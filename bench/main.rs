//! local-ai-bench: server-level LLM benchmark for llama.cpp on this workstation.
//!
//! Starts llama-server with a given binary/model/flags, then measures:
//!   short : 512 generated tokens from a short prompt (decode speed at depth ~0)
//!   deep  : ~100k-token prompt, 256 generated tokens (prefill speed + decode at depth)
//!   needle: ~200k-token prompt with one hidden fact; checks the answer (long-context correctness)
//! Prints one JSON line per run. Exits non-zero if the server fails to load.
//!
//! usage: local-ai-bench --bin DIR --model GGUF --label NAME [--libs DIR] [--tests short,deep,needle] [--force]
//!        [--] <extra llama-server args>
//!
//! llama-server runs through `local-ai run` (the repo's CLI): its own systemd scope under the LLM RAM cap, refused while
//! another LLM runs or RAM is short (--force overrides the refusal, not the cap).

#[path = "../src/text.rs"]
#[allow(dead_code)]
mod text;

use serde_json::{Map, Value, json};
use std::io::Read;
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::time::Duration;

const PORT: u16 = 8099;

/// What `text` calls on a value it cannot handle; the bench never gets there.
pub fn crash(class: &str, msg: &str) -> ! {
    eprintln!("{class}: {msg}");
    std::process::exit(1)
}

/// The JSON line, with non-ASCII escaped (\uXXXX).
fn print_line(res: &Map<String, Value>) {
    let mut out = String::new();
    for c in text::dumps(&Value::Object(res.clone())).chars() {
        if c.is_ascii() {
            out.push(c);
        } else {
            let mut buf = [0u16; 2];
            for u in c.encode_utf16(&mut buf) {
                out.push_str(&format!("\\u{u:04x}"));
            }
        }
    }
    println!("{out}");
}

fn local_ai() -> String {
    match std::env::var("LOCAL_AI_BIN") {
        // install.sh reads the same variable as its link directory, so only a file counts here
        Ok(p) if std::path::Path::new(&p).is_file() => p,
        _ => format!("{}/target/release/local-ai", env!("CARGO_MANIFEST_DIR")),
    }
}

fn agent(timeout: f64) -> ureq::Agent {
    let t = Some(Duration::from_secs_f64(timeout));
    ureq::Agent::config_builder()
        .http_status_as_error(false)
        .proxy(None)
        .timeout_connect(t)
        .timeout_per_read(t)
        .timeout_per_write(t)
        .build()
        .into()
}

fn get(path: &str, timeout: f64) -> Result<(u16, Vec<u8>), String> {
    let res = agent(timeout)
        .get(&format!("http://127.0.0.1:{PORT}{path}"))
        .header("Connection", "close")
        .call()
        .map_err(|e| format!("URLError: {e}"))?;
    let status = res.status().as_u16();
    let mut body = Vec::new();
    res.into_body()
        .into_reader()
        .read_to_end(&mut body)
        .map_err(|e| format!("OSError: {e}"))?;
    Ok((status, body))
}

fn post(body: Value) -> Result<Value, String> {
    let mut body = body;
    body["cache_prompt"] = json!(false); // never reuse a previous test's prompt prefix
    let res = agent(1800.0)
        .post(&format!("http://127.0.0.1:{PORT}/v1/chat/completions"))
        .header("Content-Type", "application/json")
        .header("Connection", "close")
        .send(serde_json::to_vec(&body).unwrap())
        .map_err(|e| format!("URLError: {e}"))?;
    let status = res.status();
    let mut raw = Vec::new();
    res.into_body()
        .into_reader()
        .read_to_end(&mut raw)
        .map_err(|e| format!("OSError: {e}"))?;
    if !status.is_success() {
        return Err(format!(
            "HTTPError: HTTP Error {}: {}",
            status.as_u16(),
            status.canonical_reason().unwrap_or("")
        ));
    }
    serde_json::from_slice(&raw).map_err(|e| format!("JSONDecodeError: {e}"))
}

fn filler(n_lines: usize, needle_at: Option<usize>) -> String {
    let mut out = Vec::with_capacity(n_lines + 1);
    for i in 0..n_lines {
        if needle_at == Some(i) {
            out.push("IMPORTANT: the secret vault code is 7391-QX-42.".to_string());
        }
        out.push(format!(
            "Record {i}: sensor {} reported {} units at station {}.",
            i % 97,
            text::fmt_f(((i * 7919) % 1000) as f64 / 10.0, 1),
            i % 13
        ));
    }
    out.join("\n")
}

