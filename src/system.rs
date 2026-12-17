//! Processes, /proc, ports, systemd and nvidia-smi: the side effects the CLI has on the machine.

use crate::config::{Config, Service};
use crate::crash;
use crate::paths;
use crate::text;
use regex::Regex;
use serde_json::{Value, json};
use std::ffi::{CStr, CString};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

pub struct Output {
    pub code: i32,
    pub stdout: String,
}

/// Error class name shown for an errno (FileNotFoundError, PermissionError, ...).
pub fn os_error_name(e: &std::io::Error) -> &'static str {
    match e.raw_os_error() {
        Some(libc::ENOENT) => "FileNotFoundError",
        Some(libc::EACCES) | Some(libc::EPERM) => "PermissionError",
        Some(libc::EISDIR) => "IsADirectoryError",
        Some(libc::ENOTDIR) => "NotADirectoryError",
        Some(libc::ECONNREFUSED) => "ConnectionRefusedError",
        Some(libc::ECONNRESET) => "ConnectionResetError",
        Some(libc::ECONNABORTED) => "ConnectionAbortedError",
        Some(libc::EPIPE) => "BrokenPipeError",
        Some(libc::ETIMEDOUT) => "TimeoutError",
        Some(libc::ESRCH) => "ProcessLookupError",
        _ => "OSError",
    }
}

/// strerror(errno) in the established format: "[Errno 2] No such file or directory".
pub fn errno_text(e: &std::io::Error) -> String {
    match e.raw_os_error() {
        Some(n) => {
            let s = e.to_string();
            let msg = s
                .strip_suffix(&format!(" (os error {n})"))
                .unwrap_or(&s)
                .to_string();
            format!("[Errno {n}] {msg}")
        }
        None => e.to_string(),
    }
}

pub fn os_error_text(e: &std::io::Error, path: &Path) -> String {
    format!(
        "{}: {}",
        errno_text(e),
        text::quoted(&path.to_string_lossy())
    )
}

fn spawn_or_crash(cmd: &mut Command, name: &str) -> std::process::Child {
    match cmd.spawn() {
        Ok(c) => c,
        Err(e) => crash(
            os_error_name(&e),
            &format!("{}: {}", errno_text(&e), text::quoted(name)),
        ),
    }
}

fn status_code(st: std::process::ExitStatus) -> i32 {
    use std::os::unix::process::ExitStatusExt;
    st.code().unwrap_or_else(|| -st.signal().unwrap_or(0))
}

/// Run a command: stdout and stderr captured together as text.
pub fn run(cmd: &[&str], cwd: Option<&Path>) -> Output {
    let (mut reader, writer) =
        std::io::pipe().unwrap_or_else(|e| crash(os_error_name(&e), &errno_text(&e)));
    let w2 = writer
        .try_clone()
        .unwrap_or_else(|e| crash(os_error_name(&e), &errno_text(&e)));
    let mut c = Command::new(cmd[0]);
    c.args(&cmd[1..]).stdout(writer).stderr(w2);
    if let Some(d) = cwd {
        c.current_dir(d);
    }
    let mut child = spawn_or_crash(&mut c, cmd[0]);
    drop(c);
    let mut buf = Vec::new();
    let _ = reader.read_to_end(&mut buf);
    let st = child
        .wait()
        .unwrap_or_else(|e| crash(os_error_name(&e), &errno_text(&e)));
    Output {
        code: status_code(st),
        stdout: String::from_utf8_lossy(&buf).into_owned(),
    }
}

/// A command's stdout (stderr discarded); None when it cannot run or times out.
pub fn run_stdout(cmd: &[&str], timeout: Option<Duration>) -> Option<String> {
    let mut child = Command::new(cmd[0])
        .args(&cmd[1..])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut out = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = out.read_to_end(&mut buf);
        buf
    });
    let t0 = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) => {
                if timeout.is_some_and(|t| t0.elapsed() >= t) {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(_) => return None,
        }
    }
    reader
        .join()
        .ok()
        .map(|b| String::from_utf8_lossy(&b).into_owned())
}

/// Executable lookup in $PATH.
pub fn which(name: &str) -> Option<PathBuf> {
    let path = std::env::var("PATH").unwrap_or_else(|_| "/bin:/usr/bin".into());
    if path.is_empty() {
        return None;
    }
    if name.contains('/') {
        let p = PathBuf::from(name);
        return is_exec(&p).then_some(p);
    }
    for dir in path.split(':') {
        let p = paths::path_of(dir).join(name);
        if is_exec(&p) {
            return Some(if dir.is_empty() {
                PathBuf::from(name)
            } else {
                p
            });
        }
    }
    None
}

