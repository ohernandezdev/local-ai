//! The memory guard: the LLM cgroup's RAM and cap, `local-ai run` scopes, /proc/meminfo, and the refusal to start
//! a second LLM or a model without enough free RAM.

use crate::config::{Config, GIB, GUARD_EXIT, LLM_PROCESS_NAMES, RUN_PREFIX};
use crate::paths;
use crate::system::{self, proc_read};
use crate::text::{self, Obj};
use regex::bytes::Regex as BRegex;
use serde_json::{Value, json};

/// RAM of a systemd user unit's cgroup and its cap (bytes; None = not set / infinity). While the unit runs, the
/// numbers come from the kernel's cgroup files (the cap in force); otherwise from the unit's configured properties.
pub fn unit_memory(unit: &str) -> Value {
    let out = system::run_stdout(
        &[
            "systemctl",
            "--user",
            "show",
            unit,
            "-p",
            "ActiveState",
            "-p",
            "ControlGroup",
            "-p",
            "MemoryCurrent",
            "-p",
            "MemoryMax",
            "-p",
            "MemorySwapCurrent",
            "-p",
            "MemorySwapMax",
            "-p",
            "Description",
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
    let set = |vals: &mut Vec<(String, String)>, k: &str, v: String| {
        if let Some(e) = vals.iter_mut().find(|(kk, _)| kk == k) {
            e.1 = v;
        } else {
            vals.push((k.to_string(), v));
        }
    };
    for l in text::splitlines(&out) {
        if let Some((k, v)) = l.split_once('=') {
            set(&mut vals, k, v.to_string());
        }
    }
    let get = |vals: &Vec<(String, String)>, k: &str| {
        vals.iter().find(|(kk, _)| kk == k).map(|(_, v)| v.clone())
    };
    let active = get(&vals, "ActiveState").as_deref() == Some("active");
    if let Some(cg) = get(&vals, "ControlGroup").filter(|c| !c.is_empty())
        && active
    {
        for (key, name) in [
            ("MemoryCurrent", "memory.current"),
            ("MemoryMax", "memory.max"),
            ("MemorySwapCurrent", "memory.swap.current"),
            ("MemorySwapMax", "memory.swap.max"),
        ] {
            if let Ok(s) = std::fs::read_to_string(format!("/sys/fs/cgroup{cg}/{name}")) {
                set(&mut vals, key, text::strip(&s).to_string());
            }
        }
    }
    let num = |k: &str| -> Value {
        let v = get(&vals, k).unwrap_or_default();
        if !v.is_empty() && v.chars().all(|c| c.is_ascii_digit()) {
            match v.parse::<i64>() {
                Ok(n) => json!(n),
                Err(_) => Value::Null,
            }
        } else {
            Value::Null
        }
    };
    json!({"unit": unit, "active": active, "current_bytes": num("MemoryCurrent"), "max_bytes": num("MemoryMax"),
           "swap_current_bytes": num("MemorySwapCurrent"), "swap_max_bytes": num("MemorySwapMax"),
           "description": get(&vals, "Description").unwrap_or_default()})
}

/// A unit's anonymous memory (memory.stat `anon`): what stopping it gives back beyond the page cache, which
/// MemAvailable already counts as free.
fn unit_anon_bytes(unit: &str) -> Option<f64> {
    let cg = system::run_stdout(
        &[
            "systemctl",
            "--user",
            "show",
            unit,
            "-p",
            "ControlGroup",
            "--value",
        ],
        None,
    )?;
    let cg = text::strip(&cg);
    if cg.is_empty() {
        return None;
    }
    let stat = std::fs::read_to_string(format!("/sys/fs/cgroup{cg}/memory.stat")).ok()?;
    stat.lines()
        .find_map(|l| l.strip_prefix("anon "))
        .and_then(|n| n.trim().parse().ok())
}

/// Active `local-ai run` scopes (unit names).
pub fn run_scope_units() -> Vec<String> {
    let pattern = format!("{RUN_PREFIX}*");
    let out = system::run_stdout(
        &[
            "systemctl",
            "--user",
            "list-units",
            "--type=scope",
            "--state=active",
            "--plain",
            "--no-legend",
            &pattern,
        ],
        None,
    )
    .unwrap_or_default();
    text::splitlines(&out)
        .into_iter()
        .filter(|l| !text::strip(l).is_empty())
        .map(|l| text::split_ws(l)[0].to_string())
        .collect()
}

/// Active `local-ai run` scopes with their RAM and cap.
pub fn run_scopes() -> Value {
    Value::Array(run_scope_units().iter().map(|u| unit_memory(u)).collect())
}

pub fn system_memory() -> Obj {
    let text = std::fs::read_to_string("/proc/meminfo").unwrap_or_default();
    let mut avail = 0i64;
    let mut total = 0i64;
    for line in text::splitlines(&text) {
        let (k, v) = line.split_once(':').unwrap_or((line, ""));
        let n: i64 = text::split_ws(v)
            .first()
            .and_then(|x| x.parse().ok())
            .unwrap_or(0)
            * 1024;
        match k {
            "MemAvailable" => avail = n,
            "MemTotal" => total = n,
            _ => {}
        }
    }
    let mut o = Obj::new();
    o.insert("available_bytes".into(), json!(avail));
    o.insert("total_bytes".into(), json!(total));
    o
}

/// A `width`-cell bar filled to `frac` (clamped to 0..1).
pub fn bar(frac: Option<f64>, width: usize) -> String {
    let f = frac.unwrap_or(0.0);
    let f = if f.is_nan() { 0.0 } else { f.clamp(0.0, 1.0) };
    let full = text::round_int(f * width as f64).max(0) as usize;
    format!(
        "{}{}",
        "█".repeat(full),
        "░".repeat(width.saturating_sub(full))
    )
}

fn opt_i(v: &Value) -> Option<f64> {
    if v.is_null() { None } else { text::as_f64(v) }
}

/// One line: a cgroup's RAM against its cap.
pub fn fmt_mem(m: &Value, width: usize) -> String {
    let g = |n: f64| format!("{:.1}", n / GIB);
    let cur = opt_i(&m["current_bytes"]);
    let cap = opt_i(&m["max_bytes"]);
    let scur = opt_i(&m["swap_current_bytes"]);
    let scap = opt_i(&m["swap_max_bytes"]);
    let active = text::truthy(&m["active"]);
    let swap = match scap {
        Some(sc) if active => format!(" · swap {}/{} GiB", g(scur.unwrap_or(0.0)), g(sc)),
        Some(sc) => format!(" · swap cap {} GiB", g(sc)),
        None => String::new(),
    };
    if active && let Some(c) = cur {
        return match cap {
            None => format!("RAM {} GiB, NO CAP (run install.sh)", g(c)),
            Some(cp) => {
                if cp == 0.0 {
                    crate::crash("ZeroDivisionError", "division by zero");
                }
                format!(
                    "RAM [{}] {}/{} GiB cap{swap}",
                    bar(Some(c / cp), width),
                    g(c),
                    g(cp)
                )
            }
        };
    }
    match cap {
        Some(cp) => format!("RAM cap {} GiB{swap}", g(cp)),
        None => "no RAM cap (run install.sh)".into(),
    }
}

// ---------- processes ----------

fn rss(pid: &str) -> i64 {
    let re = BRegex::new(r"VmRSS:\s+(\d+) kB").unwrap();
    let s = proc_read(pid, "status").unwrap_or_default();
    re.captures(&s)
        .and_then(|m| std::str::from_utf8(&m[1]).ok()?.parse::<i64>().ok())
        .map(|n| n * 1024)
        .unwrap_or(0)
}

/// (cgroup v2 path, its last component = the systemd unit).
fn proc_unit(pid: &str) -> (String, String) {
    let raw = String::from_utf8_lossy(&proc_read(pid, "cgroup").unwrap_or_default()).into_owned();
    let path = text::splitlines(&raw)
        .into_iter()
        .find(|l| l.starts_with("0::"))
        .map(|l| l[3..].to_string())
        .unwrap_or_default();
    let unit = path
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap_or("")
        .to_string();
    let unit = if unit.is_empty() {
        "?".to_string()
    } else {
        unit
    };
    (path, unit)
}

fn ppid(pid: i64) -> i64 {
    let re = BRegex::new(r"PPid:\s+(\d+)").unwrap();
    let s = proc_read(&pid.to_string(), "status").unwrap_or_default();
    re.captures(&s)
        .and_then(|m| std::str::from_utf8(&m[1]).ok()?.parse().ok())
        .unwrap_or(0)
}

/// The workspace an LLM was started from: the first ancestor whose cwd is under .../workspaces/<repo>/<name>.
fn workspace_of(mut pid: i64) -> Option<String> {
    let re = regex::Regex::new(r"/workspaces/([^/]+/[^/]+)").unwrap();
    for _ in 0..40 {
        pid = ppid(pid);
        if pid <= 1 {
            return None;
        }
        let Some(cwd) = system::proc_cwd(&pid.to_string()) else {
            continue;
        };
        if let Some(m) = re.captures(&cwd) {
            return Some(m[1].to_string());
        }
    }
    None
}

fn proc_pids() -> Vec<String> {
    let Ok(rd) = std::fs::read_dir("/proc") else {
        return vec![];
    };
    rd.filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()))
        .collect()
}