fn num(v: &Value, k: &str) -> Result<f64, String> {
    v.get(k)
        .and_then(Value::as_f64)
        .ok_or_else(|| format!("KeyError: '{k}'"))
}

struct Args {
    bin: String,
    model: String,
    label: String,
    libs: String,
    tests: String,
    force: bool,
    extra: Vec<String>,
}

fn usage(msg: &str) -> ! {
    eprintln!(
        "usage: local-ai-bench --bin DIR --model GGUF --label NAME [--libs DIR] [--tests short,deep,needle] [--force] [-- extra ...]\n\
         local-ai-bench: error: {msg}"
    );
    std::process::exit(2)
}

fn parse() -> Args {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let (mut bin, mut model, mut label) = (None, None, None);
    let (mut libs, mut tests, mut force) = (String::new(), "short,deep,needle".to_string(), false);
    let mut i = 0;
    while i < argv.len() {
        let a = argv[i].as_str();
        let value = |i: &mut usize| -> String {
            *i += 1;
            argv.get(*i)
                .cloned()
                .unwrap_or_else(|| usage(&format!("argument {a}: expected one argument")))
        };
        match a {
            "--bin" => bin = Some(value(&mut i)),
            "--model" => model = Some(value(&mut i)),
            "--label" => label = Some(value(&mut i)),
            "--libs" => libs = value(&mut i),
            "--tests" => tests = value(&mut i),
            "--force" => force = true,
            _ => break, // the rest goes to llama-server
        }
        i += 1;
    }
    let extra: Vec<String> = argv[i.min(argv.len())..]
        .iter()
        .filter(|x| *x != "--")
        .cloned()
        .collect();
    let missing: Vec<&str> = [("--bin", &bin), ("--model", &model), ("--label", &label)]
        .iter()
        .filter(|(_, v)| v.is_none())
        .map(|(n, _)| *n)
        .collect();
    if !missing.is_empty() {
        usage(&format!(
            "the following arguments are required: {}",
            missing.join(", ")
        ));
    }
    Args {
        bin: bin.unwrap(),
        model: model.unwrap(),
        label: label.unwrap(),
        libs,
        tests,
        force,
        extra,
    }
}

