//! The commands. Argument handling is deliberately loose and positional (flags anywhere, extra words ignored), and
//! every message, JSON key and exit code is part of the interface agents and scripts rely on.

use crate::comfy::{self, Launch};
use crate::config::{Config, GIB, OOM_SCORE_ADJ, RUN_PREFIX, size_bytes};
use crate::http::{self, HttpErr};
use crate::job;
use crate::memory::{self, gib};
use crate::paths;
use crate::system::{self, may_stop, run};
use crate::text::{self, Obj, show};
use crate::{crash, die};
use regex::Regex;
use serde_json::{Map, Value, json};
use std::path::Path;
use std::sync::atomic::{AtomicI32, Ordering};

const HELP: &str = include_str!("help.txt");

type Res<T> = Result<T, HttpErr>;

/// An error inside a `test` check: (class, message), reported as "<class>: <message>".
struct CheckErr(String, String);

impl From<HttpErr> for CheckErr {
    fn from(e: HttpErr) -> Self {
        let s = e.type_and_message();
        let (a, b) = s.split_once(": ").unwrap_or((&s, ""));
        CheckErr(a.into(), b.into())
    }
}

fn type_name(v: &Value) -> &'static str {
    match v {
        Value::Null => "NoneType",
        Value::Bool(_) => "bool",
        Value::Number(n) if n.is_f64() => "float",
        Value::Number(_) => "int",
        Value::String(_) => "str",
        Value::Array(_) => "list",
        Value::Object(_) => "dict",
    }
}

/// `v[key]` with the error a missing key or a wrong type gives.
fn key<'a>(v: &'a Value, k: &str) -> Result<&'a Value, CheckErr> {
    match v {
        Value::Object(o) => o
            .get(k)
            .ok_or_else(|| CheckErr("KeyError".into(), text::quoted(k))),
        Value::Array(_) => Err(CheckErr(
            "TypeError".into(),
            "list indices must be integers or slices, not str".into(),
        )),
        Value::String(_) => Err(CheckErr(
            "TypeError".into(),
            "string indices must be integers, not 'str'".into(),
        )),
        other => Err(CheckErr(
            "TypeError".into(),
            format!("'{}' object is not subscriptable", type_name(other)),
        )),
    }
}

fn index(v: &Value, i: usize) -> Result<&Value, CheckErr> {
    match v {
        Value::Array(a) => a
            .get(i)
            .ok_or_else(|| CheckErr("IndexError".into(), "list index out of range".into())),
        Value::Object(o) => o
            .get(&i.to_string())
            .ok_or_else(|| CheckErr("KeyError".into(), i.to_string())),
        other => Err(CheckErr(
            "TypeError".into(),
            format!("'{}' object is not subscriptable", type_name(other)),
        )),
    }
}

/// `d.get(k, default)` on a value that must be a dict.
fn get_or(v: &Value, k: &str, default: Value) -> Result<Value, CheckErr> {
    match v {
        Value::Object(o) => Ok(o.get(k).cloned().unwrap_or(default)),
        other => Err(CheckErr(
            "AttributeError".into(),
            format!("'{}' object has no attribute 'get'", type_name(other)),
        )),
    }
}

/// `round(x, 1)`: ints stay ints, floats are rounded.
fn round1(v: &Value) -> Result<Value, CheckErr> {
    match v {
        Value::Number(n) if n.is_f64() => Ok(text::float_value(text::round_to(
            n.as_f64().unwrap_or(0.0),
            1,
        ))),
        Value::Number(_) => Ok(v.clone()),
        Value::Bool(b) => Ok(json!(i64::from(*b))),
        other => Err(CheckErr(
            "TypeError".into(),
            format!("type {} doesn't define __round__ method", type_name(other)),
        )),
    }
}

fn emit(obj: &Value, as_json: bool, txt: &str) {
    if as_json {
        crate::say!("{}", text::dumps_pretty(obj));
    } else {
        crate::say!("{txt}");
    }
}

fn expand(cfg: &Config, target: Option<&str>, default: &str) -> Vec<String> {
    let target = match target {
        Some(t) if !t.is_empty() => t,
        _ => default,
    };
    if let Some(g) = cfg.group(target) {
        return g;
    }
    if !cfg.has(target) {
        let mut names = cfg.names();
        names.extend(["gpu".to_string(), "all".to_string()]);
        die(
            &format!(
                "unknown service '{target}'. Use one of: {}",
                names.join(", ")
            ),
            2,
        );
    }
    vec![target.to_string()]
}

fn healthy(cfg: &Config, svc: &str) -> bool {
    let s = cfg.svc(svc);
    http::healthy(&s.port, &s.health)
}

fn pid_of(st: &Value) -> i64 {
    st["pid"].as_i64().unwrap_or(0)
}

fn now() -> f64 {
    system::now()
}

// ---------- LLM models ----------

fn file_size_gb(p: &str) -> Value {
    let path = paths::path_of(p);
    match std::fs::metadata(&path) {
        Ok(m) => text::float_value(text::round_to(m.len() as f64 / 1e9, 1)),
        Err(_) => Value::Null,
    }
}

/// The router's view, or None when it does not answer in the expected shape.
fn router_models(cfg: &Config) -> Option<Vec<Value>> {
    let r = http::http_json(&format!("{}/models", cfg.llm_url()), None, 5.0).ok()?;
    let data = r.as_object()?.get("data")?.as_array()?;
    let mut out = Vec::new();
    for m in data {
        let m = m.as_object()?;
        let status = match m.get("status") {
            None => Map::new(),
            Some(Value::Object(o)) => o.clone(),
            Some(_) => return None,
        };
        let args = match status.get("args") {
            None => vec![],
            Some(Value::Array(a)) => a.clone(),
            Some(_) => return None,
        };
        let path = match args.iter().position(|a| a.as_str() == Some("--model")) {
            Some(i) => Some(args.get(i + 1)?.clone()),
            None => None,
        };
        let size = match &path {
            Some(Value::String(p)) if !p.is_empty() => file_size_gb(p),
            Some(Value::String(_)) | None => Value::Null,
            Some(v) if !text::truthy(v) => Value::Null,
            Some(_) => return None,
        };
        out.push(json!({"id": m.get("id")?.clone(), "status": status.get("value").cloned().unwrap_or(Value::Null),
                        "file": path.unwrap_or(Value::Null), "size_gb": size}));
    }
    Some(out)
}

/// Router view if it is up; otherwise the presets in models.ini.
fn llm_models(cfg: &Config) -> Vec<Value> {
    if healthy(cfg, "llm")
        && let Some(v) = router_models(cfg)
    {
        return v;
    }
    let Some(ini) = &cfg.models_ini else {
        crash(
            "AttributeError",
            "'str' object has no attribute 'read_text'",
        )
    };
    let body = match std::fs::read(ini) {
        Ok(b) => String::from_utf8(b).unwrap_or_else(|e| {
            let at = e.utf8_error().valid_up_to();
            let byte = e.as_bytes()[at];
            crash(
                "UnicodeDecodeError",
                &format!("'utf-8' codec can't decode byte 0x{byte:02x} in position {at}: invalid start byte"),
            )
        }),
        Err(e) => crash(system::os_error_name(&e), &system::os_error_text(&e, ini)),
    };
    let sec = Regex::new(r"^\[(.+)\]").unwrap();
    let mut out: Vec<Value> = Vec::new();
    let mut cur = false;
    for line in text::splitlines(&body) {
        let s = text::strip(line);
        if let Some(m) = sec.captures(s) {
            cur = &m[1] != "*";
            if cur {
                out.push(
                    json!({"id": &m[1], "status": "router down", "file": null, "size_gb": null}),
                );
            }
        } else if cur && s.starts_with("model =") {
            let p = text::strip(line.split_once('=').map(|x| x.1).unwrap_or("")).to_string();
            let last = out.last_mut().unwrap();
            last["size_gb"] = file_size_gb(&p);
            last["file"] = json!(p);
        }
    }
    out
}

fn loaded_llm(cfg: &Config) -> Vec<Value> {
    llm_models(cfg)
        .into_iter()
        .filter(|m| {
            matches!(
                m["status"].as_str(),
                Some("loaded" | "loading" | "sleeping" | "unloading")
            )
        })
        .map(|m| m["id"].clone())
        .collect()
}

fn status_of(cfg: &Config, model: &Value) -> Value {
    llm_models(cfg)
        .into_iter()
        .rev()
        .find(|m| &m["id"] == model)
        .map(|m| m["status"].clone())
        .unwrap_or(Value::Null)
}