/// Every LLM process this user owns, in any cgroup (comm or argv[0] in LLM_PROCESS_NAMES).
pub fn llm_processes(cfg: &Config) -> Vec<Value> {
    use std::os::unix::fs::MetadataExt;
    let uid = system::getuid();
    let unit = &cfg.svc("llm").unit;
    let zombie = BRegex::new(r"State:\s+[ZX]").unwrap();
    let mut out = Vec::new();
    for pid in proc_pids() {
        match std::fs::metadata(format!("/proc/{pid}")) {
            Ok(m) if m.uid() == uid => {}
            _ => continue,
        }
        let status = proc_read(&pid, "status").unwrap_or_else(|| b"State: X".to_vec());
        if zombie.is_match(&status) {
            continue; // a zombie holds no memory
        }
        let comm =
            String::from_utf8_lossy(&proc_read(&pid, "comm").unwrap_or_default()).into_owned();
        let comm = text::strip(&comm).to_string();
        let argv = system::proc_argv(&pid).unwrap_or_default();
        let name = if LLM_PROCESS_NAMES.contains(&comm.as_str()) {
            comm
        } else if let Some(a) = argv.first() {
            paths::basename(a)
        } else {
            String::new()
        };
        if !LLM_PROCESS_NAMES.contains(&name.as_str()) {
            continue;
        }
        let (path, cg_unit) = proc_unit(&pid);
        let cwd = system::proc_cwd(&pid).unwrap_or_else(|| "?".into());
        // a llama.cpp router (--models-preset) holds no model itself; its children (--model) and Strata engines do
        let holds = !name.starts_with("llama-server")
            || argv
                .iter()
                .any(|a| matches!(a.as_str(), "-m" | "--model" | "-hf" | "--hf-repo"));
        let pidn: i64 = pid.parse().unwrap_or(0);
        out.push(json!({
            "pid": pidn, "name": name, "cmd": text::head(&argv.join(" "), 160), "rss_bytes": rss(&pid),
            "cgroup": path, "unit": cg_unit, "cwd": cwd, "workspace": workspace_of(pidn),
            "in_service": format!("{path}/").contains(&format!("/{unit}/")), "holds_model": holds,
        }));
    }
    out
}

