//! CLI tests that need no GPU and touch no running service (ports point at nothing).
mod common;

use common::*;
use serde_json::{Value, json};

#[test]
#[ignore = "helper process, started by the tests themselves"]
fn helper_entry() {
    helper_main();
}

/// A config with a preset file and a pipeline, ports where nothing listens.
struct Fixture {
    tmp: Tmp,
    config: std::path::PathBuf,
    _port: std::sync::MutexGuard<'static, ()>, // port 18999: one test at a time
}

static PORT_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

const PORT: u16 = 18999;

fn fixture() -> Fixture {
    let port = PORT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let tmp = Tmp::new("local-ai-cli-");
    let d = tmp.path().display().to_string();
    std::fs::write(tmp.join("m.gguf"), vec![0u8; 1024]).unwrap();
    tmp.write(
        "models.ini",
        &format!("version = 1\n[*]\nctx-size = 4096\n[tiny]\nmodel = {d}/m.gguf\n[other]\nmodel = {d}/missing.gguf\n"),
    );
    std::fs::create_dir(tmp.join("comfy")).unwrap();
    let config = tmp.write(
        "config.toml",
        &format!(
            "[llm]\nport = {PORT}\nunit = \"local-ai-test-llm.service\"\nmodels_ini = \"{d}/models.ini\"\n\
             [comfy]\nport = 18998\nunit = \"local-ai-test-comfy.service\"\nmodels_dir = \"{d}/comfy\"\n\
             [[pipelines]]\nname = \"img\"\nkind = \"image\"\nmodel = \"Test\"\nrun = \"true\"\nfiles = [\"x.safetensors\"]\n"
        ),
    );
    Fixture {
        tmp,
        config,
        _port: port,
    }
}

impl Fixture {
    fn run(&self, args: &[&str]) -> Out {
        cli(&self.config, args, &[])
    }
}

/// The CLI's pure decisions, through its hidden `__internal` subcommand.
fn internal(config: &std::path::Path, name: &str, args: Value) -> Value {
    let o = cli(config, &["__internal", name, &args.to_string()], &[]);
    assert_eq!(o.code, 0, "{name}: {}", o.stderr);
    json(&o.stdout)
}

#[test]
fn help_exits_zero() {
    let f = fixture();
    let r = f.run(&["help"]);
    assert_eq!(r.code, 0);
    assert!(r.stdout.contains("USAGE"));
}

#[test]
fn no_args_prints_help() {
    assert!(fixture().run(&[]).stdout.contains("COMMANDS"));
}

#[test]
fn unknown_command_exits_two() {
    let r = fixture().run(&["frobnicate"]);
    assert_eq!(r.code, 2);
    assert!(r.stderr.contains("unknown command"));
}

#[test]
fn unknown_service_exits_two() {
    let r = fixture().run(&["up", "nope"]);
    assert_eq!(r.code, 2);
    assert!(r.stderr.contains("unknown service"));
}

#[test]
fn firecrawl_hidden_when_disabled() {
    assert_eq!(fixture().run(&["up", "firecrawl"]).code, 2);
}

#[test]
fn models_reads_preset_when_router_down() {
    let r = fixture().run(&["models", "--json"]);
    assert_eq!(r.code, 0, "{}", r.stderr);
    let data = json(&r.stdout);
    let ids: Vec<&str> = data["llm"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, ["tiny", "other"]);
    assert_eq!(data["llm"][0]["status"], "router down");
    assert!(data["llm"][1]["size_gb"].is_null());
    assert_eq!(data["comfy_pipelines"][0]["installed"], false);
}

#[test]
fn status_json_shape() {
    let r = fixture().run(&["status", "--json"]);
    assert_eq!(r.code, 0, "{}", r.stderr);
    let data = json(&r.stdout);
    let svcs: Vec<&String> = data["services"].as_object().unwrap().keys().collect();
    assert_eq!(svcs, ["llm", "comfy"]);
    assert_eq!(data["services"]["llm"]["running"], false);
}

#[test]
fn test_with_nothing_running_fails_cleanly() {
    let r = fixture().run(&["test"]);
    assert_eq!(r.code, 1);
    assert!(r.stderr.contains("nothing is running"));
}

// ---------- nvidia-smi output parsing: newer drivers (e.g. 620.x) report some fields with decimals ----------

