//! What `local-ai run` adds around a command: the GPU lock, a RAM/swap watchdog, and the peaks a model test reports
//! (VRAM of the card and of the job, the scope's RAM, the lowest MemAvailable, swap growth).

use crate::config::{Config, GIB, RUN_PREFIX};
use crate::system;
use crate::text;
use serde_json::{Value, json};
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

// ---------- GPU lock ----------

/// The flock() entries of a file in /proc/locks: the pid that took the lock (None when free) and the pids waiting.
/// Lines look like "100: FLOCK  ADVISORY  WRITE 4242 103:07:5261 0 EOF"; waiters "100: -> FLOCK ...".
fn lock_entries(path: &Path) -> (Option<i64>, Vec<i64>) {
    use std::os::unix::fs::MetadataExt;
    let Ok(m) = std::fs::metadata(path) else {
        return (None, vec![]);
    };
    let dev = m.dev();
    let id = format!(
        "{:02x}:{:02x}:{}",
        libc::major(dev),
        libc::minor(dev),
        m.ino()
    );
    let (mut holder, mut waiters) = (None, Vec::new());
    for l in std::fs::read_to_string("/proc/locks")
        .unwrap_or_default()
        .lines()
    {
        let f: Vec<&str> = l.split_whitespace().collect();
        let waiting = f.get(1) == Some(&"->");
        let f = if waiting { &f[1..] } else { &f[..] };
        if f.get(1) != Some(&"FLOCK") || f.get(5) != Some(&id.as_str()) {
            continue;
        }
        let pid = f.get(4).and_then(|p| p.parse::<i64>().ok());
        match (waiting, pid) {
            (true, Some(p)) => waiters.push(p),
            (false, Some(p)) => holder = Some(p),
            _ => {}
        }
    }
    (holder, waiters)
}

/// True when the file is flock()ed by anyone.
pub fn lock_held(path: &Path) -> bool {
    lock_entries(path).0.is_some()
}

fn alive(pid: i64) -> bool {
    Path::new(&format!("/proc/{pid}")).exists()
}

/// Who holds the lock. /proc/locks names the process that called flock(); with `exec 9>LOCK; flock 9` that flock(1)
/// process is gone and the lock lives on in the shell's descriptor, so the holders are then the processes that have
/// the file open, minus the waiters and their parents (a script blocked in `flock 9` has it open too), keeping only
/// the top of each tree (not every child that inherited the descriptor).
pub fn lock_holders(path: &Path) -> Vec<Value> {
    let (Some(locker), waiters) = lock_entries(path) else {
        return vec![];
    };
    let Ok(target) = std::fs::canonicalize(path) else {
        return vec![];
    };
    let describe = |p: i64| {
        let argv = system::proc_argv(&p.to_string()).unwrap_or_default();
        json!({"pid": p, "cmd": text::head(&argv.join(" "), 120)})
    };
    if alive(locker) && has_open(locker, &target) {
        return vec![describe(locker)];
    }
    let mut excluded: Vec<i64> = Vec::new();
    for w in &waiters {
        let mut p = *w;
        for _ in 0..64 {
            if p <= 1 {
                break;
            }
            excluded.push(p);
            p = ppid(p);
        }
    }
    let mut pids: Vec<i64> = Vec::new();
    if let Ok(rd) = std::fs::read_dir("/proc") {
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            let Ok(pid) = name.parse::<i64>() else {
                continue;
            };
            if !excluded.contains(&pid) && has_open(pid, &target) {
                pids.push(pid);
            }
        }
    }
    pids.iter()
        .filter(|p| !pids.contains(&ppid(**p)))
        .map(|p| describe(*p))
        .collect()
}

fn has_open(pid: i64, target: &Path) -> bool {
    let Ok(rd) = std::fs::read_dir(format!("/proc/{pid}/fd")) else {
        return false;
    };
    rd.flatten()
        .any(|fd| std::fs::read_link(fd.path()).is_ok_and(|l| l == target))
}

fn ppid(pid: i64) -> i64 {
    let s =
        String::from_utf8_lossy(&system::proc_read(&pid.to_string(), "stat").unwrap_or_default())
            .into_owned();
    // pid (comm) state ppid ...: comm may hold spaces and parentheses, so split after the last ')'
    s.rsplit_once(')')
        .and_then(|(_, rest)| rest.split_whitespace().nth(1)?.parse().ok())
        .unwrap_or(0)
}