fn top_rss(n: usize) -> Vec<Value> {
    let mut procs = Vec::new();
    for pid in proc_pids() {
        let r = rss(&pid);
        if r != 0 {
            let comm =
                String::from_utf8_lossy(&proc_read(&pid, "comm").unwrap_or_else(|| b"?".to_vec()))
                    .into_owned();
            procs.push(
                json!({"pid": pid.parse::<i64>().unwrap_or(0), "name": text::strip(&comm),
                              "rss_bytes": r, "unit": proc_unit(&pid).1}),
            );
        }
    }
    procs.sort_by_key(|p| -p["rss_bytes"].as_i64().unwrap_or(0));
    procs.truncate(n);
    procs
}

pub fn gib(n: f64) -> String {
    format!("{:.1} GiB", n / GIB)
}

/// The command that stops an LLM process without hitting what started it, as far as we can tell.
fn stop_hint(p: &Value) -> String {
    let unit = p["unit"].as_str().unwrap_or("");
    if text::truthy(&p["in_service"]) {
        return "local-ai unload   (or: local-ai down llm)".into();
    }
    let run_like = regex::Regex::new(r"^run-[pru]").unwrap();
    if unit.ends_with(".scope") && (unit.starts_with(RUN_PREFIX) || run_like.is_match(unit)) {
        return format!("systemctl --user stop {unit}");
    }
    format!("kill {}", p["pid"])
}

fn descends_from(mut pid: i64, ancestor: i64) -> bool {
    for _ in 0..40 {
        if pid == ancestor {
            return true;
        }
        if pid <= 1 {
            return false;
        }
        pid = ppid(pid);
    }
    false
}

