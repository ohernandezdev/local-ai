//! Real end-to-end run on this machine: the real GPU, the LLM service and ComfyUI, the user's own config. Ignored by
//! default because it stops and starts the real services:
//!
//!     cargo test --release --test e2e_real -- --ignored --nocapture
//!     (E2E_PRESET=inkling-2-mini by default: a llama.cpp model, whose timing lines the monitor parses)
//!
//! Steps (each must exit 0): status --json (recorded) -> up llm -> load <preset> -> monitor --watch in the background
//! -> test llm --json (a real completion with tok/s) -> the watcher sees llm_request_done -> up comfy (the LLM stops)
//! -> test comfy --json -> down -> restore the recorded state. The restore runs even when a step fails. At the end the
//! services must match the recording and no llama-server/ComfyUI process may be left outside its unit.
mod common;

use common::*;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

fn step(args: &[&str]) -> Out {
    let t0 = Instant::now();
    let o = Command::new(bin())
        .args(args)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let r = Out {
        code: status_code(&o.status),
        stdout: String::from_utf8_lossy(&o.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&o.stderr).into_owned(),
    };
    let tail = |s: &str| {
        s.trim()
            .chars()
            .rev()
            .take(600)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect::<String>()
    };
    println!(
        "{}",
        json!({"step": args.join(" "), "exit": r.code, "seconds": (t0.elapsed().as_secs_f64() * 10.0).round() / 10.0,
                          "stdout": tail(&r.stdout), "stderr": tail(&r.stderr)})
    );
    r
}

fn must(args: &[&str]) -> Out {
    let r = step(args);
    assert_eq!(r.code, 0, "local-ai {} failed", args.join(" "));
    r
}

/// llama-server and ComfyUI processes of this machine: pid -> (name, cgroup unit).
fn model_processes() -> BTreeMap<u32, (String, String)> {
    let mut out = BTreeMap::new();
    for e in std::fs::read_dir("/proc").unwrap().flatten() {
        let Ok(pid) = e.file_name().to_string_lossy().parse::<u32>() else {
            continue;
        };
        let (Ok(cmd), Ok(cg)) = (
            std::fs::read(format!("/proc/{pid}/cmdline")),
            std::fs::read_to_string(format!("/proc/{pid}/cgroup")),
        ) else {
            continue;
        };
        let argv: Vec<String> = cmd
            .split(|c| *c == 0)
            .map(|a| String::from_utf8_lossy(a).into_owned())
            .collect();
        let name = argv[0].rsplit('/').next().unwrap_or("").to_string();
        if name == "llama-server"
            || argv
                .iter()
                .any(|a| a.ends_with("main.py") && a.contains("ComfyUI"))
        {
            out.insert(
                pid,
                (name, cg.trim().rsplit('/').next().unwrap_or("").to_string()),
            );
        }
    }
    out
}

fn summary(status: &Value) -> Value {
    let mut m = serde_json::Map::new();
    for (k, v) in status["services"].as_object().unwrap() {
        let mut loaded: Vec<String> = v["loaded_models"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|x| x.as_str().unwrap_or("").to_string())
            .collect();
        loaded.sort();
        m.insert(
            k.clone(),
            json!({"running": v["running"], "loaded": loaded}),
        );
    }
    Value::Object(m)
}

