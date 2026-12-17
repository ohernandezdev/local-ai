//! local-ai: lifecycle of local AI services that share one GPU (llama.cpp router, ComfyUI, Firecrawl).
//! Run `local-ai help` for usage. Config: ~/.config/local-ai/config.toml (or $LOCAL_AI_CONFIG); see
//! config.example.toml. https://github.com/ohernandezdev/local-ai

mod cli;
mod comfy;
mod config;
mod http;
mod job;
mod memory;
mod monitor;
mod out;
mod paths;
mod system;
mod text;

use std::sync::atomic::{AtomicI32, Ordering};

/// Exit code on SIGINT: 130, or 0 while `monitor --watch` streams (an interrupted stream is a normal end).
pub static SIGINT_EXIT: AtomicI32 = AtomicI32::new(130);
/// When set (the TUI), SIGINT only raises a flag so the terminal can be restored first.
pub static SIGINT_DEFER: AtomicI32 = AtomicI32::new(0);
pub static SIGINT_SEEN: AtomicI32 = AtomicI32::new(0);
/// The `journalctl -f` child of the monitor, stopped on exit.
pub static JOURNAL_PID: AtomicI32 = AtomicI32::new(0);

/// Flush stdout (exit 120 if the reader is gone) and exit.
pub fn exit(code: i32) -> ! {
    out::flush_at_exit();
    let pid = JOURNAL_PID.load(Ordering::SeqCst);
    if pid > 0 {
        unsafe { libc::kill(pid, libc::SIGTERM) };
    }
    std::process::exit(code)
}

/// `local-ai: <msg>` on stderr and exit with `code`.
pub fn die(msg: &str, code: i32) -> ! {
    eprintln!("local-ai: {msg}");
    exit(code)
}

/// An unexpected error (a missing program, unparsable output): `<Class>: <message>` on stderr, exit 1.
pub fn crash(class: &str, msg: &str) -> ! {
    eprintln!("{class}: {msg}");
    exit(1)
}

/// Ctrl-C exits 130 (0 while `monitor --watch` streams), after writing what stdout still holds. SIGINT is
/// taken by a thread (sigwait) so that exit runs in normal context. A SIGINT that was ignored when we started (a
/// background job of a script) stays ignored. Children start with an empty signal mask (std resets it).
fn setup_sigint() {
    unsafe {
        let mut old: libc::sigaction = std::mem::zeroed();
        libc::sigaction(libc::SIGINT, std::ptr::null(), &mut old);
        if old.sa_sigaction == libc::SIG_IGN {
            return;
        }
        let mut set: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut set);
        libc::sigaddset(&mut set, libc::SIGINT);
        libc::pthread_sigmask(libc::SIG_BLOCK, &set, std::ptr::null_mut());
    }
    std::thread::spawn(|| {
        loop {
            let mut sig: libc::c_int = 0;
            let rc = unsafe {
                let mut set: libc::sigset_t = std::mem::zeroed();
                libc::sigemptyset(&mut set);
                libc::sigaddset(&mut set, libc::SIGINT);
                libc::sigwait(&set, &mut sig)
            };
            if rc != 0 {
                continue;
            }
            if SIGINT_DEFER.load(Ordering::SeqCst) != 0 {
                SIGINT_SEEN.store(1, Ordering::SeqCst);
                continue;
            }
            exit(SIGINT_EXIT.load(Ordering::SeqCst));
        }
    });
}

fn main() {
    let argv: Vec<String> = std::env::args_os()
        .skip(1)
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    // Hidden: install.sh reads values from a config file it names, before any config is loaded or validated.
    if argv.first().map(String::as_str) == Some("__read-config") {
        exit(config::read_config_value(&argv[1..]));
    }
    setup_sigint();
    let cfg = config::load();
    let code = cli::main(&cfg, &argv);
    exit(code)
}