/// The router unloads asynchronously: wait until the model is really gone (VRAM freed). 900 s: a dispatcher in
/// front of the router (llm-dispatch) may stop a model only after the requests it is generating finish.
fn unload_and_wait(cfg: &Config, model: &Value) -> Res<()> {
    let timeout = 900.0;
    http::http_json(
        &format!("{}/models/unload", cfg.llm_url()),
        Some(&json!({"model": model})),
        timeout,
    )?;
    let t0 = now();
    while now() - t0 < timeout {
        if status_of(cfg, model).as_str() == Some("unloaded") {
            return Ok(());
        }
        system::sleep(1.0);
    }
    die(
        &format!(
            "{} did not unload within 900 s; see: local-ai logs llm",
            show(model)
        ),
        1,
    )
}

// ---------- commands ----------

/// GPU jobs (`local-ai run --gpu`) of this config running now, the caller's own left out: (scope unit, name).
fn gpu_jobs(cfg: &Config) -> Vec<(String, String)> {
    job::other_gpu_jobs(cfg)
        .into_iter()
        .map(|u| {
            let n = job::run_name(&u).unwrap_or_else(|| u.clone());
            (u, n)
        })
        .collect()
}

/// The GPU lock holder owns the GPU. Some(reason) while another session holds the lock (not this process or an
/// ancestor of it). Without a `[gpu] lock` there are no sessions to tell apart: None.
fn gpu_owned_elsewhere(cfg: &Config) -> Option<String> {
    let lock = cfg.gpu_lock.as_ref()?;
    if !job::lock_held(lock) || job::held_by_caller(lock) {
        return None;
    }
    let who: Vec<String> = job::lock_holders(lock)
        .iter()
        .map(|h| format!("pid {} ({})", h["pid"], text::head(&show(&h["cmd"]), 60)))
        .collect();
    Some(format!(
        "the GPU lock {} is held by another session{}",
        lock.display(),
        if who.is_empty() {
            String::new()
        } else {
            format!(": {}", who.join(", "))
        }
    ))
}

/// Set by `restore --force`: its --force overrides the owner rule, not the memory guard or the port checks.
static OWNER_FORCED: AtomicI32 = AtomicI32::new(0);

/// Refuse (exit 1) to change the GPU services while another session owns the GPU. `--force` overrides; `down`
/// never asks.
fn refuse_if_owned_elsewhere(cfg: &Config, force: bool, action: &str) {
    if force || OWNER_FORCED.load(Ordering::SeqCst) != 0 {
        return;
    }
    if let Some(why) = gpu_owned_elsewhere(cfg) {
        die(
            &format!(
                "{why}. {action} would take the GPU from it: wait for the lock, or pass --force \
                 (`local-ai down` always stops)"
            ),
            1,
        );
    }
}

/// The service is up as asked already (nothing to stop or restart).
fn already_up(cfg: &Config, name: &str, want: Option<&Launch>) -> bool {
    let svc = cfg.svc(name);
    svc.has_unit()
        && system::unit_active(svc) == Some(true)
        && healthy(cfg, name)
        && (name != "comfy" || comfy::current(svc.unit_arg()).as_ref() == want)
        && gpu_jobs(cfg).is_empty()
}

fn cmd_up(cfg: &Config, target: Option<&str>, force: bool, launch: Option<&Launch>) {
    // before anything is stopped: while another session owns the GPU, only a no-op goes through
    let owned_elsewhere =
        !force && OWNER_FORCED.load(Ordering::SeqCst) == 0 && gpu_owned_elsewhere(cfg).is_some();
    for name in expand(cfg, target, "llm") {
        if name != "firecrawl" && owned_elsewhere {
            let want = if name == "comfy" { launch } else { None };
            if !already_up(cfg, &name, want) {
                refuse_if_owned_elsewhere(cfg, force, &format!("`up {name}`"));
            }
        }
    }
    for name in expand(cfg, target, "llm") {
        if name != "firecrawl"
            && owned_elsewhere
            && already_up(cfg, &name, if name == "comfy" { launch } else { None })
        {
            crate::say!(
                "{name}: up at http://127.0.0.1:{} (as asked; the GPU lock is another session's, nothing changed)",
                cfg.svc(&name).port
            );
            continue;
        }
        let svc = cfg.svc(&name);
        if name == "firecrawl" {
            crate::say!("firecrawl: starting (docker compose up -d) ...");
            let r = run(&["docker", "compose", "up", "-d"], Some(firecrawl_dir(cfg)));
            if r.code != 0 {
                die(
                    &format!(
                        "firecrawl failed to start:\n{}",
                        text::tail(&r.stdout, 1500)
                    ),
                    1,
                );
            }
        } else {
            // a ComfyUI job (`run --comfy`) does not conflict with the ComfyUI unit: it may pick its own launch
            if let Some(own) = job::own_scope()
                && let extra = job::scope_extra(cfg, &own, None)
                && text::truthy(&extra["gpu"])
                && !(name == "comfy" && text::truthy(&extra["comfy"]))
            {
                die(
                    &format!(
                        "this command runs inside GPU job {own}: starting {name} would stop that job (it conflicts \
                         with the GPU services). Start ComfyUI or the LLM outside `local-ai run --gpu`"
                    ),
                    1,
                );
            }
            let st = system::stray(cfg, svc);
            if let Some(s) = &st
                && !may_stop(s, force)
            {
                die(&system::foreign_msg(svc, s), 1);
            }
            // GPU jobs (`run --gpu`) give the GPU back. The guard leaves them out (their processes and RAM go away
            // with them) and runs first, so a refusal does not cost a job.
            let jobs = gpu_jobs(cfg);
            if name == "llm" && system::unit_active(svc) != Some(true) {
                // a stray llama-server on the port is replaced, not a duplicate
                let units: Vec<String> = jobs.iter().map(|(u, _)| u.clone()).collect();
                memory::guard_capped(
                    cfg,
                    "start the LLM service",
                    force,
                    false,
                    st.as_ref().map(pid_of),
                    (&cfg.memory_max, &cfg.memory_swap_max),
                    &units,
                );
            }
            for (unit, job) in &jobs {
                crate::say!("{job}: stopping GPU job {unit} (shares the GPU with {name})");
                run(&["systemctl", "--user", "stop", unit], None);
            }
            if let Some(s) = &st {
                crate::say!(
                    "{name}: port {} is held by an unmanaged process (pid {}: {}); stopping it first",
                    svc.port,
                    show(&s["pid"]),
                    text::head(&show(&s["cmd"]), 80)
                );
                system::kill(pid_of(s), 15);
                system::sleep(3.0);
            }
            for o in ["llm", "comfy"].into_iter().filter(|o| *o != name) {
                let osvc = cfg.svc(o);
                if system::unit_active(osvc) == Some(true) {
                    crate::say!("{o}: stopping (shares the GPU with {name})");
                }
                let st = system::stray(cfg, osvc);
                match &st {
                    Some(s) if may_stop(s, force) => {
                        crate::say!(
                            "{o}: stopping unmanaged process pid {} (shares the GPU with {name})",
                            show(&s["pid"])
                        );
                        system::kill(pid_of(s), 15);
                    }
                    Some(s) => crate::say!(
                        "{o}: port {} is held by pid {} ({}), not llama-server/ComfyUI; left running",
                        osvc.port,
                        show(&s["pid"]),
                        text::head(&show(&s["cmd"]), 80)
                    ),
                    None => {}
                }
            }
            let mut verb = "start";
            if name == "comfy" && svc.has_unit() {
                let was = comfy::current(svc.unit_arg());
                if comfy::apply(cfg, svc.unit_arg(), launch)
                    && matches!(
                        text::strip(
                            &run(&["systemctl", "--user", "is-active", svc.unit_arg()], None)
                                .stdout
                        ),
                        "active" | "activating" | "reloading"
                    )
                {
                    verb = "restart";
                    crate::say!(
                        "comfy: restarting it: running with {}, asked for {}",
                        was.map(|l| l.describe())
                            .unwrap_or_else(|| "the default command".into()),
                        launch
                            .map(|l| l.describe())
                            .unwrap_or_else(|| "the default command".into())
                    );
                }
                if let Some(l) = launch {
                    crate::say!("comfy: launch {}", l.describe());
                }
            }
            crate::say!("{name}: starting ...");
            let r = run(&["systemctl", "--user", verb, svc.unit_arg()], None);
            if r.code != 0 {
                die(
                    &format!(
                        "{name} failed to start: {}\nsee: local-ai logs {name}",
                        text::strip(&r.stdout)
                    ),
                    1,
                );
            }
            // the LLM is up, so ComfyUI is down (Conflicts=): a test's launch does not outlive that stop
            let csvc = cfg.svc("comfy");
            if name == "llm" && csvc.has_unit() && system::unit_active(csvc) != Some(true) {
                comfy::apply(cfg, csvc.unit_arg(), None);
            }
        }
        let t0 = now();
        loop {
            if now() - t0 >= 180.0 {
                die(
                    &format!("{name} did not answer within 180 s; see: local-ai logs {name}"),
                    1,
                );
            }
            if healthy(cfg, &name) {
                crate::say!(
                    "{name}: up at http://127.0.0.1:{}  ({}s)",
                    svc.port,
                    text::fmt_f(now() - t0, 0)
                );
                break;
            }
            if name != "firecrawl" && system::unit_active(svc) != Some(true) {
                die(
                    &format!("{name} exited during startup; see: local-ai logs {name}"),
                    1,
                );
            }
            system::sleep(1.0);
        }
    }
    if expand(cfg, target, "llm").iter().any(|s| s == "llm") {
        crate::say!(
            "llm: models load on first request, or now with: local-ai load <model>  (see: local-ai models)"
        );
    }
}

