//! Model-test launches on the real mechanisms (systemd user units and scopes, runtime drop-ins, flock, /proc):
//! `up comfy --profile/--`, `run --gpu/--name/--stats`, the watchdog, the GPU lock and `restore`.
//!
//! Stand-ins: a ComfyUI unit and an LLM unit with test-only names, written under $XDG_RUNTIME_DIR/systemd/user (gone
//! at reboot, removed on drop), whose command is a script that records its arguments and starts a helper listening on
//! a test port. They never touch local-ai-llm.service, local-ai-comfy.service or ~/.config/local-ai. One at a time.
mod common;

use common::*;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

#[test]
#[ignore = "helper process, started by the tests themselves"]
fn helper_entry() {
    helper_main();
}

const COMFY: &str = "local-ai-test-launch-comfy.service";
const LLM: &str = "local-ai-test-launch-llm.service";
const COMFY_PORT: u16 = 18981;
const LLM_PORT: u16 = 18982;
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

fn unit_dir() -> PathBuf {
    let rt = std::env::var("XDG_RUNTIME_DIR")
        .unwrap_or_else(|_| format!("/run/user/{}", unsafe { libc::getuid() }));
    PathBuf::from(rt).join("systemd/user")
}

fn systemctl(args: &[&str]) -> String {
    let o = Command::new("systemctl")
        .arg("--user")
        .args(args)
        .output()
        .unwrap();
    String::from_utf8_lossy(&o.stdout).trim().to_string()
}

fn active(unit: &str) -> bool {
    systemctl(&["is-active", unit]) == "active"
}

struct World {
    tmp: Tmp,
    _g: std::sync::MutexGuard<'static, ()>,
}

/// A fake service command: writes its arguments, one per line, to `<tmp>/<name>.args`, then listens on `port`.
fn fake_command(tmp: &Tmp, name: &str, port: u16) -> PathBuf {
    let script = tmp.write(
        name,
        &format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" > {args}\nexec env LOCAL_AI_TEST_HELPER=listen:{port} {exe} {helper}\n",
            args = tmp.join(&format!("{name}.args")).display(),
            exe = test_exe().display(),
            helper = helper_args().join(" "),
        ),
    );
    std::fs::set_permissions(&script, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    script
}

fn world() -> World {
    let g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let tmp = Tmp::new("local-ai-launch-");
    let comfy = fake_command(&tmp, "comfy", COMFY_PORT);
    let llm = fake_command(&tmp, "llm", LLM_PORT);
    let d = unit_dir();
    std::fs::create_dir_all(&d).unwrap();
    std::fs::write(
        d.join(COMFY),
        format!(
            "[Unit]\nDescription=local-ai test: ComfyUI\nConflicts={LLM}\n[Service]\nExecStart={}\nKillMode=control-group\n",
            comfy.display()
        ),
    )
    .unwrap();
    std::fs::write(
        d.join(LLM),
        format!(
            "[Unit]\nDescription=local-ai test: LLM\nConflicts={COMFY}\n[Service]\nExecStart={}\nKillMode=control-group\n",
            llm.display()
        ),
    )
    .unwrap();
    systemctl(&["daemon-reload"]);
    World { tmp, _g: g }
}

impl World {
    fn config(&self, extra: &str) -> PathBuf {
        let t = self.tmp.path().display();
        self.tmp.write(
            "config.toml",
            &format!(
                "[llm]\nport = {LLM_PORT}\nunit = \"{LLM}\"\ncommand = \"{t}/llm\"\nmemory_max = \"2G\"\n\
                 memory_swap_max = \"0\"\nmin_available_gb = 0\n\
                 [comfy]\nport = {COMFY_PORT}\nunit = \"{COMFY}\"\ncommand = \"{t}/comfy\"\nmodels_dir = \"{t}/models\"\n\
                 [comfy.profiles.lowram]\nargs = [\"--disable-pinned-memory\", \"--cache-ram\", \"18\", \"24\"]\n\
                 memory_max = \"3g\"\nmemory_swap_max = \"1G\"\n\
                 [gpu]\nlock = \"{t}/gpu.lock\"\n{extra}"
            ),
        )
    }

    fn cli(&self, args: &[&str]) -> Out {
        cli(&self.config(""), args, &[])
    }

    fn args_of(&self, name: &str) -> Vec<String> {
        std::fs::read_to_string(self.tmp.join(&format!("{name}.args")))
            .unwrap_or_default()
            .lines()
            .filter(|l| !l.is_empty()) // printf with no arguments still prints one empty line
            .map(String::from)
            .collect()
    }

    fn status(&self) -> Value {
        let o = self.cli(&["status", "--json"]);
        assert_eq!(o.code, 0, "{}", o.stderr);
        json(&o.stdout)
    }

    fn our_scopes(&self) -> Vec<String> {
        systemctl(&[
            "list-units",
            "--all",
            "--plain",
            "--no-legend",
            "local-ai-run-*",
        ])
        .lines()
        .filter(|l| l.contains(&self.tmp.path().display().to_string()))
        .map(|l| l.split_whitespace().next().unwrap_or("").to_string())
        .collect()
    }
}

impl Drop for World {
    fn drop(&mut self) {
        for s in self.our_scopes() {
            systemctl(&["stop", &s]);
        }
        for u in [COMFY, LLM] {
            systemctl(&["stop", u]);
            systemctl(&["reset-failed", u]);
            let _ = std::fs::remove_file(unit_dir().join(u));
            let _ = std::fs::remove_dir_all(unit_dir().join(format!("{u}.d")));
        }
        systemctl(&["daemon-reload"]);
        if !std::thread::panicking() {
            assert!(
                self.our_scopes().is_empty(),
                "a local-ai run scope was left behind"
            );
        }
    }
}

fn dropin() -> PathBuf {
    unit_dir()
        .join(format!("{COMFY}.d"))
        .join("local-ai-launch.conf")
}

// ---- up comfy --profile / -- ----

#[test]
fn comfy_profile_and_args_reach_the_unit_and_status() {
    if !need_systemd() {
        return;
    }
    let w = world();
    let r = w.cli(&[
        "up",
        "comfy",
        "--profile",
        "lowram",
        "--",
        "--input-directory",
        "/tmp/a dir/in$put",
        "--vram-headroom",
        "2",
    ]);
    assert_eq!(r.code, 0, "{}", r.all());
    assert!(r.stdout.contains("comfy: launch profile lowram: --disable-pinned-memory --cache-ram 18 24 --input-directory '/tmp/a dir/in$put' --vram-headroom 2 (RAM cap 3G)"), "{}", r.stdout);
    assert!(r.stdout.contains("comfy: up at"), "{}", r.stdout);
    assert_eq!(
        w.args_of("comfy"),
        [
            "--disable-pinned-memory",
            "--cache-ram",
            "18",
            "24",
            "--input-directory",
            "/tmp/a dir/in$put",
            "--vram-headroom",
            "2"
        ]
    );
    // the profile's cap is the unit's cgroup limit
    assert_eq!(
        systemctl(&["show", COMFY, "-p", "MemoryMax", "--value"]),
        "3221225472"
    );
    assert_eq!(
        systemctl(&["show", COMFY, "-p", "MemorySwapMax", "--value"]),
        "1073741824"
    );
    let s = w.status();
    let c = &s["services"]["comfy"];
    assert_eq!(c["running"], true);
    assert_eq!(c["unit_active"], true);
    assert!(c.get("unmanaged_process").is_none(), "{c}");
    assert_eq!(c["launch"]["profile"], "lowram");
    assert_eq!(c["launch"]["args"][5], "/tmp/a dir/in$put");
    assert_eq!(c["launch"]["memory_max"], "3G");
    let text = w.cli(&["status"]).stdout;
    assert!(
        text.contains("[profile lowram: --disable-pinned-memory"),
        "{text}"
    );

    // the same launch again: nothing restarts
    let pid = systemctl(&["show", COMFY, "-p", "MainPID", "--value"]);
    let r = w.cli(&[
        "up",
        "comfy",
        "--profile",
        "lowram",
        "--",
        "--input-directory",
        "/tmp/a dir/in$put",
        "--vram-headroom",
        "2",
    ]);
    assert_eq!(r.code, 0, "{}", r.all());
    assert!(!r.stdout.contains("restarting"), "{}", r.stdout);
    assert_eq!(systemctl(&["show", COMFY, "-p", "MainPID", "--value"]), pid);

    // plain `up comfy` goes back to the default command, restarting the running one
    let r = w.cli(&["up", "comfy"]);
    assert_eq!(r.code, 0, "{}", r.all());
    assert!(
        r.stdout
            .contains("comfy: restarting it: running with profile lowram"),
        "{}",
        r.stdout
    );
    assert!(w.args_of("comfy").is_empty(), "{:?}", w.args_of("comfy"));
    assert!(!dropin().exists());
    assert!(w.status()["services"]["comfy"].get("launch").is_none());
    assert_eq!(
        systemctl(&["show", COMFY, "-p", "MemoryMax", "--value"]),
        "infinity"
    );

    // args only, then `down comfy` removes the drop-in
    let r = w.cli(&["up", "comfy", "--", "--cache-ram", "8"]);
    assert_eq!(r.code, 0, "{}", r.all());
    assert_eq!(w.args_of("comfy"), ["--cache-ram", "8"]);
    assert_eq!(
        w.status()["services"]["comfy"]["launch"]["profile"],
        Value::Null
    );
    let r = w.cli(&["down", "comfy"]);
    assert_eq!(r.code, 0, "{}", r.all());
    assert!(!active(COMFY));
    assert!(!dropin().exists());
}