/// `status --json` → `gpu_lock`.
pub fn lock_status(path: &Path) -> Value {
    let (holder, waiters) = lock_entries(path);
    let held = holder.is_some();
    json!({"path": path.display().to_string(), "held": held,
           "holders": if held { lock_holders(path) } else { vec![] }, "waiting": waiters.len()})
}

/// True when the caller already holds the lock: a script that ran `exec 9>LOCK; flock 9` and then calls
/// `local-ai run --gpu`. When the descriptor was inherited, flock() on that same descriptor answers exactly while the
/// lock is held (it succeeds for the description that holds it, and blocks for anyone else). When it was not (a
/// Python harness with close_fds), an ancestor must be one of the holders `lock_holders` finds.
fn held_by_caller(path: &Path) -> bool {
    let Ok(target) = std::fs::canonicalize(path) else {
        return false;
    };
    if !lock_held(path) {
        return false; // free: take it with our own descriptor (a probe on the caller's would keep it after we exit)
    }
    let mut inherited = false;
    if let Ok(rd) = std::fs::read_dir("/proc/self/fd") {
        for fd in rd.flatten() {
            if std::fs::read_link(fd.path()).is_ok_and(|l| l == target)
                && let Ok(n) = fd.file_name().to_string_lossy().parse::<i32>()
            {
                inherited = true;
                // On a description that already holds the lock, flock() is a no-op and /proc/locks keeps the old
                // locker pid. If it names us afterwards, the holder let go in between and the probe took the lock
                // for the caller's descriptor: give it back.
                let before = lock_entries(path).0;
                if unsafe { libc::flock(n, libc::LOCK_EX | libc::LOCK_NB) } == 0 {
                    let me = Some(system::getpid() as i64);
                    if lock_entries(path).0 == me && before != me {
                        unsafe { libc::flock(n, libc::LOCK_UN) };
                        return false;
                    }
                    return true;
                }
            }
        }
    }
    if inherited {
        return false; // our copy of the caller's descriptor would block: someone else holds it
    }
    let holders: Vec<i64> = lock_holders(path)
        .iter()
        .filter_map(|h| h["pid"].as_i64())
        .collect();
    let mut pid = ppid(system::getpid() as i64);
    for _ in 0..64 {
        if pid <= 1 {
            return false;
        }
        if holders.contains(&pid) {
            return true;
        }
        pid = ppid(pid);
    }
    false
}

/// Take the GPU lock for this process's lifetime (the descriptor is close-on-exec, so the command does not inherit
/// it). Waits while someone else holds it. None when there is no lock to take (none configured, or the caller holds it).
pub fn acquire_gpu_lock(cfg: &Config) -> Option<std::fs::File> {
    let path = cfg.gpu_lock.as_ref()?;
    if held_by_caller(path) {
        eprintln!(
            "local-ai: GPU lock {} is held by this session already",
            path.display()
        );
        return None;
    }
    let f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .unwrap_or_else(|e| {
            crate::die(
                &format!("cannot open the GPU lock {}: {e}", path.display()),
                1,
            )
        });
    if unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
        return Some(f);
    }
    let who: Vec<String> = lock_holders(path)
        .iter()
        .map(|h| format!("pid {} ({})", h["pid"], text::show(&h["cmd"])))
        .collect();
    eprintln!(
        "local-ai: waiting for the GPU lock {} (held by {}) ...",
        path.display(),
        if who.is_empty() {
            "another process".to_string()
        } else {
            who.join(", ")
        }
    );
    let t0 = system::monotonic();
    loop {
        while unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX) } != 0 {
            if std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
                crate::die("flock on the GPU lock failed", 1);
            }
        }
        // A GPU job still running here let go of the lock because its own script takes it: it is that script's
        // turn, not ours. Give the lock back and queue again.
        let running: Vec<String> = crate::memory::run_scope_units()
            .into_iter()
            .filter(|u| text::truthy(&scope_extra(cfg, u, None)["gpu"]))
            .collect();
        if running.is_empty() {
            break;
        }
        unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_UN) };
        system::sleep(2.0);
    }
    eprintln!(
        "local-ai: got the GPU lock after {}",
        fmt_secs(system::monotonic() - t0)
    );
    Some(f)
}

// ---------- run scopes in status ----------

