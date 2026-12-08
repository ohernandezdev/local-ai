//! `local-ai monitor`: live dashboard for the local AI services.
//! Data: nvidia-smi, llama.cpp router (/models, /slots, /metrics), ComfyUI (/queue, /system_stats), the systemd
//! journal of the llm/comfy units (timings, progress, load events), systemd's view of the LLM cgroup's RAM and cap
//! (and of `local-ai run` scopes), /proc/meminfo.

mod journal;
mod render;
mod tui;

use crate::config::Config;
use crate::http;
use crate::memory;
use crate::system;
use crate::text::{self, Obj, show, truthy};
use journal::Journal;
use serde_json::{Value, json};
use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub use render::frame_lines;

/// Ports and units the monitor watches, from the CLI config.
pub struct Targets {
    /// (service, port text) in config order: llm, comfy, then firecrawl when enabled.
    pub ports: Vec<(String, String)>,
    pub llm_unit: String,
    pub comfy_unit: String,
}

impl Targets {
    fn from(cfg: &Config) -> Self {
        let unit = |name: &str, default: &str| {
            let svc = cfg.svc(name);
            let u = if svc.has_unit() { svc.unit_arg() } else { "" };
            if u.is_empty() {
                default.to_string()
            } else {
                u.to_string()
            }
        };
        Targets {
            ports: cfg
                .services
                .iter()
                .map(|s| (s.name.clone(), s.port.clone()))
                .collect(),
            llm_unit: unit("llm", "local-ai-llm.service"),
            comfy_unit: unit("comfy", "local-ai-comfy.service"),
        }
    }

    fn port(&self, svc: &str) -> Option<&str> {
        self.ports
            .iter()
            .find(|(n, _)| n == svc)
            .map(|(_, p)| p.as_str())
    }

    fn llm(&self) -> String {
        format!("http://127.0.0.1:{}", self.port("llm").unwrap_or("8080"))
    }

    fn comfy(&self) -> String {
        format!("http://127.0.0.1:{}", self.port("comfy").unwrap_or("8188"))
    }
}

type Shared = Arc<Mutex<Journal>>;