#[test]
fn the_llm_still_stops_a_comfy_with_a_profile() {
    if !need_systemd() {
        return;
    }
    let w = world();
    assert_eq!(w.cli(&["up", "comfy", "--profile", "lowram"]).code, 0);
    assert!(active(COMFY));
    let r = w.cli(&["up", "llm"]);
    assert_eq!(r.code, 0, "{}", r.all());
    assert!(active(LLM));
    assert!(!active(COMFY));
    // restart comfy with a launch
    let r = w.cli(&["restart", "comfy", "--", "--cache-ram", "4"]);
    assert_eq!(r.code, 0, "{}", r.all());
    assert!(active(COMFY) && !active(LLM));
    assert_eq!(w.args_of("comfy"), ["--cache-ram", "4"]);
}

#[test]
fn bad_launches_are_bad_usage() {
    if !need_systemd() {
        return;
    }
    let w = world();
    for (args, msg) in [
        (
            &["up", "comfy", "--profile", "nope"][..],
            "unknown ComfyUI profile 'nope'. Profiles: lowram",
        ),
        (
            &["up", "comfy", "--", "--port", "9999"],
            "--port can't be changed per launch",
        ),
        (
            &["up", "comfy", "--", "--listen=0.0.0.0"],
            "--listen can't be changed per launch",
        ),
        (
            &["up", "llm", "--profile", "lowram"],
            "--profile and arguments after -- go with `local-ai up comfy`",
        ),
        (
            &["up", "--", "--cache-ram", "1"],
            "--profile and arguments after -- go with",
        ),
        (&["up", "comfy", "--profile"], "--profile needs a name"),
    ] {
        let r = w.cli(args);
        assert_eq!(r.code, 2, "{args:?}: {}", r.all());
        assert!(r.stderr.contains(msg), "{args:?}: {}", r.stderr);
    }
    let bad = w.config("[comfy.profiles.x]\nargs = \"--cache-ram 1\"\n");
    let r = cli(&bad, &["up", "comfy", "--profile", "x"], &[]);
    assert_eq!(r.code, 2);
    assert!(
        r.stderr
            .contains("[comfy.profiles.x] args must be a list of strings"),
        "{}",
        r.stderr
    );
    let bad = w.config("[comfy.profiles.x]\nmemory_max = \"lots\"\n");
    let r = cli(&bad, &["up", "comfy", "--profile", "x"], &[]);
    assert_eq!(r.code, 2);
    assert!(
        r.stderr
            .contains("memory_max = 'lots' is not a systemd size"),
        "{}",
        r.stderr
    );
    assert!(!active(COMFY));
    assert!(!dropin().exists());
}

// ---- run --gpu ----

fn spawn_cli(config: &Path, args: &[&str]) -> std::process::Child {
    Command::new(bin())
        .args(args)
        .env("LOCAL_AI_CONFIG", config)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap()
}