/// `1h02m`, `3m07s`, `42s`.
pub fn fmt_secs(s: f64) -> String {
    let s = s.max(0.0).round() as i64;
    if s >= 3600 {
        format!("{}h{:02}m", s / 3600, (s % 3600) / 60)
    } else if s >= 60 {
        format!("{}m{:02}s", s / 60, s % 60)
    } else {
        format!("{s}s")
    }
}

/// The name given with `run --name`: `local-ai-run-<name>.scope` (unnamed runs are `local-ai-run-<pid>-<6 hex>`).
pub fn run_name(unit: &str) -> Option<String> {
    let base = unit.strip_suffix(".scope")?.strip_prefix(RUN_PREFIX)?;
    let unnamed = regex::Regex::new(r"^\d+-[0-9a-f]{6}$").unwrap();
    if unnamed.is_match(base) {
        None
    } else {
        Some(base.to_string())
    }
}

pub fn valid_name(name: &str) -> bool {
    let re = regex::Regex::new(r"^[A-Za-z0-9_.-]{1,64}$").unwrap();
    let unnamed = regex::Regex::new(r"^\d+-[0-9a-f]{6}$").unwrap();
    re.is_match(name) && !unnamed.is_match(name)
}

fn cgroup_pids(cg: &str) -> Vec<i64> {
    let mut out = Vec::new();
    if cg.is_empty() || cg == "/" {
        return out; // a scope that just ended: never the whole tree
    }
    let root = PathBuf::from(format!("/sys/fs/cgroup{cg}"));
    let mut stack = vec![root];
    while let Some(d) = stack.pop() {
        if let Ok(s) = std::fs::read_to_string(d.join("cgroup.procs")) {
            out.extend(s.lines().filter_map(|l| l.trim().parse::<i64>().ok()));
        }
        if let Ok(rd) = std::fs::read_dir(&d) {
            stack.extend(rd.flatten().filter(|e| e.path().is_dir()).map(|e| e.path()));
        }
    }
    out.sort();
    out
}

fn vram_of(gpu: Option<&Value>, pids: &[i64]) -> Option<i64> {
    let procs = gpu?["processes"].as_array()?;
    Some(
        procs
            .iter()
            .filter(|p| pids.contains(&p["pid"].as_i64().unwrap_or(-1)))
            .map(|p| p["vram_mib"].as_i64().unwrap_or(0))
            .sum(),
    )
}

/// The fields a run scope adds to its `memory.runs` entry: name, whether it owns the GPU, PIDs, VRAM, elapsed.
pub fn scope_extra(cfg: &Config, unit: &str, gpu: Option<&Value>) -> Value {
    let out = system::run_stdout(
        &[
            "systemctl",
            "--user",
            "show",
            unit,
            "-p",
            "Conflicts",
            "-p",
            "ControlGroup",
            "-p",
            "ActiveEnterTimestampMonotonic",
        ],
        None,
    )
    .unwrap_or_default();
    let get = |k: &str| {
        out.lines()
            .find_map(|l| l.strip_prefix(&format!("{k}=")))
            .unwrap_or("")
            .to_string()
    };
    let conflicts = get("Conflicts");
    let owns_gpu = conflicts
        .split_whitespace()
        .any(|u| u == cfg.svc("llm").unit || u == cfg.svc("comfy").unit);
    let pids = cgroup_pids(&get("ControlGroup"));
    let since: f64 = get("ActiveEnterTimestampMonotonic").parse().unwrap_or(0.0);
    let elapsed = if since > 0.0 {
        json!(((system::monotonic() - since / 1e6) * 10.0).round() / 10.0)
    } else {
        Value::Null
    };
    json!({"name": run_name(unit), "gpu": owns_gpu, "pids": pids,
           "vram_mib": vram_of(gpu, &pids), "elapsed_s": elapsed})
}

// ---------- watchdog and peaks ----------

#[derive(Default, Clone)]
pub struct Peaks {
    pub vram_card_mib: Option<i64>,
    pub vram_job_mib: Option<i64>,
    pub ram_bytes: Option<i64>,
    pub mem_available_min: Option<i64>,
    pub swap_growth_max: i64,
    pub watchdog: Option<String>,
}