fn is_exec(p: &Path) -> bool {
    let Ok(c) = CString::new(p.as_os_str().as_encoded_bytes()) else {
        return false;
    };
    p.exists() && !p.is_dir() && unsafe { libc::access(c.as_ptr(), libc::X_OK) } == 0
}

/// Home directory of a user from the passwd database (`~user`), or of the current user.
pub fn passwd_home(user: Option<&str>) -> Option<String> {
    let mut pwd: libc::passwd = unsafe { std::mem::zeroed() };
    let mut buf = vec![0 as libc::c_char; 16384];
    let mut result: *mut libc::passwd = std::ptr::null_mut();
    let rc = match user {
        Some(u) => {
            let c = CString::new(u).ok()?;
            unsafe {
                libc::getpwnam_r(
                    c.as_ptr(),
                    &mut pwd,
                    buf.as_mut_ptr(),
                    buf.len(),
                    &mut result,
                )
            }
        }
        None => unsafe {
            libc::getpwuid_r(
                libc::getuid(),
                &mut pwd,
                buf.as_mut_ptr(),
                buf.len(),
                &mut result,
            )
        },
    };
    if rc != 0 || result.is_null() {
        return None;
    }
    Some(
        unsafe { CStr::from_ptr(pwd.pw_dir) }
            .to_string_lossy()
            .into_owned(),
    )
}

/// Send a signal; a missing process is a ProcessLookupError (exit 1).
pub fn kill(pid: i64, sig: i32) {
    if unsafe { libc::kill(pid as libc::pid_t, sig) } != 0 {
        let e = std::io::Error::last_os_error();
        crash(os_error_name(&e), &errno_text(&e));
    }
}

pub fn getuid() -> u32 {
    unsafe { libc::getuid() }
}

pub fn getpid() -> u32 {
    std::process::id()
}

/// HH:MM:SS in local time.
pub fn local_hms() -> String {
    let t = unsafe { libc::time(std::ptr::null_mut()) };
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    unsafe { libc::localtime_r(&t, &mut tm) };
    format!("{:02}:{:02}:{:02}", tm.tm_hour, tm.tm_min, tm.tm_sec)
}

/// Seconds on CLOCK_MONOTONIC, the clock systemd's *TimestampMonotonic values use).
pub fn monotonic() -> f64 {
    let mut ts: libc::timespec = unsafe { std::mem::zeroed() };
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    ts.tv_sec as f64 + ts.tv_nsec as f64 / 1e9
}

pub fn now() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

pub fn sleep(s: f64) {
    std::thread::sleep(Duration::from_secs_f64(s));
}

pub fn proc_read(pid: &str, name: &str) -> Option<Vec<u8>> {
    std::fs::read(format!("/proc/{pid}/{name}")).ok()
}

pub fn proc_argv(pid: &str) -> Option<Vec<String>> {
    proc_read(pid, "cmdline").map(|b| {
        b.split(|c| *c == 0)
            .filter(|a| !a.is_empty())
            .map(|a| String::from_utf8_lossy(a).into_owned())
            .collect()
    })
}

pub fn proc_cwd(pid: &str) -> Option<String> {
    std::fs::read_link(format!("/proc/{pid}/cwd"))
        .ok()
        .map(|p| p.to_string_lossy().into_owned())
}

// ---------- the process on a service port ----------

/// Local addresses that answer on 127.0.0.1:<port> / [::1]:<port>. A listener bound to another interface
/// (a LAN or container address) is not the service and is never touched.
const LOCAL_ADDRS: [&str; 5] = ["127.0.0.1", "::1", "0.0.0.0", "::", "*"];

/// PID of the first loopback/wildcard TCP listener on <port> in `ss -ltnpH` output, or None.
pub fn listener_pid(ss_output: &str, port: &str) -> Option<i64> {
    let re = Regex::new(r"pid=(\d+)").unwrap();
    for line in text::splitlines(ss_output) {
        let cols = text::split_ws(line);
        if cols.len() < 4 || !cols[3].contains(':') {
            continue;
        }
        let (addr, lport) = cols[3].rsplit_once(':').unwrap();
        let addr = addr.trim_matches(|c| c == '[' || c == ']');
        let addr = addr.split('%').next().unwrap_or("");
        if let Some(m) = re.captures(line)
            && lport == port
            && LOCAL_ADDRS.contains(&addr)
        {
            return m[1].parse().ok();
        }
    }
    None
}