fn wait_for(what: &str, mut f: impl FnMut() -> bool) {
    let t0 = Instant::now();
    while t0.elapsed() < Duration::from_secs(20) {
        if f() {
            return;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    panic!("timed out waiting for {what}");
}

fn finish(mut c: std::process::Child) -> Out {
    let st = c.wait().unwrap();
    Out {
        code: status_code(&st),
        stdout: read_all(c.stdout.as_mut().unwrap()),
        stderr: read_all(c.stderr.as_mut().unwrap()),
    }
}

#[test]
fn a_gpu_job_frees_the_gpu_shows_in_status_and_up_stops_it() {
    if !need_systemd() {
        return;
    }
    let w = world();
    let config = w.config("");
    assert_eq!(w.cli(&["up", "comfy", "--profile", "lowram"]).code, 0);
    let marker = w.tmp.join("job-ran");
    let script = format!("touch {}; sleep 60", marker.display());
    let job = spawn_cli(
        &config,
        &["run", "--gpu", "--name", "t-job", "--", "sh", "-c", &script],
    );
    wait_for("the job", || marker.exists());
    assert!(!active(COMFY), "comfy kept running next to a GPU job");
    assert!(
        !dropin().exists(),
        "the test's ComfyUI launch outlived the stop"
    );
    let s = w.status();
    let runs = s["memory"]["runs"].as_array().unwrap();
    let r = runs
        .iter()
        .find(|r| r["unit"] == "local-ai-run-t-job.scope")
        .unwrap_or_else(|| panic!("{runs:?}"));
    assert_eq!(r["name"], "t-job");
    assert_eq!(r["gpu"], true);
    assert!(!r["pids"].as_array().unwrap().is_empty());
    assert!(r["elapsed_s"].as_f64().unwrap() >= 0.0);
    assert_eq!(r["max_bytes"], 2147483648i64);
    // the job holds the GPU lock: local-ai run itself, not the command
    assert_eq!(s["gpu_lock"]["held"], true, "{}", s["gpu_lock"]);
    assert_eq!(s["gpu_lock"]["holders"][0]["pid"], job.id());
    let text = w.cli(&["status"]).stdout;
    assert!(text.contains("local-ai-run-t-job.scope [GPU,"), "{text}");
    assert!(text.contains("GPU lock"), "{text}");
    assert!(
        text.contains(&format!("held by pid {}", job.id())),
        "{text}"
    );
    // a second named job with the same name is refused
    let r = w.cli(&["run", "--name", "t-job", "--", "true"]);
    assert_eq!(r.code, 1);
    assert!(
        r.stderr.contains("local-ai-run-t-job.scope is active"),
        "{}",
        r.stderr
    );
    // the job holds the GPU lock: `up comfy` refuses to take the GPU from it, `--force` does
    let up = w.cli(&["up", "comfy"]);
    assert_eq!(up.code, 1, "{}", up.all());
    assert!(
        up.stderr
            .contains(&format!("is held by another session: pid {}", job.id()))
            && up.stderr.contains("`up comfy` would take the GPU from it"),
        "{}",
        up.stderr
    );
    let up = w.cli(&["up", "comfy", "--force"]);
    assert_eq!(up.code, 0, "{}", up.all());
    assert!(
        up.stdout
            .contains("t-job: stopping GPU job local-ai-run-t-job.scope"),
        "{}",
        up.stdout
    );
    let out = finish(job);
    assert_eq!(out.code, 143, "{}", out.stderr);
    assert!(
        out.stderr
            .contains("comfy: stopping (the GPU goes to t-job)"),
        "{}",
        out.stderr
    );
    assert!(out.stderr.contains("owns the GPU"), "{}", out.stderr);
    assert!(
        out.stderr.contains("local-ai: sh ended (exit 143) after"),
        "{}",
        out.stderr
    );
    assert_eq!(w.status()["gpu_lock"]["held"], false);
}

#[test]
fn down_stops_gpu_jobs_but_not_plain_runs() {
    if !need_systemd() {
        return;
    }
    let w = world();
    let config = w.config("");
    let m1 = w.tmp.join("gpu-ran");
    let m2 = w.tmp.join("plain-ran");
    let gpu = spawn_cli(
        &config,
        &[
            "run",
            "--gpu",
            "--name",
            "t-gpu",
            "--",
            "sh",
            "-c",
            &format!("touch {}; sleep 60", m1.display()),
        ],
    );
    let plain = spawn_cli(
        &config,
        &[
            "run",
            "--name",
            "t-plain",
            "--",
            "sh",
            "-c",
            &format!("touch {}; sleep 3", m2.display()),
        ],
    );
    wait_for("both jobs", || m1.exists() && m2.exists());
    let r = w.cli(&["down"]);
    assert_eq!(r.code, 0, "{}", r.all());
    assert!(
        r.stdout
            .contains("t-gpu: stopped GPU job local-ai-run-t-gpu.scope"),
        "{}",
        r.stdout
    );
    assert!(!r.stdout.contains("t-plain"), "{}", r.stdout);
    assert_eq!(finish(gpu).code, 143);
    assert_eq!(finish(plain).code, 0);
}

#[test]
fn a_gpu_job_waits_for_the_lock_unless_its_caller_holds_it() {
    if !need_systemd() {
        return;
    }
    let w = world();
    let config = w.config("");
    let lock = w.tmp.join("gpu.lock");
    // someone else holds the lock: the job waits, then runs when it is released
    let mut holder = Command::new("flock")
        .args([lock.to_str().unwrap(), "sleep", "3"])
        .spawn()
        .unwrap();
    std::thread::sleep(Duration::from_millis(500));
    let t0 = Instant::now();
    let r = cli(&config, &["run", "--gpu", "--", "true"], &[]);
    assert_eq!(r.code, 0, "{}", r.stderr);
    assert!(t0.elapsed() >= Duration::from_secs(2), "did not wait");
    assert!(
        r.stderr.contains("waiting for the GPU lock"),
        "{}",
        r.stderr
    );
    assert!(r.stderr.contains("got the GPU lock after"), "{}", r.stderr);
    holder.wait().unwrap();
    // a script that took the lock itself (exec 9>LOCK; flock 9) and then calls run --gpu: no deadlock
    let r = sh(
        &format!(
            "exec 9>{lock}; flock 9; timeout 20 {bin} run --gpu -- true",
            lock = lock.display(),
            bin = bin().display()
        ),
        &[("LOCAL_AI_CONFIG", config.to_str().unwrap())],
    );
    assert_eq!(r.code, 0, "{}", r.all());
    assert!(
        r.stderr.contains("is held by this session already"),
        "{}",
        r.stderr
    );
    // the lock file open in the caller (not locked by it) while another process holds it: still a wait
    let mut holder = Command::new("flock")
        .args([lock.to_str().unwrap(), "sleep", "3"])
        .spawn()
        .unwrap();
    std::thread::sleep(Duration::from_millis(500));
    let t0 = Instant::now();
    let r = sh(
        &format!(
            "exec 9>{lock}; timeout 20 {bin} run --gpu -- true",
            lock = lock.display(),
            bin = bin().display()
        ),
        &[("LOCAL_AI_CONFIG", config.to_str().unwrap())],
    );
    holder.wait().unwrap();
    assert_eq!(r.code, 0, "{}", r.all());
    assert!(
        t0.elapsed() >= Duration::from_secs(2),
        "did not wait: {}",
        r.stderr
    );
    assert!(
        r.stderr.contains("waiting for the GPU lock"),
        "{}",
        r.stderr
    );
}

#[test]
fn review_cases_of_the_gpu_lock() {
    if !need_systemd() {
        return;
    }
    let w = world();
    let config = w.config("");
    let lock = w.tmp.join("gpu.lock");
    let env = [("LOCAL_AI_CONFIG", config.to_str().unwrap())];
    let b = bin();
    // the job's own script takes the lock (as produce.sh does): local-ai lets go instead of deadlocking
    let r = sh(
        &format!(
            "timeout 30 {b} run --gpu -- sh -c 'exec 9>{l}; flock 9; echo got-it'",
            b = b.display(),
            l = lock.display()
        ),
        &env,
    );
    assert_eq!(r.code, 0, "{}", r.all());
    assert!(r.stdout.contains("got-it"), "{}", r.all());
    assert!(
        r.stderr.contains("the job takes the GPU lock"),
        "{}",
        r.stderr
    );
    // the caller has the file open but does not hold it, and its descriptor is not inherited (9>&-), while
    // another process holds the lock: a wait, not "held by this session"
    let mut holder = Command::new("flock")
        .args([lock.to_str().unwrap(), "sleep", "3"])
        .spawn()
        .unwrap();
    std::thread::sleep(Duration::from_millis(500));
    let t0 = Instant::now();
    let r = sh(
        &format!(
            "exec 9>{l}; timeout 20 {b} run --gpu -- true 9>&-",
            b = b.display(),
            l = lock.display()
        ),
        &env,
    );
    holder.wait().unwrap();
    assert_eq!(r.code, 0, "{}", r.all());
    assert!(!r.stderr.contains("held by this session"), "{}", r.stderr);
    assert!(
        t0.elapsed() >= Duration::from_secs(2),
        "did not wait: {}",
        r.stderr
    );
    // an inherited descriptor of a free lock is not left locked after the job
    let r = sh(
        &format!(
            "exec 9>{l}; {b} run --gpu -- true; flock -n {l} echo free-after",
            b = b.display(),
            l = lock.display()
        ),
        &env,
    );
    assert!(r.stdout.contains("free-after"), "{}", r.all());
}

#[test]
fn a_nested_run_and_a_queued_job_wait_for_a_job_that_takes_the_lock_itself() {
    if !need_systemd() {
        return;
    }
    let w = world();
    let config = w.config("");
    let lock = w.tmp.join("gpu.lock");
    let b = bin();
    let env = [("LOCAL_AI_CONFIG", config.to_str().unwrap())];
    // inside an outer run whose name starts with the inner one: the inner job is still seen in its own scope
    let r = sh(
        &format!(
            "timeout 40 {b} run --name t-sr-batch -- {b} run --gpu --name t-sr -- sh -c 'exec 9>{l}; flock 9; echo got-it'",
            b = b.display(),
            l = lock.display()
        ),
        &env,
    );
    assert_eq!(r.code, 0, "{}", r.all());
    assert!(r.stdout.contains("got-it"), "{}", r.all());
    // job A's script takes the lock itself; job B, queued meanwhile, must not start until A has ended
    let a_locked = w.tmp.join("a-locked");
    let b_ran = w.tmp.join("b-ran");
    let job_a = spawn_cli(
        &config,
        &[
            "run",
            "--gpu",
            "--name",
            "t-a",
            "--",
            "sh",
            "-c",
            &format!(
                "sleep 2; exec 9>{l}; flock 9; touch {m}; sleep 4",
                l = lock.display(),
                m = a_locked.display()
            ),
        ],
    );
    wait_for("job A's hold", || {
        json(&w.cli(&["status", "--json"]).stdout)["gpu_lock"]["holders"][0]["pid"] == job_a.id()
    });
    let job_b = spawn_cli(
        &config,
        &[
            "run",
            "--gpu",
            "--name",
            "t-b",
            "--",
            "touch",
            b_ran.to_str().unwrap(),
        ],
    );
    wait_for("job A's script to take the lock", || a_locked.exists());
    std::thread::sleep(Duration::from_secs(1));
    assert!(
        !b_ran.exists(),
        "job B started while job A was still running"
    );
    let out_a = finish(job_a);
    assert_eq!(out_a.code, 0, "{}", out_a.stderr);
    let out_b = finish(job_b);
    assert_eq!(out_b.code, 0, "{}", out_b.stderr);
    assert!(b_ran.exists());
}

#[test]
fn up_llm_stops_a_gpu_job_before_the_memory_guard() {
    if !need_systemd() {
        return;
    }
    let w = world();
    // no [gpu] lock: no session owns the job, so `up llm` takes the GPU back
    let config = without_lock(&w, "");
    // a GPU job that is a llama-server: the guard would call it "another LLM" if it were still running
    let link = w.tmp.join("llama-server");
    std::os::unix::fs::symlink(test_exe(), &link).unwrap();
    let mut args = vec![
        "run".to_string(),
        "--gpu".into(),
        "--force".into(),
        "--name".into(),
        "t-llama".into(),
        "--".into(),
        "env".into(),
        "LOCAL_AI_TEST_HELPER=sleep:60".into(),
        link.display().to_string(),
    ];
    args.extend(helper_args());
    let a: Vec<&str> = args.iter().map(String::as_str).collect();
    let job = spawn_cli(&config, &a);
    wait_for("the job's llama-server", || {
        json(&w.cli(&["status", "--json"]).stdout)["memory"]["llm_processes_outside_service"]
            .as_array()
            .is_some_and(|p| !p.is_empty())
    });
    let r = w.cli(&["up", "llm"]);
    assert_eq!(r.code, 0, "{}", r.all());
    assert!(
        r.stdout
            .contains("t-llama: stopping GPU job local-ai-run-t-llama.scope"),
        "{}",
        r.stdout
    );
    assert!(active(LLM));
    assert_eq!(finish(job).code, 143);
}

#[test]
fn status_names_the_lock_holder_not_the_waiters() {
    if !need_systemd() {
        return;
    }
    let w = world();
    let lock = w.tmp.join("gpu.lock");
    let ready = w.tmp.join("holding");
    // the pattern the tests use: the flock(1) process that took the lock exits, the shell keeps it
    let mut a = Command::new("bash")
        .args([
            "-c",
            &format!(
                "exec 9>{l}; flock 9; touch {r}; sleep 30",
                l = lock.display(),
                r = ready.display()
            ),
        ])
        .spawn()
        .unwrap();
    wait_for("the holder", || ready.exists());
    let mut b = Command::new("bash")
        .args([
            "-c",
            &format!("exec 8>{l}; flock 8; true", l = lock.display()),
        ])
        .spawn()
        .unwrap();
    std::thread::sleep(Duration::from_millis(500));
    let s = w.status();
    unsafe { libc::kill(a.id() as i32, libc::SIGKILL) };
    let _ = a.wait();
    let _ = b.wait();
    let l = &s["gpu_lock"];
    assert_eq!(l["held"], true, "{l}");
    assert_eq!(l["waiting"], 1, "{l}");
    let holders = l["holders"].as_array().unwrap();
    assert_eq!(holders.len(), 1, "{l}");
    assert_eq!(holders[0]["pid"], a.id(), "{l}");
}

#[test]
fn a_gpu_job_does_not_kill_an_unmanaged_comfyui_without_force() {
    if !need_systemd() {
        return;
    }
    let w = world();
    let config = w.config("");
    assert_eq!(cli(&config, &["up", "llm"], &[]).code, 0);
    // a ComfyUI started by hand: argv has main.py, cwd is the ComfyUI dir (parent of models_dir)
    let dir = w.tmp.path();
    let mut stray = Command::new(test_exe())
        .args(helper_args())
        .arg("main.py")
        .current_dir(dir)
        .env("LOCAL_AI_TEST_HELPER", format!("listen:{COMFY_PORT}"))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    wait_port(COMFY_PORT);
    let r = cli(&config, &["run", "--gpu", "--", "true"], &[]);
    let alive = stray.try_wait().unwrap().is_none();
    kill(&mut stray);
    assert_eq!(r.code, 1, "{}", r.stderr);
    assert!(r.stderr.contains("maybe another test's"), "{}", r.stderr);
    assert!(active(LLM), "the refusal stopped the LLM first");
    assert!(alive, "the unmanaged ComfyUI was stopped");
    assert_eq!(cli(&config, &["down", "llm"], &[]).code, 0);
    // any other program on a service port (here a `node` on the LLM port) is not ours: left alone, the job runs
    let mut other = spawn_helper(
        &format!("listen:{LLM_PORT}"),
        w.tmp.path(),
        Some("node"),
        false,
    );
    wait_port(LLM_PORT);
    let r = cli(&config, &["run", "--gpu", "--", "true"], &[]);
    let alive = other.try_wait().unwrap().is_none();
    kill(&mut other);
    assert_eq!(r.code, 0, "{}", r.stderr);
    assert!(
        r.stderr.contains("not llama-server/ComfyUI; left running"),
        "{}",
        r.stderr
    );
    assert!(alive, "the foreign program was stopped");
}

// ---- watchdog, stats, caps ----

#[test]
fn stats_file_and_per_run_cap() {
    if !need_systemd() {
        return;
    }
    let w = world();
    let config = w.config("");
    let stats = w.tmp.join("stats.json");
    let r = cli(
        &config,
        &[
            "run",
            "--name",
            "t-cap",
            "--memory-max=600M",
            "--memory-swap-max",
            "0",
            "--stats",
            stats.to_str().unwrap(),
            "--",
            "env",
            "LOCAL_AI_TEST_HELPER=hog:0.25:1.5",
            test_exe().to_str().unwrap(),
            "helper_entry",
            "--exact",
            "--ignored",
            "--nocapture",
            "--test-threads=1",
            "-q",
        ],
        &[],
    );
    assert_eq!(r.code, 0, "{}", r.all());
    assert!(r.stdout.contains("memory.max 629145600"), "{}", r.stdout);
    assert!(
        r.stderr.contains("memory_max 600M, memory_swap_max 0"),
        "{}",
        r.stderr
    );
    assert!(
        r.stderr.contains("local-ai: env ended (exit 0) after"),
        "{}",
        r.stderr
    );
    assert!(r.stderr.contains("lowest MemAvailable"), "{}", r.stderr);
    let s = json(&std::fs::read_to_string(&stats).unwrap());
    assert_eq!(s["exit_code"], 0);
    assert_eq!(s["unit"], "local-ai-run-t-cap.scope");
    assert_eq!(s["name"], "t-cap");
    assert_eq!(s["memory_max"], "600M");
    assert_eq!(s["watchdog"], Value::Null);
    assert_eq!(s["oom_killed"], false);
    // the scope's own RAM: the helper touched 256 MiB
    let ram = s["ram_peak_bytes"].as_i64().unwrap_or(0);
    assert!(ram >= 250 << 20, "ram_peak_bytes {ram}");
    assert!(s["mem_available_min_bytes"].as_i64().unwrap() > 0);
    for k in [
        "vram_peak_mib",
        "vram_job_peak_mib",
        "swap_growth_bytes",
        "elapsed_s",
        "started_at",
    ] {
        assert!(s.get(k).is_some(), "{k} missing: {s}");
    }
    let bad = cli(&config, &["run", "--memory-max", "lots", "--", "true"], &[]);
    assert_eq!(bad.code, 2);
    assert!(
        bad.stderr
            .contains("--memory-max 'lots' is not a systemd size"),
        "{}",
        bad.stderr
    );
    let bad = cli(&config, &["run", "--name", "a b", "--", "true"], &[]);
    assert_eq!(bad.code, 2);
    let bad = cli(&config, &["run", "--name"], &[]);
    assert_eq!(bad.code, 2);
    assert!(
        bad.stderr.contains("--name needs a value"),
        "{}",
        bad.stderr
    );
}

#[test]
fn the_watchdog_stops_a_run_when_memavailable_is_too_low() {
    if !need_systemd() {
        return;
    }
    let w = world();
    // a line 1.5 GiB under the free memory now, and a command that takes 4 GiB: it crosses the line
    let line = mem_available_gib() - 1.5;
    let config = w.config(&format!("[run]\nwatchdog_min_available_gb = {line:.2}\n"));
    let stats = w.tmp.join("stats.json");
    let t0 = Instant::now();
    let r = cli(
        &config,
        &[
            "run",
            "--watchdog",
            "--memory-max",
            "8G",
            "--stats",
            stats.to_str().unwrap(),
            "--",
            "env",
            "LOCAL_AI_TEST_HELPER=hog:4:60",
            test_exe().to_str().unwrap(),
            "helper_entry",
            "--exact",
            "--ignored",
            "--nocapture",
            "--test-threads=1",
            "-q",
        ],
        &[],
    );
    assert!(
        t0.elapsed() < Duration::from_secs(45),
        "watchdog did not stop it"
    );
    assert_eq!(r.code, 143, "{}", r.stderr);
    assert!(r.stderr.contains("watchdog: MemAvailable"), "{}", r.stderr);
    let s = json(&std::fs::read_to_string(&stats).unwrap());
    assert!(s["watchdog"].as_str().unwrap().contains("MemAvailable"));
    // already below the line at start (run --force past the guard): that check is off, the command runs
    let low = w.config("[run]\nwatchdog_min_available_gb = 100000\n");
    let r = cli(
        &low,
        &["run", "--watchdog", "--force", "--", "sleep", "1"],
        &[],
    );
    assert_eq!(r.code, 0, "{}", r.stderr);
    assert!(
        r.stderr.contains("only the swap check is on for this run"),
        "{}",
        r.stderr
    );
    // a plain run (a server for hours, a bench) has no watchdog unless asked: peaks only
    let r = cli(&low, &["run", "--force", "--", "sleep", "1"], &[]);
    assert_eq!(r.code, 0, "{}", r.stderr);
    assert!(!r.stderr.contains("watchdog"), "{}", r.stderr);
    assert!(r.stderr.contains("lowest MemAvailable"), "{}", r.stderr);
    // 0 turns it off
    let off = w.config("[run]\nwatchdog_min_available_gb = 0\nwatchdog_swap_growth_gb = 0\n");
    let r = cli(&off, &["run", "--watchdog", "--", "sleep", "1.5"], &[]);
    assert_eq!(r.code, 0, "{}", r.stderr);
    assert!(!r.stderr.contains("watchdog"), "{}", r.stderr);
}

fn mem_available_gib() -> f64 {
    let m = std::fs::read_to_string("/proc/meminfo").unwrap();
    let kb: f64 = m
        .lines()
        .find_map(|l| l.strip_prefix("MemAvailable:"))
        .unwrap()
        .split_whitespace()
        .next()
        .unwrap()
        .parse()
        .unwrap();
    kb / 1048576.0
}

// ---- restore ----

#[test]
fn restore_brings_back_the_saved_launch_and_stops_what_was_down() {
    if !need_systemd() {
        return;
    }
    let w = world();
    let config = w.config("");
    // saved: comfy up with a profile
    assert_eq!(
        w.cli(&[
            "up",
            "comfy",
            "--profile",
            "lowram",
            "--",
            "--cache-ram",
            "9"
        ])
        .code,
        0
    );
    let saved = w
        .tmp
        .write("before.json", &w.cli(&["status", "--json"]).stdout);
    // the test switched to the LLM
    assert_eq!(w.cli(&["up", "llm"]).code, 0);
    assert!(!active(COMFY));
    let r = cli(&config, &["restore", saved.to_str().unwrap()], &[]);
    assert_eq!(r.code, 0, "{}", r.all());
    assert!(active(COMFY) && !active(LLM), "{}", r.stdout);
    assert_eq!(
        w.status()["services"]["comfy"]["launch"]["profile"],
        "lowram"
    );
    assert_eq!(w.args_of("comfy").last().map(String::as_str), Some("9"));
    // saved: nothing up
    assert_eq!(w.cli(&["down"]).code, 0);
    let empty = w
        .tmp
        .write("empty.json", &w.cli(&["status", "--json"]).stdout);
    assert_eq!(w.cli(&["up", "comfy", "--", "--cache-ram", "1"]).code, 0);
    // the lock is free (or held by this session): the GPU is the caller's to put back
    let r = sh(
        &format!(
            "exec 9>{l}; flock 9; {b} restore {f}",
            l = w.tmp.join("gpu.lock").display(),
            b = bin().display(),
            f = empty.display()
        ),
        &[("LOCAL_AI_CONFIG", config.to_str().unwrap())],
    );
    assert_eq!(r.code, 0, "{}", r.all());
    assert!(
        r.stdout.contains("comfy: stopped (it was down)"),
        "{}",
        r.stdout
    );
    assert!(!active(COMFY));
    assert!(!dropin().exists());
    // bad input
    let r = cli(&config, &["restore"], &[]);
    assert_eq!(r.code, 2);
    let junk = w.tmp.write("junk.json", "{\"x\": 1}");
    let r = cli(&config, &["restore", junk.to_str().unwrap()], &[]);
    assert_eq!(r.code, 2);
    assert!(
        r.stderr
            .contains("is not a `local-ai status --json` output"),
        "{}",
        r.stderr
    );
    // a saved launch goes through the same checks as the command line before it reaches the drop-in
    let forged = w.tmp.write(
        "forged.json",
        r#"{"services": {"comfy": {"running": true, "unit_active": true,
            "launch": {"profile": null, "args": ["--por", "9999"]}}}}"#,
    );
    let r = cli(&config, &["restore", forged.to_str().unwrap()], &[]);
    assert_eq!(r.code, 2, "{}", r.all());
    assert!(
        r.stderr.contains("--port can't be changed per launch"),
        "{}",
        r.stderr
    );
    assert!(!dropin().exists());
}