/// Follow the units' journal in a thread (`journalctl -f`, last 600 lines first).
fn start_journal(t: &Targets) -> Shared {
    let j: Shared = Arc::new(Mutex::new(Journal::new()));
    let child = Command::new("journalctl")
        .args([
            "--user",
            "-f",
            "-n",
            "600",
            "-o",
            "short-iso",
            "-u",
            &t.llm_unit,
            "-u",
            &t.comfy_unit,
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn();
    if let Ok(mut child) = child {
        crate::JOURNAL_PID.store(child.id() as i32, Ordering::SeqCst);
        let out = child.stdout.take();
        let jj = j.clone();
        std::thread::spawn(move || {
            let Some(out) = out else { return };
            let mut r = BufReader::new(out);
            let mut buf = Vec::new();
            loop {
                buf.clear();
                match r.read_until(b'\n', &mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {
                        let line = String::from_utf8_lossy(&buf);
                        let line = line.strip_suffix('\n').unwrap_or(&line);
                        if let Ok(mut g) = jj.lock() {
                            g.feed(line);
                        }
                    }
                }
            }
            let _ = child.wait();
        });
    }
    j
}

fn unit_state(unit: &str) -> (String, Value) {
    let out = system::run_stdout(
        &[
            "systemctl",
            "--user",
            "show",
            unit,
            "-p",
            "ActiveState",
            "-p",
            "ActiveEnterTimestampMonotonic",
        ],
        None,
    )
    .unwrap_or_else(|| {
        crate::crash(
            "FileNotFoundError",
            "[Errno 2] No such file or directory: 'systemctl'",
        )
    });
    let mut vals: Vec<(String, String)> = Vec::new();
    for l in text::splitlines(text::strip(&out)) {
        if let Some((k, v)) = l.split_once('=') {
            match vals.iter_mut().find(|(kk, _)| kk == k) {
                Some(e) => e.1 = v.to_string(),
                None => vals.push((k.to_string(), v.to_string())),
            }
        }
    }
    let get = |k: &str| vals.iter().find(|(kk, _)| kk == k).map(|(_, v)| v.clone());
    let state = get("ActiveState").unwrap_or_else(|| "unknown".into());
    let raw = get("ActiveEnterTimestampMonotonic").unwrap_or_else(|| "0".into());
    let up = match text::strip(&raw).parse::<i64>() {
        Ok(n) if n != 0 => text::float_value(system::monotonic() - n as f64 / 1e6),
        _ => Value::Null,
    };
    (state, up)
}

/// Parse the monitor's nvidia-smi query; None if it does not have the expected fields.
pub fn parse_gpu(out: &str) -> Option<Value> {
    let q: Vec<&str> = text::strip(out).split(", ").collect();
    let n = |i: usize| -> Option<i64> { Some(text::round_int(text::parse_float(q.get(i)?)?)) };
    Some(
        json!({"name": q.first()?.replace("NVIDIA GeForce ", ""), "util": n(1)?, "used": n(2)?, "total": n(3)?,
                "temp": n(4)?, "power": text::float_value(text::parse_float(q.get(5)?)?), "sm": n(6)?, "mem": n(7)?}),
    )
}

fn gpu() -> Option<Value> {
    let out = system::run_stdout(
        &[
            "nvidia-smi",
            "--query-gpu=name,utilization.gpu,memory.used,memory.total,temperature.gpu,power.draw,clocks.sm,clocks.mem",
            "--format=csv,noheader,nounits",
        ],
        Some(Duration::from_secs(3)),
    )?;
    parse_gpu(&out)
}

fn metrics(t: &Targets, model: &str) -> Value {
    let Some(Value::String(txt)) = http::get(&format!("{}/metrics?model={model}", t.llm()), 1.5)
    else {
        return Value::Null;
    };
    if !txt.contains("llamacpp") {
        return Value::Null;
    }
    let mut out = Obj::new();
    for line in text::splitlines(&txt) {
        if line.starts_with("llamacpp:") {
            let (k, v) = line.split_once(' ').unwrap_or((line, ""));
            if let Some(x) = text::parse_float(v) {
                out.insert(
                    k.split_once(':').map(|x| x.1).unwrap_or("").to_string(),
                    text::float_value(x),
                );
            }
        }
    }
    Value::Object(out)
}

/// The key a JSON object gets for a model id (ids are strings; other values are written the way JSON keys are).
fn key_of(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => "null".into(),
        Value::Bool(b) => b.to_string(),
        other => show(other),
    }
}

fn snapshot(j: &Shared, t: &Targets) -> Value {
    let mut s = Obj::new();
    s.insert("time".into(), json!(system::local_hms()));
    s.insert("services".into(), json!({}));
    s.insert("gpu".into(), gpu().unwrap_or(Value::Null));
    s.insert("llm".into(), Value::Null);
    s.insert("comfy".into(), Value::Null);
    let mut mem = Obj::new();
    mem.insert("llm".into(), memory::unit_memory(&t.llm_unit));
    mem.insert("runs".into(), memory::run_scopes());
    mem.extend(memory::system_memory());
    s.insert("memory".into(), Value::Object(mem));
    let mut svcs = Obj::new();
    for (svc, unit) in [("llm", &t.llm_unit), ("comfy", &t.comfy_unit)] {
        let (state, up) = unit_state(unit);
        let path = if svc == "llm" {
            "health"
        } else {
            "system_stats"
        };
        let healthy = http::get(
            &format!("http://127.0.0.1:{}/{path}", t.port(svc).unwrap_or("")),
            1.5,
        )
        .is_some();
        svcs.insert(
            svc.into(),
            json!({"state": state, "healthy": healthy, "uptime_s": up}),
        );
    }
    if let Some(p) = t.port("firecrawl") {
        let healthy = http::get(&format!("http://127.0.0.1:{p}/"), 1.0).is_some();
        svcs.insert(
            "firecrawl".into(),
            json!({"state": "docker", "healthy": healthy, "uptime_s": null}),
        );
    }
    let llm_healthy = truthy(&svcs["llm"]["healthy"]);
    let comfy_healthy = truthy(&svcs["comfy"]["healthy"]);
    s.insert("services".into(), Value::Object(svcs));

    if llm_healthy {
        let models = match http::get(&format!("{}/models", t.llm()), 1.5) {
            Some(v) if truthy(&v) => match v {
                Value::Object(o) => o.get("data").cloned().unwrap_or(json!([])),
                other => crate::crash(
                    "AttributeError",
                    &format!("'{}' object has no attribute 'get'", kind(&other)),
                ),
            },
            _ => json!([]),
        };
        let mut mstate = Obj::new();
        for m in text::iterate(&models) {
            let id = match &m {
                Value::Object(o) => o
                    .get("id")
                    .unwrap_or_else(|| crate::crash("KeyError", "'id'")),
                Value::Array(_) => crate::crash(
                    "TypeError",
                    "list indices must be integers or slices, not str",
                ),
                Value::String(_) => {
                    crate::crash("TypeError", "string indices must be integers, not 'str'")
                }
                other => crate::crash(
                    "TypeError",
                    &format!("'{}' object is not subscriptable", text::type_name(other)),
                ),
            };
            let st = match m.get("status") {
                None => Value::Null,
                Some(Value::Object(o)) => o.get("value").cloned().unwrap_or(Value::Null),
                Some(other) => crate::crash(
                    "AttributeError",
                    &format!("'{}' object has no attribute 'get'", kind(other)),
                ),
            };
            mstate.insert(key_of(id), st);
        }
        let loaded: Vec<String> = mstate
            .iter()
            .filter(|(_, v)| matches!(v.as_str(), Some("loaded" | "loading" | "sleeping")))
            .map(|(k, _)| k.clone())
            .collect();
        let mut llm = Obj::new();
        llm.insert("models".into(), Value::Object(mstate.clone()));
        llm.insert("slot".into(), Value::Null);
        llm.insert("metrics".into(), Value::Null);
        if let Some(first) = loaded.first()
            && mstate[first].as_str() == Some("loaded")
        {
            if let Some(Value::Array(slots)) =
                http::get(&format!("{}/slots?model={first}", t.llm()), 1.5)
                && let Some(s0) = slots.first()
            {
                let mut slot = Obj::new();
                for k in [
                    "is_processing",
                    "id_task",
                    "n_ctx",
                    "n_prompt_tokens",
                    "n_prompt_tokens_cache",
                    "n_prompt_tokens_processed",
                ] {
                    slot.insert(
                        k.into(),
                        text::dict_get(s0, k).cloned().unwrap_or(Value::Null),
                    );
                }
                // remember prompt/cache size per task to join with the finished-request timings
                if truthy(&slot["is_processing"])
                    && let Some(task) = slot["id_task"].as_i64().or_else(|| {
                        slot["id_task"]
                            .as_f64()
                            .filter(|f| f.fract() == 0.0)
                            .map(|f| f as i64)
                    })
                {
                    let mut g = j.lock().unwrap();
                    let p = g.partial.entry(task).or_default();
                    p.insert("prompt".into(), slot["n_prompt_tokens"].clone());
                    p.insert("cache".into(), slot["n_prompt_tokens_cache"].clone());
                }
                llm.insert("slot".into(), Value::Object(slot));
            }
            llm.insert("metrics".into(), metrics(t, first));
        }
        s.insert("llm".into(), Value::Object(llm));
    }

    if comfy_healthy {
        let q = http::get(&format!("{}/queue", t.comfy()), 1.5)
            .filter(truthy)
            .unwrap_or(json!({}));
        let st = http::get(&format!("{}/system_stats", t.comfy()), 1.5)
            .filter(truthy)
            .unwrap_or(json!({}));
        let list = json!([]);
        let len = |v: &Value, k: &str| text::len_of(text::dict_get(v, k).unwrap_or(&list));
        let (running, pending) = (len(&q, "queue_running"), len(&q, "queue_pending"));
        let devices = text::dict_get(&st, "devices")
            .cloned()
            .unwrap_or(Value::Null);
        let dev = if truthy(&devices) {
            match &devices {
                Value::Array(a) => a[0].clone(),
                Value::String(s) => json!(s.chars().next().map(String::from).unwrap_or_default()),
                Value::Object(o) => o
                    .get("0")
                    .cloned()
                    .unwrap_or_else(|| crate::crash("KeyError", "0")),
                other => crate::crash(
                    "TypeError",
                    &format!("'{}' object is not subscriptable", text::type_name(other)),
                ),
            }
        } else {
            json!({})
        };
        let vf = text::dict_get(&dev, "vram_free")
            .cloned()
            .unwrap_or(json!(0));
        let vram_free = text::as_f64(&vf).unwrap_or_else(|| {
            crate::crash(
                "TypeError",
                &format!(
                    "unsupported operand type(s) for /: '{}' and 'float'",
                    text::type_name(&vf)
                ),
            )
        });
        let last = j.lock().unwrap().comfy_last;
        s.insert(
            "comfy".into(),
            json!({"running": running, "pending": pending,
                   "vram_free_gb": text::float_value(text::round_to(vram_free / 1e9, 1)),
                   "last_s": last.map(text::float_value)}),
        );
    }
    let g = j.lock().unwrap();
    s.insert("live".into(), Value::Object(g.live.clone()));
    s.insert(
        "requests".into(),
        Value::Array(g.requests.iter().cloned().map(Value::Object).collect()),
    );
    s.insert("moe_cache_mib".into(), json!(g.moe_cache_mib));
    let n = g.lines.len();
    s.insert(
        "log".into(),
        json!(
            g.lines
                .iter()
                .skip(n.saturating_sub(60))
                .collect::<Vec<_>>()
        ),
    );
    Value::Object(s)
}

fn kind(v: &Value) -> &'static str {
    match v {
        Value::Array(_) => "list",
        Value::String(_) => "str",
        Value::Number(n) if n.is_f64() => "float",
        Value::Number(_) => "int",
        Value::Bool(_) => "bool",
        Value::Null => "NoneType",
        Value::Object(_) => "dict",
    }
}

