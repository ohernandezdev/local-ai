//! Follows the llm/comfy units' journal and turns lines into requests, live progress and events.

use crate::system;
use crate::text::{self, Obj};
use regex::Regex;
use serde_json::{Value, json};
use std::collections::{HashMap, VecDeque};
use std::sync::LazyLock;

struct Patterns {
    final_pp: Regex,
    final_tg: Regex,
    total: Regex,
    progress: Regex,
    gen_: Regex,
    comfy_done: Regex,
    moecache: Regex,
    select: Regex,
    launch: Regex,
    prefix: Regex,
    model_log: Regex,
}

static RE: LazyLock<Patterns> = LazyLock::new(|| {
    Patterns {
    final_pp: Regex::new(r"task (\d+) \| prompt eval time =\s*([\d.]+) ms /\s*(\d+) tokens.*?([\d.]+) tokens per second")
        .unwrap(),
    final_tg: Regex::new(r"task (\d+) \|\s+eval time =\s*([\d.]+) ms /\s*(\d+) tokens.*?([\d.]+) tokens per second")
        .unwrap(),
    total: Regex::new(r"task (\d+) \|\s+total time =\s*([\d.]+) ms").unwrap(),
    progress: Regex::new(
        r"task (\d+) \| prompt processing, n_tokens =\s*(\d+), progress = ([\d.]+), t =\s*([\d.]+) s /\s*([\d.]+)",
    )
    .unwrap(),
    gen_: Regex::new(r"task (\d+) \| n_gen =\s*(\d+), tg =\s*([\d.]+) t/s").unwrap(),
    comfy_done: Regex::new(r"Prompt executed in ([\d.]+) seconds").unwrap(),
    moecache: Regex::new(r"moe cache auto: .*?cache (\d+) MiB").unwrap(),
    select: Regex::new(r"selected slot by LCP similarity, f_sim_best = ([\d.]+)").unwrap(),
    launch: Regex::new(r"task (\d+) \| processing task").unwrap(),
    prefix: Regex::new(r"^\d{4}-\d\d-\d\dT(\d\d:\d\d:\d\d)\S*\s+\S+\s+[^:]+:\s?").unwrap(),
    model_log: Regex::new(
        r"load_model: loading model|server_run_i: model loaded|exiting due to model loading error|failed to load",
    )
    .unwrap(),
}
});

#[derive(Default)]
pub struct Journal {
    /// Raw journal messages (without the timestamp/host prefix), newest last; at most 400.
    pub lines: VecDeque<String>,
    /// Finished LLM requests; at most 200.
    pub requests: VecDeque<Obj>,
    /// task id -> request being built.
    pub partial: HashMap<i64, Obj>,
    /// Latest progress for the running task.
    pub live: Obj,
    pub comfy_last: Option<f64>,
    /// Cache share announced for the next task.
    pub pending_sim: Option<f64>,
    pub moe_cache_mib: Option<i64>,
    /// For --watch (agents); at most 1000.
    pub events: VecDeque<Value>,
    /// Journal history replayed; only new lines become events.
    pub backlog_done: bool,
    /// A line with a malformed number stopped the reader for good (as it always has): nothing is read after it.
    pub dead: bool,
}

fn push_bounded<T>(q: &mut VecDeque<T>, v: T, max: usize) {
    if q.len() == max {
        q.pop_front();
    }
    q.push_back(v);
}

/// The numbers in a matched line; the first one that does not parse is reported and ends the reader.
fn f(s: &str, bad: &mut Option<String>) -> Option<f64> {
    let v = s.parse().ok();
    if v.is_none() && bad.is_none() {
        *bad = Some(format!(
            "could not convert string to float: {}",
            text::quoted(s)
        ));
    }
    v
}

fn i(s: &str, bad: &mut Option<String>) -> Option<i64> {
    let v = s.parse().ok();
    if v.is_none() && bad.is_none() {
        *bad = Some(format!(
            "invalid literal for int() with base 10: {}",
            text::quoted(s)
        ));
    }
    v
}

impl Journal {
    pub fn new() -> Self {
        Self::default()
    }

    fn partial(&mut self, task: i64) -> &mut Obj {
        self.partial.entry(task).or_default()
    }

    pub fn feed(&mut self, raw: &str) {
        if self.dead {
            return;
        }
        let mut bad = None;
        self.feed_line(raw, &mut bad);
        if let Some(msg) = bad {
            self.dead = true;
            eprintln!("Exception in thread Thread-1:\nValueError: {msg}");
        }
    }

