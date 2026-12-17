//! Memory guard tests on the real mechanisms: systemd user scopes and services, the kernel's cgroup OOM killer, /proc.
//! A helper process (this test binary run again) stands in for a model; started as `llama-server` it stands in for
//! llama.cpp.
//!
//! They never load a model and never touch local-ai-llm.service or ~/.config/local-ai: every run uses its own config
//! through $LOCAL_AI_CONFIG and test-only unit names, and leaves no process or scope behind. Other LLMs running on the
//! machine do not change the outcome: tests that are not about the duplicate check pass --force or only assert on their
//! own fake process. They run one at a time (they share the test unit name).
mod common;

use common::*;
use regex::Regex;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

#[test]
#[ignore = "helper process, started by the tests themselves"]
fn helper_entry() {
    helper_main();
}

const UNIT: &str = "local-ai-test-memguard-llm"; // never the real local-ai-llm.service
static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn need_systemd() -> bool {
    which("systemd-run").is_some()
        && matches!(
            Command::new("systemctl")
                .args(["--user", "is-system-running"])
                .output()
                .map(|o| o.status.code()),
            Ok(Some(0 | 1))
        )
}

fn mem_available() -> u64 {
    let m = std::fs::read_to_string("/proc/meminfo").unwrap();
    let re = Regex::new(r"MemAvailable:\s+(\d+)").unwrap();
    re.captures(&m).unwrap()[1].parse::<u64>().unwrap() * 1024
}

/// One test's world: a temp dir, its config, the processes it started; cleaned up and checked on drop.
struct World {
    tmp: Tmp,
    procs: Vec<std::process::Child>,
    _g: std::sync::MutexGuard<'static, ()>,
}

fn world() -> World {
    let g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    World {
        tmp: Tmp::new("local-ai-memguard-"),
        procs: vec![],
        _g: g,
    }
}

impl World {
    fn config(&self, llm: &[(&str, &str)]) -> PathBuf {
        let mut vals: Vec<(String, String)> = [
            ("port", "18997"),
            ("unit", &format!("\"{UNIT}.service\"")),
            ("memory_max", "\"1G\""),
            ("memory_swap_max", "\"0\""),
            ("min_available_gb", "0"),
        ]
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
        for (k, v) in llm {
            match vals.iter_mut().find(|(kk, _)| kk == k) {
                Some(e) => e.1 = v.to_string(),
                None => vals.push((k.to_string(), v.to_string())),
            }
        }
        let mut body = String::from("[llm]\n");
        for (k, v) in &vals {
            body += &format!("{k} = {v}\n");
        }
        body += &format!(
            "[comfy]\nport = 18996\nunit = \"local-ai-test-memguard-comfy.service\"\nmodels_dir = \"{}/comfy\"\n",
            self.tmp.path().display()
        );
        self.tmp.write("config.toml", &body)
    }

    fn cli(&self, args: &[&str], config: Option<&Path>) -> Out {
        let c = match config {
            Some(c) => c.to_path_buf(),
            None => self.config(&[]),
        };
        cli(&c, args, &[])
    }

    /// A process named llama-server (comm and argv[0]), owned by this user, in this test's cgroup.
    fn fake_llama_server(&mut self) -> u32 {
        self.fake_llm("llama-server")
    }