fn the_steps(preset: &str) -> Result<(), String> {
    must(&["up", "llm"]);
    must(&["load", preset]);
    let mut watch = Guard(
        Command::new(bin())
            .args(["monitor", "--watch"])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let events: Arc<Mutex<Vec<Value>>> = Arc::default();
    let ev = events.clone();
    let out = watch.0.stdout.take().unwrap();
    let reader = std::thread::spawn(move || {
        for line in BufReader::new(out).lines().map_while(Result::ok) {
            if let Ok(v) = serde_json::from_str(&line) {
                ev.lock().unwrap().push(v);
            }
        }
    });
    std::thread::sleep(Duration::from_secs(4)); // past the 1.5 s backlog replay
    let r = must(&["test", "llm", "--json"]);
    let res = json(&r.stdout)["results"]["llm"].clone();
    if !(res["ok"] == true && res["tok_per_s"].as_f64().unwrap_or(0.0) > 0.0) {
        return Err(format!("test llm: {res}"));
    }
    let t0 = Instant::now();
    let done = |e: &Arc<Mutex<Vec<Value>>>| {
        e.lock()
            .unwrap()
            .iter()
            .any(|e| e["event"] == "llm_request_done")
    };
    while t0.elapsed() < Duration::from_secs(60) && !done(&events) {
        std::thread::sleep(Duration::from_secs(1));
    }
    unsafe { libc::kill(watch.0.id() as i32, libc::SIGINT) };
    let code = status_code(&watch.0.wait().unwrap());
    let _ = reader.join();
    let evs = events.lock().unwrap().clone();
    println!(
        "{}",
        json!({"step": "monitor --watch", "exit": code, "events": evs.iter().map(|e| e["event"].clone()).collect::<Vec<_>>(),
                          "llm_request_done": evs.iter().filter(|e| e["event"] == "llm_request_done").collect::<Vec<_>>()})
    );
    if code != 0 || !done(&events) {
        return Err("no llm_request_done event".into());
    }
    let r = must(&["up", "comfy"]);
    if !r
        .stdout
        .contains("llm: stopping (shares the GPU with comfy)")
    {
        return Err(format!("up comfy did not stop the llm: {}", r.stdout));
    }
    let st = json(&must(&["status", "--json"]).stdout);
    if st["services"]["llm"]["running"] != false || st["services"]["comfy"]["running"] != true {
        return Err(format!("after up comfy: {}", summary(&st)));
    }
    println!(
        "{}",
        json!({"check": "llm stopped automatically when comfy started", "services": summary(&st)})
    );
    let r = must(&["test", "comfy", "--json"]);
    if json(&r.stdout)["results"]["comfy"]["ok"] != true {
        return Err("test comfy".into());
    }
    must(&["down"]);
    Ok(())
}

#[test]
#[ignore = "drives the real services on this machine"]
fn e2e_real() {
    let preset = std::env::var("E2E_PRESET").unwrap_or_else(|_| "inkling-2-mini".into());
    let before_procs = model_processes();
    let before = json(&must(&["status", "--json"]).stdout);
    let rec = summary(&before);
    println!("{}", json!({"recorded": rec}));
    let result = std::panic::catch_unwind(|| the_steps(&preset))
        .unwrap_or_else(|_| Err("a step failed".into()));
    if let Err(e) = &result {
        println!("{}", json!({"failed": e}));
    }
    // restore the recorded state, whatever happened
    let running = |s: &str| rec[s]["running"] == true;
    if !running("llm") && !running("comfy") {
        step(&["down"]);
    }
    if running("comfy") {
        step(&["up", "comfy"]);
    }
    if running("llm") {
        step(&["up", "llm"]);
        let now = summary(&json(&step(&["status", "--json"]).stdout));
        let want: Vec<String> = rec["llm"]["loaded"]
            .as_array()
            .unwrap()
            .iter()
            .map(|x| x.as_str().unwrap().to_string())
            .collect();
        for m in now["llm"]["loaded"].as_array().unwrap() {
            let m = m.as_str().unwrap();
            if !want.iter().any(|w| w == m) {
                step(&["unload", m]);
            }
        }
        for m in &want {
            if !now["llm"]["loaded"]
                .as_array()
                .unwrap()
                .iter()
                .any(|x| x == m.as_str())
            {
                step(&["load", m]);
            }
        }
    }
    let after = summary(&json(&step(&["status", "--json"]).stdout));
    std::thread::sleep(Duration::from_secs(2));
    let stray: Vec<(u32, (String, String))> = model_processes()
        .into_iter()
        .filter(|(p, (_, unit))| {
            !before_procs.contains_key(p)
                && !unit.starts_with("local-ai-llm.service")
                && !unit.starts_with("local-ai-comfy.service")
        })
        .collect();
    println!(
        "{}",
        json!({"restored": after == rec, "after": after, "new_model_processes_outside_units": format!("{stray:?}")})
    );
    let ok = result.is_ok() && after == rec && stray.is_empty();
    println!("{}", json!({"e2e": if ok { "PASS" } else { "FAIL" }}));
    assert!(ok);
}