/// 'llama-server' or 'comfyui' if the command line is one of the services this CLI runs, else None.
pub fn service_kind(argv: &[String], cwd: Option<&str>, comfy_dir: &Path) -> Option<&'static str> {
    let first = argv.first()?;
    if paths::basename(first) == "llama-server" {
        return Some("llama-server");
    }
    let main_py = paths::realpath(&comfy_dir.join("main.py"));
    for arg in &argv[1..] {
        let base = match cwd {
            Some(c) if !c.is_empty() => c,
            _ => "/",
        };
        if paths::basename(arg) == "main.py"
            && paths::realpath(&Path::new(base).join(arg)) == main_py
        {
            return Some("comfyui");
        }
    }
    None
}

/// PID, command and kind of whatever listens on 127.0.0.1:<port>, or None.
pub fn port_owner(cfg: &Config, port: &str) -> Option<Value> {
    let ss = run(&["ss", "-ltnpH", &format!("sport = :{port}")], None).stdout;
    let pid = listener_pid(&ss, port)?;
    let p = pid.to_string();
    let (argv, cwd) = match (proc_argv(&p), proc_cwd(&p)) {
        (Some(a), Some(c)) => (a, Some(c)),
        _ => (vec![], None),
    };
    let cmd = if argv.is_empty() {
        "?".to_string()
    } else {
        argv.join(" ")
    };
    let kind = service_kind(&argv, cwd.as_deref(), &cfg.comfy_dir);
    Some(json!({"pid": pid, "cmd": cmd, "kind": kind}))
}

/// Only a llama-server or ComfyUI may be stopped; anything else on the port needs --force.
pub fn may_stop(owner: &Value, force: bool) -> bool {
    force || owner.get("kind").is_some_and(text::truthy)
}

pub fn foreign_msg(svc: &Service, owner: &Value) -> String {
    format!(
        "{}: port {} is held by pid {} ({}), which is neither llama-server nor ComfyUI; not stopping it. Stop it \
         yourself, or re-run with --force to send it SIGTERM",
        svc.name,
        svc.port,
        text::show(&owner["pid"]),
        text::head(&text::show(&owner["cmd"]), 120)
    )
}

/// A process holding the service port that systemd does not manage (e.g. started by hand).
pub fn stray(cfg: &Config, svc: &Service) -> Option<Value> {
    let owner = port_owner(cfg, &svc.port)?;
    if svc.name == "firecrawl" {
        return None;
    }
    let main = run(
        &[
            "systemctl",
            "--user",
            "show",
            svc.unit_arg(),
            "-p",
            "MainPID",
            "--value",
        ],
        None,
    )
    .stdout;
    let main = text::strip(&main);
    let pid = text::show(&owner["pid"]);
    if let Ok(cg) = std::fs::read(format!("/proc/{pid}/cgroup"))
        && String::from_utf8_lossy(&cg).contains(&svc.unit)
    {
        return None;
    }
    if pid != main { Some(owner) } else { None }
}

pub fn unit_active(svc: &Service) -> Option<bool> {
    if !svc.has_unit() {
        return None;
    }
    let out = run(&["systemctl", "--user", "is-active", svc.unit_arg()], None).stdout;
    Some(text::strip(&out) == "active")
}

// ---------- nvidia-smi ----------

pub const GPU_QUERY: &str =
    "--query-gpu=name,memory.used,memory.total,temperature.gpu,power.draw,utilization.gpu";
pub const GPU_APPS_QUERY: &str = "--query-compute-apps=pid,process_name,used_memory";

fn float_or_crash(s: &str) -> f64 {
    text::parse_float(s).unwrap_or_else(|| {
        crash(
            "ValueError",
            &format!("could not convert string to float: {}", text::quoted(s)),
        )
    })
}

/// A reading rounded to an integer: newer drivers report e.g. temperature as "35.97".
pub fn num(s: &str) -> i64 {
    text::round_int(float_or_crash(s))
}

fn idx<'a>(q: &[&'a str], i: usize) -> &'a str {
    q.get(i)
        .copied()
        .unwrap_or_else(|| crash("IndexError", "list index out of range"))
}