fn firecrawl_dir(cfg: &Config) -> &Path {
    cfg.firecrawl_dir.as_deref().unwrap_or_else(|| {
        crash(
            "FileNotFoundError",
            "[Errno 2] No such file or directory: ''",
        )
    })
}

fn cmd_down(cfg: &Config, target: Option<&str>, force: bool) {
    let mut blocked = Vec::new();
    if matches!(
        target.filter(|t| !t.is_empty()).unwrap_or("gpu"),
        "gpu" | "all"
    ) {
        for (unit, job) in gpu_jobs(cfg) {
            run(&["systemctl", "--user", "stop", &unit], None);
            crate::say!("{job}: stopped GPU job {unit}");
        }
    }
    for name in expand(cfg, target, "gpu") {
        let svc = cfg.svc(&name);
        if name == "firecrawl" {
            let r = run(&["docker", "compose", "down"], Some(firecrawl_dir(cfg)));
            if r.code == 0 {
                crate::say!("firecrawl: stopped");
            } else {
                crate::say!("firecrawl: stop failed\n{}", text::tail(&r.stdout, 800));
            }
            continue;
        }
        let was = system::unit_active(svc);
        run(&["systemctl", "--user", "stop", svc.unit_arg()], None);
        if name == "comfy" && svc.has_unit() {
            comfy::apply(cfg, svc.unit_arg(), None); // back to the default command
        }
        let mut st = system::stray(cfg, svc);
        if let Some(s) = &st {
            if !may_stop(s, force) {
                blocked.push(system::foreign_msg(svc, s));
                st = None;
            } else {
                system::kill(pid_of(s), 15);
                crate::say!("{name}: stopped unmanaged process pid {}", show(&s["pid"]));
            }
        }
        let stopped = was == Some(true) || st.is_some();
        crate::say!(
            "{name}: {}",
            if stopped {
                "stopped"
            } else {
                "was not running"
            }
        );
    }
    if !blocked.is_empty() {
        die(&blocked.join("\n"), 1);
    }
}

fn cmd_restart(cfg: &Config, target: Option<&str>, force: bool, launch: Option<&Launch>) {
    let t = Some(target.filter(|t| !t.is_empty()).unwrap_or("llm"));
    if expand(cfg, t, "llm").iter().any(|n| n != "firecrawl") {
        refuse_if_owned_elsewhere(cfg, force, "`restart`");
    }
    cmd_down(cfg, t, force);
    system::sleep(1.0);
    cmd_up(cfg, t, force, launch);
}

fn cmd_status(cfg: &Config, as_json: bool) {
    let mut svcs = Obj::new();
    for s in &cfg.services {
        let up = healthy(cfg, &s.name);
        let mut e = Obj::new();
        e.insert("running".into(), json!(up));
        e.insert("url".into(), json!(format!("http://127.0.0.1:{}", s.port)));
        e.insert(
            "managed_by".into(),
            json!(if s.has_unit() { "systemd" } else { "docker" }),
        );
        e.insert("description".into(), json!(s.desc));
        if s.has_unit() {
            let active = system::unit_active(s);
            e.insert("unit_active".into(), json!(active));
            if s.name == "comfy"
                && matches!(
                    text::strip(
                        &run(&["systemctl", "--user", "is-active", s.unit_arg()], None).stdout
                    ),
                    "active" | "activating" | "reloading"
                )
                && let Some(l) = comfy::current(s.unit_arg())
            {
                e.insert("launch".into(), l.to_json());
            }
            if let Some(st) = system::stray(cfg, s) {
                e.insert("unmanaged_process".into(), st);
            }
        }
        if s.name == "llm" && up {
            e.insert("loaded_models".into(), Value::Array(loaded_llm(cfg)));
        }
        if s.name == "llm" {
            let mut m = match memory::unit_memory(s.unit_arg()) {
                Value::Object(o) => o,
                _ => unreachable!(),
            };
            m.insert("config_max".into(), json!(cfg.memory_max));
            m.insert("config_swap_max".into(), json!(cfg.memory_swap_max));
            e.insert("memory".into(), Value::Object(m));
        }
        svcs.insert(s.name.clone(), Value::Object(e));
    }
    let g = system::gpu_info();
    let outside: Vec<Value> = memory::llm_processes(cfg)
        .into_iter()
        .filter(|p| !text::truthy(&p["in_service"]))
        .collect();
    let mut mem = memory::status_memory(cfg, &outside);
    if let Some(runs) = mem["runs"].as_array_mut() {
        for r in runs {
            let extra = job::scope_extra(cfg, &show(&r["unit"]), g.as_ref());
            if let (Value::Object(r), Value::Object(x)) = (r, extra) {
                r.extend(x);
            }
        }
    }
    let mut obj = json!({"services": Value::Object(svcs.clone()), "gpu": g, "memory": mem});
    if let Some(lock) = &cfg.gpu_lock {
        obj["gpu_lock"] = job::lock_status(lock);
    }
    let mut lines = Vec::new();
    for (name, e) in &svcs {
        let running = text::truthy(&e["running"]);
        let mark = if running { "●" } else { "○" };
        let mut extra = String::new();
        if name == "llm" && running {
            let loaded: Vec<String> = e["loaded_models"]
                .as_array()
                .unwrap()
                .iter()
                .map(show)
                .collect();
            let l = loaded.join(", ");
            extra = format!(
                "  loaded: {}",
                if l.is_empty() {
                    "none (loads on first request)".to_string()
                } else {
                    l
                }
            );
        }
        if let Some(u) = e.get("unmanaged_process").filter(|u| text::truthy(u)) {
            extra += &format!("  [unmanaged pid {}]", show(&u["pid"]));
        }
        if let Some(l) = e.get("launch") {
            let l = comfy::current(cfg.svc(name).unit_arg()).unwrap_or(Launch {
                profile: l["profile"].as_str().map(String::from),
                args: vec![],
                memory_max: None,
                memory_swap_max: None,
            });
            extra += &format!("  [{}]", text::head(&l.describe(), 100));
        }
        lines.push(format!(
            "{mark} {} {}  {}{extra}",
            text::ljust(name, 10),
            if running { "up  " } else { "down" },
            show(&e["url"])
        ));
        if name == "llm" {
            let m = &e["memory"];
            let want = |s: &str| match size_bytes(s) {
                Ok(Some(n)) => json!(n),
                _ => Value::Null,
            };
            let mut drift = String::new();
            if (&m["max_bytes"], &m["swap_max_bytes"])
                != (&want(&cfg.memory_max), &want(&cfg.memory_swap_max))
            {
                drift = format!(
                    "  (config says {} + swap {}: re-run install.sh)",
                    cfg.memory_max, cfg.memory_swap_max
                );
            }
            lines.push(format!(
                "  {}       {}{drift}",
                " ".repeat(10),
                memory::fmt_mem(m, 16)
            ));
        }
    }
    for r in obj["memory"]["runs"].as_array().unwrap() {
        let mut tags = Vec::new();
        if text::truthy(&r["comfy"]) {
            tags.push("GPU via ComfyUI".to_string());
        } else if text::truthy(&r["gpu"]) {
            tags.push("GPU".to_string());
        }
        if let Some(v) = r["vram_mib"].as_i64().filter(|v| *v > 0) {
            tags.push(format!("{v} MiB VRAM"));
        }
        if let Some(t) = r["elapsed_s"].as_f64() {
            tags.push(job::fmt_secs(t));
        }
        if let Some(p) = r["pids"].as_array().and_then(|p| p.first()) {
            tags.push(format!("pid {p}"));
        }
        let tags = if tags.is_empty() {
            String::new()
        } else {
            format!(" [{}]", tags.join(", "))
        };
        lines.push(format!(
            "◆ run scope         {}  {}{tags}: {}",
            memory::fmt_mem(r, 16),
            show(&r["unit"]),
            text::head(
                &{
                    let d = show(&r["description"]);
                    job::desc_command(&d).to_string()
                },
                70
            )
        ));
    }
    for p in &outside {
        let mut l = format!(
            "! LLM outside the service: pid {} {} {} in {}",
            show(&p["pid"]),
            show(&p["name"]),
            gib(p["rss_bytes"].as_f64().unwrap_or(0.0)),
            show(&p["unit"])
        );
        if text::truthy(&p["workspace"]) {
            l += &format!(" (workspace {})", show(&p["workspace"]));
        }
        lines.push(l);
    }
    lines.push(format!(
        "\nRAM {} available of {} (a model needs {} GiB to start)",
        gib(obj["memory"]["available_bytes"].as_f64().unwrap_or(0.0)),
        gib(obj["memory"]["total_bytes"].as_f64().unwrap_or(0.0)),
        text::fmt_g(cfg.min_available_gb)
    ));
    if let Some(g) = &obj["gpu"].as_object() {
        lines.push(format!("\n{}", gpu_line(g)));
    }
    if let Some(l) = obj.get("gpu_lock") {
        let holders: Vec<String> = l["holders"]
            .as_array()
            .map(|h| {
                h.iter()
                    .map(|h| format!("pid {} ({})", h["pid"], text::head(&show(&h["cmd"]), 60)))
                    .collect()
            })
            .unwrap_or_default();
        lines.push(format!(
            "GPU lock {}: {}",
            show(&l["path"]),
            if !text::truthy(&l["held"]) {
                "free".to_string()
            } else if holders.is_empty() {
                "held".to_string()
            } else {
                format!("held by {}", holders.join(", "))
            } + &match l["waiting"].as_u64() {
                Some(n) if n > 0 => format!("; {n} waiting"),
                _ => String::new(),
            }
        ));
    }
    emit(&obj, as_json, &lines.join("\n"));
}