/// Refuse to start a model (exit 3) while another LLM runs or RAM is short. --force only warns.
/// service_models: also count models loaded by the service itself (for `run`, which starts a second engine).
/// skip: a pid that the caller is about to stop; it and its children are not counted.
pub fn guard(cfg: &Config, action: &str, force: bool, service_models: bool, skip: Option<i64>) {
    guard_capped(
        cfg,
        action,
        force,
        service_models,
        skip,
        (&cfg.memory_max, &cfg.memory_swap_max),
        &[],
    );
}

/// `guard`, naming the cap the command will run under (`run --memory-max` changes it).
pub fn guard_capped(
    cfg: &Config,
    action: &str,
    force: bool,
    service_models: bool,
    skip: Option<i64>,
    (memory_max, memory_swap_max): (&str, &str),
    stopping: &[String],
) {
    let mut problems = Vec::new();
    let others: Vec<Value> = llm_processes(cfg)
        .into_iter()
        .filter(|p| {
            (!text::truthy(&p["in_service"]) || (service_models && text::truthy(&p["holds_model"])))
                && !skip.is_some_and(|s| s != 0 && descends_from(p["pid"].as_i64().unwrap_or(0), s))
                && !stopping
                    .iter()
                    .any(|u| p["unit"].as_str() == Some(u.as_str()))
        })
        .collect();
    if !others.is_empty() {
        let home = crate::config::home();
        let mut lines = vec!["another LLM is already running (one LLM at a time):".to_string()];
        for p in &others {
            let where_ = if text::truthy(&p["in_service"]) {
                format!("inside {}", cfg.svc("llm").unit)
            } else {
                format!("cgroup {}", text::show(&p["unit"]))
            };
            let origin = if text::truthy(&p["workspace"]) {
                format!("workspace {}", text::show(&p["workspace"]))
            } else {
                format!(
                    "cwd {}",
                    text::replace_once(&text::show(&p["cwd"]), &home, "~")
                )
            };
            lines.push(format!(
                "  pid {}  {}  {} RSS  {where_}  {origin}",
                p["pid"],
                text::show(&p["name"]),
                gib(p["rss_bytes"].as_f64().unwrap_or(0.0))
            ));
            lines.push(format!("    stop it: {}", stop_hint(p)));
        }
        problems.push(lines.join("\n"));
    }
    if cfg.min_available_gb > 0.0 {
        let mem = system_memory();
        // units about to be stopped (GPU jobs before `up`) give their RAM back
        let freed: f64 = stopping.iter().filter_map(|u| unit_anon_bytes(u)).sum();
        let avail = mem["available_bytes"].as_f64().unwrap_or(0.0) + freed;
        if avail < cfg.min_available_gb * GIB {
            let mut lines = vec![format!(
                "only {} of RAM available (MemAvailable, of {} total), below min_available_gb = {} GiB. Top RAM users:",
                gib(avail),
                gib(mem["total_bytes"].as_f64().unwrap_or(0.0)),
                text::fmt_g(cfg.min_available_gb)
            )];
            for p in top_rss(3) {
                lines.push(format!(
                    "  pid {} {} {}  {}",
                    text::ljust(&p["pid"].to_string(), 8),
                    text::ljust(&text::show(&p["name"]), 16),
                    text::rjust(&gib(p["rss_bytes"].as_f64().unwrap_or(0.0)), 10),
                    text::show(&p["unit"])
                ));
            }
            problems.push(lines.join("\n"));
        }
    }
    if problems.is_empty() {
        return;
    }
    let text = problems.join("\n");
    if force {
        eprintln!(
            "local-ai: WARNING (--force): {action} although {text}\nlocal-ai: the RAM cap still applies (memory_max = {}, \
             memory_swap_max = {})",
            memory_max, memory_swap_max
        );
        return;
    }
    crate::die(
        &format!(
            "refusing to {action}: {text}\nOverride with --force (the RAM cap memory_max = {} still applies).",
            memory_max
        ),
        GUARD_EXIT,
    );
}

/// The `memory` object of `status --json` (without the per-service part).
pub fn status_memory(cfg: &Config, outside: &[Value]) -> Value {
    let mut m = system_memory();
    m.insert(
        "min_available_gb".into(),
        text::float_value(cfg.min_available_gb),
    );
    m.insert("runs".into(), run_scopes());
    m.insert(
        "llm_processes_outside_service".into(),
        Value::Array(outside.to_vec()),
    );
    Value::Object(m)
}