/// One NDJSON line, flushed; false once stdout is gone (the reader quit).
fn out(v: &Value) -> bool {
    crate::out::line_now(&text::dumps(v))
}

/// NDJSON event stream for agents: one JSON object per line, flushed immediately.
fn watch(j: &Shared, t: &Targets) {
    let heartbeat = 10.0;
    system::sleep(1.5);
    j.lock().unwrap().backlog_done = true;
    let mut prev: Option<Obj> = None;
    let mut last_beat = 0.0;
    loop {
        let s = snapshot(j, t);
        let mut state = Obj::new();
        for (k, v) in s["services"].as_object().unwrap() {
            state.insert(k.clone(), v["healthy"].clone());
        }
        if truthy(&s["llm"]) {
            let mut l: Vec<String> = s["llm"]["models"]
                .as_object()
                .unwrap()
                .iter()
                .filter(|(_, v)| v.as_str() == Some("loaded"))
                .map(|(k, _)| k.clone())
                .collect();
            l.sort();
            state.insert("llm_loaded".into(), json!(l));
        }
        if prev.as_ref() != Some(&state) {
            let mut e = Obj::new();
            e.insert("event".into(), json!("state"));
            e.insert("time".into(), s["time"].clone());
            e.extend(state.clone());
            if !out(&Value::Object(e)) {
                return;
            }
            prev = Some(state);
        }
        let evs: Vec<Value> = j.lock().unwrap().events.drain(..).collect();
        for e in evs {
            if !out(&e) {
                return;
            }
        }
        if system::now() - last_beat >= heartbeat {
            let g = &s["gpu"];
            let sl = &s["llm"]["slot"];
            let live = if truthy(&s["live"]) {
                s["live"].clone()
            } else {
                Value::Null
            };
            let m = &s["memory"];
            let beat = json!({"event": "heartbeat", "time": s["time"], "gpu_util": g.get("util").cloned(),
                              "vram_used_mib": g.get("used").cloned(),
                              "llm_ram_bytes": m["llm"]["current_bytes"], "llm_ram_max_bytes": m["llm"]["max_bytes"],
                              "mem_available_bytes": m["available_bytes"], "runs": m["runs"].as_array().map(Vec::len),
                              "llm_processing": sl.get("is_processing").cloned(), "live": live});
            if !out(&beat) {
                return;
            }
            last_beat = system::now();
        }
        system::sleep(1.0);
    }
}