/// `restore <file>`: bring llm, comfy and firecrawl back to a saved `status --json`. Only services local-ai manages
/// are stopped or started; a process started by hand (maybe another test's) is left alone.
fn cmd_restore(cfg: &Config, file: Option<&str>, force: bool) -> Res<()> {
    let usage = "usage: local-ai restore <file>   (the output of `local-ai status --json` saved before the work)";
    let file = file.unwrap_or_else(|| die(usage, 2));
    let raw = std::fs::read_to_string(file)
        .unwrap_or_else(|e| die(&format!("restore: cannot read {file}: {e}"), 1));
    let saved: Value = serde_json::from_str(&raw).unwrap_or(Value::Null);
    let Some(svcs) = saved["services"].as_object() else {
        die(
            &format!("restore: {file} is not a `local-ai status --json` output\n{usage}"),
            2,
        );
    };
    // up, or starting (unit active before it answers) when the snapshot was taken
    let was_up = |n: &str| {
        svcs.get(n)
            .is_some_and(|e| text::truthy(&e["running"]) || e["unit_active"] == json!(true))
    };
    let was_managed = |n: &str| {
        svcs.get(n)
            .is_some_and(|e| n == "firecrawl" || e["unit_active"] == json!(true))
    };
    // The GPU services are left alone while the GPU is someone else's: their lock, a GPU job, or a ComfyUI or
    // llama-server started by hand (maybe another test's render). Firecrawl is restored anyway.
    // the saved launch is checked before anything is stopped
    let saved_launch = svcs
        .get("comfy")
        .and_then(|e| Launch::from_json(&e["launch"]));
    if let Some(l) = &saved_launch
        && let Err(err) = l.check()
    {
        die(&format!("restore: {file}: services.comfy.launch: {err}"), 2);
    }
    let saved_pids: Vec<Value> = svcs
        .values()
        .map(|e| e["unmanaged_process"]["pid"].clone())
        .filter(|p| !p.is_null())
        .collect();
    let busy = if force {
        OWNER_FORCED.store(1, Ordering::SeqCst);
        None
    } else {
        gpu_busy_elsewhere(cfg, &saved_pids)
    };
    if let Some(why) = &busy {
        crate::say!("llm, comfy: left as they are: {why}. Run restore again when the GPU is free");
    }
    let skip = |n: &str| busy.is_some() && n != "firecrawl";
    // stop first: llm and comfy share the GPU
    for name in cfg.names() {
        if svcs.get(&name).is_none() || was_up(&name) || skip(&name) {
            continue;
        }
        let svc = cfg.svc(&name);
        if name == "firecrawl" {
            if healthy(cfg, &name) {
                cmd_down(cfg, Some("firecrawl"), false);
            }
        } else if system::unit_active(svc) == Some(true) {
            run(&["systemctl", "--user", "stop", svc.unit_arg()], None);
            crate::say!("{name}: stopped (it was down)");
        }
        if name == "comfy" && svc.has_unit() {
            comfy::apply(cfg, svc.unit_arg(), None);
        }
    }
    for name in cfg.names() {
        if !was_up(&name) || skip(&name) {
            continue;
        }
        let e = &svcs[&name];
        let svc = cfg.svc(&name);
        if name == "firecrawl" && healthy(cfg, &name) {
            crate::say!("firecrawl: up (as it was)");
            continue;
        }
        if !was_managed(&name) {
            let pid = e["unmanaged_process"]["pid"].clone();
            crate::say!(
                "{name}: it was a process local-ai does not manage (pid {}); {}",
                show(&pid),
                if healthy(cfg, &name) {
                    "something answers on its port, left alone"
                } else {
                    "not restarted"
                }
            );
            continue;
        }
        if name != "firecrawl"
            && let Some(s) = system::stray(cfg, svc)
        {
            crate::say!(
                "{name}: port {} is held by a process local-ai does not manage (pid {}: {}); left alone",
                svc.port,
                show(&s["pid"]),
                text::head(&show(&s["cmd"]), 80)
            );
            continue;
        }
        let launch = if name == "comfy" {
            saved_launch.clone()
        } else {
            None
        };
        // --force only claims a test's ComfyUI as this session's; the guard and port checks stay on
        cmd_up(cfg, Some(&name), false, launch.as_ref());
        if name == "llm" {
            // the router holds one model: the one it had, or none
            match e["loaded_models"].as_array().and_then(|m| m.first()) {
                Some(m) => cmd_load(cfg, Some(&show(m)), false)?,
                None if !loaded_llm(cfg).is_empty() => cmd_unload(cfg, None)?,
                None => {}
            }
        }
    }
    if busy.is_some() {
        crate::exit(1);
    }
    Ok(())
}

/// Why the GPU is not ours to switch now, if it is someone else's.
/// `known`: pids of hand-started processes the saved state already had (they are part of what restore restores).
fn gpu_busy_elsewhere(cfg: &Config, known: &[Value]) -> Option<String> {
    if let Some(why) = gpu_owned_elsewhere(cfg) {
        return Some(why);
    }
    if let Some((unit, _)) = gpu_jobs(cfg).first() {
        return Some(format!("GPU job {unit} is running"));
    }
    for o in ["llm", "comfy"] {
        let svc = cfg.svc(o);
        if svc.has_unit()
            && let Some(s) = system::stray(cfg, svc)
            && !s["kind"].is_null()
            && !known.contains(&s["pid"])
        {
            return Some(format!(
                "pid {} ({}) holds the {o} port and local-ai does not manage it",
                show(&s["pid"]),
                show(&s["kind"])
            ));
        }
    }
    None
}

fn gpu_line(g: &Obj) -> String {
    format!(
        "GPU {}: {}/{} MiB VRAM, {}°C, {} W, {}% util",
        show(&g["name"]),
        show(&g["vram_used_mib"]),
        show(&g["vram_total_mib"]),
        show(&g["temp_c"]),
        text::fmt_f(g["power_w"].as_f64().unwrap_or(0.0), 0),
        show(&g["util_pct"])
    )
}