    fn feed_line(&mut self, raw: &str, bad: &mut Option<String>) {
        let (when, line) = match RE.prefix.captures(raw) {
            Some(m) => (m[1].to_string(), raw[m.get(0).unwrap().end()..].to_string()),
            None => (system::local_hms(), raw.to_string()),
        };
        push_bounded(&mut self.lines, line.clone(), 400);
        let line = line.as_str();
        if let Some(m) = RE.moecache.captures(line) {
            self.moe_cache_mib = i(&m[1], bad);
            return;
        }
        if let Some(m) = RE.select.captures(line) {
            self.pending_sim = f(&m[1], bad);
            return;
        }
        if let Some(m) = RE.launch.captures(line) {
            if let (Some(sim), Some(t)) = (self.pending_sim, i(&m[1], bad)) {
                self.partial(t).insert("sim".into(), text::float_value(sim));
            }
            self.pending_sim = None;
            return;
        }
        if let Some(m) = RE.progress.captures(line) {
            if let (Some(t), Some(p), Some(pp)) = (i(&m[1], bad), f(&m[3], bad), f(&m[5], bad)) {
                self.live = obj(
                    json!({"task": t, "phase": "prompt", "progress": text::float_value(p),
                                       "pp": text::float_value(pp), "t": text::float_value(system::now())}),
                );
            }
            return;
        }
        if let Some(m) = RE.gen_.captures(line) {
            if let (Some(t), Some(n), Some(tg)) = (i(&m[1], bad), i(&m[2], bad), f(&m[3], bad)) {
                self.live = obj(
                    json!({"task": t, "phase": "gen", "n_gen": n, "tg": text::float_value(tg),
                                       "t": text::float_value(system::now())}),
                );
            }
            return;
        }
        if let Some(m) = RE.final_pp.captures(line) {
            if let (Some(t), Some(n), Some(pp)) = (i(&m[1], bad), i(&m[3], bad), f(&m[4], bad)) {
                let p = self.partial(t);
                p.insert("pp_tokens".into(), json!(n));
                p.insert("pp".into(), text::float_value(pp));
            }
            return;
        }
        if let Some(m) = RE.final_tg.captures(line) {
            if let (Some(t), Some(n), Some(tg)) = (i(&m[1], bad), i(&m[3], bad), f(&m[4], bad)) {
                let p = self.partial(t);
                p.insert("gen".into(), json!(n));
                p.insert("tg".into(), text::float_value(tg));
            }
            return;
        }
        if let Some(m) = RE.total.captures(line) {
            let (Some(t), Some(ms)) = (i(&m[1], bad), f(&m[2], bad)) else {
                return;
            };
            let mut req = self.partial.remove(&t).unwrap_or_default();
            req.insert("task".into(), json!(t));
            req.insert("total_s".into(), text::float_value(ms / 1000.0));
            req.insert("when".into(), json!(when));
            // prompt/cache from the log when the monitor did not see the slot live:
            // f_sim = share of the new prompt reused from cache; processed tokens = the rest
            if !req.contains_key("prompt")
                && let Some(ppt) = req.get("pp_tokens").and_then(Value::as_i64)
            {
                let sim = req.get("sim").and_then(text::as_f64).unwrap_or(0.0);
                let total = if sim < 0.999 {
                    text::round_int(ppt as f64 / (1.0 - sim))
                } else {
                    ppt
                };
                req.insert("prompt".into(), json!(total));
                req.insert("cache".into(), json!(total - ppt));
                req.insert("estimated".into(), json!(true));
            }
            if self.backlog_done {
                let mut e = Obj::new();
                e.insert("event".into(), json!("llm_request_done"));
                e.extend(req.clone());
                push_bounded(&mut self.events, Value::Object(e), 1000);
            }
            push_bounded(&mut self.requests, req, 200);
            self.live = Obj::new();
            return;
        }
        if let Some(m) = RE.comfy_done.captures(line) {
            let Some(secs) = f(&m[1], bad) else { return };
            self.comfy_last = Some(secs);
            if self.backlog_done {
                push_bounded(
                    &mut self.events,
                    json!({"event": "comfy_prompt_done", "when": when, "seconds": text::float_value(secs)}),
                    1000,
                );
            }
            return;
        }
        if self.backlog_done && RE.model_log.is_match(line) {
            push_bounded(
                &mut self.events,
                json!({"event": "llm_model_log", "when": when, "line": text::head(line, 200)}),
                1000,
            );
        }
    }
}

