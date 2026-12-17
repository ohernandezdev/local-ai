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

/// The flock() entries of a file in /proc/locks: whether someone holds it, and the pids waiting for it.
/// Lines look like "100: FLOCK  ADVISORY  WRITE 4242 103:07:5261 0 EOF"; waiters "100: -> FLOCK ...". Matched by
/// device and inode; on btrfs by inode alone, since /proc/locks prints the superblock's device there, which is not
/// stat's st_dev for a subvolume.
fn lock_entries(path: &Path) -> (bool, Vec<i64>) {
    let (held, waiters, btrfs) = lock_scan(path);
    // on btrfs the inode alone could be another file's: a holder must be visible too
    if held && btrfs && lock_holders(path).is_empty() {
        return (false, waiters);
    }
    (held, waiters)
}

/// The pids waiting for the lock (no holder check: cheap enough to call every 0.2 s).
fn lock_waiters(path: &Path) -> Vec<i64> {
    lock_scan(path).1
}

fn lock_scan(path: &Path) -> (bool, Vec<i64>, bool) {
    use std::os::unix::fs::MetadataExt;
    let Ok(m) = std::fs::metadata(path) else {
        return (false, vec![], false);
    };
    let ino = m.ino().to_string();
    let dev = format!("{:02x}:{:02x}", libc::major(m.dev()), libc::minor(m.dev()));
    let btrfs = {
        let c = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).unwrap_or_default();
        let mut st: libc::statfs = unsafe { std::mem::zeroed() };
        let ok = unsafe { libc::statfs(c.as_ptr(), &mut st) } == 0;
        ok && st.f_type as i64 == 0x9123683E
    };
    let (mut held, mut waiters) = (false, Vec::new());
    for l in std::fs::read_to_string("/proc/locks")
        .unwrap_or_default()
        .lines()
    {
        let f: Vec<&str> = l.split_whitespace().collect();
        let waiting = f.get(1) == Some(&"->");
        let f = if waiting { &f[1..] } else { &f[..] };
        let Some((d, i)) = f.get(5).and_then(|x| x.rsplit_once(':')) else {
            continue;
        };
        if f.get(1) != Some(&"FLOCK") || i != ino || (!btrfs && d != dev) {
            continue;
        }
        if waiting {
            waiters.extend(f.get(4).and_then(|p| p.parse::<i64>().ok()));
        } else {
            held = true;
        }
    }
    (held, waiters, btrfs)
}

/// True when the file is flock()ed by anyone.
pub fn lock_held(path: &Path) -> bool {
    lock_entries(path).0
}

/// The descriptors of `pid` open on `target`, each with whether its open file description holds a flock():
/// /proc/<pid>/fdinfo/<fd> has a "lock:" line for a lock that description holds (a waiter's says "->").
fn fds_on(pid: &str, target: &Path) -> Vec<(i32, bool)> {
    let Ok(rd) = std::fs::read_dir(format!("/proc/{pid}/fd")) else {
        return vec![];
    };
    rd.flatten()
        .filter(|fd| std::fs::read_link(fd.path()).is_ok_and(|l| l == target))
        .filter_map(|fd| {
            let n: i32 = fd.file_name().to_string_lossy().parse().ok()?;
            let info =
                std::fs::read_to_string(format!("/proc/{pid}/fdinfo/{n}")).unwrap_or_default();
            let holds = info
                .lines()
                .any(|l| l.starts_with("lock:") && l.contains("FLOCK") && !l.contains("->"));
            Some((n, holds))
        })
        .collect()
}

fn holds(pid: &str, target: &Path) -> bool {
    fds_on(pid, target).iter().any(|(_, h)| *h)
}

/// Who holds the lock: the processes whose descriptor holds it (from fdinfo, so a script that only opened the file
/// or waits in `flock 9` is not one), keeping only the top of each tree (a shell, not every child that inherited
/// its descriptor). Empty when the holder is not visible (another user).
pub fn lock_holders(path: &Path) -> Vec<Value> {
    let Ok(target) = std::fs::canonicalize(path) else {
        return vec![];
    };
    let mut pids: Vec<i64> = Vec::new();
    if let Ok(rd) = std::fs::read_dir("/proc") {
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if let Ok(pid) = name.parse::<i64>()
                && holds(&name, &target)
            {
                pids.push(pid);
            }
        }
    }
    pids.iter()
        .filter(|p| !pids.contains(&ppid(**p)))
        .map(|p| {
            let argv = system::proc_argv(&p.to_string()).unwrap_or_default();
            json!({"pid": p, "cmd": text::head(&argv.join(" "), 120)})
        })
        .collect()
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
    let (held, waiters) = lock_entries(path);
    json!({"path": path.display().to_string(), "held": held,
           "holders": if held { lock_holders(path) } else { vec![] }, "waiting": waiters.len()})
}