fn cmd_models(cfg: &Config, as_json: bool) {
    let llm = llm_models(cfg);
    let mut pipes = Vec::new();
    for p in text::iterate(&cfg.pipelines) {
        let po = match &p {
            Value::Object(o) => o,
            Value::Array(_) => crash(
                "TypeError",
                "list indices must be integers or slices, not str",
            ),
            Value::String(_) => crash("TypeError", "string indices must be integers, not 'str'"),
            other => crash(
                "TypeError",
                &format!("'{}' object is not subscriptable", type_name(other)),
            ),
        };
        let files = po
            .get("files")
            .unwrap_or_else(|| crash("KeyError", "'files'"));
        let mut present = true;
        for f in text::iterate(files) {
            let Value::String(f) = f else {
                crash(
                    "TypeError",
                    &format!(
                        "unsupported operand type(s) for /: 'PosixPath' and '{}'",
                        type_name(&f)
                    ),
                )
            };
            if !cfg.comfy_models.join(&f).exists() {
                present = false;
                break;
            }
        }
        let mut o = po.clone();
        o.insert("installed".into(), json!(present));
        pipes.push(Value::Object(o));
    }
    let listdir = |d: &Path| -> Vec<std::path::PathBuf> {
        let rd = std::fs::read_dir(d)
            .unwrap_or_else(|e| crash(system::os_error_name(&e), &system::os_error_text(&e, d)));
        let mut v: Vec<_> = rd
            .map(|e| {
                e.unwrap_or_else(|e| {
                    crash(system::os_error_name(&e), &system::os_error_text(&e, d))
                })
                .path()
            })
            .collect();
        v.sort();
        v
    };
    let utf8_name = |p: &Path| -> String {
        let n = p.file_name().unwrap_or_default();
        n.to_str().map(String::from).unwrap_or_else(|| {
            crash(
                "UnicodeEncodeError",
                "'utf-8' codec can't encode characters: surrogates not allowed",
            )
        })
    };
    let mut files = Obj::new();
    if cfg.comfy_models.exists() {
        for d in listdir(&cfg.comfy_models) {
            if !d.is_dir() {
                continue;
            }
            let mut items = Vec::new();
            for f in listdir(&d) {
                let raw = f
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned();
                if f.is_file()
                    && [".safetensors", ".gguf", ".ckpt", ".pt"].contains(&paths::suffix(&raw))
                {
                    let size = std::fs::metadata(&f).map(|m| m.len()).unwrap_or(0);
                    items.push(json!({"file": utf8_name(&f), "size_gb": text::float_value(text::round_to(size as f64 / 1e9, 1))}));
                }
            }
            if !items.is_empty() {
                files.insert(utf8_name(&d), Value::Array(items));
            }
        }
    }
    let obj =
        json!({"llm": llm, "comfy_pipelines": pipes, "comfy_files": Value::Object(files.clone())});
    let mut lines = vec!["LLM (local-ai up llm · local-ai load <id>)".to_string()];
    for m in &llm {
        lines.push(format!(
            "  {} {}  {}",
            text::ljust(&text::spec(&m["id"]), 28),
            text::rjust(&format!("{} GB", show(&m["size_gb"])), 8),
            show(&m["status"])
        ));
    }
    lines.push("\nComfyUI pipelines (local-ai up comfy)".into());
    for p in &pipes {
        let f = |k: &str| {
            text::spec(
                p.get(k)
                    .unwrap_or_else(|| crash("KeyError", &text::quoted(k))),
            )
        };
        lines.push(format!(
            "  {} {} {} {}",
            text::ljust(&f("name"), 8),
            text::ljust(&f("kind"), 12),
            text::ljust(&f("model"), 24),
            if text::truthy(&p["installed"]) {
                "installed"
            } else {
                "MISSING FILES"
            }
        ));
        lines.push(format!(
            "           {}",
            show(p.get("run").unwrap_or_else(|| crash("KeyError", "'run'")))
        ));
    }
    lines.push("\nComfyUI model files".into());
    for (d, items) in &files {
        lines.push(format!("  {d}/"));
        for it in items.as_array().unwrap() {
            lines.push(format!(
                "    {} {} GB",
                text::ljust(&show(&it["file"]), 66),
                text::rjust(&show(&it["size_gb"]), 5)
            ));
        }
    }
    emit(&obj, as_json, &lines.join("\n"));
}

fn cmd_load(cfg: &Config, model: Option<&str>, force: bool) -> Res<()> {
    let model = match model {
        Some(m) if !m.is_empty() => m,
        _ => die("usage: local-ai load <model>   (see: local-ai models)", 2),
    };
    let was_up = healthy(cfg, "llm");
    if !was_up {
        cmd_up(cfg, Some("llm"), force, None); // runs the guard
    }
    let mv = json!(model);
    let ids: Vec<Value> = llm_models(cfg)
        .into_iter()
        .map(|m| m["id"].clone())
        .collect();
    if !ids.contains(&mv) {
        let list: Vec<String> = ids.iter().map(show).collect();
        die(
            &format!("unknown model '{model}'. Available: {}", list.join(", ")),
            2,
        );
    }
    let loaded = loaded_llm(cfg);
    for other in &loaded {
        if other != &mv {
            unload_and_wait(cfg, other)?;
            crate::say!("llm: unloaded {}", show(other));
        }
    }
    if was_up && !loaded.contains(&mv) {
        // after the unloads, so the RAM they held counts as available
        memory::guard(cfg, &format!("load {model}"), force, false, None);
    }
    crate::say!("llm: loading {model} ...");
    http::http_json(
        &format!("{}/models/load", cfg.llm_url()),
        Some(&json!({"model": model})),
        300.0,
    )?;
    let t0 = now();
    let mut st = Value::Null;
    while now() - t0 < 300.0 {
        st = status_of(cfg, &mv);
        if st.as_str() == Some("loaded") {
            crate::say!("llm: {model} loaded ({}s)", text::fmt_f(now() - t0, 0));
            return Ok(());
        }
        if !(st.is_null() || matches!(st.as_str(), Some("loading" | "unloaded"))) {
            break;
        }
        system::sleep(2.0);
    }
    die(
        &format!(
            "{model} did not load (status: {}); see: local-ai logs llm",
            show(&st)
        ),
        1,
    )
}

fn cmd_unload(cfg: &Config, model: Option<&str>) -> Res<()> {
    if !healthy(cfg, "llm") {
        crate::say!("llm: router is down, nothing loaded");
        return Ok(());
    }
    let targets = match model {
        Some(m) if !m.is_empty() => vec![json!(m)],
        _ => loaded_llm(cfg),
    };
    if targets.is_empty() {
        crate::say!("llm: no model loaded");
    }
    for m in &targets {
        unload_and_wait(cfg, m)?;
        crate::say!("llm: unloaded {}", show(m));
    }
    Ok(())
}

fn test_llm(cfg: &Config) -> Result<Value, CheckErr> {
    let loaded = loaded_llm(cfg);
    let model = match loaded.first() {
        Some(m) => m.clone(),
        None if text::truthy(&cfg.default_model) => cfg.default_model.clone(),
        None => index(&Value::Array(llm_models(cfg)), 0)?["id"].clone(),
    };
    let t0 = now();
    let body = json!({"model": model, "max_tokens": 600, "ignore_eos": true,
                      "messages": [{"role": "user", "content": "Write 200 words about the history of the printing press."}]});
    let r = http::http_json(
        &format!("{}/v1/chat/completions", cfg.llm_url()),
        Some(&body),
        600.0,
    )?;
    let tm = get_or(&r, "timings", json!({}))?;
    let msg = key(index(key(&r, "choices")?, 0)?, "message")?;
    let n = get_or(&tm, "predicted_n", json!(0))?;
    let positive = match &n {
        Value::Number(x) => x.as_f64().unwrap_or(0.0) > 0.0,
        Value::Bool(b) => *b,
        other => {
            return Err(CheckErr(
                "TypeError".into(),
                format!(
                    "'>' not supported between instances of '{}' and 'int'",
                    type_name(other)
                ),
            ));
        }
    };
    let generated = positive && {
        let c = get_or(msg, "content", Value::Null)?;
        text::truthy(&c) || text::truthy(&get_or(msg, "reasoning_content", Value::Null)?)
    };
    let tps = round1(&get_or(&tm, "predicted_per_second", json!(0))?)?;
    Ok(
        json!({"ok": generated, "model": model, "tokens": n, "tok_per_s": tps,
              "seconds": text::float_value(text::round_to(now() - t0, 1))}),
    )
}

fn test_comfy(cfg: &Config) -> Result<Value, CheckErr> {
    let s = http::http_json(&format!("{}/system_stats", cfg.comfy_url()), None, 5.0)?;
    let version = key(key(&s, "system")?, "comfyui_version")?.clone();
    let device = key(index(key(&s, "devices")?, 0)?, "name")?.clone();
    Ok(json!({"ok": true, "version": version, "device": device}))
}

fn test_firecrawl(cfg: &Config) -> Result<Value, CheckErr> {
    let url = format!("http://127.0.0.1:{}/v2/scrape", cfg.svc("firecrawl").port);
    let r = http::http_json(
        &url,
        Some(&json!({"url": "https://example.com", "formats": ["markdown"]})),
        120.0,
    )?;
    let ok = text::truthy(&get_or(&r, "success", Value::Null)?);
    let data = get_or(&r, "data", json!({}))?;
    let md = get_or(&data, "markdown", json!(""))?;
    let chars = match &md {
        Value::String(s) => s.chars().count(),
        Value::Array(a) => a.len(),
        Value::Object(o) => o.len(),
        other => {
            return Err(CheckErr(
                "TypeError".into(),
                format!("object of type '{}' has no len()", type_name(other)),
            ));
        }
    };
    Ok(json!({"ok": ok, "chars": chars}))
}