fn meminfo() -> (i64, i64) {
    let t = std::fs::read_to_string("/proc/meminfo").unwrap_or_default();
    let mut v = std::collections::HashMap::new();
    for l in t.lines() {
        if let Some((k, rest)) = l.split_once(':') {
            let n: i64 = rest
                .split_whitespace()
                .next()
                .and_then(|x| x.parse().ok())
                .unwrap_or(0);
            v.insert(k.to_string(), n * 1024);
        }
    }
    let g = |k: &str| v.get(k).copied().unwrap_or(0);
    (g("MemAvailable"), g("SwapTotal") - g("SwapFree"))
}

fn read_i64(p: &str) -> Option<i64> {
    std::fs::read_to_string(p).ok()?.trim().parse().ok()
}

pub struct Watch {
    /// The GPU lock held for the job; released when the job itself waits for it.
    lock: Arc<Mutex<Option<std::fs::File>>>,
    stop: Arc<AtomicBool>,
    peaks: Arc<Mutex<Peaks>>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl Watch {
    /// Sample until finished (memory every 0.2 s, nvidia-smi every second); stop the scope when the watchdog's limits
    /// are crossed.
    pub fn start(cfg: &Config, scope: String, pid: u32, lock: Option<std::fs::File>) -> Watch {
        let lock_path = cfg.gpu_lock.clone();
        let lock = Arc::new(Mutex::new(lock));
        let l2 = lock.clone();
        let stop = Arc::new(AtomicBool::new(false));
        let peaks = Arc::new(Mutex::new(Peaks::default()));
        let (min_avail, max_growth) = (cfg.watchdog_min_available_gb, cfg.watchdog_swap_growth_gb);
        let has_gpu = system::which("nvidia-smi").is_some();
        let (s2, p2) = (stop.clone(), peaks.clone());
        let handle = std::thread::spawn(move || {
            let (_, swap0) = meminfo();
            let cg_of = || -> Option<String> {
                let raw = std::fs::read_to_string(format!("/proc/{pid}/cgroup")).ok()?;
                raw.lines()
                    .find_map(|l| l.strip_prefix("0::"))
                    .map(String::from)
            };
            let mut cg: Option<String> = None;
            let mut fired = false;
            let mut tick = 0u64;
            while !s2.load(Ordering::SeqCst) {
                let in_scope = |c: &str| c.ends_with(&format!("/{scope}.scope"));
                if cg.as_deref().is_none_or(|c| !in_scope(c)) {
                    cg = cg_of();
                }
                let (avail, swap) = meminfo();
                let gpu = if has_gpu && tick.is_multiple_of(5) {
                    system::gpu_info_quiet()
                } else {
                    None
                };
                tick += 1;
                // the job's own processes, once systemd-run has moved into the scope (before that: the caller's)
                let pids = cg
                    .as_deref()
                    .filter(|c| in_scope(c))
                    .map(cgroup_pids)
                    .unwrap_or_default();
                // a job script that takes the GPU lock itself (exec 9>LOCK; flock 9) would wait for us forever
                if let Some(lp) = &lock_path
                    && l2.lock().unwrap().is_some()
                    && lock_entries(lp).1.iter().any(|w| pids.contains(w))
                {
                    l2.lock().unwrap().take();
                    eprintln!(
                        "local-ai: the job takes the GPU lock {} itself; released local-ai's hold on it",
                        lp.display()
                    );
                }
                {
                    let mut p = p2.lock().unwrap();
                    p.mem_available_min = Some(p.mem_available_min.map_or(avail, |m| m.min(avail)));
                    p.swap_growth_max = p.swap_growth_max.max(swap - swap0);
                    if let Some(g) = &gpu {
                        let card = g["vram_used_mib"].as_i64().unwrap_or(0);
                        p.vram_card_mib = Some(p.vram_card_mib.map_or(card, |m| m.max(card)));
                        if let Some(j) = vram_of(Some(g), &pids) {
                            p.vram_job_mib = Some(p.vram_job_mib.map_or(j, |m| m.max(j)));
                        }
                    }
                    if let Some(c) = cg.as_deref().filter(|c| in_scope(c)) {
                        let base = format!("/sys/fs/cgroup{c}");
                        let now = read_i64(&format!("{base}/memory.peak"))
                            .or_else(|| read_i64(&format!("{base}/memory.current")));
                        if let Some(n) = now {
                            p.ram_bytes = Some(p.ram_bytes.map_or(n, |m| m.max(n)));
                        }
                    }
                    if !fired {
                        let why = if min_avail > 0.0 && (avail as f64) < min_avail * GIB {
                            Some(format!(
                                "MemAvailable {:.1} GiB < watchdog_min_available_gb = {}",
                                avail as f64 / GIB,
                                text::fmt_g(min_avail)
                            ))
                        } else if max_growth > 0.0 && ((swap - swap0) as f64) > max_growth * GIB {
                            Some(format!(
                                "swap grew {:.1} GiB > watchdog_swap_growth_gb = {}",
                                (swap - swap0) as f64 / GIB,
                                text::fmt_g(max_growth)
                            ))
                        } else {
                            None
                        };
                        if let Some(w) = why {
                            fired = true;
                            eprintln!("local-ai: watchdog: {w}; stopping {scope}");
                            p.watchdog = Some(w);
                            let sc = format!("{scope}.scope");
                            std::thread::spawn(move || {
                                system::run_stdout(
                                    &["systemctl", "--user", "kill", "--signal=SIGTERM", &sc],
                                    None,
                                );
                                std::thread::sleep(std::time::Duration::from_secs(10));
                                system::run_stdout(
                                    &["systemctl", "--user", "kill", "--signal=SIGKILL", &sc],
                                    None,
                                );
                            });
                        }
                    }
                }
                for _ in 0..4 {
                    if s2.load(Ordering::SeqCst) {
                        break;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(50));
                }
            }
        });
        Watch {
            lock,
            stop,
            peaks,
            handle: Some(handle),
        }
    }

    pub fn finish(mut self) -> Peaks {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
        self.lock.lock().unwrap().take(); // the job is over: release the GPU lock
        self.peaks.lock().unwrap().clone()
    }
}

/// The line `run` prints when the command ends.
pub fn summary(prog: &str, code: i32, elapsed: f64, p: &Peaks) -> String {
    let mut parts = vec![format!(
        "{prog} ended (exit {code}) after {}",
        fmt_secs(elapsed)
    )];
    if let Some(v) = p.vram_card_mib {
        let job = p
            .vram_job_mib
            .map(|j| format!(", this job {j} MiB"))
            .unwrap_or_default();
        parts.push(format!("peak VRAM {v} MiB on the card{job}"));
    }
    if let Some(r) = p.ram_bytes {
        parts.push(format!("peak RAM {:.1} GiB", r as f64 / GIB));
    }
    if let Some(m) = p.mem_available_min {
        parts.push(format!("lowest MemAvailable {:.1} GiB", m as f64 / GIB));
    }
    parts.push(format!("swap {:+.1} GiB", p.swap_growth_max as f64 / GIB));
    format!("local-ai: {}", parts.join(" · "))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_durations() {
        assert_eq!(run_name("local-ai-run-1234-0a1b2c.scope"), None);
        assert_eq!(
            run_name("local-ai-run-kandinsky.scope").as_deref(),
            Some("kandinsky")
        );
        assert!(valid_name("dwd-r2.turbo_1"));
        assert!(!valid_name("a b"));
        assert!(!valid_name("12-abcdef"));
        assert!(!valid_name(""));
        assert_eq!(fmt_secs(42.4), "42s");
        assert_eq!(fmt_secs(187.0), "3m07s");
        assert_eq!(fmt_secs(3720.0), "1h02m");
    }

    #[test]
    fn summary_line() {
        let p = Peaks {
            vram_card_mib: Some(13754),
            vram_job_mib: Some(12100),
            ram_bytes: Some(25 * 1073741824),
            mem_available_min: Some(30 * 1073741824),
            swap_growth_max: 0,
            watchdog: None,
        };
        assert_eq!(
            summary("sr.py", 0, 83.0, &p),
            "local-ai: sr.py ended (exit 0) after 1m23s · peak VRAM 13754 MiB on the card, this job 12100 MiB · \
             peak RAM 25.0 GiB · lowest MemAvailable 30.0 GiB · swap +0.0 GiB"
        );
    }

    #[test]
    fn an_empty_control_group_is_no_processes() {
        assert!(cgroup_pids("").is_empty());
        assert!(cgroup_pids("/").is_empty());
    }

    #[test]
    fn parent_pid_survives_odd_process_names() {
        assert_eq!(ppid(system::getpid() as i64), unsafe { libc::getppid() }
            as i64);
    }
}