#[test]
fn gpu_decimal_fields_are_accepted() {
    let f = fixture();
    let bin_dir = f.tmp.join("fakebin");
    std::fs::create_dir(&bin_dir).unwrap();
    let fake = bin_dir.join("nvidia-smi");
    std::fs::write(
        &fake,
        "#!/bin/sh\ncase \"$1\" in\n  --query-gpu=*) echo 'NVIDIA GeForce RTX 5070, 956, 12227, 35.97, 27.00, 5';;\n  \
         --query-compute-apps=*) echo '4242, /usr/bin/llama-server, 10470.0';;\nesac\n",
    )
    .unwrap();
    std::fs::set_permissions(&fake, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    let path = format!("{}:/usr/bin:/bin", bin_dir.display());
    let r = cli(&f.config, &["gpu", "--json"], &[("PATH", &path)]);
    assert_eq!(r.code, 0, "{}", r.stderr);
    let g = json(&r.stdout);
    assert_eq!(
        (
            &g["vram_used_mib"],
            &g["vram_total_mib"],
            &g["temp_c"],
            &g["util_pct"]
        ),
        (&json!(956), &json!(12227), &json!(36), &json!(5))
    );
    assert_eq!(
        g["processes"],
        json!([{"pid": 4242, "process": "llama-server", "vram_mib": 10470}])
    );
    let none = cli(&f.config, &["gpu", "--json"], &[("PATH", "/nonexistent")]);
    assert_eq!(
        (none.code, none.stderr.trim()),
        (1, "local-ai: nvidia-smi not found")
    );
}

// ---------- which process on a service port may be stopped (pure logic, no processes) ----------

struct PortOwner {
    tmp: Tmp,
    config: std::path::PathBuf,
}

fn port_owner() -> PortOwner {
    let tmp = Tmp::new("local-ai-owner-");
    tmp.write("ComfyUI/models/.keep", "");
    tmp.write("ComfyUI/main.py", "");
    tmp.write("elsewhere/main.py", "");
    let config = tmp.write(
        "config.toml",
        &format!(
            "[comfy]\nmodels_dir = \"{}/ComfyUI/models\"\n",
            tmp.path().display()
        ),
    );
    PortOwner { tmp, config }
}

impl PortOwner {
    fn owner(&self, argv: &[&str], cwd: &str) -> Value {
        let kind = internal(&self.config, "service_kind", json!([argv, cwd]));
        json!({"pid": 4242, "cmd": argv.join(" "), "kind": kind})
    }
    fn may_stop(&self, owner: &Value, force: bool) -> bool {
        internal(&self.config, "may_stop", json!([owner, force])) == json!(true)
    }
    fn d(&self) -> String {
        self.tmp.path().display().to_string()
    }
}

#[test]
fn llama_server_is_stopped() {
    let p = port_owner();
    let o = p.owner(
        &[
            "/opt/llama.cpp/build/bin/llama-server",
            "--models-preset",
            "x.ini",
            "--port",
            "8080",
        ],
        "/",
    );
    assert_eq!(o["kind"], "llama-server");
    assert!(p.may_stop(&o, false));
}

#[test]
fn comfyui_main_py_is_stopped() {
    let p = port_owner();
    let main = format!("{}/ComfyUI/main.py", p.d());
    let o = p.owner(&["/usr/bin/python3", &main, "--port", "8188"], "/");
    assert_eq!(o["kind"], "comfyui");
    assert!(p.may_stop(&o, false));
}

#[test]
fn comfyui_relative_main_py_resolves_against_cwd() {
    let p = port_owner();
    assert_eq!(
        p.owner(&["python", "main.py"], &format!("{}/ComfyUI", p.d()))["kind"],
        "comfyui"
    );
    assert!(p.owner(&["python", "main.py"], &format!("{}/elsewhere", p.d()))["kind"].is_null());
}

#[test]
fn unrelated_process_aborts() {
    let p = port_owner();
    let elsewhere = format!("{}/elsewhere/main.py", p.d());
    for argv in [
        vec!["/usr/bin/python3", "-m", "http.server", "8080"],
        vec!["node", "server.js"],
        vec!["python", &elsewhere], // a main.py that is not ComfyUI's
        vec!["/usr/bin/java", "-jar", "llama-server.jar"], // the name only as an argument
        vec![],
    ] {
        let o = p.owner(&argv, "/");
        assert!(o["kind"].is_null(), "{argv:?}");
        assert!(!p.may_stop(&o, false), "{argv:?}");
    }
}

#[test]
fn force_stops_unrelated_process() {
    let p = port_owner();
    let o = p.owner(&["/usr/bin/python3", "-m", "http.server", "8080"], "/");
    assert!(p.may_stop(&o, true));
}

#[test]
fn abort_message_names_pid_command_and_force() {
    let p = port_owner();
    let msg = internal(
        &p.config,
        "foreign_msg",
        json!(["llm", p.owner(&["node", "server.js"], "/")]),
    );
    let msg = msg.as_str().unwrap();
    for part in ["4242", "node server.js", "--force", "8080"] {
        assert!(msg.contains(part), "{part} in {msg}");
    }
}

#[test]
fn only_loopback_and_wildcard_listeners_count() {
    let p = port_owner();
    let line =
        |addr: &str| format!("LISTEN 0 4096 {addr}:8080 0.0.0.0:* users:((\"x\",pid=77,fd=3))\n");
    let pid = |text: String, port: u16| internal(&p.config, "listener_pid", json!([text, port]));
    for addr in ["127.0.0.1", "[::1]", "0.0.0.0", "[::]", "*"] {
        assert_eq!(pid(line(addr), 8080), json!(77), "{addr}");
    }
    for addr in ["192.168.1.20", "172.17.0.1", "[fe80::1%eth0]", "10.0.0.5"] {
        assert!(pid(line(addr), 8080).is_null(), "{addr}");
    }
    assert!(pid(line("127.0.0.1"), 808).is_null());
    assert_eq!(
        pid(
            line("192.168.1.20") + &line("127.0.0.1").replace("77", "88"),
            8080
        ),
        json!(88)
    );
    assert!(pid("LISTEN 0 4096 127.0.0.1:8080 0.0.0.0:*\n".into(), 8080).is_null()); // another user's
}

// ---------- `down` against real processes listening on the test llm port (18999) ----------

fn has_systemd() -> bool {
    which("ss").is_some() && which("systemctl").is_some()
}

/// A listener on the llm port, started as `argv0` (a symlink to this test binary in the fixture's directory).
fn listen(f: &Fixture, argv0: &str) -> Guard {
    let c = Guard(spawn_helper(
        &format!("listen:{PORT}"),
        f.tmp.path(),
        Some(argv0),
        false,
    ));
    wait_port(PORT);
    c
}

#[test]
fn unrelated_process_is_not_killed() {
    if !has_systemd() {
        return;
    }
    let f = fixture();
    let mut proc = listen(&f, "unrelated-server");
    let r = f.run(&["down", "llm"]);
    assert_eq!(r.code, 1, "{}", r.all());
    assert!(
        r.stderr.contains(&format!("pid {}", proc.0.id())),
        "{}",
        r.stderr
    );
    assert!(r.stderr.contains("unrelated-server"), "{}", r.stderr);
    assert!(r.stderr.contains("--force"));
    std::thread::sleep(std::time::Duration::from_millis(500));
    assert!(
        proc.0.try_wait().unwrap().is_none(),
        "the unrelated process must survive"
    );
}

#[test]
fn up_aborts_on_unrelated_process() {
    if !has_systemd() {
        return;
    }
    let f = fixture();
    let mut proc = listen(&f, "unrelated-server");
    let r = f.run(&["up", "llm"]);
    assert_eq!(r.code, 1, "{}", r.all());
    assert!(r.stderr.contains(&format!("pid {}", proc.0.id())));
    assert!(!r.stdout.contains("starting"));
    assert!(proc.0.try_wait().unwrap().is_none());
}

#[test]
fn force_stops_unrelated_listener() {
    if !has_systemd() {
        return;
    }
    let f = fixture();
    let mut proc = listen(&f, "unrelated-server");
    let r = f.run(&["down", "llm", "--force"]);
    assert_eq!(r.code, 0, "{}", r.all());
    assert!(
        r.stdout
            .contains(&format!("stopped unmanaged process pid {}", proc.0.id()))
    );
    assert_eq!(status_code(&proc.0.wait().unwrap()), 128 + 15);
}

#[test]
fn llama_server_is_stopped_without_force() {
    if !has_systemd() {
        return;
    }
    let f = fixture();
    let mut proc = listen(&f, "llama-server");
    let r = f.run(&["down", "llm"]);
    assert_eq!(r.code, 0, "{}", r.all());
    assert!(
        r.stdout
            .contains(&format!("stopped unmanaged process pid {}", proc.0.id()))
    );
    assert_eq!(status_code(&proc.0.wait().unwrap()), 128 + 15);
}

#[test]
fn status_reports_kind() {
    if !has_systemd() {
        return;
    }
    let f = fixture();
    let proc = listen(&f, "unrelated-server");
    let data = json(&f.run(&["status", "--json"]).stdout);
    let st = &data["services"]["llm"]["unmanaged_process"];
    assert_eq!(
        (st["pid"].as_u64().unwrap() as u32, &st["kind"]),
        (proc.0.id(), &Value::Null)
    );
    assert!(st["cmd"].as_str().unwrap().contains("unrelated-server"));
}