fn cmd_test(cfg: &Config, target: Option<&str>, as_json: bool) -> i32 {
    let svcs: Vec<String> = match target {
        Some(t) if !t.is_empty() => expand(cfg, Some(t), ""),
        _ => cfg
            .names()
            .into_iter()
            .filter(|s| healthy(cfg, s))
            .collect(),
    };
    if svcs.is_empty() {
        die(
            "nothing is running; start something with: local-ai up [llm|comfy|firecrawl]",
            1,
        );
    }
    let mut results = Obj::new();
    let mut ok = true;
    for svc in &svcs {
        if !healthy(cfg, svc) {
            results.insert(svc.clone(), json!({"ok": false, "error": "not running"}));
            ok = false;
            continue;
        }
        let r = match svc.as_str() {
            "llm" => test_llm(cfg),
            "comfy" => test_comfy(cfg),
            _ => test_firecrawl(cfg),
        };
        let r = r.unwrap_or_else(
            |CheckErr(c, m)| json!({"ok": false, "error": text::head(&format!("{c}: {m}"), 200)}),
        );
        ok &= text::truthy(&r["ok"]);
        results.insert(svc.clone(), r);
    }
    let mut lines = Vec::new();
    for (svc, r) in &results {
        let detail: Vec<String> = r
            .as_object()
            .unwrap()
            .iter()
            .filter(|(k, _)| *k != "ok")
            .map(|(k, v)| format!("{k}={}", show(v)))
            .collect();
        lines.push(format!(
            "{}  {} {}",
            if text::truthy(&r["ok"]) {
                "PASS"
            } else {
                "FAIL"
            },
            text::ljust(svc, 10),
            detail.join(", ")
        ));
    }
    emit(
        &json!({"ok": ok, "results": Value::Object(results)}),
        as_json,
        &lines.join("\n"),
    );
    if ok { 0 } else { 1 }
}

fn cmd_gpu(as_json: bool) {
    let Some(g) = system::gpu_info() else {
        die("nvidia-smi not found", 1)
    };
    let go = g.as_object().unwrap();
    let line = gpu_line(go);
    let mut lines = vec![line.strip_prefix("GPU ").unwrap_or(&line).to_string()];
    for p in g["processes"].as_array().unwrap() {
        lines.push(format!(
            "  pid {} {} {} MiB",
            text::ljust(&show(&p["pid"]), 8),
            text::ljust(&show(&p["process"]), 20),
            show(&p["vram_mib"])
        ));
    }
    emit(&g, as_json, &lines.join("\n"));
}

fn cmd_logs(cfg: &Config, svc: Option<&str>, follow: bool) -> ! {
    use std::os::unix::process::CommandExt;
    let Some(svc) = svc.filter(|s| cfg.has(s)) else {
        die("usage: local-ai logs <llm|comfy|firecrawl> [-f]", 2)
    };
    let mut cmd: Vec<String> = if svc == "firecrawl" {
        let d = firecrawl_dir(cfg);
        if let Err(e) = std::env::set_current_dir(d) {
            crash(system::os_error_name(&e), &system::os_error_text(&e, d));
        }
        ["docker", "compose", "logs", "--tail", "100"]
            .map(String::from)
            .to_vec()
    } else {
        [
            "journalctl",
            "--user",
            "-u",
            cfg.svc(svc).unit_arg(),
            "-n",
            "100",
            "--no-pager",
        ]
        .map(String::from)
        .to_vec()
    };
    if follow {
        cmd.push("-f".into());
    }
    let mut c = std::process::Command::new(&cmd[0]);
    c.args(&cmd[1..]);
    // The program inherits an ignored SIGPIPE, as it always has (`logs | head` ends quietly).
    unsafe {
        c.pre_exec(|| {
            libc::signal(libc::SIGPIPE, libc::SIG_IGN);
            Ok(())
        });
    }
    let e = c.exec();
    crash(
        system::os_error_name(&e),
        &format!("{}: {}", system::errno_text(&e), text::quoted(&cmd[0])),
    )
}

static RUN_CHILD: AtomicI32 = AtomicI32::new(0);

extern "C" fn forward_signal(sig: libc::c_int) {
    let pid = RUN_CHILD.load(Ordering::SeqCst);
    if pid > 0 {
        unsafe { libc::kill(pid, sig) };
    }
}

fn random_hex3() -> String {
    let mut b = [0u8; 3];
    if let Ok(mut f) = std::fs::File::open("/dev/urandom") {
        use std::io::Read;
        let _ = f.read_exact(&mut b);
    }
    b.iter().map(|x| format!("{x:02x}")).collect()
}

const RUN_USAGE: &str = "usage: local-ai run [--force] [--gpu | --comfy [--profile NAME]] [--name NAME] [--watchdog] \
                         [--memory-max SIZE] [--memory-swap-max SIZE] [--stats FILE] [--] <command> [args...]";

/// `run --gpu`: free the GPU for a job. Managed units are stopped; a llama-server or ComfyUI started by hand (maybe
/// another test's) is stopped only with --force; any other program on a service port is not ours to judge: left alone.
/// `run --gpu`'s refusals about processes started by hand on the service ports (exit 1), before anything else;
/// returns the ones --force will stop.
fn gpu_strays(cfg: &Config, force: bool) -> Vec<(&'static str, Value)> {
    let mut strays = Vec::new();
    for o in ["llm", "comfy"] {
        let svc = cfg.svc(o);
        if !svc.has_unit() {
            continue;
        }
        let Some(s) = system::stray(cfg, svc) else {
            continue;
        };
        if s["kind"].is_null() {
            eprintln!(
                "local-ai: {o}: port {} is held by pid {} ({}), not llama-server/ComfyUI; left running",
                svc.port,
                show(&s["pid"]),
                text::head(&show(&s["cmd"]), 80)
            );
        } else if !force {
            die(
                &format!(
                    "run --gpu: {o} port {} is held by a process local-ai does not manage (pid {}: {}), maybe \
                     another test's. Wait for it, stop it, or pass --force to stop it",
                    svc.port,
                    show(&s["pid"]),
                    text::head(&show(&s["cmd"]), 100)
                ),
                1,
            );
        } else {
            strays.push((o, s));
        }
    }
    strays
}