#[test]
fn restore_leaves_the_gpu_alone_while_it_is_someone_elses() {
    if !need_systemd() {
        return;
    }
    let w = world();
    let config = w.config("");
    assert_eq!(w.cli(&["up", "comfy"]).code, 0);
    let saved = w
        .tmp
        .write("before.json", &w.cli(&["status", "--json"]).stdout);
    assert_eq!(w.cli(&["down", "comfy"]).code, 0);
    // another test holds the GPU lock: restore does not start comfy over its work
    let lock = w.tmp.join("gpu.lock");
    let mut holder = {
        use std::os::unix::process::CommandExt;
        Command::new("flock")
            .args([lock.to_str().unwrap(), "sleep", "30"])
            .process_group(0)
            .spawn()
            .unwrap()
    };
    std::thread::sleep(Duration::from_millis(500));
    let r = cli(&config, &["restore", saved.to_str().unwrap()], &[]);
    let still_down = !active(COMFY);
    // --force overrides the owner rule all the way, starting included
    let forced = cli(
        &config,
        &["restore", "--force", saved.to_str().unwrap()],
        &[],
    );
    let forced_up = active(COMFY);
    assert_eq!(w.cli(&["down", "comfy"]).code, 0);
    // flock and its sleep (which inherited the locked descriptor) both go
    unsafe { libc::killpg(holder.id() as i32, libc::SIGKILL) };
    let _ = holder.wait();
    assert!(still_down);
    assert_eq!(forced.code, 0, "{}", forced.all());
    assert!(forced_up, "{}", forced.all());
    assert_eq!(r.code, 1, "{}", r.all());
    assert!(
        r.stdout
            .contains("llm, comfy: left as they are: the GPU lock"),
        "{}",
        r.stdout
    );
    assert!(!active(COMFY));
    // a GPU job is running: same
    let marker = w.tmp.join("job-ran");
    let job = spawn_cli(
        &config,
        &[
            "run",
            "--gpu",
            "--name",
            "t-busy",
            "--",
            "sh",
            "-c",
            &format!("touch {}; sleep 60", marker.display()),
        ],
    );
    wait_for("the job", || marker.exists());
    let r = cli(&config, &["restore", saved.to_str().unwrap()], &[]);
    assert_eq!(r.code, 1, "{}", r.all());
    // the job's local-ai holds the lock, which is what restore reports
    assert!(
        r.stdout.contains(&format!(
            "left as they are: the GPU lock {} is held by another session: pid {}",
            lock.display(),
            job.id()
        )),
        "{}",
        r.stdout
    );
    assert!(!active(COMFY));
    assert_eq!(w.cli(&["down"]).code, 0);
    assert_eq!(finish(job).code, 143);
    // free again: restored
    let r = cli(&config, &["restore", saved.to_str().unwrap()], &[]);
    assert_eq!(r.code, 0, "{}", r.all());
    assert!(active(COMFY));
}