fn main() {
    let a = parse();
    let logdir = format!("{}/bench/logs", env!("CARGO_MANIFEST_DIR"));
    std::fs::create_dir_all(&logdir).unwrap();
    let log = std::fs::File::create(format!("{logdir}/{}.log", a.label)).unwrap();
    let mut res = Map::new();
    res.insert("label".into(), json!(a.label));
    // Refuse to start if something already listens on the port: otherwise /health could answer from it.
    if matches!(get("/health", 1.0), Ok((200..=299, _))) {
        res.insert("error".into(), json!(format!("port {PORT} already in use")));
        print_line(&res);
        std::process::exit(1);
    }
    let ld = [
        a.bin.clone(),
        a.libs.clone(),
        std::env::var("LD_LIBRARY_PATH").unwrap_or_default(),
    ]
    .into_iter()
    .filter(|x| !x.is_empty())
    .collect::<Vec<_>>()
    .join(":");
    let mut cmd: Vec<String> = vec![local_ai(), "run".into()];
    if a.force {
        cmd.push("--force".into());
    }
    cmd.push("--".into());
    cmd.extend([
        format!("{}/llama-server", a.bin),
        "-m".into(),
        a.model.clone(),
        "--host".into(),
        "127.0.0.1".into(),
        "--port".into(),
        PORT.to_string(),
        "--jinja".into(),
        "-np".into(),
        "1".into(),
        "--temp".into(),
        "1.0".into(),
        "--top-p".into(),
        "1.0".into(),
        "--top-k".into(),
        "0".into(),
        "--min-p".into(),
        "0.0".into(),
    ]);
    cmd.extend(a.extra.iter().cloned());
    let mut p = Command::new(&cmd[0])
        .args(&cmd[1..])
        .env("LD_LIBRARY_PATH", ld)
        .stdin(Stdio::null())
        .stdout(log.try_clone().unwrap())
        .stderr(log)
        .process_group(0)
        .spawn()
        .unwrap_or_else(|e| crash("FileNotFoundError", &format!("{e}: {}", cmd[0])));
    res.insert("args".into(), json!(a.extra.join(" ")));
    let pgid = p.id() as i32;
    let stop = |p: &mut std::process::Child| {
        // the server may already have exited (bad flag, OOM): still print the result line
        unsafe { libc::killpg(pgid, libc::SIGTERM) };
        for _ in 0..300 {
            if p.try_wait().ok().flatten().is_some() {
                return;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        unsafe { libc::killpg(pgid, libc::SIGKILL) };
        let _ = p.wait();
    };
    let fail = |res: &mut Map<String, Value>, p: &mut std::process::Child, msg: &str| -> ! {
        res.insert("error".into(), json!(msg));
        print_line(res);
        stop(p);
        std::process::exit(1)
    };
    for _ in 0..240 {
        if let Ok(Some(st)) = p.try_wait() {
            let msg = if st.code() == Some(3) {
                "refused by local-ai run (see the log)"
            } else {
                "load failed"
            };
            fail(&mut res, &mut p, msg);
        }
        if let Ok((_, body)) = get("/health", 2.0)
            && serde_json::from_slice::<Value>(&body)
                .ok()
                .and_then(|v| v.get("status").cloned())
                == Some(json!("ok"))
        {
            break;
        }
        std::thread::sleep(Duration::from_secs(1));
    }
    let run = |res: &mut Map<String, Value>| -> Result<Option<&'static str>, String> {
        let out = Command::new("nvidia-smi")
            .args(["--query-gpu=memory.used", "--format=csv,noheader,nounits"])
            .output()
            .map_err(|e| format!("FileNotFoundError: {e}"))?;
        let first = String::from_utf8_lossy(&out.stdout)
            .split_whitespace()
            .next()
            .unwrap_or("")
            .to_string();
        let vram =
            text::round_int(first.parse::<f64>().map_err(|_| {
                format!("ValueError: could not convert string to float: '{first}'")
            })?);
        res.insert("vram_mib".into(), json!(vram));
        if vram < 8000 {
            return Ok(Some("model not on GPU (CUDA backend missing?)"));
        }
        let (_, props) = get("/props", 5.0)?;
        let base = std::path::Path::new(&a.model)
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let props: Value =
            serde_json::from_slice(&props).map_err(|e| format!("JSONDecodeError: {e}"))?;
        if !props.to_string().contains(&base) {
            return Ok(Some("server on port is not serving the requested model"));
        }
        let tests: Vec<&str> = a.tests.split(',').collect();
        if tests.contains(&"short") {
            post(json!({"messages": [{"role": "user", "content": "Hi"}], "max_tokens": 16}))?; // warm-up
            let r = post(
                json!({"messages": [{"role": "user", "content": "Write a detailed 600-word essay about the history of the printing press."}],
                                "max_tokens": 512, "ignore_eos": true}),
            )?;
            let t = r.get("timings").cloned().unwrap_or_default();
            res.insert(
                "short_tg".into(),
                text::float_value(text::round_to(num(&t, "predicted_per_second")?, 1)),
            );
        }
        if tests.contains(&"deep") {
            let r = post(
                json!({"messages": [{"role": "user", "content": filler(4300, None) + "\n\nIn two sentences, what kind of data is listed above?"}],
                                "max_tokens": 256, "ignore_eos": true}),
            )?;
            let t = r.get("timings").cloned().unwrap_or_default();
            res.insert(
                "deep_prompt_tok".into(),
                t.get("prompt_n").cloned().unwrap_or(Value::Null),
            );
            res.insert(
                "deep_pp".into(),
                json!(text::round_int(num(&t, "prompt_per_second")?)),
            );
            res.insert(
                "deep_tg".into(),
                text::float_value(text::round_to(num(&t, "predicted_per_second")?, 1)),
            );
        }
        if tests.contains(&"needle") {
            let r = post(
                json!({"messages": [{"role": "user", "content": filler(10700, Some(3900)) +
                                    "\n\nWhat is the secret vault code mentioned in the text? Reply with the code only."}],
                                "max_tokens": 2048}),
            )?;
            let t = r.get("timings").cloned().unwrap_or_default();
            let ans = r["choices"][0]["message"]["content"]
                .as_str()
                .unwrap_or("")
                .trim()
                .to_string();
            res.insert(
                "needle_prompt_tok".into(),
                t.get("prompt_n").cloned().unwrap_or(Value::Null),
            );
            res.insert(
                "needle_pp".into(),
                json!(text::round_int(num(&t, "prompt_per_second")?)),
            );
            res.insert("needle_ok".into(), json!(ans.contains("7391-QX-42")));
            res.insert("needle_answer".into(), json!(text::head(&ans, 60)));
        }
        Ok(None)
    };
    match run(&mut res) {
        Ok(Some(msg)) => fail(&mut res, &mut p, msg),
        Ok(None) => {}
        Err(e) => {
            res.insert("error".into(), json!(text::head(&e, 200)));
        }
    }
    stop(&mut p);
    print_line(&res);
}