/// `keep_comfy`: a ComfyUI job (`run --comfy`) uses the ComfyUI service, so only the LLM is stopped.
fn free_gpu_for_job(cfg: &Config, job: &str, strays: Vec<(&'static str, Value)>, keep_comfy: bool) {
    for (o, s) in strays {
        eprintln!(
            "local-ai: {o}: stopping unmanaged process pid {} (--force; the GPU goes to {job})",
            show(&s["pid"])
        );
        system::kill(pid_of(&s), 15);
        // until it is gone (CUDA memory goes with the process), SIGKILL after 20 s
        let pid = pid_of(&s);
        let t0 = system::monotonic();
        while std::path::Path::new(&format!("/proc/{pid}")).exists() {
            if system::monotonic() - t0 > 20.0 {
                unsafe { libc::kill(pid as i32, libc::SIGKILL) };
            }
            if system::monotonic() - t0 > 25.0 {
                break;
            }
            system::sleep(0.2);
        }
    }
    for o in ["llm", "comfy"] {
        let svc = cfg.svc(o);
        if !svc.has_unit() || (keep_comfy && o == "comfy") {
            continue;
        }
        if system::unit_active(svc) == Some(true) {
            eprintln!("local-ai: {o}: stopping (the GPU goes to {job})");
            run(&["systemctl", "--user", "stop", svc.unit_arg()], None);
        }
        if o == "comfy" {
            comfy::apply(cfg, svc.unit_arg(), None); // a test's launch does not outlive the stop
        }
    }
}

fn cmd_run(cfg: &Config, argv: &[String]) -> i32 {
    use std::os::unix::process::{CommandExt, ExitStatusExt};
    let mut force = false;
    let mut gpu = false;
    let mut comfy_job = false;
    let mut profile: Option<String> = None;
    let mut watchdog = false;
    let mut name: Option<String> = None;
    let mut memory_max = cfg.memory_max.clone();
    let mut memory_swap_max = cfg.memory_swap_max.clone();
    let mut stats: Option<String> = None;
    let mut i = 0;
    while i < argv.len() && argv[i].starts_with('-') {
        let a = argv[i].as_str();
        if a == "--" {
            i += 1;
            break;
        }
        let (flag, inline) = match a.split_once('=') {
            Some((f, v)) => (f, Some(v.to_string())),
            None => (a, None),
        };
        let takes_value = matches!(
            flag,
            "--name" | "--memory-max" | "--memory-swap-max" | "--stats" | "--profile"
        );
        if !takes_value && !matches!(a, "--force" | "--gpu" | "--comfy" | "--watchdog") {
            die(
                &format!("run: unknown option '{a}'; put the command after --"),
                2,
            );
        }
        let value = if takes_value {
            match inline {
                Some(v) => v,
                None => {
                    i += 1;
                    argv.get(i)
                        .filter(|v| !v.starts_with('-'))
                        .cloned()
                        .unwrap_or_else(|| die(&format!("run: {flag} needs a value"), 2))
                }
            }
        } else {
            String::new()
        };
        match flag {
            "--force" => force = true,
            "--gpu" => gpu = true,
            "--comfy" => comfy_job = true,
            "--profile" => profile = Some(value),
            "--watchdog" => watchdog = true,
            "--name" => {
                if !job::valid_name(&value) {
                    die(
                        &format!(
                            "run: --name '{value}': use letters, digits, '.', '_' or '-' (up to 64)"
                        ),
                        2,
                    );
                }
                name = Some(value);
            }
            "--stats" => stats = Some(value),
            _ => {
                if size_bytes(&value).is_err() {
                    die(
                        &format!(
                            "run: {flag} {} is not a systemd size (e.g. \"48G\", \"512M\", \"infinity\")",
                            text::quoted(&value)
                        ),
                        2,
                    );
                }
                if flag == "--memory-max" {
                    memory_max = text::strip(&value).to_string();
                } else {
                    memory_swap_max = text::strip(&value).to_string();
                }
            }
        }
        i += 1;
    }
    let cmd = &argv[i..];
    if cmd.is_empty() {
        die(RUN_USAGE, 2);
    }
    if profile.is_some() && !comfy_job {
        die(
            "run: --profile goes with --comfy (a job that renders through ComfyUI)",
            2,
        );
    }
    // --comfy: a GPU job whose engine is the ComfyUI service (its command is a client of it, e.g. a render script)
    let comfy_launch = if comfy_job {
        gpu = true;
        if !cfg.svc("comfy").has_unit() {
            die(
                "run --comfy: no ComfyUI service in this config ([comfy] command)",
                1,
            );
        }
        profile
            .as_deref()
            .and_then(|p| comfy::resolve(cfg, Some(p), &[]))
    } else {
        None
    };
    if system::which("systemd-run").is_none() {
        die(
            "run: systemd-run not found; it needs systemd with a user manager",
            1,
        );
    }
    let prog = paths::basename(&cmd[0]);
    let unit = match &name {
        Some(n) => format!("{RUN_PREFIX}{n}"),
        None => format!("{RUN_PREFIX}{}-{}", system::getpid(), random_hex3()),
    };
    // A named scope must be free: checked now and again after the lock wait, before anything is stopped. A failed
    // one (left by a local-ai that was killed before its reset-failed) is cleared.
    let name_free = || {
        if name.is_none() {
            return;
        }
        let scope = format!("{unit}.scope");
        let st = run(
            &[
                "systemctl",
                "--user",
                "show",
                &scope,
                "-p",
                "ActiveState",
                "--value",
            ],
            None,
        );
        match text::strip(&st.stdout) {
            "inactive" | "" => {}
            "failed" => {
                run(&["systemctl", "--user", "reset-failed", &scope], None);
            }
            state => die(
                &format!("run: {scope} is {state}; pick another --name or stop it first"),
                1,
            ),
        }
    };
    name_free();
    let job_label = name.clone().unwrap_or_else(|| prog.clone());
    // The lock first (never stop a service while someone else's job holds the GPU), then free the GPU, then check RAM:
    // a ComfyUI that holds 23 GB must be gone before MemAvailable is measured.
    // before this process takes the lock itself
    let caller_holds_lock = cfg
        .gpu_lock
        .as_ref()
        .is_some_and(|l| job::held_by_caller(l));
    let lock = if gpu {
        job::acquire_gpu_lock(cfg)
    } else {
        None
    };
    name_free();
    // A ComfyUI job's launch: its --profile; without one, the launch ComfyUI runs with only when the caller holds the
    // [gpu] lock (it set that launch itself, `flock LOCK sh -c 'up comfy ... && run --comfy ...'`), else the default
    // command: a launch left by an earlier job or test is not this job's.
    let comfy_want: Option<Launch> = if !comfy_job {
        None
    } else if profile.is_some() {
        comfy_launch.clone()
    } else if caller_holds_lock && system::unit_active(cfg.svc("comfy")) == Some(true) {
        comfy::current(cfg.svc("comfy").unit_arg())
    } else {
        None
    };
    // The guard runs before anything is stopped, so a refusal costs nothing: the services --gpu is about to stop
    // count as gone (their processes are left out, their memory as freed). A ComfyUI job keeps a ComfyUI that already
    // runs as asked: its memory is not freed.
    let stopping: Vec<String> = if gpu {
        ["llm", "comfy"]
            .iter()
            .map(|o| cfg.svc(o))
            .filter(|svc| svc.has_unit() && system::unit_active(svc) == Some(true))
            .filter(|svc| {
                !(comfy_job && svc.name == "comfy" && comfy::current(svc.unit_arg()) == comfy_want)
            })
            .map(|svc| svc.unit.clone())
            .collect()
    } else {
        vec![]
    };
    let strays = if gpu { gpu_strays(cfg, force) } else { vec![] };
    if comfy_job && !force {
        // a program that is not ComfyUI on ComfyUI's port: `up comfy` would refuse, so refuse now, before the LLM
        // is stopped
        let csvc = cfg.svc("comfy");
        if let Some(s) = system::stray(cfg, csvc)
            && !may_stop(&s, false)
        {
            die(&system::foreign_msg(csvc, &s), 1);
        }
    }
    memory::guard_capped(
        cfg,
        &format!("run {prog}"),
        force,
        true,
        None,
        (&memory_max, &memory_swap_max),
        &stopping,
    );
    if gpu {
        free_gpu_for_job(cfg, &job_label, strays, comfy_job);
    }
    let engine = if comfy_job {
        let csvc = cfg.svc("comfy");
        crate::out::TO_STDERR.store(true, Ordering::SeqCst);
        cmd_up(cfg, Some("comfy"), force, comfy_want.as_ref());
        crate::out::TO_STDERR.store(false, Ordering::SeqCst);
        job::unit_cgroup(csvc.unit_arg()).map(|cg| (csvc.unit_arg().to_string(), cg))
    } else {
        None
    };
    eprintln!(
        "local-ai: running in {unit}.scope (memory_max {memory_max}, memory_swap_max {memory_swap_max}, oom_score_adj {OOM_SCORE_ADJ}{})",
        if comfy_job {
            ", owns the GPU through ComfyUI"
        } else if gpu {
            ", owns the GPU"
        } else {
            ""
        }
    );
    let desc = format!(
        "--description={}{}",
        if comfy_job {
            job::comfy_desc(cfg)
        } else if gpu {
            job::gpu_desc(cfg)
        } else {
            job::RUN_DESC.to_string()
        },
        text::head(&text::shlex_join(cmd), 200)
    );
    let mut c = std::process::Command::new("systemd-run");
    c.args([
        "--user",
        "--scope",
        "--quiet",
        &format!("--unit={unit}.scope"),
        &desc,
    ])
    .args([
        "-p",
        &format!("MemoryMax={}", crate::config::systemd_size(&memory_max)),
        "-p",
        &format!(
            "MemorySwapMax={}",
            crate::config::systemd_size(&memory_swap_max)
        ),
    ]);
    if gpu {
        // `up llm` / `up comfy` stop this job, as they stop each other (a ComfyUI job: only `up llm`; a conflict
        // with the ComfyUI unit would stop the ComfyUI it uses)
        for o in ["llm", "comfy"] {
            let svc = cfg.svc(o);
            if svc.has_unit() && !(comfy_job && o == "comfy") {
                c.args(["-p", &format!("Conflicts={}", svc.unit_arg())]);
            }
        }
    }
    c.arg("--").args(cmd);
    // OOMScoreAdjust= is not a scope property; the value is inherited through systemd-run's exec.
    unsafe {
        c.pre_exec(|| {
            let path = c"/proc/self/oom_score_adj";
            let fd = libc::open(path.as_ptr(), libc::O_WRONLY);
            if fd < 0 {
                return Err(std::io::Error::last_os_error());
            }
            let v = b"800";
            let n = libc::write(fd, v.as_ptr().cast(), v.len());
            libc::close(fd);
            if n < 0 {
                Err(std::io::Error::last_os_error())
            } else {
                Ok(())
            }
        });
    }
    let t0 = system::monotonic();
    let started_at = system::now();
    let mut child = match c.spawn() {
        Ok(ch) => ch,
        Err(e) => crash(system::os_error_name(&e), &system::errno_text(&e)),
    };
    RUN_CHILD.store(child.id() as i32, Ordering::SeqCst);
    let watch = job::Watch::start(
        cfg,
        unit.clone(),
        child.id(),
        lock,
        gpu || watchdog,
        gpu || stats.is_some(),
        engine,
    );
    unsafe {
        // Ctrl-C reaches the command itself (same process group); SIGTERM/SIGHUP are passed on to it.
        libc::signal(libc::SIGINT, libc::SIG_IGN);
        let h = forward_signal as *const () as libc::sighandler_t;
        libc::signal(libc::SIGTERM, h);
        libc::signal(libc::SIGHUP, h);
    }
    let st = loop {
        match child.wait() {
            Ok(s) => break s,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => crash(system::os_error_name(&e), &system::errno_text(&e)),
        }
    };
    let elapsed = system::monotonic() - t0;
    let (peaks, lock) = watch.finish();
    let scope = format!("{unit}.scope");
    // only a scope this run created (systemd-run fails on a name taken meanwhile: that scope is someone else's).
    // A command that ended before the watcher saw it in the scope: the scope started after our spawn.
    let ours = peaks.in_scope || {
        let since = run(
            &[
                "systemctl",
                "--user",
                "show",
                &scope,
                "-p",
                "ActiveEnterTimestampMonotonic",
                "--value",
            ],
            None,
        );
        text::strip(&since.stdout)
            .parse::<f64>()
            .is_ok_and(|us| us > 0.0 && us / 1e6 >= t0 - 0.5)
    };
    if gpu && peaks.watchdog.is_none() && ours {
        // a GPU job ends with its command: a server it left in the background would hold the GPU with no owner
        run(&["systemctl", "--user", "stop", &scope], None);
    }
    if peaks.watchdog.is_some() {
        // the main process is gone; children that ignore SIGTERM are not: SIGKILL what is left of the scope
        let t1 = system::monotonic();
        while text::strip(&run(&["systemctl", "--user", "is-active", &scope], None).stdout)
            == "active"
            && system::monotonic() - t1 < 10.0
        {
            system::sleep(0.5);
        }
        run(
            &["systemctl", "--user", "kill", "--signal=SIGKILL", &scope],
            None,
        );
    }
    if comfy_job && peaks.watchdog.is_some() {
        // the memory was ComfyUI's: it must be gone (and its launch with it) before the lock is
        let csvc = cfg.svc("comfy");
        run(&["systemctl", "--user", "stop", csvc.unit_arg()], None);
        comfy::apply(cfg, csvc.unit_arg(), None);
    }
    drop(lock); // the job and what it left behind are gone: the GPU lock goes now
    let result = run(
        &[
            "systemctl",
            "--user",
            "show",
            &scope,
            "-p",
            "Result",
            "--value",
        ],
        None,
    )
    .stdout;
    run(&["systemctl", "--user", "reset-failed", &scope], None); // a failed scope would stay listed
    let oom = text::strip(&result) == "oom-kill";
    if oom {
        eprintln!(
            "local-ai: the kernel OOM killer stopped {prog}: it went over memory_max = {memory_max} (+ memory_swap_max = \
             {memory_swap_max}) in {scope}. Only that scope was killed."
        );
    }
    let code = match st.code() {
        Some(c) => c,
        None => 128 + st.signal().unwrap_or(0),
    };
    // a command that exits 0 on SIGTERM still did not finish its work
    let code = if peaks.watchdog.is_some() && code == 0 {
        143
    } else {
        code
    };
    eprintln!("{}", job::summary(&prog, code, elapsed, &peaks));
    if let Some(path) = stats {
        let obj = json!({
            "command": cmd, "unit": scope, "name": name, "gpu": gpu, "comfy": comfy_job, "exit_code": code,
            "started_at": text::float_value((started_at * 1000.0).round() / 1000.0),
            "elapsed_s": text::float_value((elapsed * 10.0).round() / 10.0),
            "oom_killed": oom, "watchdog": peaks.watchdog,
            "memory_max": memory_max, "memory_swap_max": memory_swap_max,
            "vram_peak_mib": peaks.vram_card_mib, "vram_job_peak_mib": peaks.vram_job_mib,
            "ram_peak_bytes": peaks.ram_bytes, "mem_available_min_bytes": peaks.mem_available_min,
            "swap_growth_bytes": peaks.swap_growth_max,
        });
        if let Err(e) = std::fs::write(&path, text::dumps_pretty(&obj) + "\n") {
            eprintln!("local-ai: cannot write --stats {path}: {e}");
        }
    }
    code
}

/// Hidden `__internal <fn> <json-args>`: the pure decisions the Python-side test suite checks, run in this binary.
fn internal(cfg: &Config, args: &[String]) -> i32 {
    let name = args.first().map(String::as_str).unwrap_or("");
    let a: Vec<Value> = args
        .get(1)
        .and_then(|s| serde_json::from_str(s).ok())
        .unwrap_or_default();
    let arg = |i: usize| a.get(i).cloned().unwrap_or(Value::Null);
    let strs = |v: &Value| -> Vec<String> {
        v.as_array()
            .map(|x| x.iter().map(show).collect())
            .unwrap_or_default()
    };
    let out = match name {
        "service_kind" => {
            let cwd = arg(1);
            json!(system::service_kind(
                &strs(&arg(0)),
                cwd.as_str(),
                &cfg.comfy_dir
            ))
        }
        "listener_pid" => json!(system::listener_pid(&show(&arg(0)), &show(&arg(1)))),
        "may_stop" => json!(may_stop(&arg(0), text::truthy(&arg(1)))),
        "foreign_msg" => json!(system::foreign_msg(cfg.svc(&show(&arg(0))), &arg(1))),
        "size_bytes" => match size_bytes(&show(&arg(0))) {
            Ok(Some(n)) => json!(n),
            Ok(None) => Value::Null,
            Err(()) => json!(false),
        },
        "constants" => json!({"MEMORY_MAX": cfg.memory_max, "MEMORY_SWAP_MAX": cfg.memory_swap_max,
                               "MIN_AVAILABLE_GB": text::float_value(cfg.min_available_gb), "GIB": GIB as i64}),
        _ => die(&format!("unknown internal function '{name}'"), 2),
    };
    crate::say!("{}", text::dumps(&out));
    0
}

pub fn main(cfg: &Config, argv: &[String]) -> i32 {
    if argv.first().map(String::as_str) == Some("run") {
        // everything after `run` belongs to the command: no global flag parsing
        return cmd_run(cfg, &argv[1..]);
    }
    if argv.first().map(String::as_str) == Some("__internal") {
        return internal(cfg, &argv[1..]);
    }
    // up/restart comfy [--profile NAME] [-- ComfyUI args...]
    let mut argv = argv.to_vec();
    let mut profile: Option<String> = None;
    let mut extra: Vec<String> = Vec::new();
    let command_word = argv
        .iter()
        .find(|a| !matches!(a.as_str(), "--json" | "-f" | "--follow" | "--force"))
        .cloned();
    if matches!(command_word.as_deref(), Some("up" | "start" | "restart")) {
        if let Some(p) = argv.iter().position(|a| a == "--") {
            extra = argv.split_off(p + 1);
            argv.pop();
        }
        let mut i = 0;
        while i < argv.len() {
            if argv[i] == "--profile" {
                profile = Some(
                    argv.get(i + 1)
                        .filter(|v| !v.starts_with('-'))
                        .cloned()
                        .unwrap_or_else(|| die("--profile needs a name", 2)),
                );
                argv.drain(i..i + 2);
            } else if let Some(v) = argv[i].strip_prefix("--profile=") {
                profile = Some(v.to_string());
                argv.remove(i);
            } else {
                i += 1;
            }
        }
    }
    let has = |f: &str| argv.iter().any(|a| a == f);
    let as_json = has("--json");
    let follow = has("-f") || has("--follow");
    let force = has("--force");
    let args: Vec<&str> = argv
        .iter()
        .map(String::as_str)
        .filter(|a| !matches!(*a, "--json" | "-f" | "--follow" | "--force"))
        .collect();
    if args.is_empty() || matches!(args[0], "help" | "-h" | "--help") {
        crate::say!("{HELP}");
        return 0;
    }
    let (cmd, arg) = (args[0], args.get(1).copied());
    let launch = if profile.is_some() || !extra.is_empty() {
        if arg != Some("comfy") {
            die(
                "--profile and arguments after -- go with `local-ai up comfy` or `local-ai restart comfy`",
                2,
            );
        }
        comfy::resolve(cfg, profile.as_deref(), &extra)
    } else {
        None
    };
    let res: Res<i32> = match cmd {
        "up" | "start" => {
            cmd_up(cfg, arg, force, launch.as_ref());
            Ok(0)
        }
        "down" | "stop" => {
            cmd_down(cfg, arg, force);
            Ok(0)
        }
        "restart" => {
            cmd_restart(cfg, arg, force, launch.as_ref());
            Ok(0)
        }
        "status" | "ps" => {
            cmd_status(cfg, as_json);
            Ok(0)
        }
        "models" | "ls" => {
            cmd_models(cfg, as_json);
            Ok(0)
        }
        "load" => cmd_load(cfg, arg, force).map(|_| 0),
        "unload" => cmd_unload(cfg, arg).map(|_| 0),
        "restore" => cmd_restore(cfg, arg, force).map(|_| 0),
        "test" => Ok(cmd_test(cfg, arg, as_json)),
        "gpu" => {
            cmd_gpu(as_json);
            Ok(0)
        }
        "logs" => cmd_logs(cfg, arg, follow),
        "monitor" | "top" => Ok(crate::monitor::main(&argv[1..], cfg)),
        _ => die(&format!("unknown command '{cmd}'. Run: local-ai help"), 2),
    };
    match res {
        Ok(c) => c,
        Err(HttpErr::Status {
            code, url, body, ..
        }) => die(&format!("HTTP {code} from {url}: {body}"), 1),
        Err(HttpErr::Url(reason)) => die(&format!("cannot reach service: {reason}"), 1),
        Err(HttpErr::Other(class, msg)) => crash(class, &msg),
    }
}
