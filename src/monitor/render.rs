//! The dashboard as rows of (text, style): the same rows feed the TUI and `monitor --once`.

use crate::memory::{bar, fmt_mem};
use crate::text::{self, as_f64, show, truthy};
use regex::Regex;
use serde_json::Value;
use std::sync::LazyLock;

pub type Row = (String, Option<&'static str>);

const GIB: f64 = crate::config::GIB;

/// Compact count: 1.2M, 3.4K, 56; "-" for none.
pub fn fmt_k(n: &Value) -> String {
    if n.is_null() {
        return "-".into();
    }
    let n = as_f64(n)
        .or_else(|| n.as_str().and_then(text::parse_float))
        .unwrap_or(0.0);
    if n >= 1e6 {
        format!("{}M", text::fmt_f(n / 1e6, 1))
    } else if n >= 1e3 {
        format!("{}K", text::fmt_f(n / 1e3, 1))
    } else {
        text::fmt_f(n, 0)
    }
}

fn num(v: &Value) -> f64 {
    as_f64(v).unwrap_or(0.0)
}

/// `v` or `default` when the key is missing (a present null stays null).
fn get_or<'a>(o: &'a Value, k: &str, default: &'a Value) -> &'a Value {
    o.get(k).unwrap_or(default)
}

static LOG_PREFIX: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\[\d+\] [\d.]+ [IWE] ").unwrap());

/// Rows for one frame; style in {"title", "ok", "warn", "bad", "dim", None}. `ports` maps service -> port text.
pub fn frame_lines(
    s: &Value,
    width: usize,
    height: usize,
    big_log: bool,
    ports: &[(String, String)],
) -> Vec<Row> {
    let mut rows: Vec<Row> = Vec::new();
    let limit = width as i64 - 1;
    let add = |rows: &mut Vec<Row>, t: String, st: Option<&'static str>| {
        rows.push((text::head(&t, limit), st))
    };
    let zero = Value::from(0);
    let port_of = |svc: &str| {
        ports
            .iter()
            .find(|(n, _)| n == svc)
            .map(|(_, p)| p.clone())
            .unwrap_or_default()
    };

    add(
        &mut rows,
        format!(" local-ai monitor   {}   q quit · l logs", show(&s["time"])),
        Some("title"),
    );
    add(&mut rows, String::new(), None);
    if !big_log {
        add(&mut rows, "SERVICES".into(), Some("title"));
        if let Some(svcs) = s["services"].as_object() {
            for (svc, e) in svcs {
                let healthy = truthy(&e["healthy"]);
                let state = e["state"].as_str().unwrap_or("");
                let (mark, st, word) = if healthy {
                    ("●", "ok", "up")
                } else if matches!(state, "activating" | "reloading" | "active") {
                    ("◐", "warn", "starting")
                } else {
                    ("○", "bad", "down")
                };
                let mut up = String::new();
                if truthy(&e["uptime_s"]) && healthy {
                    let m = (num(&e["uptime_s"]) / 60.0).floor() as i64;
                    up = if m >= 60 {
                        format!("{}h{:02}m", m.div_euclid(60), m.rem_euclid(60))
                    } else {
                        format!("{m}m")
                    };
                }
                let mut extra = String::new();
                if svc == "llm" && truthy(&s["llm"]) {
                    let act: Vec<String> = s["llm"]["models"]
                        .as_object()
                        .map(|m| {
                            m.iter()
                                .filter(|(_, v)| {
                                    matches!(v.as_str(), Some("loaded" | "loading" | "sleeping"))
                                })
                                .map(|(k, v)| format!("{k} ({})", show(v)))
                                .collect()
                        })
                        .unwrap_or_default();
                    extra = format!(
                        "  {}",
                        if act.is_empty() {
                            "no model loaded (loads on first request)".to_string()
                        } else {
                            act.join(", ")
                        }
                    );
                }
                add(
                    &mut rows,
                    format!(
                        "  {mark} {} {} {}  :{}{extra}",
                        text::ljust(svc, 10),
                        text::ljust(word, 10),
                        text::rjust(&up, 6),
                        port_of(svc)
                    ),
                    Some(st),
                );
            }
        }
        add(&mut rows, String::new(), None);
        let g = &s["gpu"];
        add(&mut rows, "GPU".into(), Some("title"));
        if truthy(g) {
            let (used, total) = (num(&g["used"]), num(&g["total"]));
            if total == 0.0 {
                crate::crash("ZeroDivisionError", "division by zero");
            }
            add(
                &mut rows,
                format!(
                    "  {}  util {}%  VRAM [{}] {}/{} GB  {}°C  {} W  core {} MHz  memory {} MHz",
                    show(&g["name"]),
                    text::rjust(&show(&g["util"]), 3),
                    bar(Some(used / total), 18),
                    text::fmt_f(used / 1024.0, 1),
                    text::fmt_f(total / 1024.0, 1),
                    show(&g["temp"]),
                    text::fmt_f(num(&g["power"]), 0),
                    show(&g["sm"]),
                    show(&g["mem"])
                ),
                if num(&g["temp"]) >= 80.0 {
                    Some("warn")
                } else {
                    None
                },
            );
        } else {
            add(&mut rows, "  nvidia-smi not available".into(), Some("bad"));
        }
        add(&mut rows, String::new(), None);
        let mem = s.get("memory").unwrap_or(&Value::Null);
        if truthy(mem) {
            add(&mut rows, "MEMORY".into(), Some("title"));
            let lm = &mem["llm"];
            let max = num(&lm["max_bytes"]);
            let near = truthy(&lm["active"])
                && truthy(&lm["max_bytes"])
                && (if lm["current_bytes"].is_null() {
                    0.0
                } else {
                    num(&lm["current_bytes"])
                }) >= 0.9 * max;
            let bad = near || (truthy(&lm["active"]) && lm["max_bytes"].is_null());
            add(
                &mut rows,
                format!("  llm cgroup   {}", fmt_mem(lm, 18)),
                if bad { Some("bad") } else { None },
            );
            for r in mem["runs"].as_array().into_iter().flatten() {
                add(
                    &mut rows,
                    format!(
                        "  run scope    {}  {}: {}",
                        fmt_mem(r, 18),
                        show(&r["unit"]),
                        text::head(
                            &text::skip(&show(&r["description"]), "local-ai run: ".len()),
                            60
                        )
                    ),
                    Some("warn"),
                );
            }
            let avail = num(&mem["available_bytes"]);
            add(
                &mut rows,
                format!(
                    "  system       {} of {} GiB available",
                    text::fmt_f(avail / GIB, 1),
                    text::fmt_f(num(&mem["total_bytes"]) / GIB, 1)
                ),
                if avail < 8.0 * GIB { Some("bad") } else { None },
            );
            add(&mut rows, String::new(), None);
        }
        if truthy(&s["llm"]) {
            add(&mut rows, "LLM NOW".into(), Some("title"));
            let sl = &s["llm"]["slot"];
            let live = &s["live"];
            if !truthy(sl) {
                add(&mut rows, "  no model loaded".into(), Some("dim"));
            } else {
                let processing = truthy(&sl["is_processing"]);
                let phase = live.get("phase").and_then(Value::as_str);
                let (state, st) = if processing && phase == Some("gen") {
                    (
                        format!(
                            "generating · {} tokens at {} t/s",
                            show(&live["n_gen"]),
                            text::fmt_f(num(&live["tg"]), 1)
                        ),
                        "warn",
                    )
                } else if processing && phase == Some("prompt") {
                    (
                        format!(
                            "reading prompt · {}% at {} t/s",
                            text::fmt_f(num(&live["progress"]) * 100.0, 0),
                            text::fmt_f(num(&live["pp"]), 0)
                        ),
                        "warn",
                    )
                } else if processing {
                    ("processing".to_string(), "warn")
                } else {
                    ("idle".to_string(), "ok")
                };
                add(&mut rows, format!("  state: {state}"), Some(st));
                let or0 = |v: &Value| if truthy(v) { v.clone() } else { Value::from(0) };
                let p = or0(&sl["n_prompt_tokens"]);
                let c = or0(&sl["n_prompt_tokens_cache"]);
                let ctx = if truthy(&sl["n_ctx"]) {
                    sl["n_ctx"].clone()
                } else {
                    Value::from(1)
                };
                let (pf, cf, ctxf) = (num(&p), num(&c), num(&ctx));
                let hit = if truthy(&p) {
                    format!("{}%", text::fmt_f(cf / pf * 100.0, 0))
                } else {
                    "-".into()
                };
                if processing {
                    add(
                        &mut rows,
                        format!(
                            "  prompt {} tok · cache {} ({hit}) · processed {} · context [{}] {}/{}",
                            fmt_k(&p),
                            fmt_k(&c),
                            fmt_k(sl.get("n_prompt_tokens_processed").unwrap_or(&Value::Null)),
                            bar(Some(pf / ctxf), 16),
                            fmt_k(&p),
                            fmt_k(&ctx)
                        ),
                        if truthy(&p) && cf / pf >= 0.5 {
                            Some("ok")
                        } else {
                            None
                        },
                    );
                } else {
                    // idle: the slot keeps the last conversation (prompt + reply) for prefix reuse
                    add(
                        &mut rows,
                        format!(
                            "  cached context ready for reuse: {} tok · [{}] {}/{}",
                            fmt_k(&p),
                            bar(Some(pf / ctxf), 16),
                            fmt_k(&p),
                            fmt_k(&ctx)
                        ),
                        Some("dim"),
                    );
                }
                if s.get("moe_cache_mib").is_some_and(truthy) {
                    add(
                        &mut rows,
                        format!(
                            "  MoE expert cache in VRAM: {} GB (more cache = more t/s)",
                            text::fmt_f(num(&s["moe_cache_mib"]) / 1024.0, 1)
                        ),
                        Some("dim"),
                    );
                }
                let m = &s["llm"]["metrics"];
                if truthy(m) {
                    let null = Value::Null;
                    add(
                        &mut rows,
                        format!(
                            "  server: {} tok read · {} generated · {} decodes · requests in progress {}, queued {}",
                            fmt_k(get_or(m, "prompt_tokens_total", &null)),
                            fmt_k(get_or(m, "tokens_predicted_total", &null)),
                            text::fmt_f(num(get_or(m, "n_decode_total", &zero)), 0),
                            text::fmt_f(num(get_or(m, "requests_processing", &zero)), 0),
                            text::fmt_f(num(get_or(m, "requests_deferred", &zero)), 0)
                        ),
                        Some("dim"),
                    );
                } else {
                    add(
                        &mut rows,
                        "  server metrics: disabled until the next `local-ai restart llm`".into(),
                        Some("dim"),
                    );
                }
            }
            add(&mut rows, String::new(), None);
            let reqs: Vec<&Value> = s["requests"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|r| r.get("tg").is_some() || r.get("pp").is_some())
                .collect();
            add(
                &mut rows,
                "RECENT REQUESTS (~ = estimated from the log)".into(),
                Some("title"),
            );
            add(
                &mut rows,
                format!(
                    "  {}{}{}{}{}{}{}",
                    text::ljust("time", 9),
                    text::rjust("prompt", 8),
                    text::rjust("cache", 8),
                    text::rjust("prefill t/s", 13),
                    text::rjust("gen", 7),
                    text::rjust("gen t/s", 9),
                    text::rjust("total", 8)
                ),
                Some("dim"),
            );
            let reserve = if truthy(&s["comfy"]) { 14 } else { 10 };
            let room = (height as i64 - rows.len() as i64 - reserve).max(1) as usize;
            let null = Value::Null;
            for r in &reqs[reqs.len().saturating_sub(room)..] {
                let p = get_or(r, "prompt", &null);
                let c = get_or(r, "cache", &null);
                let hit = if truthy(p) && !c.is_null() {
                    format!("{}%", text::fmt_f(num(c) / num(p) * 100.0, 0))
                } else {
                    "-".into()
                };
                let ptxt = format!(
                    "{}{}",
                    if truthy(get_or(r, "estimated", &null)) {
                        "~"
                    } else {
                        ""
                    },
                    fmt_k(p)
                );
                let good = truthy(p) && truthy(c) && num(c) / num(p) >= 0.5;
                add(
                    &mut rows,
                    format!(
                        "  {}{}{}{}{}{}{}s",
                        text::ljust(&show(&r["when"]), 9),
                        text::rjust(&ptxt, 8),
                        text::rjust(&hit, 8),
                        text::rjust(&text::fmt_f(num(get_or(r, "pp", &zero)), 0), 13),
                        text::rjust(&show(get_or(r, "gen", &zero)), 7),
                        text::rjust(&text::fmt_f(num(get_or(r, "tg", &zero)), 1), 9),
                        text::rjust(&text::fmt_f(num(get_or(r, "total_s", &zero)), 1), 7)
                    ),
                    if good { Some("ok") } else { None },
                );
            }
            if !reqs.is_empty() {
                let n = reqs.len() as f64;
                let read: f64 = reqs
                    .iter()
                    .map(|r| num(get_or(r, "pp_tokens", &zero)))
                    .sum();
                let cached: f64 = reqs.iter().map(|r| num(get_or(r, "cache", &zero))).sum();
                let gen_: f64 = reqs.iter().map(|r| num(get_or(r, "gen", &zero))).sum();
                let avg = reqs
                    .iter()
                    .map(|r| num(get_or(r, "tg", &zero)))
                    .sum::<f64>()
                    / n;
                let int_or = |x: f64| Value::from(x as i64);
                add(
                    &mut rows,
                    format!(
                        "  total: {} requests · {} tok read · {} from cache · {} generated · avg {} t/s",
                        reqs.len(),
                        fmt_k(&int_or(read)),
                        fmt_k(&int_or(cached)),
                        fmt_k(&int_or(gen_)),
                        text::fmt_f(avg, 1)
                    ),
                    Some("dim"),
                );
            } else {
                add(
                    &mut rows,
                    "  none yet: they show up here as each request finishes".into(),
                    Some("dim"),
                );
            }
            add(&mut rows, String::new(), None);
        }
        if truthy(&s["comfy"]) {
            let c = &s["comfy"];
            add(&mut rows, "COMFYUI".into(), Some("title"));
            let last = if truthy(&c["last_s"]) {
                format!("{} s", text::fmt_f(num(&c["last_s"]), 1))
            } else {
                "-".into()
            };
            add(
                &mut rows,
                format!(
                    "  queue: {} running, {} pending · last: {last} · VRAM free {} GB",
                    show(&c["running"]),
                    show(&c["pending"]),
                    show(&c["vram_free_gb"])
                ),
                if truthy(&c["running"]) {
                    Some("warn")
                } else {
                    None
                },
            );
            add(&mut rows, String::new(), None);
        }
    }
    add(&mut rows, "LOG".into(), Some("title"));
    let room = (height as i64 - rows.len() as i64 - 1).max(1) as usize;
    let log: Vec<String> = s["log"]
        .as_array()
        .into_iter()
        .flatten()
        .map(show)
        .collect();
    for line in &log[log.len().saturating_sub(room)..] {
        add(
            &mut rows,
            format!("  {}", LOG_PREFIX.replace(line, "")),
            Some("dim"),
        );
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::fmt_mem;
    use serde_json::json;

    fn ports() -> Vec<(String, String)> {
        vec![
            ("llm".into(), "8080".into()),
            ("comfy".into(), "8188".into()),
        ]
    }

    fn snapshot() -> Value {
        let gib = 1i64 << 30;
        json!({"time": "12:00:00",
               "services": {"llm": {"state": "active", "healthy": true, "uptime_s": 90},
                            "comfy": {"state": "inactive", "healthy": false, "uptime_s": null}},
               "gpu": {"name": "RTX 5080", "util": 90, "used": 14000, "total": 16303, "temp": 60, "power": 300.0,
                       "sm": 2800, "mem": 15000},
               "llm": {"models": {"m": "loaded"}, "metrics": null,
                       "slot": {"is_processing": true, "id_task": 1, "n_ctx": 262144, "n_prompt_tokens": 50000,
                                "n_prompt_tokens_cache": 47000, "n_prompt_tokens_processed": 3000}},
               "comfy": null, "live": {"phase": "gen", "n_gen": 10, "tg": 80.0}, "requests": [], "log": ["a", "b"],
               "moe_cache_mib": 7759,
               "memory": {"llm": {"unit": "local-ai-llm.service", "active": true, "current_bytes": 31 * gib,
                                  "max_bytes": 38 * gib, "swap_current_bytes": 0, "swap_max_bytes": 2 * gib,
                                  "description": "local-ai: LLM endpoint"},
                          "runs": [], "available_bytes": 20 * gib, "total_bytes": 59 * gib}})
    }

    fn joined(rows: &[Row]) -> String {
        rows.iter()
            .map(|(t, _)| t.as_str())
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn renders_and_truncates_to_width() {
        let rows = frame_lines(&snapshot(), 60, 40, false, &ports());
        assert!(rows.iter().all(|(t, _)| t.chars().count() < 60));
        let text = joined(&rows);
        assert!(text.contains("generating"));
        assert!(text.contains("94%")); // 47000/50000 cache share
    }

    #[test]
    fn memory_row_shows_the_llm_cgroup_against_its_cap() {
        let text = joined(&frame_lines(&snapshot(), 120, 40, false, &ports()));
        assert!(
            text.contains("31.0/38.0 GiB cap · swap 0.0/2.0 GiB"),
            "{text}"
        );
        assert!(text.contains("20.0 of 59.0 GiB available"));
        let mut mem = snapshot()["memory"]["llm"].clone();
        mem["max_bytes"] = Value::Null;
        assert!(fmt_mem(&mem, 16).contains("NO CAP"));
        mem["active"] = json!(false);
        mem["current_bytes"] = Value::Null;
        mem["max_bytes"] = json!(38i64 << 30);
        assert_eq!(fmt_mem(&mem, 16), "RAM cap 38.0 GiB · swap cap 2.0 GiB");
    }

    #[test]
    fn everything_down() {
        let down = json!({"state": "inactive", "healthy": false, "uptime_s": null});
        let mut s = snapshot();
        s["services"] = json!({"llm": down, "comfy": down});
        s["llm"] = Value::Null;
        s["gpu"] = Value::Null;
        assert!(joined(&frame_lines(&s, 120, 30, false, &ports())).contains("nvidia-smi"));
    }

    #[test]
    fn big_log_mode() {
        let rows = frame_lines(&snapshot(), 120, 30, true, &ports());
        assert_eq!(rows.last().unwrap().0.trim(), "b");
    }
}
