//! stdout the way the CLI has always written it: line by line on a terminal; on a pipe or file, in 8 KiB blocks
//! written when the block fills or at exit. So with `2>&1 | ...` an error line comes before the progress lines
//! that preceded it, as it always has. A reader that went away makes the exit status 120 with the usual note on
//! stderr.

use std::io::{IsTerminal, Write};
use std::sync::Mutex;
use std::sync::OnceLock;

const BLOCK: usize = 8192;

static BUF: Mutex<Vec<u8>> = Mutex::new(Vec::new());
static TTY: OnceLock<bool> = OnceLock::new();
/// Set by `run`: its own messages go to stderr (prefixed `local-ai: `), so the command's stdout is the command's alone.
pub static TO_STDERR: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn tty() -> bool {
    *TTY.get_or_init(|| std::io::stdout().is_terminal())
}

fn write_all(bytes: &[u8]) -> std::io::Result<()> {
    let mut so = std::io::stdout().lock();
    so.write_all(bytes)?;
    so.flush()
}

fn broken_pipe() -> ! {
    eprintln!(
        "Exception ignored while flushing sys.stdout:\nBrokenPipeError: [Errno 32] Broken pipe"
    );
    std::process::exit(120)
}

/// One line of output (`print`).
pub fn line(s: &str) {
    if TO_STDERR.load(std::sync::atomic::Ordering::SeqCst) {
        for l in s.lines() {
            eprintln!("local-ai: {l}");
        }
        return;
    }
    let mut b = BUF.lock().unwrap_or_else(|e| e.into_inner());
    b.extend_from_slice(s.as_bytes());
    b.push(b'\n');
    if tty() || b.len() >= BLOCK {
        let data = std::mem::take(&mut *b);
        drop(b);
        if write_all(&data).is_err() {
            broken_pipe();
        }
    }
}

/// One line written and flushed now (the NDJSON stream). False when the reader went away; the line stays pending,
/// so the exit flush reports the broken pipe.
pub fn line_now(s: &str) -> bool {
    let mut b = BUF.lock().unwrap_or_else(|e| e.into_inner());
    b.extend_from_slice(s.as_bytes());
    b.push(b'\n');
    if write_all(&b).is_err() {
        return false;
    }
    b.clear();
    true
}

/// Flush what is pending; at exit a failure means exit status 120.
pub fn flush_at_exit() {
    let mut b = BUF.lock().unwrap_or_else(|e| e.into_inner());
    if b.is_empty() {
        return;
    }
    let data = std::mem::take(&mut *b);
    drop(b);
    if write_all(&data).is_err() {
        broken_pipe();
    }
}

/// `println!` through the CLI's stdout buffering.
#[macro_export]
macro_rules! say {
    ($($t:tt)*) => {
        $crate::out::line(&format!($($t)*))
    };
}