/// True when the caller already holds the lock: a script that ran `exec 9>LOCK; flock 9` (or a harness that took it
/// and started us with close_fds) and then calls `local-ai run --gpu`. This process or an ancestor must have a
/// descriptor whose open file description holds the lock; merely having the file open does not count.
pub fn held_by_caller(path: &Path) -> bool {
    let Ok(target) = std::fs::canonicalize(path) else {
        return false;
    };
    let mut pid = system::getpid() as i64;
    for _ in 0..64 {
        if pid <= 1 {
            return false;
        }
        if holds(&pid.to_string(), &target) {
            return true;
        }
        pid = ppid(pid);
    }
    false
}

/// Take the GPU lock for this process's lifetime (the descriptor is close-on-exec, so the command does not inherit
/// it). Waits while someone else holds it. None when there is no lock to take (none configured, or the caller holds it).
pub fn acquire_gpu_lock(cfg: &Config) -> Option<(std::fs::File, PathBuf)> {
    // Without a [gpu] lock, or when the caller holds it already, GPU jobs still queue on an internal lock of this
    // setup, so two of them never pass the "no GPU job running" check at the same time.
    let internal = || {
        let rt = std::env::var("XDG_RUNTIME_DIR")
            .unwrap_or_else(|_| format!("/run/user/{}", system::getuid()));
        PathBuf::from(format!(
            "{rt}/local-ai-gpu-{}-{}.lock",
            cfg.svc("llm").port,
            cfg.svc("comfy").port
        ))
    };
    let path = match cfg.gpu_lock.as_ref() {
        Some(p) if held_by_caller(p) => {
            eprintln!(
                "local-ai: GPU lock {} is held by this session already",
                p.display()
            );
            internal()
        }
        Some(p) => p.clone(),
        None => internal(),
    };
    let path = &path;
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
    let t0 = system::monotonic();
    let mut waited = false;
    loop {
        if unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            if !waited {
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
                waited = true;
            }
            while unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX) } != 0 {
                if std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
                    crate::die("flock on the GPU lock failed", 1);
                }
            }
        }
        // A GPU job still running without the lock (its script took it and let go, or its local-ai was killed):
        // the GPU is still in use. Give the lock back and queue again.
        let running = other_gpu_jobs(cfg);
        if running.is_empty() {
            break;
        }
        unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_UN) };
        if !waited {
            eprintln!(
                "local-ai: waiting for GPU job {} to end ...",
                running.join(", ")
            );
            waited = true;
        }
        system::sleep(2.0);
    }
    if waited {
        eprintln!(
            "local-ai: got the GPU lock after {}",
            fmt_secs(system::monotonic() - t0)
        );
    }
    Some((f, path.clone()))
}

// ---------- run scopes in status ----------

/// Description prefix of a `local-ai run` scope.
pub const RUN_DESC: &str = "local-ai run: ";

/// Description prefix of a GPU job: it names the service ports it shares the GPU with, so a GPU job belongs to the
/// config (machine setup) that started it, and a test config with its own ports never sees the real jobs.
pub fn gpu_desc(cfg: &Config) -> String {
    format!(
        "local-ai run --gpu {}/{}: ",
        cfg.svc("llm").port,
        cfg.svc("comfy").port
    )
}

/// Description prefix of a ComfyUI job (`run --comfy`): a GPU job whose engine is the managed ComfyUI service.
pub fn comfy_desc(cfg: &Config) -> String {
    format!(
        "local-ai run --gpu --comfy {}/{}: ",
        cfg.svc("llm").port,
        cfg.svc("comfy").port
    )
}