pub fn obj(v: Value) -> Obj {
    match v {
        Value::Object(o) => o,
        _ => Obj::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Real llama.cpp router journal lines (Inkling 2 Mini, Unsloth b12776).
    const P: &str = "2026-11-28T17:46:30+01:00 host llm-server[1]: [55581] 19.25.765.940 I ";

    fn request() -> Vec<String> {
        [
            "slot       select: id  0 | task -1 | selected slot by LCP similarity, f_sim_best = 0.972 (> 0.100 thold), f_keep = 1.000",
            "slot launch_slot_: id  0 | task 21016 | processing task, is_child = 0",
            "slot print_timing: id  0 | task 21016 | prompt processing, n_tokens =   4096, progress = 0.94, t =   3.12 s / 1313.08 tokens per second",
            "slot print_timing: id  0 | task 21016 | n_gen =    224, tg =  74.24 t/s, tg_3s =  74.57 t/s",
            "slot print_timing: id  0 | task 21016 | prompt eval time =    1512.00 ms /  1587 tokens (    0.95 ms per token,  1049.49 tokens per second)",
            "slot print_timing: id  0 | task 21016 |        eval time =   73259.00 ms /  5460 tokens (   13.42 ms per token,    74.52 tokens per second)",
            "slot print_timing: id  0 | task 21016 |       total time =   74771.12 ms /  7047 tokens",
        ]
        .iter()
        .map(|l| format!("{P}{l}"))
        .collect()
    }

    #[test]
    fn full_request_is_parsed() {
        let mut j = Journal::new();
        let req = request();
        for line in &req[..4] {
            j.feed(line);
        }
        assert_eq!(j.live["phase"], "gen");
        assert_eq!(j.live["n_gen"], 224);
        for line in &req[4..] {
            j.feed(line);
        }
        assert!(j.live.is_empty());
        let r = j.requests.back().unwrap();
        assert_eq!(r["when"], "17:46:30");
        assert_eq!(r["pp_tokens"], 1587);
        assert!((r["tg"].as_f64().unwrap() - 74.52).abs() < 1e-7);
        assert_eq!(r["gen"], 5460);
        // f_sim 0.972 of the prompt came from cache, 1587 tokens were processed -> ~56.7k prompt
        assert_eq!(r["estimated"], true);
        let want = (1587.0f64 / (1.0 - 0.972)).round() as i64;
        assert!((r["prompt"].as_i64().unwrap() - want).abs() <= 1);
        assert_eq!(
            r["cache"].as_i64().unwrap(),
            r["prompt"].as_i64().unwrap() - 1587
        );
    }

    #[test]
    fn events_only_after_backlog() {
        let mut j = Journal::new();
        for line in request() {
            j.feed(&line);
        }
        assert_eq!(j.events.len(), 0);
        j.backlog_done = true;
        for line in request() {
            j.feed(&line.replace("21016", "21017"));
        }
        let names: Vec<&str> = j
            .events
            .iter()
            .map(|e| e["event"].as_str().unwrap())
            .collect();
        assert_eq!(names, ["llm_request_done"]);
    }

    #[test]
    fn moe_cache_and_comfy_lines() {
        let mut j = Journal::new();
        j.feed(&format!(
            "{P}common_params_fit_impl: moe cache auto: all routed experts in host RAM, cache 7759 MiB (margin 1024 MiB)"
        ));
        j.feed("2026-11-28T17:26:08+01:00 host comfyui[2]: [INFO] Prompt executed in 8.21 seconds");
        assert_eq!(j.moe_cache_mib, Some(7759));
        assert!((j.comfy_last.unwrap() - 8.21).abs() < 1e-9);
    }

    #[test]
    fn a_malformed_number_stops_the_reader() {
        let mut j = Journal::new();
        j.feed("2026-11-28T17:26:08+01:00 host comfyui[2]: Prompt executed in 1.2.3 seconds");
        j.feed("2026-11-28T17:26:09+01:00 host comfyui[2]: Prompt executed in 8.21 seconds");
        assert!(j.dead);
        assert_eq!(j.comfy_last, None);
        assert_eq!(j.lines.len(), 1);
    }

    #[test]
    fn request_done_event_keeps_field_order() {
        let mut j = Journal::new();
        j.backlog_done = true;
        for line in request() {
            j.feed(&line);
        }
        assert_eq!(
            text::dumps(&j.events[0]),
            "{\"event\": \"llm_request_done\", \"sim\": 0.972, \"pp_tokens\": 1587, \"pp\": 1049.49, \"gen\": 5460, \
             \"tg\": 74.52, \"task\": 21016, \"total_s\": 74.77112, \"when\": \"17:46:30\", \"prompt\": 56679, \
             \"cache\": 55092, \"estimated\": true}"
        );
    }
}