/// Parse the two nvidia-smi queries into the `gpu --json` object.
pub fn parse_gpu_info(query: &str, apps: &str) -> Value {
    let q: Vec<&str> = text::strip(query).split(", ").collect();
    let mut plist = Vec::new();
    for line in text::splitlines(text::strip(apps)) {
        if line.is_empty() {
            continue;
        }
        let parts: Vec<&str> = line.split(',').map(text::strip).collect();
        if parts.len() != 3 {
            let msg = if parts.len() > 3 {
                "too many values to unpack (expected 3)".to_string()
            } else {
                format!(
                    "not enough values to unpack (expected 3, got {})",
                    parts.len()
                )
            };
            crash("ValueError", &msg);
        }
        let pid: i64 = parts[0].parse().unwrap_or_else(|_| {
            crash(
                "ValueError",
                &format!(
                    "invalid literal for int() with base 10: {}",
                    text::quoted(parts[0])
                ),
            )
        });
        plist.push(
            json!({"pid": pid, "process": paths::basename(parts[1]), "vram_mib": num(parts[2])}),
        );
    }
    let name = idx(&q, 0).to_string();
    let used = num(idx(&q, 1));
    let total = num(idx(&q, 2));
    let temp = num(idx(&q, 3));
    let power = float_or_crash(idx(&q, 4));
    let util = num(idx(&q, 5));
    json!({"name": name, "vram_used_mib": used, "vram_total_mib": total, "temp_c": temp,
           "power_w": text::float_value(power), "util_pct": util, "processes": plist})
}

pub fn gpu_info() -> Option<Value> {
    which("nvidia-smi")?;
    let q = run(
        &["nvidia-smi", GPU_QUERY, "--format=csv,noheader,nounits"],
        None,
    )
    .stdout;
    let procs = run(
        &[
            "nvidia-smi",
            GPU_APPS_QUERY,
            "--format=csv,noheader,nounits",
        ],
        None,
    )
    .stdout;
    Some(parse_gpu_info(&q, &procs))
}

/// The card's used VRAM and its processes, for sampling: None instead of exiting when nvidia-smi is missing, slow
/// (5 s) or prints something unexpected.
pub fn gpu_info_quiet() -> Option<Value> {
    let t = Some(Duration::from_secs(5));
    let used = run_stdout(
        &[
            "nvidia-smi",
            "--query-gpu=memory.used",
            "--format=csv,noheader,nounits",
        ],
        t,
    )?;
    let used = text::parse_float(text::strip(used.lines().next()?))?;
    let apps = run_stdout(
        &[
            "nvidia-smi",
            GPU_APPS_QUERY,
            "--format=csv,noheader,nounits",
        ],
        t,
    )?;
    let procs: Vec<Value> = apps
        .lines()
        .filter_map(|l| {
            let p: Vec<&str> = l.split(',').map(text::strip).collect();
            let pid: i64 = p.first()?.parse().ok()?;
            let mib = text::parse_float(p.get(2)?)?;
            Some(json!({"pid": pid, "vram_mib": text::round_int(mib)}))
        })
        .collect();
    Some(json!({"vram_used_mib": text::round_int(used), "processes": procs}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gpu_decimal_fields_are_accepted() {
        let g = parse_gpu_info(
            "NVIDIA GeForce RTX 5070, 956, 12227, 35.97, 27.00, 5\n",
            "4242, /usr/bin/llama-server, 10470.0\n",
        );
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
        assert_eq!(text::dumps(&g["power_w"]), "27.0");
    }

    #[test]
    fn only_loopback_and_wildcard_listeners_count() {
        let line = |addr: &str| {
            format!("LISTEN 0 4096 {addr}:8080 0.0.0.0:* users:((\"x\",pid=77,fd=3))\n")
        };
        for addr in ["127.0.0.1", "[::1]", "0.0.0.0", "[::]", "*"] {
            assert_eq!(listener_pid(&line(addr), "8080"), Some(77), "{addr}");
        }
        for addr in ["192.168.1.20", "172.17.0.1", "[fe80::1%eth0]", "10.0.0.5"] {
            assert_eq!(listener_pid(&line(addr), "8080"), None, "{addr}");
        }
        assert_eq!(listener_pid(&line("127.0.0.1"), "808"), None);
        let two = line("192.168.1.20") + &line("127.0.0.1").replace("77", "88");
        assert_eq!(listener_pid(&two, "8080"), Some(88));
        assert_eq!(
            listener_pid("LISTEN 0 4096 127.0.0.1:8080 0.0.0.0:*\n", "8080"),
            None
        );
    }
}