/// The control group of a unit (`/user.slice/.../local-ai-comfy.service`), None when it has none (not running).
pub fn unit_cgroup(unit: &str) -> Option<String> {
    let out = system::run_stdout(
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
    let cg = text::strip(&out).to_string();
    (!cg.is_empty() && cg != "/").then_some(cg)
}

/// The command part of a run scope's description.
pub fn desc_command(d: &str) -> &str {
    if d.starts_with("local-ai run") {
        d.split_once(": ").map(|x| x.1).unwrap_or(d)
    } else {
        d
    }
}

/// The `local-ai run` scope this process runs in, if any.
pub fn own_scope() -> Option<String> {
    let raw = std::fs::read_to_string("/proc/self/cgroup").ok()?;
    let path = raw.lines().find_map(|l| l.strip_prefix("0::"))?;
    let unit = path.rsplit('/').next()?;
    (unit.starts_with(RUN_PREFIX) && unit.ends_with(".scope")).then(|| unit.to_string())
}

/// GPU jobs of this config running now, the caller's own job left out.
pub fn other_gpu_jobs(cfg: &Config) -> Vec<String> {
    let own = own_scope();
    crate::memory::run_scope_units()
        .into_iter()
        .filter(|u| Some(u) != own.as_ref() && text::truthy(&scope_extra(cfg, u, None)["gpu"]))
        .collect()
}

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
    let re = regex::Regex::new(r"^[A-Za-z0-9_.][A-Za-z0-9_.-]{0,63}$").unwrap();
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
            "ControlGroup",
            "-p",
            "ActiveEnterTimestampMonotonic",
            "-p",
            "Description",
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
    let desc = get("Description");
    let comfy = desc.starts_with(&comfy_desc(cfg));
    let owns_gpu = comfy || desc.starts_with(&gpu_desc(cfg));
    let pids = cgroup_pids(&get("ControlGroup"));
    // a ComfyUI job's VRAM is ComfyUI's: the job's command is only its client
    let engine_pids = if comfy {
        unit_cgroup(cfg.svc("comfy").unit_arg())
            .map(|cg| cgroup_pids(&cg))
            .unwrap_or_default()
    } else {
        vec![]
    };
    let all: Vec<i64> = pids.iter().chain(engine_pids.iter()).copied().collect();
    let since: f64 = get("ActiveEnterTimestampMonotonic").parse().unwrap_or(0.0);
    let elapsed = if since > 0.0 {
        json!(((system::monotonic() - since / 1e6) * 10.0).round() / 10.0)
    } else {
        Value::Null
    };
    let mut v = json!({"name": run_name(unit), "gpu": owns_gpu, "pids": pids,
           "vram_mib": vram_of(gpu, &all), "elapsed_s": elapsed});
    if comfy {
        v["comfy"] = json!(true);
        v["comfy_pids"] = json!(engine_pids);
    }
    v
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
    /// The command was seen inside its scope: this run created the scope (and may stop it).
    pub in_scope: bool,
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
    /// `watchdog`: stop the command past the [run] limits (GPU jobs and `--watchdog`). `sample_gpu`: nvidia-smi every
    /// second for the VRAM peaks (GPU jobs, `--stats`): a plain run such as a benchmark is not disturbed by it.
    pub fn start(
        cfg: &Config,
        scope: String,
        pid: u32,
        lock: Option<(std::fs::File, PathBuf)>,
        watchdog: bool,
        sample_gpu: bool,
        engine: Option<(String, String)>,
    ) -> Watch {
        let lock_path = lock.as_ref().map(|(_, p)| p.clone());
        let lock = Arc::new(Mutex::new(lock.map(|(f, _)| f)));
        let l2 = lock.clone();
        let stop = Arc::new(AtomicBool::new(false));
        let peaks = Arc::new(Mutex::new(Peaks::default()));
        let (min_avail, max_growth) = if watchdog {
            (cfg.watchdog_min_available_gb, cfg.watchdog_swap_growth_gb)
        } else {
            (0.0, 0.0)
        };
        let has_gpu = sample_gpu && system::which("nvidia-smi").is_some();
        let (s2, p2) = (stop.clone(), peaks.clone());
        // nvidia-smi on its own thread: a slow call (up to 5 s under load) must not delay the memory checks
        let job_pids: Arc<Mutex<Vec<i64>>> = Arc::new(Mutex::new(vec![]));
        if has_gpu {
            let (s3, p3, j3) = (stop.clone(), peaks.clone(), job_pids.clone());
            std::thread::spawn(move || {
                while !s3.load(Ordering::SeqCst) {
                    if let Some(g) = system::gpu_info_quiet() {
                        let pids = j3.lock().unwrap().clone();
                        let mut p = p3.lock().unwrap();
                        let card = g["vram_used_mib"].as_i64().unwrap_or(0);
                        p.vram_card_mib = Some(p.vram_card_mib.map_or(card, |m| m.max(card)));
                        if let Some(j) = vram_of(Some(&g), &pids) {
                            p.vram_job_mib = Some(p.vram_job_mib.map_or(j, |m| m.max(j)));
                        }
                    }
                    for _ in 0..10 {
                        if s3.load(Ordering::SeqCst) {
                            break;
                        }
                        std::thread::sleep(std::time::Duration::from_millis(100));
                    }
                }
            });
        }
        let handle = std::thread::spawn(move || {
            let (avail0, swap0) = meminfo();
            // started below the line already (run --force, or a low min_available_gb): that check would only kill
            // the command at once, so it is off for this run
            let min_avail = if min_avail > 0.0 && (avail0 as f64) < min_avail * GIB {
                eprintln!(
                    "local-ai: watchdog: MemAvailable is {:.1} GiB at start, below watchdog_min_available_gb = {}; \
                     {}",
                    avail0 as f64 / GIB,
                    text::fmt_g(min_avail),
                    if max_growth > 0.0 {
                        "only the swap check is on for this run"
                    } else {
                        "the watchdog is off for this run"
                    }
                );
                0.0
            } else {
                min_avail
            };
            let cg_of = || -> Option<String> {
                let raw = std::fs::read_to_string(format!("/proc/{pid}/cgroup")).ok()?;
                raw.lines()
                    .find_map(|l| l.strip_prefix("0::"))
                    .map(String::from)
            };
            let mut cg: Option<String> = None;
            let mut fired = false;
            while !s2.load(Ordering::SeqCst) {
                let in_scope = |c: &str| c.ends_with(&format!("/{scope}.scope"));
                if cg.as_deref().is_none_or(|c| !in_scope(c)) {
                    cg = cg_of();
                }
                let (avail, swap) = meminfo();
                // the job's own processes, once systemd-run has moved into the scope (before that: the caller's)
                let pids = cg
                    .as_deref()
                    .filter(|c| in_scope(c))
                    .map(cgroup_pids)
                    .unwrap_or_default();
                // a ComfyUI job: ComfyUI's processes hold its VRAM and RAM
                let engine_pids = engine
                    .as_ref()
                    .map(|(_, ecg)| cgroup_pids(ecg))
                    .unwrap_or_default();
                *job_pids.lock().unwrap() =
                    pids.iter().chain(engine_pids.iter()).copied().collect();
                // a job script that takes the GPU lock itself (exec 9>LOCK; flock 9) would wait for us forever
                if let Some(lp) = &lock_path
                    && l2.lock().unwrap().is_some()
                    && lock_waiters(lp).iter().any(|w| pids.contains(w))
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
                    if let Some(c) = cg.as_deref().filter(|c| in_scope(c)) {
                        p.in_scope = true;
                        let base = format!("/sys/fs/cgroup{c}");
                        let now = match &engine {
                            // the client's and ComfyUI's memory now (ComfyUI's memory.peak predates the job)
                            Some((_, ecg)) => {
                                read_i64(&format!("{base}/memory.current")).map(|n| {
                                    n + read_i64(&format!("/sys/fs/cgroup{ecg}/memory.current"))
                                        .unwrap_or(0)
                                })
                            }
                            None => read_i64(&format!("{base}/memory.peak"))
                                .or_else(|| read_i64(&format!("{base}/memory.current"))),
                        };
                        if let Some(n) = now {
                            p.ram_bytes = Some(p.ram_bytes.map_or(n, |m| m.max(n)));
                        }
                    }
                    // only once the job is in its scope: before that, `systemctl kill` has nothing to stop
                    if !fired && cg.as_deref().is_some_and(in_scope) {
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
                        // a command that already ended on its own is not the watchdog's
                        let why = why.filter(|_| {
                            !s2.load(Ordering::SeqCst)
                                && Path::new(&format!("/proc/{pid}")).exists()
                        });
                        if let Some(w) = why {
                            fired = true;
                            eprintln!("local-ai: watchdog: {w}; stopping {scope}");
                            p.watchdog = Some(w);
                            let sc = format!("{scope}.scope");
                            if let Some((eunit, _)) = &engine {
                                // the memory is ComfyUI's: it goes too
                                eprintln!(
                                    "local-ai: watchdog: stopping {eunit} (the job's ComfyUI)"
                                );
                                let eunit = eunit.clone();
                                std::thread::spawn(move || {
                                    system::run_stdout(
                                        &["systemctl", "--user", "stop", &eunit],
                                        None,
                                    );
                                });
                            }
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

    /// Stop sampling. The GPU lock comes back to the caller, to be dropped once the job's scope is gone.
    pub fn finish(mut self) -> (Peaks, Option<std::fs::File>) {
        self.stop.store(true, Ordering::SeqCst);
        // a sample in flight may be waiting on nvidia-smi (up to 5 s): give it a second, not the GPU lock's time
        if let Some(h) = self.handle.take() {
            let t0 = system::monotonic();
            while !h.is_finished() && system::monotonic() - t0 < 1.0 {
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            if h.is_finished() {
                let _ = h.join();
            }
        }
        let lock = self.lock.lock().unwrap().take();
        (self.peaks.lock().unwrap().clone(), lock)
    }
}

/// The line `run` prints when the command ends.
pub fn summary(prog: &str, code: i32, elapsed: f64, p: &Peaks) -> String {
    let mut parts = vec![format!(
        "{prog} {} (exit {code}) after {}",
        match &p.watchdog {
            Some(w) => format!("stopped by the watchdog: {w}"),
            None => "ended".to_string(),
        },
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
            in_scope: true,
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
