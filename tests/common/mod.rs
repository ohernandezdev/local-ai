//! Shared helpers for the integration tests: the binary under test, throwaway directories, and helper processes.
//!
//! A helper process is this test binary started again with `LOCAL_AI_TEST_HELPER` set: libtest runs only the ignored
//! `helper_entry` test, which does what the variable says (listen on a port, hold memory, sleep). Started through a
//! symlink named `llama-server`, its /proc/<pid>/cmdline and comm carry that name, which is how the CLI recognises
//! the processes it may stop.
#![allow(dead_code)]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

pub const GIB: u64 = 1 << 30;

pub fn bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_local-ai"))
}

/// A directory removed when dropped.
pub struct Tmp(pub PathBuf);

impl Tmp {
    pub fn new(prefix: &str) -> Tmp {
        let base = std::env::temp_dir();
        for i in 0.. {
            let p = base.join(format!("{prefix}{}-{i}", std::process::id()));
            if std::fs::create_dir(&p).is_ok() {
                return Tmp(p);
            }
        }
        unreachable!()
    }

    pub fn path(&self) -> &Path {
        &self.0
    }

    pub fn join(&self, p: &str) -> PathBuf {
        self.0.join(p)
    }

    pub fn write(&self, rel: &str, text: &str) -> PathBuf {
        let p = self.join(rel);
        if let Some(d) = p.parent() {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(&p, text).unwrap();
        p
    }
}

impl Drop for Tmp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub struct Out {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

impl Out {
    pub fn all(&self) -> String {
        format!("{}{}", self.stdout, self.stderr)
    }
}

pub fn status_code(o: &std::process::ExitStatus) -> i32 {
    use std::os::unix::process::ExitStatusExt;
    o.code().unwrap_or_else(|| 128 + o.signal().unwrap_or(0))
}

fn out(o: Output) -> Out {
    Out {
        code: status_code(&o.status),
        stdout: String::from_utf8_lossy(&o.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&o.stderr).into_owned(),
    }
}

/// Run the CLI with `LOCAL_AI_CONFIG=config` (and extra environment).
pub fn cli(config: &Path, args: &[&str], env: &[(&str, &str)]) -> Out {
    let mut c = Command::new(bin());
    c.args(args)
        .env("LOCAL_AI_CONFIG", config)
        .stdin(Stdio::null());
    for (k, v) in env {
        c.env(k, v);
    }
    out(c.output().unwrap())
}

pub fn sh(script: &str, env: &[(&str, &str)]) -> Out {
    let mut c = Command::new("bash");
    c.args(["-c", script]).stdin(Stdio::null());
    for (k, v) in env {
        c.env(k, v);
    }
    out(c.output().unwrap())
}

pub fn which(name: &str) -> Option<PathBuf> {
    std::env::var("PATH")
        .ok()?
        .split(':')
        .map(|d| Path::new(d).join(name))
        .find(|p| p.is_file())
}

/// The command line that starts this test binary as a helper (argv after the program).
pub fn helper_args() -> Vec<String> {
    [
        "helper_entry",
        "--exact",
        "--ignored",
        "--nocapture",
        "--test-threads=1",
        "-q",
    ]
    .map(String::from)
    .to_vec()
}

pub fn test_exe() -> PathBuf {
    std::env::current_exe().unwrap()
}

/// What a helper process does, from `LOCAL_AI_TEST_HELPER`: `listen:<port>`, `hog:<GiB>:<seconds>` or `sleep:<s>`.
pub fn helper_main() {
    let Ok(what) = std::env::var("LOCAL_AI_TEST_HELPER") else {
        return;
    };
    let parts: Vec<&str> = what.split(':').collect();
    match parts[0] {
        "listen" => {
            let l = TcpListener::bind(("127.0.0.1", parts[1].parse::<u16>().unwrap())).unwrap();
            for s in l.incoming().flatten() {
                let mut s = s;
                let _ = s.write_all(b"HTTP/1.0 200 OK\r\nContent-Length: 2\r\n\r\nok");
            }
        }
        "hog" => {
            let cg = std::fs::read_to_string("/proc/self/cgroup").unwrap();
            println!("{}", cg.trim());
            let path = cg.trim().split_once("::").map(|x| x.1).unwrap_or("");
            let max = std::fs::read_to_string(format!("/sys/fs/cgroup{path}/memory.max"))
                .unwrap_or_default();
            println!("memory.max {}", max.trim());
            println!(
                "oom_score_adj {}",
                std::fs::read_to_string("/proc/self/oom_score_adj")
                    .unwrap()
                    .trim()
            );
            let gib: f64 = parts[1].parse().unwrap();
            let mut chunks: Vec<Vec<u8>> = Vec::new();
            for _ in 0..(gib * 16.0) as usize {
                let mut v = vec![0u8; 64 << 20];
                for i in (0..v.len()).step_by(4096) {
                    v[i] = 1; // touch every page
                }
                chunks.push(v);
            }
            println!("allocated {} GiB", parts[1]);
            std::io::stdout().flush().unwrap();
            std::thread::sleep(Duration::from_secs_f64(parts[2].parse().unwrap()));
            drop(chunks);
        }
        "sleep" => std::thread::sleep(Duration::from_secs_f64(parts[1].parse().unwrap())),
        other => panic!("unknown helper {other}"),
    }
    std::process::exit(0);
}

/// A helper started through `argv0` (a symlink to this test binary when it is a bare name such as `llama-server`).
pub fn spawn_helper(what: &str, dir: &Path, argv0: Option<&str>, new_session: bool) -> Child {
    use std::os::unix::process::CommandExt;
    let exe = match argv0 {
        Some(name) => {
            let link = dir.join(name);
            if !link.exists() {
                std::os::unix::fs::symlink(test_exe(), &link).unwrap();
            }
            link
        }
        None => test_exe(),
    };
    let mut c = Command::new(exe);
    c.args(helper_args())
        .env("LOCAL_AI_TEST_HELPER", what)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if new_session {
        c.process_group(0);
    }
    c.spawn().unwrap()
}

/// A child that is killed when dropped, so a failing test leaves nothing behind.
pub struct Guard(pub Child);

impl Drop for Guard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

pub fn wait_port(port: u16) {
    let t0 = Instant::now();
    while t0.elapsed() < Duration::from_secs(10) {
        if TcpStream::connect(("127.0.0.1", port)).is_ok() {
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    panic!("nothing listens on {port}");
}

pub fn kill(child: &mut Child) {
    let _ = child.kill();
    let _ = child.wait();
}

/// Lines a child prints until one starts with `prefix` (or it ends).
pub fn read_until(child: &mut Child, prefix: &str) -> Vec<String> {
    let mut lines = Vec::new();
    let out = child.stdout.as_mut().unwrap();
    let mut r = BufReader::new(out);
    let mut line = String::new();
    while r.read_line(&mut line).unwrap_or(0) > 0 {
        let done = line.starts_with(prefix);
        lines.push(line.trim_end().to_string());
        line.clear();
        if done {
            break;
        }
    }
    lines
}

pub fn read_all(r: &mut impl Read) -> String {
    let mut s = String::new();
    let _ = r.read_to_string(&mut s);
    s
}

pub fn json(s: &str) -> serde_json::Value {
    serde_json::from_str(s).unwrap_or_else(|e| panic!("not JSON ({e}): {s}"))
}