    /// A process with this name (comm and argv[0]), owned by this user, in this test's cgroup.
    fn fake_llm(&mut self, name: &str) -> u32 {
        let p = spawn_helper("sleep:300", self.tmp.path(), Some(name), true);
        let pid = p.id();
        self.procs.push(p);
        for _ in 0..100 {
            if std::fs::read_to_string(format!("/proc/{pid}/comm"))
                .unwrap_or_default()
                .trim()
                == name
            {
                std::thread::sleep(Duration::from_millis(200));
                let st = std::fs::read_to_string(format!("/proc/{pid}/status")).unwrap();
                assert!(!st.contains("State:\tZ"), "fake {name} exited");
                return pid;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        panic!("fake {name} did not start");
    }

    fn our_scopes(&self) -> Vec<String> {
        let o = Command::new("systemctl")
            .args([
                "--user",
                "list-units",
                "--all",
                "--plain",
                "--no-legend",
                "local-ai-run-*",
            ])
            .output()
            .unwrap();
        String::from_utf8_lossy(&o.stdout)
            .lines()
            .filter(|l| l.contains(&self.tmp.path().display().to_string()))
            .map(|l| l.split_whitespace().next().unwrap_or("").to_string())
            .collect()
    }

    fn service_pid(&self) -> u32 {
        for _ in 0..50 {
            let o = Command::new("systemctl")
                .args([
                    "--user",
                    "show",
                    &format!("{UNIT}.service"),
                    "-p",
                    "MainPID",
                    "--value",
                ])
                .output()
                .unwrap();
            let pid = String::from_utf8_lossy(&o.stdout).trim().to_string();
            if !pid.is_empty()
                && pid != "0"
                && std::fs::read_to_string(format!("/proc/{pid}/comm"))
                    .unwrap_or_default()
                    .trim()
                    == "llama-server"
            {
                return pid.parse().unwrap();
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        panic!("test service did not start");
    }
}

impl Drop for World {
    fn drop(&mut self) {
        for p in &mut self.procs {
            unsafe { libc::killpg(p.id() as i32, libc::SIGKILL) };
            let _ = p.wait();
        }
        for verb in ["stop", "reset-failed"] {
            let _ = Command::new("systemctl")
                .args(["--user", verb, &format!("{UNIT}.service")])
                .output();
        }
        std::thread::sleep(Duration::from_millis(300));
        if !std::thread::panicking() {
            assert_eq!(
                self.our_scopes(),
                Vec::<String>::new(),
                "a local-ai run scope was left behind"
            );
            let left = Command::new("pgrep")
                .args(["-f", &self.tmp.path().display().to_string()])
                .output()
                .unwrap();
            assert!(left.stdout.is_empty(), "a test process was left behind");
        }
    }
}

fn helper_cmd(what: &str) -> String {
    format!(
        "env LOCAL_AI_TEST_HELPER={what} {} {}",
        test_exe().display(),
        helper_args().join(" ")
    )
}

// ---- the cap ----

#[test]
fn hog_is_oom_killed_inside_its_scope_and_the_parent_shell_survives() {
    if !need_systemd() {
        return;
    }
    let w = world();
    let config = w.config(&[("memory_max", "\"1G\""), ("memory_swap_max", "\"0\"")]);
    let script = format!(
        "\"{}\" run --force -- {}; echo \"parent shell alive, rc=$?\"",
        bin().display(),
        helper_cmd("hog:3:0")
    );
    let r = sh(&script, &[("LOCAL_AI_CONFIG", config.to_str().unwrap())]);
    eprintln!(
        "\n--- OOM test stdout ---\n{}--- stderr ---\n{}",
        r.stdout, r.stderr
    );
    assert_eq!(r.code, 0);
    assert!(r.stdout.contains("parent shell alive, rc=137")); // SIGKILL from the OOM killer
    assert!(
        Regex::new(r"0::/user\.slice/.*/local-ai-run-\d+-[0-9a-f]+\.scope")
            .unwrap()
            .is_match(&r.stdout)
    );
    assert!(r.stdout.contains(&format!("memory.max {GIB}")));
    assert!(r.stdout.contains("oom_score_adj 800"));
    assert!(!r.stdout.contains("allocated")); // it never got its 3 GiB
    assert!(r.stderr.contains("the kernel OOM killer stopped env")); // systemd's Result=oom-kill for the scope
    assert!(r.stderr.contains("Only that scope was killed"));
}

#[test]
fn run_passes_the_exit_code_and_applies_the_caps() {
    if !need_systemd() {
        return;
    }
    let w = world();
    let config = w.config(&[("memory_max", "\"768M\""), ("memory_swap_max", "\"256M\"")]);
    let r = w.cli(
        &[
            "run", "--force", "--", "sh", "-c",
            "cg=/sys/fs/cgroup$(cut -d: -f3 /proc/self/cgroup); cat /proc/self/oom_score_adj $cg/memory.max $cg/memory.swap.max; exit 7",
        ],
        Some(&config),
    );
    assert_eq!(r.code, 7, "{}", r.stderr);
    let want = [
        "800".to_string(),
        (768u64 << 20).to_string(),
        (256u64 << 20).to_string(),
    ];
    assert_eq!(r.stdout.split_whitespace().collect::<Vec<_>>(), want);
}

#[test]
fn run_takes_the_command_flags_verbatim() {
    if !need_systemd() {
        return;
    }
    let w = world();
    let r = w.cli(
        &[
            "run",
            "--force",
            "--",
            "sh",
            "-c",
            "echo \"$@\"",
            "sh",
            "--force",
            "-f",
            "--json",
        ],
        None,
    );
    assert_eq!(r.code, 0, "{}", r.stderr);
    assert_eq!(r.stdout.trim(), "--force -f --json");
}

#[test]
fn run_without_a_command_is_bad_usage() {
    if !need_systemd() {
        return;
    }
    let w = world();
    assert_eq!(w.cli(&["run"], None).code, 2);
    assert_eq!(w.cli(&["run", "--nope", "true"], None).code, 2);
}

// ---- one LLM at a time ----

#[test]
fn other_engines_are_refused() {
    if !need_systemd() {
        return;
    }
    for name in ["strata-host", "basalt", "basalt-vision"] {
        let mut w = world();
        let pid = w.fake_llm(name);
        let r = w.cli(&["run", "--", "true"], None);
        assert_eq!(r.code, 3, "{name}: {}", r.stderr);
        assert!(
            r.stderr.contains("another LLM is already running"),
            "{name}: {}",
            r.stderr
        );
        assert!(
            r.stderr.contains(&format!("pid {pid}  {name}  ")),
            "{name}: {}",
            r.stderr
        );
    }
}

#[test]
fn duplicate_llm_is_refused_and_force_overrides() {
    if !need_systemd() {
        return;
    }
    let mut w = world();
    let pid = w.fake_llama_server();
    for args in [
        &["run", "--", "true"][..],
        &["up", "llm"],
        &["load", "tiny"],
    ] {
        let r = w.cli(args, None);
        assert_eq!(r.code, 3, "{args:?}: {}", r.stderr);
        assert!(r.stderr.contains("another LLM is already running"));
        assert!(
            Regex::new(&format!(
                r"pid {pid}  llama-server  [\d.]+ GiB RSS  cgroup \S+\.scope"
            ))
            .unwrap()
            .is_match(&r.stderr),
            "{}",
            r.stderr
        );
        assert!(r.stderr.contains(&format!("stop it: kill {pid}")));
        assert!(r.stderr.contains("--force"));
    }
    let r = w.cli(&["run", "--force", "--", "true"], None);
    assert_eq!(r.code, 0, "{}", r.stderr);
    assert!(r.stderr.contains("WARNING (--force)"));
    assert!(r.stderr.contains(&format!("pid {pid}")));
    let r = w.cli(&["up", "llm", "--force"], None); // passes the guard; the test unit does not exist
    assert!(r.stderr.contains("WARNING (--force)"));
    assert!(r.stderr.contains("failed to start"));
    assert_eq!(r.code, 1);
    let status = json(&w.cli(&["status", "--json"], None).stdout);
    let outside: Vec<u64> = status["memory"]["llm_processes_outside_service"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["pid"].as_u64().unwrap())
        .collect();
    assert!(outside.contains(&(pid as u64)));
    assert!(
        w.procs[0].try_wait().unwrap().is_none(),
        "the guard must never stop the other LLM itself"
    );
}

#[test]
fn a_dead_llm_process_is_not_a_duplicate() {
    if !need_systemd() {
        return;
    }
    let mut w = world();
    let pid = w.fake_llama_server();
    unsafe { libc::kill(pid as i32, libc::SIGKILL) };
    std::thread::sleep(Duration::from_millis(200)); // not reaped yet: a zombie named llama-server
    assert!(
        std::fs::read_to_string(format!("/proc/{pid}/status"))
            .unwrap()
            .contains("State:\tZ")
    );
    let r = w.cli(&["run", "--", "true"], None);
    assert!(!r.stderr.contains(&format!("pid {pid}")));
}

#[test]
fn processes_of_the_service_itself_are_not_duplicates() {
    if !need_systemd() {
        return;
    }
    let w = world();
    // a script named llama-server: its comm is the script's name and it takes any arguments
    let fake = w.tmp.write("llama-server", "#!/bin/sh\nsleep 300\n");
    std::fs::set_permissions(&fake, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    let start = |extra: &[&str]| {
        let mut args: Vec<String> = [
            "--user",
            "--quiet",
            "--collect",
            &format!("--unit={UNIT}"),
            "--",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        args.push(fake.display().to_string());
        args.extend(extra.iter().map(|s| s.to_string()));
        assert!(
            Command::new("systemd-run")
                .args(&args)
                .status()
                .unwrap()
                .success()
        );
    };
    // the router holds no model: neither up/load nor run count it
    start(&["--models-preset", "x.ini"]);
    let pid = w.service_pid();
    let r = w.cli(&["run", "--", "true"], None);
    assert!(!r.stderr.contains(&format!("pid {pid}")));
    let status = json(&w.cli(&["status", "--json"], None).stdout);
    assert!(
        !status["memory"]["llm_processes_outside_service"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["pid"] == pid)
    );
    assert!(
        Command::new("systemctl")
            .args(["--user", "stop", &format!("{UNIT}.service")])
            .status()
            .unwrap()
            .success()
    );
    // a model loaded by the service: a manual `run` would be a second LLM
    start(&["-m", "model.gguf"]);
    let pid = w.service_pid();
    let r = w.cli(&["run", "--", "true"], None);
    assert_eq!(r.code, 3, "{}", r.stderr);
    assert!(r.stderr.contains(&format!("pid {pid}  llama-server")));
    assert!(r.stderr.contains(&format!("inside {UNIT}.service")));
    assert!(r.stderr.contains("stop it: local-ai unload"));
}

// ---- RAM check ----

#[test]
fn low_memavailable_is_refused_with_numbers_and_top_three() {
    if !need_systemd() {
        return;
    }
    let w = world();
    let config = w.config(&[("min_available_gb", "100000")]); // far above the real free memory
    let before = mem_available() as f64;
    let re = Regex::new(
        r"only ([\d.]+) GiB of RAM available \(MemAvailable, of ([\d.]+) GiB total\), below min_available_gb = 100000 GiB\. Top RAM users:\n((?:  pid .*\n){3})",
    )
    .unwrap();
    // comm can hold spaces ("Unity Main Thre"): up to 15 characters, padded to 16
    let top_line = Regex::new(r"^  pid \d+\s+.{1,16}?\s+[\d.]+ GiB  \S+").unwrap();
    for args in [&["run", "--", "true"][..], &["up", "llm"]] {
        let r = w.cli(args, Some(&config));
        assert_eq!(r.code, 3, "{}", r.stderr);
        let m = re
            .captures(&r.stderr)
            .unwrap_or_else(|| panic!("{}", r.stderr));
        assert!((m[1].parse::<f64>().unwrap() * GIB as f64 - before).abs() < 3.0 * GIB as f64);
        for line in m[3].lines() {
            assert!(top_line.is_match(line), "{line}");
        }
    }
    let r = w.cli(&["run", "--force", "--", "true"], Some(&config));
    assert_eq!(r.code, 0, "{}", r.stderr);
    assert!(r.stderr.contains("WARNING (--force)"));
    assert!(r.stderr.contains("min_available_gb = 100000"));
}

#[test]
fn zero_turns_the_ram_check_off() {
    if !need_systemd() {
        return;
    }
    let w = world();
    let r = w.cli(
        &["run", "--force", "--", "true"],
        Some(&w.config(&[("min_available_gb", "0")])),
    );
    assert!(!r.stderr.contains("RAM available"));
}

// ---- status / monitor ----

#[test]
fn status_and_monitor_show_a_run_scope_against_its_cap() {
    if !need_systemd() {
        return;
    }
    use std::os::unix::process::CommandExt;
    let mut w = world();
    let config = w.config(&[("memory_max", "\"1G\"")]);
    let mut c = Command::new(bin());
    // the marker comes first: the scope's description keeps only the first 200 characters of the command
    c.args([
        "run",
        "--force",
        "--",
        "env",
        &format!("LOCAL_AI_TEST_MARKER={}", w.tmp.path().display()),
        "LOCAL_AI_TEST_HELPER=hog:0.3:60",
    ])
    .arg(test_exe())
    .args(helper_args())
    .env("LOCAL_AI_CONFIG", &config)
    .stdout(Stdio::piped())
    .stderr(Stdio::null())
    .process_group(0);
    let mut p = c.spawn().unwrap();
    read_until(&mut p, "allocated");
    let status = json(&cli(&config, &["status", "--json"], &[]).stdout);
    let runs: Vec<&serde_json::Value> = status["memory"]["runs"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|r| {
            r["description"]
                .as_str()
                .unwrap_or("")
                .contains(&w.tmp.path().display().to_string())
        })
        .collect();
    assert_eq!(runs.len(), 1, "{}", status["memory"]);
    assert_eq!(runs[0]["max_bytes"].as_u64().unwrap(), GIB);
    assert!(runs[0]["current_bytes"].as_u64().unwrap() as f64 > 0.25 * GIB as f64);
    let llm = &status["services"]["llm"]["memory"];
    assert_eq!(
        (
            llm["config_max"].as_str().unwrap(),
            llm["config_swap_max"].as_str().unwrap()
        ),
        ("1G", "0")
    );
    let text = cli(&config, &["status"], &[]).stdout;
    assert!(
        Regex::new(r"run scope .*\] 0\.\d/1\.0 GiB cap")
            .unwrap()
            .is_match(&text),
        "{text}"
    );
    let mon = json(&cli(&config, &["monitor", "--json"], &[]).stdout);
    let unit = runs[0]["unit"].as_str().unwrap();
    assert!(
        mon["memory"]["runs"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["unit"] == unit)
    );
    assert!(mon["memory"]["available_bytes"].as_u64().unwrap() > 0);
    unsafe { libc::kill(p.id() as i32, libc::SIGTERM) }; // forwarded to the command; the scope goes away
    let code = status_code(&p.wait().unwrap());
    assert_eq!(code, 128 + 15);
    w.procs.clear();
}

// ---- the bench goes through `local-ai run` ----

#[test]
fn bench_starts_llama_server_inside_a_capped_scope() {
    if !need_systemd() {
        return;
    }
    let busy = Command::new("ss")
        .args(["-ltnH", "sport = :8099"])
        .output()
        .unwrap();
    if !String::from_utf8_lossy(&busy.stdout).trim().is_empty() {
        eprintln!("port 8099 is busy (another bench): skipped");
        return;
    }
    let w = world();
    let bindir = w.tmp.join("bin");
    std::fs::create_dir(&bindir).unwrap();
    let seen = w.tmp.join("seen.txt");
    let fake = bindir.join("llama-server");
    std::fs::write(
        &fake,
        format!(
            "#!/bin/sh\ncg=$(cut -d: -f3 /proc/self/cgroup)\n\
             printf '%s\\n%s\\n%s\\n%s\\n' \"$cg\" \"$(cat /sys/fs/cgroup$cg/memory.max)\" \"$(cat /proc/self/oom_score_adj)\" \"$LD_LIBRARY_PATH\" > '{}'\nexit 1\n",
            seen.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&fake, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    let label = format!("memguard-test-{}", std::process::id());
    let config = w.config(&[("memory_max", "\"2G\"")]);
    let o = Command::new(env!("CARGO_BIN_EXE_local-ai-bench"))
        .args([
            "--bin",
            bindir.to_str().unwrap(),
            "--model",
            "x.gguf",
            "--label",
            &label,
            "--tests",
            "short",
            "--force",
        ])
        .env("LOCAL_AI_CONFIG", &config)
        .env("LOCAL_AI_BIN", bin())
        .output()
        .unwrap();
    let _ = std::fs::remove_file(
        Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("bench/logs/{label}.log")),
    );
    let stdout = String::from_utf8_lossy(&o.stdout);
    assert!(
        stdout.contains("\"error\": \"load failed\""),
        "{stdout} {}",
        String::from_utf8_lossy(&o.stderr)
    );
    let seen = std::fs::read_to_string(&seen).unwrap();
    let lines: Vec<&str> = seen.lines().collect();
    assert!(
        Regex::new(r"/local-ai-run-\d+-[0-9a-f]+\.scope$")
            .unwrap()
            .is_match(lines[0]),
        "{}",
        lines[0]
    );
    assert_eq!((lines[1], lines[2]), (&*(2 * GIB).to_string(), "800"));
    assert!(lines[3].starts_with(bindir.to_str().unwrap()));
}

// ---- sizes in the config ----

#[test]
fn systemd_sizes() {
    let w = world();
    let config = w.tmp.join("missing.toml");
    let call = |name: &str, arg: serde_json::Value| {
        let o = cli(&config, &["__internal", name, &arg.to_string()], &[]);
        json(&o.stdout)
    };
    assert_eq!(
        call("size_bytes", serde_json::json!(["38G"])),
        serde_json::json!(38 * GIB)
    );
    assert_eq!(
        call("size_bytes", serde_json::json!(["512m"])),
        serde_json::json!(512u64 << 20)
    );
    assert_eq!(
        call("size_bytes", serde_json::json!(["0"])),
        serde_json::json!(0)
    );
    assert!(call("size_bytes", serde_json::json!(["infinity"])).is_null());
    assert_eq!(
        call("size_bytes", serde_json::json!(["lots"])),
        serde_json::json!(false)
    );
    let c = call("constants", serde_json::json!([]));
    assert_eq!(
        (
            c["MEMORY_MAX"].as_str().unwrap(),
            c["MEMORY_SWAP_MAX"].as_str().unwrap(),
            c["MIN_AVAILABLE_GB"].as_f64().unwrap()
        ),
        ("38G", "2G", 40.0)
    );
}

#[test]
fn bad_size_in_config_is_bad_usage() {
    let w = world();
    let c = w.tmp.write("c.toml", "[llm]\nmemory_max = \"lots\"\n");
    let r = cli(&c, &["help"], &[]);
    assert_eq!(r.code, 2);
    assert!(r.stderr.contains("is not a systemd size"));
}

// ---- install.sh in a throwaway $HOME: renders the drop-in from the config. No daemon-reload, no real units. ----

fn install(llm_toml: &str) -> (Out, Tmp) {
    let d = Tmp::new("local-ai-install-");
    d.write(
        ".config/local-ai/config.toml",
        &format!("[llm]\ncommand = \"~/bin/llm-server\"\n{llm_toml}"),
    );
    let home = std::env::var("HOME").unwrap();
    let cargo_home = std::env::var("CARGO_HOME").unwrap_or(format!("{home}/.cargo"));
    let rustup_home = std::env::var("RUSTUP_HOME").unwrap_or(format!("{home}/.rustup"));
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("install.sh");
    let r = sh(
        &format!("bash '{}'", script.display()),
        &[
            ("HOME", d.path().to_str().unwrap()),
            ("LOCAL_AI_BIN", d.join("bin").to_str().unwrap()),
            ("LOCAL_AI_SKIP_RELOAD", "1"),
            // install.sh runs cargo: keep the real toolchain while $HOME is the throwaway one
            ("CARGO_HOME", &cargo_home),
            ("RUSTUP_HOME", &rustup_home),
        ],
    );
    (r, d)
}

#[test]
fn drop_in_takes_the_config_values() {
    let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let (r, d) = install("memory_max = \"20G\"\nmemory_swap_max = \"1G\"\n");
    assert_eq!(r.code, 0, "{}", r.all());
    let units = d.join(".config/systemd/user");
    let conf =
        std::fs::read_to_string(units.join("local-ai-llm.service.d/memory-guard.conf")).unwrap();
    let lines: Vec<&str> = conf
        .lines()
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .collect();
    assert_eq!(
        lines,
        [
            "[Service]",
            "MemoryMax=20G",
            "MemorySwapMax=1G",
            "OOMScoreAdjust=800"
        ]
    );
    let unit = std::fs::read_to_string(units.join("local-ai-llm.service")).unwrap();
    assert!(unit.contains(&format!("ExecStart={}/bin/llm-server", d.path().display())));
    assert!(unit.contains("TimeoutStopSec=150"));
    assert!(unit.contains("LimitRTTIME=infinity"));
}

#[test]
fn lowercase_sizes_are_written_as_systemd_reads_them() {
    let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let (r, d) = install("memory_max = \"20g\"\nmemory_swap_max = \"INFINITY\"\n");
    assert_eq!(r.code, 0, "{}", r.all());
    let conf = std::fs::read_to_string(
        d.join(".config/systemd/user/local-ai-llm.service.d/memory-guard.conf"),
    )
    .unwrap();
    assert!(conf.contains("MemoryMax=20G\n"), "{conf}");
    assert!(conf.contains("MemorySwapMax=infinity\n"), "{conf}");
}

#[test]
fn defaults_match_the_stopgap() {
    let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let (r, d) = install("");
    assert_eq!(r.code, 0, "{}", r.all());
    let conf = std::fs::read_to_string(
        d.join(".config/systemd/user/local-ai-llm.service.d/memory-guard.conf"),
    )
    .unwrap();
    for line in ["MemoryMax=38G", "MemorySwapMax=2G", "OOMScoreAdjust=800"] {
        assert!(conf.lines().any(|l| l == line), "{line}");
    }
}

#[test]
fn bad_size_stops_the_install() {
    let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let (r, d) = install("memory_max = \"38 gigs\"\n");
    assert_eq!(r.code, 1);
    assert!(r.stdout.contains("is not a systemd size"));
    assert!(
        !d.join(".config/systemd/user/local-ai-llm.service.d")
            .exists()
    );
}