#[test]
fn a_gpu_job_is_one_without_service_units_too() {
    if !need_systemd() {
        return;
    }
    let w = world();
    let t = w.tmp.path().display();
    let config = w.tmp.write(
        "nounits.toml",
        &format!(
            "[llm]\nport = {LLM_PORT}\nunit = \"\"\nmin_available_gb = 0\nmemory_max = \"2G\"\nmemory_swap_max = \"0\"\n\
             [comfy]\nport = {COMFY_PORT}\nunit = \"\"\nmodels_dir = \"{t}/models\"\n"
        ),
    );
    let marker = w.tmp.join("job-ran");
    let job = spawn_cli(
        &config,
        &[
            "run",
            "--gpu",
            "--name",
            "t-nounit",
            "--",
            "sh",
            "-c",
            &format!("touch {}; sleep 60", marker.display()),
        ],
    );
    wait_for("the job", || marker.exists());
    let s = json(&cli(&config, &["status", "--json"], &[]).stdout);
    let r = s["memory"]["runs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["name"] == "t-nounit")
        .cloned()
        .unwrap();
    assert_eq!(r["gpu"], true, "{r}");
    let d = cli(&config, &["down"], &[]);
    assert!(
        d.stdout.contains("t-nounit: stopped GPU job"),
        "{}",
        d.all()
    );
    assert_eq!(finish(job).code, 143);
}

#[test]
fn gpu_jobs_of_another_setup_are_left_alone() {
    if !need_systemd() {
        return;
    }
    let w = world();
    let config = w.config("");
    // the same machine with other service ports (the real setup, from the tests' point of view)
    let t = w.tmp.path().display();
    let other = w.tmp.write(
        "other.toml",
        &format!(
            "[llm]\nport = 18983\nunit = \"\"\nmin_available_gb = 0\nmemory_max = \"2G\"\nmemory_swap_max = \"0\"\n\
             [comfy]\nport = 18984\nunit = \"\"\nmodels_dir = \"{t}/models\"\n"
        ),
    );
    let marker = w.tmp.join("other-ran");
    let job = spawn_cli(
        &other,
        &[
            "run",
            "--gpu",
            "--name",
            "t-other",
            "--",
            "sh",
            "-c",
            &format!("touch {}; sleep 60", marker.display()),
        ],
    );
    wait_for("the other setup's job", || marker.exists());
    let d = cli(&config, &["down"], &[]);
    assert!(!d.stdout.contains("t-other"), "{}", d.all());
    assert_eq!(cli(&config, &["up", "comfy"], &[]).code, 0);
    assert!(
        active("local-ai-run-t-other.scope"),
        "a test config stopped another setup's GPU job"
    );
    let s = json(&cli(&config, &["status", "--json"], &[]).stdout);
    let r = s["memory"]["runs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["name"] == "t-other")
        .cloned()
        .unwrap();
    assert_eq!(
        r["gpu"], false,
        "another setup's job counted as this one's: {r}"
    );
    assert!(
        cli(&other, &["down"], &[])
            .stdout
            .contains("t-other: stopped GPU job")
    );
    assert_eq!(finish(job).code, 143);
}

#[test]
fn inside_a_gpu_job_up_is_refused_and_restore_does_not_count_the_job() {
    if !need_systemd() {
        return;
    }
    let w = world();
    let config = w.config("");
    let saved = w
        .tmp
        .write("before.json", &w.cli(&["status", "--json"]).stdout);
    let b = bin().display().to_string();
    let r = cli(
        &config,
        &["run", "--gpu", "--name", "t-inner", "--", &b, "up", "comfy"],
        &[],
    );
    assert_eq!(r.code, 1, "{}", r.all());
    assert!(
        r.stderr
            .contains("runs inside GPU job local-ai-run-t-inner.scope"),
        "{}",
        r.stderr
    );
    assert!(!active(COMFY));
    let r = cli(
        &config,
        &[
            "run",
            "--gpu",
            "--name",
            "t-inner",
            "--",
            &b,
            "restore",
            saved.to_str().unwrap(),
        ],
        &[],
    );
    assert_eq!(r.code, 0, "{}", r.all());
    assert!(!r.stdout.contains("left as they are"), "{}", r.stdout);
}

fn without_lock(w: &World, lock: &str) -> PathBuf {
    let c = std::fs::read_to_string(w.config("")).unwrap();
    let re = regex::Regex::new(r#"(?m)^lock = ".*"$"#).unwrap();
    w.tmp.write(
        "nolock.toml",
        &re.replace(&c, format!("lock = {lock:?}").as_str()),
    )
}

#[test]
fn without_a_lock_a_gpu_job_still_waits_for_the_running_one() {
    if !need_systemd() {
        return;
    }
    let w = world();
    let config = without_lock(&w, "");
    let marker = w.tmp.join("a-ran");
    let a = spawn_cli(
        &config,
        &[
            "run",
            "--gpu",
            "--name",
            "t-first",
            "--",
            "sh",
            "-c",
            &format!("touch {}; sleep 3", marker.display()),
        ],
    );
    wait_for("the first job", || marker.exists());
    let t0 = Instant::now();
    let r = cli(
        &config,
        &["run", "--gpu", "--name", "t-second", "--", "true"],
        &[],
    );
    assert_eq!(r.code, 0, "{}", r.stderr);
    assert!(
        r.stderr.contains("waiting for the GPU lock"),
        "{}",
        r.stderr
    );
    assert!(t0.elapsed() >= Duration::from_secs(1), "did not wait");
    assert_eq!(finish(a).code, 0);
    // a relative lock path would be a different file in every directory
    let bad = without_lock(&w, "gpu.lock");
    let r = cli(&bad, &["status"], &[]);
    assert_eq!(r.code, 2, "{}", r.all());
    assert!(
        r.stderr.contains("[gpu] lock must be an absolute path"),
        "{}",
        r.stderr
    );
}

#[test]
fn the_caller_holding_the_lock_still_waits_for_its_running_gpu_job() {
    if !need_systemd() {
        return;
    }
    let w = world();
    let config = w.config("");
    let r = sh(
        &format!(
            "exec 9>{l}; flock 9; {b} run --gpu --name t-one -- sleep 3 & sleep 1.5; {b} run --gpu --name t-two -- true; wait",
            l = w.tmp.join("gpu.lock").display(),
            b = bin().display()
        ),
        &[("LOCAL_AI_CONFIG", config.to_str().unwrap())],
    );
    assert_eq!(r.code, 0, "{}", r.all());
    assert!(
        r.stderr.contains("waiting for the GPU lock"),
        "{}",
        r.stderr
    );
}

#[test]
fn restore_counts_a_hand_started_comfyui_it_saved_as_part_of_the_state() {
    if !need_systemd() {
        return;
    }
    let w = world();
    let config = w.config("");
    let mut stray = Command::new(test_exe())
        .args(helper_args())
        .arg("main.py")
        .current_dir(w.tmp.path())
        .env("LOCAL_AI_TEST_HELPER", format!("listen:{COMFY_PORT}"))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    wait_port(COMFY_PORT);
    let saved = w
        .tmp
        .write("before.json", &w.cli(&["status", "--json"]).stdout);
    let r = cli(&config, &["restore", saved.to_str().unwrap()], &[]);
    let alive = stray.try_wait().unwrap().is_none();
    kill(&mut stray);
    assert_eq!(r.code, 0, "{}", r.all());
    assert!(!r.stdout.contains("left as they are"), "{}", r.stdout);
    assert!(
        r.stdout
            .contains("comfy: it was a process local-ai does not manage"),
        "{}",
        r.stdout
    );
    assert!(alive);
}

#[test]
fn relative_paths_after_the_double_dash_are_refused() {
    if !need_systemd() {
        return;
    }
    let w = world();
    let config = w.config("");
    std::fs::create_dir_all(w.tmp.join("raw")).unwrap();
    for arg in ["raw", "./out", "../x"] {
        let r = sh(
            &format!(
                "cd {d} && {b} up comfy -- --output-directory {arg}",
                d = w.tmp.path().display(),
                b = bin().display()
            ),
            &[("LOCAL_AI_CONFIG", config.to_str().unwrap())],
        );
        assert_eq!(r.code, 2, "{arg}: {}", r.all());
        assert!(r.stderr.contains("give an absolute path"), "{}", r.stderr);
    }
    assert!(!active(COMFY));
}

#[test]
fn seventh_review_cases() {
    if !need_systemd() {
        return;
    }
    let w = world();
    let config = w.config("");
    let lock = w.tmp.join("gpu.lock");
    // another session holds the lock and runs ComfyUI with its launch: a plain `up comfy` does not restart it
    assert_eq!(w.cli(&["up", "comfy", "--profile", "lowram"]).code, 0);
    let pid = systemctl(&["show", COMFY, "-p", "MainPID", "--value"]);
    let mut holder = {
        use std::os::unix::process::CommandExt;
        Command::new("flock")
            .args([lock.to_str().unwrap(), "sleep", "30"])
            .process_group(0)
            .spawn()
            .unwrap()
    };
    std::thread::sleep(Duration::from_millis(500));
    let r = w.cli(&["up", "comfy"]);
    // restart and starting the LLM would end it too; nothing is stopped before the refusal
    let restart = w.cli(&[
        "restart",
        "comfy",
        "--profile",
        "lowram",
        "--",
        "--cache-ram",
        "2",
    ]);
    let llm = w.cli(&["up", "llm"]);
    // asking for what is already there changes nothing, so it goes through
    let same = w.cli(&["up", "comfy", "--profile", "lowram"]);
    unsafe { libc::killpg(holder.id() as i32, libc::SIGKILL) };
    assert_eq!(same.code, 0, "{}", same.all());
    assert!(same.stdout.contains("nothing changed"), "{}", same.stdout);
    let _ = holder.wait();
    assert_eq!(restart.code, 1, "{}", restart.all());
    assert_eq!(llm.code, 1, "{}", llm.all());
    assert!(
        llm.stderr.contains("`up llm` would take the GPU from it"),
        "{}",
        llm.stderr
    );
    assert!(!active(LLM));
    assert_eq!(r.code, 1, "{}", r.all());
    assert!(
        r.stderr.contains("is held by another session"),
        "{}",
        r.stderr
    );
    assert_eq!(systemctl(&["show", COMFY, "-p", "MainPID", "--value"]), pid);
    assert!(dropin().exists());
    // a refused GPU job stops nothing: the memory guard runs before the services are stopped
    let strict = w.tmp.write(
        "strict.toml",
        &std::fs::read_to_string(&config)
            .unwrap()
            .replace("min_available_gb = 0", "min_available_gb = 100000"),
    );
    let r = cli(&strict, &["run", "--gpu", "--", "true"], &[]);
    assert_eq!(r.code, 3, "{}", r.all());
    assert!(active(COMFY), "the refused job stopped ComfyUI");
    assert!(dropin().exists());
    // a flag value that is another flag is a missing value
    for args in [
        &["run", "--stats", "--gpu", "--", "true"][..],
        &["run", "--name", "--gpu", "--", "true"],
        &["up", "comfy", "--profile", "--force"],
    ] {
        let r = cli(&config, args, &[]);
        assert_eq!(r.code, 2, "{args:?}: {}", r.all());
        assert!(r.stderr.contains("needs a "), "{}", r.stderr);
    }
}

#[test]
fn flags_before_the_command_word_keep_the_launch() {
    if !need_systemd() {
        return;
    }
    let w = world();
    let r = w.cli(&[
        "--force",
        "up",
        "comfy",
        "--profile",
        "lowram",
        "--",
        "--cache-ram",
        "7",
    ]);
    assert_eq!(r.code, 0, "{}", r.all());
    assert_eq!(w.args_of("comfy").last().map(String::as_str), Some("7"));
    assert_eq!(
        w.status()["services"]["comfy"]["launch"]["profile"],
        "lowram"
    );
}

#[test]
fn a_profile_expands_the_home_in_flag_equals_values() {
    if !need_systemd() {
        return;
    }
    let w = world();
    let config = w.config("[comfy.profiles.tilde]\nargs = [\"--input-directory=~/lai-in\", \"--user-directory\", \"~/lai-user\"]\n");
    let r = cli(&config, &["up", "comfy", "--profile", "tilde"], &[]);
    assert_eq!(r.code, 0, "{}", r.all());
    let home = std::env::var("HOME").unwrap();
    assert_eq!(
        w.args_of("comfy"),
        [
            format!("--input-directory={home}/lai-in"),
            "--user-directory".to_string(),
            format!("{home}/lai-user")
        ]
    );
}

// ---- run --comfy ----

#[test]
fn a_comfy_job_starts_comfyui_with_its_profile_and_shows_in_status() {
    if !need_systemd() {
        return;
    }
    let w = world();
    let config = w.config("");
    assert_eq!(w.cli(&["up", "llm"]).code, 0);
    let marker = w.tmp.join("render-ran");
    let script = format!("touch {}; sleep 60", marker.display());
    let job = spawn_cli(
        &config,
        &[
            "run",
            "--comfy",
            "--profile",
            "lowram",
            "--name",
            "t-render",
            "--",
            "sh",
            "-c",
            &script,
        ],
    );
    wait_for("the render", || marker.exists());
    assert!(active(COMFY), "the job's ComfyUI is not running");
    assert!(!active(LLM), "the LLM kept running next to a ComfyUI job");
    let args = w.args_of("comfy");
    assert!(
        args.windows(3).any(|a| a == ["--cache-ram", "18", "24"]),
        "{args:?}"
    );
    let s = w.status();
    assert_eq!(s["services"]["comfy"]["launch"]["profile"], "lowram");
    let runs = s["memory"]["runs"].as_array().unwrap();
    let r = runs
        .iter()
        .find(|r| r["unit"] == "local-ai-run-t-render.scope")
        .unwrap_or_else(|| panic!("{runs:?}"));
    assert_eq!(r["name"], "t-render");
    assert_eq!(r["gpu"], true);
    assert_eq!(r["comfy"], true);
    let main_pid: i64 = systemctl(&["show", COMFY, "-p", "MainPID", "--value"])
        .parse()
        .unwrap();
    assert!(
        r["comfy_pids"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p.as_i64() == Some(main_pid)),
        "{r}"
    );
    assert_eq!(s["gpu_lock"]["holders"][0]["pid"], job.id());
    let text = w.cli(&["status"]).stdout;
    assert!(
        text.contains("local-ai-run-t-render.scope [GPU via ComfyUI,"),
        "{text}"
    );
    // another session: `up llm` would take the GPU from the job, refused while it holds the lock
    let up = w.cli(&["up", "llm"]);
    assert_eq!(up.code, 1, "{}", up.all());
    // `down` stops the job and its ComfyUI
    let down = w.cli(&["down"]);
    assert_eq!(down.code, 0, "{}", down.all());
    assert!(
        down.stdout
            .contains("t-render: stopped GPU job local-ai-run-t-render.scope"),
        "{}",
        down.stdout
    );
    let out = finish(job);
    assert_eq!(out.code, 143, "{}", out.stderr);
    assert!(
        out.stderr
            .contains("local-ai: llm: stopping (the GPU goes to t-render)"),
        "{}",
        out.stderr
    );
    assert!(
        out.stderr
            .contains("local-ai: comfy: launch profile lowram"),
        "{}",
        out.stderr
    );
    assert!(
        out.stderr.contains("owns the GPU through ComfyUI"),
        "{}",
        out.stderr
    );
    assert!(
        out.stdout.is_empty(),
        "local-ai wrote to the job's stdout: {}",
        out.stdout
    );
    assert!(!active(COMFY));
}

#[test]
fn a_comfy_job_leaves_comfyui_up_and_its_stdout_is_the_commands() {
    if !need_systemd() {
        return;
    }
    let w = world();
    let config = w.config("");
    let stats = w.tmp.join("stats.json");
    // ComfyUI down: the job starts it with the default command
    let r = cli(
        &config,
        &[
            "run",
            "--comfy",
            "--name",
            "t-client",
            "--stats",
            stats.to_str().unwrap(),
            "--",
            "echo",
            "rendered",
        ],
        &[],
    );
    assert_eq!(r.code, 0, "{}", r.all());
    assert_eq!(r.stdout, "rendered\n", "{}", r.all());
    assert!(r.stderr.contains("local-ai: comfy: up at"), "{}", r.stderr);
    assert!(active(COMFY), "ComfyUI should stay up after the job");
    assert!(!dropin().exists(), "no profile: the default command");
    let s = json(&std::fs::read_to_string(&stats).unwrap());
    assert_eq!(s["comfy"], true);
    assert_eq!(s["gpu"], true);
    assert_eq!(s["exit_code"], 0);
    assert_eq!(w.status()["gpu_lock"]["held"], false);
    // a launch the caller set under the [gpu] lock it holds is kept by a job without --profile
    let lock = w.tmp.join("gpu.lock");
    let both = format!(
        "{b} up comfy --profile lowram -- --disable-auto-launch && pid0=$(systemctl --user show {COMFY} -p MainPID \
         --value) && {b} run --comfy -- true && test \"$pid0\" = \"$(systemctl --user show {COMFY} -p MainPID --value)\"",
        b = bin().display()
    );
    let o = Command::new("flock")
        .args([lock.to_str().unwrap(), "sh", "-c", &both])
        .env("LOCAL_AI_CONFIG", &config)
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    assert!(
        w.args_of("comfy")
            .contains(&"--disable-auto-launch".to_string())
    );
    // without the lock in hand, that launch is not this job's: back to the default command
    let r = cli(&config, &["run", "--comfy", "--", "true"], &[]);
    assert_eq!(r.code, 0, "{}", r.all());
    assert!(!dropin().exists(), "{}", r.stderr);
    // same profile again: no restart either
    let r = cli(
        &config,
        &["run", "--comfy", "--profile", "lowram", "--", "true"],
        &[],
    );
    assert_eq!(r.code, 0, "{}", r.all());
    assert_ne!(systemctl(&["show", COMFY, "-p", "MainPID", "--value"]), "0");
    // usage
    let bad = cli(&config, &["run", "--profile", "lowram", "--", "true"], &[]);
    assert_eq!(bad.code, 2, "{}", bad.all());
    assert!(
        bad.stderr.contains("--profile goes with --comfy"),
        "{}",
        bad.stderr
    );
    let bad = cli(
        &config,
        &["run", "--comfy", "--profile", "nope", "--", "true"],
        &[],
    );
    assert_eq!(bad.code, 2, "{}", bad.all());
    assert!(
        bad.stderr.contains("unknown ComfyUI profile 'nope'"),
        "{}",
        bad.stderr
    );
}

#[test]
fn the_watchdog_of_a_comfy_job_stops_comfyui_too() {
    if !need_systemd() {
        return;
    }
    let w = world();
    let line = mem_available_gib() - 1.5;
    let config = w.config(&format!("[run]\nwatchdog_min_available_gb = {line:.2}\n"));
    let r = cli(
        &config,
        &[
            "run",
            "--comfy",
            "--memory-max",
            "8G",
            "--",
            "env",
            "LOCAL_AI_TEST_HELPER=hog:4:60",
            test_exe().to_str().unwrap(),
            "helper_entry",
            "--exact",
            "--ignored",
            "--nocapture",
            "--test-threads=1",
            "-q",
        ],
        &[],
    );
    assert_eq!(r.code, 143, "{}", r.stderr);
    assert!(r.stderr.contains("watchdog: MemAvailable"), "{}", r.stderr);
    assert!(
        r.stderr.contains(&format!("watchdog: stopping {COMFY}")),
        "{}",
        r.stderr
    );
    wait_for("ComfyUI to stop", || !active(COMFY));
}

// ---- run --comfy: red-team cases (each failed before its fix) ----

fn unit_mem(unit: &str) -> i64 {
    let cg = systemctl(&["show", unit, "-p", "ControlGroup", "--value"]);
    std::fs::read_to_string(format!("/sys/fs/cgroup{cg}/memory.current"))
        .ok()
        .and_then(|s| s.trim().parse().ok())
        .unwrap_or(0)
}

fn rt_hog_cmd() -> Vec<String> {
    [
        "env",
        "LOCAL_AI_TEST_HELPER=hog:4:60",
        test_exe().to_str().unwrap(),
        "helper_entry",
        "--exact",
        "--ignored",
        "--nocapture",
        "--test-threads=1",
        "-q",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect()
}

#[test]
fn rt_guard_counts_the_kept_comfyui_as_freed() {
    if !need_systemd() {
        return;
    }
    let w = world();
    std::fs::write(w.tmp.join("comfy"), format!(
        "#!/bin/sh\nprintf '%s\\n' \"$@\" > {a}\nenv LOCAL_AI_TEST_HELPER=hog:3:600 {e} {h} >/dev/null &\n\
         exec env LOCAL_AI_TEST_HELPER=listen:{COMFY_PORT} {e} {h}\n",
        a = w.tmp.join("comfy.args").display(), e = test_exe().display(), h = helper_args().join(" "))).unwrap();
    let base = w.config("");
    assert_eq!(cli(&base, &["up", "comfy"], &[]).code, 0);
    wait_for("ComfyUI's 3 GiB", || {
        unit_mem(COMFY) > 3 * (1 << 30) - (64 << 20)
    });
    let pid0 = systemctl(&["show", COMFY, "-p", "MainPID", "--value"]);
    let line = mem_available_gib() + 1.0;
    let cfg = w.tmp.write(
        "guard.toml",
        &std::fs::read_to_string(&base).unwrap().replace(
            "min_available_gb = 0",
            &format!("min_available_gb = {line:.2}"),
        ),
    );
    assert_eq!(
        cli(&cfg, &["run", "--", "true"], &[]).code,
        3,
        "control: a plain run is refused"
    );
    let r = cli(&cfg, &["run", "--comfy", "--", "true"], &[]);
    assert_eq!(
        pid0,
        systemctl(&["show", COMFY, "-p", "MainPID", "--value"]),
        "ComfyUI kept"
    );
    assert_eq!(
        r.code,
        3,
        "guard counted the ComfyUI the job keeps as freed: {}",
        r.all()
    );
}

#[test]
fn rt_a_job_without_profile_inherits_the_previous_jobs_launch() {
    if !need_systemd() {
        return;
    }
    let w = world();
    let config = w.config("");
    assert_eq!(
        cli(
            &config,
            &["run", "--comfy", "--profile", "lowram", "--", "true"],
            &[]
        )
        .code,
        0
    );
    assert_eq!(w.status()["gpu_lock"]["held"], false);
    let b = cli(&config, &["run", "--comfy", "--", "true"], &[]);
    assert_eq!(b.code, 0, "{}", b.all());
    let args = w.args_of("comfy");
    assert!(
        !args.windows(3).any(|a| a == ["--cache-ram", "18", "24"]),
        "inherited {args:?}"
    );
}

#[test]
fn rt_the_watchdog_leaves_the_profile_dropin_behind() {
    if !need_systemd() {
        return;
    }
    let w = world();
    let line = mem_available_gib() - 1.5;
    let config = w.config(&format!("[run]\nwatchdog_min_available_gb = {line:.2}\n"));
    let mut a: Vec<String> = [
        "run",
        "--comfy",
        "--profile",
        "lowram",
        "--memory-max",
        "8G",
        "--",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    a.extend(rt_hog_cmd());
    let r = cli(
        &config,
        &a.iter().map(String::as_str).collect::<Vec<_>>(),
        &[],
    );
    assert_eq!(r.code, 143, "{}", r.stderr);
    wait_for("ComfyUI to stop", || !active(COMFY));
    assert!(!dropin().exists(), "drop-in left behind");
}

#[test]
fn rt_the_lock_goes_before_the_watchdog_has_stopped_comfyui() {
    if !need_systemd() {
        return;
    }
    let w = world();
    std::fs::write(w.tmp.join("comfy"), format!(
        "#!/bin/sh\nsh -c 'trap \"\" TERM; sleep 15; sleep 15' &\nexec env LOCAL_AI_TEST_HELPER=listen:{COMFY_PORT} {e} {h}\n",
        e = test_exe().display(), h = helper_args().join(" "))).unwrap();
    let unit = unit_dir().join(COMFY);
    let u = std::fs::read_to_string(&unit)
        .unwrap()
        .replace("[Service]\n", "[Service]\nTimeoutStopSec=15\n");
    std::fs::write(&unit, u).unwrap();
    systemctl(&["daemon-reload"]);
    let line = mem_available_gib() - 1.5;
    let config = w.config(&format!("[run]\nwatchdog_min_available_gb = {line:.2}\n"));
    let mut a: Vec<String> = ["run", "--comfy", "--memory-max", "8G", "--"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    a.extend(rt_hog_cmd());
    let r = cli(
        &config,
        &a.iter().map(String::as_str).collect::<Vec<_>>(),
        &[],
    );
    assert_eq!(r.code, 143, "{}", r.stderr);
    let state = systemctl(&["is-active", COMFY]);
    let held = w.status()["gpu_lock"]["held"].clone();
    let next = cli(&config, &["run", "--gpu", "--", "true"], &[]);
    eprintln!(
        "comfy {state}, lock held {held}; next run --gpu exit {}, comfy then {}",
        next.code,
        systemctl(&["is-active", COMFY])
    );
    assert!(
        !(state == "deactivating" && held == false),
        "lock released while ComfyUI {state}"
    );
}

#[test]
fn rt_a_refused_comfy_job_has_stopped_the_llm() {
    if !need_systemd() {
        return;
    }
    let w = world();
    let config = w.config("");
    assert_eq!(cli(&config, &["up", "llm"], &[]).code, 0);
    let mut other = spawn_helper(
        &format!("listen:{COMFY_PORT}"),
        w.tmp.path(),
        Some("node"),
        false,
    );
    wait_port(COMFY_PORT);
    let r = cli(&config, &["run", "--comfy", "--", "true"], &[]);
    let llm_up = active(LLM);
    kill(&mut other);
    assert_eq!(r.code, 1, "{}", r.all());
    assert!(llm_up, "the refusal stopped the LLM first");
}

#[test]
fn rt_up_comfy_inside_a_comfy_job() {
    if !need_systemd() {
        return;
    }
    let w = world();
    let config = w.config("");
    let r = cli(
        &config,
        &[
            "run",
            "--comfy",
            "--",
            bin().to_str().unwrap(),
            "up",
            "comfy",
            "--profile",
            "lowram",
        ],
        &[],
    );
    assert_eq!(r.code, 0, "refused with a wrong reason: {}", r.all());
}