pub fn main(args: &[String], cfg: &Config) -> i32 {
    let t = Targets::from(cfg);
    let j = start_journal(&t);
    let has = |f: &str| args.iter().any(|a| a == f);
    if has("--watch") {
        crate::SIGINT_EXIT.store(0, Ordering::SeqCst); // Ctrl-C ends the stream normally
        watch(&j, &t);
        return 0;
    }
    if has("--once") || has("--json") {
        system::sleep(1.5); // let the journal backlog arrive
        let mut s = snapshot(&j, &t);
        if has("--json") {
            s.as_object_mut().unwrap().shift_remove("log");
            crate::say!("{}", text::dumps_pretty(&s));
        } else {
            for (line, _) in frame_lines(&s, 160, 60, false, &t.ports) {
                crate::say!("{line}");
            }
        }
        return 0;
    }
    let mut interval = 1.0;
    if let Some(i) = args.iter().position(|a| a == "--interval")
        && let Some(v) = args.get(i + 1).and_then(|v| text::parse_float(v))
    {
        interval = if v.is_nan() { 0.3 } else { v.max(0.3) };
    }
    tui::run(&j, &t, interval)
}

pub(crate) fn snapshot_for_tui(j: &Shared, t: &Targets) -> Value {
    snapshot(j, t)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gpu_decimal_fields_are_accepted() {
        let g = parse_gpu("NVIDIA GeForce RTX 5070, 5, 956.0, 12227, 35.97, 27.00, 2520, 14001")
            .unwrap();
        assert_eq!(
            g,
            json!({"name": "RTX 5070", "util": 5, "used": 956, "total": 12227, "temp": 36, "power": 27.0,
                   "sm": 2520, "mem": 14001})
        );
        assert_eq!(text::dumps(&g["power"]), "27.0");
    }
}
