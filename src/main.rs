//! local-ai: lifecycle of local AI services that share one GPU (llama.cpp router, ComfyUI, Firecrawl).
//! Run `local-ai help` for usage. Config: ~/.config/local-ai/config.toml (or $LOCAL_AI_CONFIG); see
//! config.example.toml. https://github.com/ohernandezdev/local-ai

mod cli;
mod config;
mod http;
mod memory;
mod monitor;
mod paths;
mod system;
mod text;

use std::io::Write;
use std::sync::atomic::{AtomicI32, Ordering};

/// Exit code on SIGINT: 130, or 0 while `monitor --watch` streams (an interrupted stream is a normal end).
pub static SIGINT_EXIT: AtomicI32 = AtomicI32::new(130);
/// When set (the TUI), SIGINT only raises a flag so the terminal can be restored first.
pub static SIGINT_DEFER: AtomicI32 = AtomicI32::new(0);
pub static SIGINT_SEEN: AtomicI32 = AtomicI32::new(0);
/// The `journalctl -f` child of the monitor, stopped on exit.
pub static JOURNAL_PID: AtomicI32 = AtomicI32::new(0);

/// Flush stdout and exit.
pub fn exit(code: i32) -> ! {
    let _ = std::io::stdout().flush();
    let pid = JOURNAL_PID.load(Ordering::SeqCst);
    if pid > 0 {
        unsafe { libc::kill(pid, libc::SIGTERM) };
    }
    std::process::exit(code)
}

/// `local-ai: <msg>` on stderr and exit with `code`.
pub fn die(msg: &str, code: i32) -> ! {
    let _ = std::io::stdout().flush();
    eprintln!("local-ai: {msg}");
    exit(code)
}

/// An unexpected error (a missing program, unparsable output): `<Class>: <message>` on stderr, exit 1.
pub fn crash(class: &str, msg: &str) -> ! {
    let _ = std::io::stdout().flush();
    eprintln!("{class}: {msg}");
    exit(1)
}

extern "C" fn on_sigint(_: libc::c_int) {
    if SIGINT_DEFER.load(Ordering::SeqCst) != 0 {
        SIGINT_SEEN.store(1, Ordering::SeqCst);
        return;
    }
    let pid = JOURNAL_PID.load(Ordering::SeqCst);
    if pid > 0 {
        unsafe { libc::kill(pid, libc::SIGTERM) };
    }
    unsafe { libc::_exit(SIGINT_EXIT.load(Ordering::SeqCst)) };
}

/// Ctrl-C exits 130. A SIGINT that was ignored when we started (a background job of a script) stays ignored.
fn setup_sigint() {
    unsafe {
        let mut old: libc::sigaction = std::mem::zeroed();
        libc::sigaction(libc::SIGINT, std::ptr::null(), &mut old);
        if old.sa_sigaction == libc::SIG_IGN {
            return;
        }
        let mut sa: libc::sigaction = std::mem::zeroed();
        sa.sa_sigaction = on_sigint as *const () as usize;
        libc::sigemptyset(&mut sa.sa_mask);
        sa.sa_flags = libc::SA_RESTART;
        libc::sigaction(libc::SIGINT, &sa, std::ptr::null_mut());
    }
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
