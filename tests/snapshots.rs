//! Snapshot tests: every command that needs no running service, on fixture configs (a fake nvidia-smi and none at
//! all, bad configs), and the service commands against a fake llama.cpp router and ComfyUI (redirects, malformed data,
//! `2>&1` ordering, a closed pipe). Each case's exit code, stdout, stderr and the HTTP requests it made are compared
//! with `tests/snapshots/<case>.txt`.
//!
//! The snapshots were taken from the binary after it matched the original Python CLI on every one of these cases
//! (stdout, exit code, requests), and checked against it once more before the Python code left the repo.
//!
//! UPDATE_SNAPSHOTS=1 rewrites them. LOCAL_AI_SNAPSHOT_CMD runs another implementation of the CLI (a command line
//! split on spaces) and compares everything but stderr.
mod common;

use common::*;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

const LLM_PORT: u16 = 19681;
const COMFY_PORT: u16 = 19682;

fn sparse(p: &Path, size: u64) {
    if let Some(d) = p.parent() {
        std::fs::create_dir_all(d).unwrap();
    }
    std::fs::File::create(p).unwrap().set_len(size).unwrap();
}

fn executable(p: &Path, text: &str) {
    std::fs::write(p, text).unwrap();
    std::fs::set_permissions(p, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
}

/// A fake nvidia-smi with fixed readings, and a PATH without one (the tools the CLI calls, linked one by one).
fn paths(dir: &Path) -> Vec<(&'static str, String)> {
    let fake = dir.join("fakebin");
    std::fs::create_dir_all(&fake).unwrap();
    executable(
        &fake.join("nvidia-smi"),
        "#!/bin/sh\ncase \"$1\" in\n  --query-gpu=name,memory.used,memory.total,temperature.gpu,power.draw,utilization.gpu)\n    \
         echo \"NVIDIA GeForce RTX 5080, 3636, 16303, 33.5, 44.98, 18\";;\n  --query-gpu=name,utilization.gpu,*)\n    \
         echo \"NVIDIA GeForce RTX 5080, 18, 3636, 16303, 34.5, 44.98, 2700, 15001\";;\n  --query-compute-apps=*)\n    \
         printf '%s\\n' \"543267, /home/u/strata, 2868\" \"1987530, gnome-text-editor, 16.4\";;\nesac\n",
    );
    let nobin = dir.join("nobin");
    std::fs::create_dir_all(&nobin).unwrap();
    for tool in [
        "systemctl",
        "ss",
        "journalctl",
        "docker",
        "systemd-run",
        "sh",
        "cat",
        "true",
    ] {
        if let Some(src) = which(tool) {
            let _ = std::os::unix::fs::symlink(src, nobin.join(tool));
        }
    }
    vec![
        ("fake-gpu", format!("{}:/usr/bin:/bin", fake.display())),
        ("no-gpu", nobin.display().to_string()),
    ]
}

/// Fixture configs: (name, LOCAL_AI_CONFIG, HOME).
fn fixtures(tmp: &Path) -> Vec<(&'static str, PathBuf, PathBuf)> {
    let home = tmp.join("home");
    for d in [
        "llm",
        "ComfyUI/models/checkpoints",
        "ComfyUI/models/loras",
        "ComfyUI/models/empty",
        "fc",
    ] {
        std::fs::create_dir_all(home.join(d)).unwrap();
    }
    let m = home.join("ComfyUI/models");
    sparse(&m.join("checkpoints/b.safetensors"), 2_500_000);
    sparse(&m.join("checkpoints/a.gguf"), 140_000_000);
    std::fs::write(m.join("checkpoints/notes.txt"), "x").unwrap();
    std::fs::write(m.join("checkpoints/.pt"), "x").unwrap(); // a dotfile, not a .pt
    sparse(&m.join("loras/x.pt"), 10);
    sparse(&m.join("loras/y.ckpt"), 51_000_000);
    sparse(&m.join("stray.safetensors"), 1); // a file at the top level is skipped
    sparse(&home.join("m.gguf"), 1024);
    let h = home.display();
    let ini = format!(
        "version = 1\n[*]\nctx-size = 4096\n[tiny]\nmodel = {h}/m.gguf\n  [indented] # comment\nmodel = {h}/missing.gguf\n\
         model=/not/read/without/the/space\n[empty-model]\nmodel =\n[other]\nmmproj = {h}/m.gguf\n"
    );
    std::fs::write(home.join("llm/models.ini"), &ini).unwrap();
    std::fs::write(tmp.join("models.ini"), &ini).unwrap();
    let t = tmp.display();
    let cfgs: Vec<(&str, String)> = vec![
        (
            "basic",
            format!(
                "[llm]\nport = 18999\nunit = \"local-ai-diff-llm.service\"\nmodels_ini = \"{t}/models.ini\"\n\
                 [comfy]\nport = 18998\nunit = \"local-ai-diff-comfy.service\"\nmodels_dir = \"~/ComfyUI/models\"\n\
                 [[pipelines]]\nname = \"img\"\nkind = \"image\"\nmodel = \"Test\"\nrun = \"true\"\nfiles = [\"checkpoints/a.gguf\"]\n\
                 [[pipelines]]\nname = \"a-much-longer-name\"\nkind = \"video+audio\"\nmodel = \"Ünïcödé model ✓\"\n\
                 run = \"python gen.py --prompt '...'\"\nfiles = [\"checkpoints/a.gguf\", \"missing/x.safetensors\"]\n\
                 extra = {{ nested = [1, 2.5, true] }}\n"
            ),
        ),
        (
            "firecrawl",
            format!(
                "[llm]\nport = \"18999\"\nunit = \"local-ai-diff-llm.service\"\nmodels_ini = \"~/llm/models.ini\"\n\
                 default_model = \"tiny\"\nhealth = \"/v1/models\"\nmemory_max = \" 20g \"\nmemory_swap_max = \"infinity\"\n\
                 min_available_gb = \"0.5\"\n[comfy]\nport = 18998\nunit = \"local-ai-diff-comfy.service\"\n\
                 models_dir = \"~/ComfyUI/models\"\ndir = \"~/ComfyUI\"\nhealth = \"/\"\n\
                 [firecrawl]\nenabled = true\nport = 18997\ndir = \"{t}/fc\"\n"
            ),
        ),
        ("badsize", "[llm]\nmemory_max = \"lots\"\n".into()),
        (
            "badswap",
            // test ports and units: the defaults would reach the real service
            "[llm]\nport = 18999\nunit = \"local-ai-diff-llm.service\"\nmemory_swap_max = 12\nmemory_max = \"1.5T\"\n\
             [comfy]\nport = 18998\nunit = \"local-ai-diff-comfy.service\"\n"
                .into(),
        ),
        ("badmin", "[llm]\nmin_available_gb = \"many\"\n".into()),
        ("badtoml", "[llm\nport = 1\n".into()),
    ];
    std::fs::create_dir_all(tmp.join("fc")).unwrap();
    cfgs.into_iter()
        .map(|(n, body)| {
            let p = tmp.join(format!("{n}.toml"));
            std::fs::write(&p, body).unwrap();
            (n, p, home.clone())
        })
        .collect()
}

const COMMANDS: &[&[&str]] = &[
    &[],
    &["help"],
    &["-h"],
    &["--help"],
    &["help", "extra", "--json"],
    &["status"],
    &["status", "--json"],
    &["ps", "--json"],
    &["--json", "status"],
    &["models"],
    &["models", "--json"],
    &["ls"],
    &["gpu"],
    &["gpu", "--json"],
    &["frobnicate"],
    &["up", "nope"],
    &["up", "firecrawl"],
    &["down", "nope"],
    &["restart", "nope"],
    &["test", "nope"],
    &["load"],
    &["logs"],
    &["logs", "nope"],
    &["logs", "gpu"],
    &["test"],
    &["test", "--json"],
    &["test", "llm", "--json"],
    &["test", "gpu"],
    &["test", "all", "--json"],
    &["unload"],
    &["unload", "tiny"],
    &["down"],
    &["down", "llm"],
    &["stop", "comfy"],
    &["down", "all"],
    &["run"],
    &["run", "--nope", "true"],
    &["run", "--force"],
    &["run", "--"],
    &["monitor", "--once"],
    &["monitor", "--json"],
    &["top", "--once"],
];

// ---------- a fake HTTP server: routes from JSON, sequences, a log of the requests ----------

#[derive(Default)]
struct Fake {
    routes: Value,
    counts: HashMap<String, usize>,
    log: Vec<String>,
}

type Shared = Arc<Mutex<Fake>>;

fn reason(code: u64) -> &'static str {
    match code {
        200 => "OK",
        301 => "Moved Permanently",
        302 => "Found",
        307 => "Temporary Redirect",
        404 => "Not Found",
        500 => "Internal Server Error",
        _ => "Unknown",
    }
}

fn serve(port: u16, state: Shared) {
    let l = TcpListener::bind(("127.0.0.1", port)).unwrap();
    std::thread::spawn(move || {
        for s in l.incoming().flatten() {
            let state = state.clone();
            std::thread::spawn(move || {
                let mut r = BufReader::new(s.try_clone().unwrap());
                let mut first = String::new();
                if r.read_line(&mut first).unwrap_or(0) == 0 {
                    return;
                }
                let mut headers = HashMap::new();
                loop {
                    let mut l = String::new();
                    if r.read_line(&mut l).unwrap_or(0) == 0 || l == "\r\n" {
                        break;
                    }
                    if let Some((k, v)) = l.trim_end().split_once(':') {
                        headers.insert(k.to_lowercase(), v.trim().to_string());
                    }
                }
                let n: usize = headers
                    .get("content-length")
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(0);
                let mut body = vec![0u8; n];
                let _ = r.read_exact(&mut body);
                let mut it = first.split_whitespace();
                let (method, path) = (
                    it.next().unwrap_or("").to_string(),
                    it.next().unwrap_or("").to_string(),
                );
                let route = {
                    let mut st = state.lock().unwrap();
                    if path != "/" {
                        // GET / never comes from the CLI here (Firecrawl is off): a desktop tool probing new ports
                        st.log.push(format!(
                            "{port} {method} {path} Connection: {} Content-Type: {} body: {}",
                            headers
                                .get("connection")
                                .map(String::as_str)
                                .unwrap_or("None"),
                            headers
                                .get("content-type")
                                .map(String::as_str)
                                .unwrap_or("None"),
                            n > 0
                        ));
                    }
                    let plain = path.split('?').next().unwrap_or("").to_string();
                    let key = [format!("{method} {path}"), path.clone(), plain]
                        .into_iter()
                        .find(|k| st.routes.get(k).is_some());
                    match key.and_then(|k| st.routes.get(&k).cloned().map(|v| (k, v))) {
                        Some((k, Value::Array(seq))) => {
                            let i = st.counts.entry(k).or_insert(0);
                            let r = seq[(*i).min(seq.len() - 1)].clone();
                            *i += 1;
                            r
                        }
                        Some((_, r)) => r,
                        None => json!({"status": 404, "body": "not found"}),
                    }
                };
                let status = route["status"].as_u64().unwrap_or(200);
                let body = match &route["body"] {
                    Value::String(s) => s.clone().into_bytes(),
                    Value::Null if route.get("body").is_none() => Vec::new(),
                    other => serde_json::to_vec(other).unwrap(),
                };
                let mut head = format!(
                    "HTTP/1.1 {status} {}\r\n",
                    route["reason"].as_str().unwrap_or(reason(status))
                );
                for (k, v) in route["headers"].as_object().into_iter().flatten() {
                    head += &format!("{k}: {}\r\n", v.as_str().unwrap_or(""));
                }
                head += &format!(
                    "Content-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let mut s = s;
                let _ = s.write_all(head.as_bytes());
                let _ = s.write_all(&body);
            });
        }
    });
}

fn models(pairs: &[(&str, &str)]) -> Value {
    json!({"body": {"data": pairs.iter().map(|(i, v)| json!({"id": i, "status": {"value": v, "args": ["--models-preset", "x.ini"]}})).collect::<Vec<_>>()}})
}

enum Cmd {
    Args(Vec<&'static str>),
    Shell(&'static str),
}

/// (name, llm routes, comfy routes, commands)
fn scenarios(home: &Path) -> Vec<(&'static str, Value, Value, Vec<Cmd>)> {
    use Cmd::*;
    let slots = json!({"body": [{"is_processing": false, "id_task": 5.0, "n_ctx": 4096, "n_prompt_tokens": 100,
                                  "n_prompt_tokens_cache": 50, "n_prompt_tokens_processed": 50}]});
    let metrics = json!({"body": "# HELP x\nllamacpp:prompt_tokens_total 1234\nllamacpp:tokens_predicted_total 99\nllamacpp:n_decode_total 7\nllamacpp:requests_deferred nan\nllamacpp:bad x\n"});
    let chat = json!({"body": {"choices": [{"message": {"content": "hi"}}], "timings": {"predicted_n": 600, "predicted_per_second": 91.2345}}});
    let stats = json!({"body": {"system": {"comfyui_version": "0.3.1"}, "devices": [{"name": "cuda:0 RTX", "vram_free": 12345678901u64}]}});
    let queue = json!({"body": {"queue_running": [[1]], "queue_pending": []}});
    let up = |extra: Value| {
        let mut r = json!({"/health": {"body": {"status": "ok"}}, "/slots": slots, "/metrics": metrics, "POST /v1/chat/completions": chat});
        for (k, v) in extra.as_object().unwrap() {
            r[k] = v.clone();
        }
        r
    };
    let comfy = |extra: Value| {
        let mut r = json!({"/system_stats": stats, "/queue": queue});
        for (k, v) in extra.as_object().unwrap() {
            r[k] = v.clone();
        }
        r
    };
    let loaded = models(&[("tiny", "loaded"), ("other", "unloaded")]);
    let unloaded = models(&[("tiny", "unloaded"), ("other", "unloaded")]);
    vec![
        (
            "services-up",
            up(json!({"/models": {"body": {"data": [
                {"id": "tiny", "status": {"value": "loaded", "args": ["--model", format!("{}/m.gguf", home.display())]}},
                {"id": "other", "status": {"value": "unloaded"}}]}}})),
            comfy(json!({})),
            vec![
                Args(vec!["status"]),
                Args(vec!["status", "--json"]),
                Args(vec!["models", "--json"]),
                Args(vec!["models"]),
                Args(vec!["test", "--json"]),
                Args(vec!["test"]),
                Args(vec!["test", "llm"]),
                Args(vec!["monitor", "--json"]),
                Args(vec!["monitor", "--once"]),
                Args(vec!["load", "nope"]),
            ],
        ),
        (
            "comfy-queue-html",
            up(json!({"/models": loaded})),
            comfy(json!({"/queue": {"body": "<html>busy</html>"}})),
            vec![Args(vec!["monitor", "--json"])],
        ),
        (
            "comfy-vram-null",
            up(json!({"/models": loaded})),
            comfy(json!({"/system_stats": {"body": {"devices": [{"vram_free": null}]}}})),
            vec![
                Args(vec!["monitor", "--json"]),
                Args(vec!["test", "comfy", "--json"]),
            ],
        ),
        (
            "router-data-null",
            up(json!({"/models": {"body": {"data": null}}})),
            json!({}),
            vec![
                Args(vec!["monitor", "--json"]),
                Args(vec!["models", "--json"]),
            ],
        ),
        (
            "slots-not-dicts",
            up(json!({"/models": loaded, "/slots": {"body": ["x"]}})),
            json!({}),
            vec![Args(vec!["monitor", "--json"])],
        ),
        (
            "comfy-html-stats",
            json!({}),
            json!({"/system_stats": {"body": "<html>"}}),
            vec![Args(vec!["test", "comfy", "--json"]), Args(vec!["status"])],
        ),
        (
            "chat-redirect-307",
            up(
                json!({"/models": loaded, "POST /v1/chat/completions": {"status": 307, "headers": {"Location": "/v1/other"}}}),
            ),
            json!({}),
            vec![Args(vec!["test", "llm", "--json"])],
        ),
        (
            "health-redirect-loop",
            json!({"/health": {"status": 302, "headers": {"Location": "/health"}}}),
            json!({"/system_stats": {"status": 301, "headers": {"Location": "/s2"}}, "/s2": stats}),
            vec![Args(vec!["status", "--json"]), Args(vec!["test", "--json"])],
        ),
        (
            "http-500-on-load",
            up(
                json!({"/models": [loaded, loaded, unloaded], "POST /models/unload": {"body": {}},
                      "POST /models/load": {"status": 500, "body": "boom"}}),
            ),
            json!({}),
            vec![Shell("\"$LAI\" load other --force 2>&1 | cat")],
        ),
        (
            "load-flow",
            up(
                json!({"/models": [loaded, loaded, unloaded, models(&[("tiny", "unloaded"), ("other", "loaded")])],
                      "POST /models/unload": {"body": {}}, "POST /models/load": {"body": {"success": true}}}),
            ),
            json!({}),
            vec![Args(vec!["load", "other", "--force"])],
        ),
        (
            "unload-flow",
            up(json!({"/models": [loaded, loaded, unloaded], "POST /models/unload": {"body": ""}})),
            json!({}),
            vec![Args(vec!["unload"])],
        ),
        (
            "broken-pipe",
            json!({}),
            json!({}),
            vec![
                Shell("\"$LAI\" help | true; echo rc=${PIPESTATUS[0]}"),
                Shell("\"$LAI\" status --json | true; echo rc=${PIPESTATUS[0]}"),
            ],
        ),
    ]
}

// ---------- masking and comparison ----------

/// Values that change between two runs or two machines: RAM figures, other processes, the clock, temp paths.
fn mask(s: &str, tmp: &Path) -> String {
    // the fake servers run in this test process: its pid and path show up as the port's unmanaged process
    let mut s = s
        .replace(&tmp.display().to_string(), "<TMP>")
        .replace(&test_exe().display().to_string(), "<TESTBIN>");
    s = regex::Regex::new(&format!(r"\b{}\b", std::process::id()))
        .unwrap()
        .replace_all(&s, "<SELF>")
        .into_owned();
    let rules: &[(&str, &str)] = &[
        (r"system\s+[\d.]+ of (?:[\d.]+|<G>)", "system <G> of <G>"),
        (
            r#"("(?:available_bytes|total_bytes|rss_bytes|current_bytes|swap_current_bytes)": )\d+"#,
            "${1}<N>",
        ),
        (r#"("time": )"\d\d:\d\d:\d\d""#, r#"${1}"<T>""#),
        (r#"("uptime_s": )[\d.e+-]+"#, "${1}<S>"),
        (
            r#"(?s)("llm_processes_outside_service": )\[.*?\n    \]|("llm_processes_outside_service": )\[\]"#,
            "${1}${2}<PROCS>",
        ),
        (
            r#"(?s)("runs": )\[.*?\n    \]|("runs": )\[\]"#,
            "${1}${2}<RUNS>",
        ),
        (r"(?m)^! LLM outside the service: .*\n", ""),
        // the duplicate-LLM warning of a --force start lists whatever other LLMs run on this machine
        (
            r"(?s)local-ai: WARNING \(--force\): .*?local-ai: the RAM cap still applies[^\n]*\n",
            "",
        ),
        (r"(?m)^◆ run scope .*\n", ""),
        (r"\b\d+\.\d GiB( RSS| available|\s{2,}\S)", "<G> GiB$1"),
        (r"\bRAM \[[█░]+\] [\d.]+/", "RAM [<bar>] <G>/"),
        (r"of \d+\.\d GiB \(a model", "of <G> GiB (a model"),
        (
            r"local-ai monitor   \d\d:\d\d:\d\d",
            "local-ai monitor   <T>",
        ),
    ];
    for (pat, rep) in rules {
        s = regex::Regex::new(pat)
            .unwrap()
            .replace_all(&s, *rep)
            .into_owned();
    }
    s
}

fn slug(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        out.push(if c.is_ascii_alphanumeric() || c == '-' {
            c
        } else {
            '_'
        });
    }
    out.trim_matches('_').chars().take(120).collect()
}

struct Runner {
    cmd: Vec<String>,
    other_impl: bool,
    update: bool,
    dir: PathBuf,
    failures: Vec<String>,
    seen: Vec<String>,
}

impl Runner {
    fn check(&mut self, label: &str, tmp: &Path, o: Out, requests: &str) {
        let name = slug(label);
        assert!(!self.seen.contains(&name), "two cases named {name}");
        self.seen.push(name.clone());
        let mut got = format!(
            "case: {label}\nexit: {}\n--- stdout\n{}",
            o.code,
            mask(&o.stdout, tmp)
        );
        if !requests.is_empty() {
            got += &format!("--- requests\n{requests}");
        }
        let with_err = format!("{got}--- stderr\n{}", mask(&o.stderr, tmp));
        let path = self.dir.join(format!("{name}.txt"));
        if self.update {
            std::fs::write(&path, &with_err).unwrap();
            return;
        }
        let want = std::fs::read_to_string(&path)
            .unwrap_or_else(|_| format!("(no snapshot {})", path.display()));
        let (want, got) = if self.other_impl {
            (
                want.split("--- stderr\n").next().unwrap_or("").to_string(),
                got,
            )
        } else {
            (want, with_err)
        };
        if want != got {
            self.failures
                .push(format!("{label}\n--- want\n{want}\n--- got\n{got}"));
        }
    }

    fn run(&self, args: &[&str], env: &[(&str, String)], cwd: &Path) -> Out {
        let mut c = std::process::Command::new(&self.cmd[0]);
        c.args(&self.cmd[1..])
            .args(args)
            .current_dir(cwd)
            .env_remove("LOCAL_AI_BIN")
            .env_remove("http_proxy");
        for (k, v) in env {
            c.env(k, v);
        }
        let o = c.stdin(std::process::Stdio::null()).output().unwrap();
        Out {
            code: status_code(&o.status),
            stdout: String::from_utf8_lossy(&o.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&o.stderr).into_owned(),
        }
    }

    fn shell(&self, line: &str, env: &[(&str, String)], cwd: &Path) -> Out {
        let lai = self
            .cmd
            .iter()
            .map(|x| format!("'{x}'"))
            .collect::<Vec<_>>()
            .join(" ");
        let mut c = std::process::Command::new("bash");
        c.args(["-c", &line.replace("\"$LAI\"", &lai)])
            .current_dir(cwd)
            .env_remove("LOCAL_AI_BIN")
            .env_remove("http_proxy");
        for (k, v) in env {
            c.env(k, v);
        }
        let o = c.output().unwrap();
        Out {
            code: status_code(&o.status),
            stdout: String::from_utf8_lossy(&o.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&o.stderr).into_owned(),
        }
    }
}

#[test]
fn snapshots() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/snapshots");
    std::fs::create_dir_all(&dir).unwrap();
    let other = std::env::var("LOCAL_AI_SNAPSHOT_CMD").ok();
    let mut r = Runner {
        cmd: other
            .clone()
            .map(|c| c.split(' ').map(String::from).collect())
            .unwrap_or_else(|| vec![bin().display().to_string()]),
        other_impl: other.is_some(),
        update: std::env::var("UPDATE_SNAPSHOTS").is_ok(),
        dir,
        failures: vec![],
        seen: vec![],
    };
    let tmp = Tmp::new("local-ai-snap-");
    let t = tmp.path().to_path_buf();

    for (cname, config, home) in fixtures(&t) {
        for (pname, path) in paths(&t.join(cname)) {
            let cmds: Vec<&[&str]> =
                if matches!(cname, "basic" | "firecrawl") || pname == "fake-gpu" {
                    COMMANDS.to_vec()
                } else {
                    vec![&[]]
                };
            for cmd in cmds {
                if cname.starts_with("bad") && !(cmd.is_empty() || cmd == ["status", "--json"]) {
                    continue;
                }
                let env = [
                    ("LOCAL_AI_CONFIG", config.display().to_string()),
                    ("HOME", home.display().to_string()),
                    ("PATH", path.clone()),
                ];
                let o = r.run(cmd, &env, &t);
                r.check(
                    &format!("{cname}/{pname}: local-ai {}", cmd.join(" ")),
                    &t,
                    o,
                    "",
                );
            }
        }
    }

    // ---- fake services ----
    let home = t.join("svc-home");
    sparse(&home.join("m.gguf"), 3_000_000);
    std::fs::write(
        home.join("models.ini"),
        "[tiny]\nmodel = /x\n[other]\nmodel = /y\n",
    )
    .unwrap();
    let cfg = t.join("svc.toml");
    std::fs::write(
        &cfg,
        format!(
            "[llm]\nport = {LLM_PORT}\nunit = \"local-ai-diff-llm.service\"\nmodels_ini = \"{h}/models.ini\"\nmin_available_gb = 0\n\
             [comfy]\nport = {COMFY_PORT}\nunit = \"local-ai-diff-comfy.service\"\nmodels_dir = \"{h}/comfy\"\n",
            h = home.display()
        ),
    )
    .unwrap();
    let fake_gpu = paths(&t.join("svc")).remove(0).1;
    let llm: Shared = Arc::default();
    let comfy: Shared = Arc::default();
    serve(LLM_PORT, llm.clone());
    serve(COMFY_PORT, comfy.clone());
    for (name, lr, cr, cmds) in scenarios(&home) {
        llm.lock().unwrap().routes = lr;
        comfy.lock().unwrap().routes = cr;
        let env = [
            ("LOCAL_AI_CONFIG", cfg.display().to_string()),
            ("HOME", home.display().to_string()),
            ("PATH", fake_gpu.clone()),
        ];
        for cmd in cmds {
            for s in [&llm, &comfy] {
                let mut s = s.lock().unwrap();
                s.counts.clear();
                s.log.clear();
            }
            let (label, o) = match &cmd {
                Cmd::Args(a) => (
                    format!("services/{name}: local-ai {}", a.join(" ")),
                    r.run(a, &env, &t),
                ),
                Cmd::Shell(line) => (format!("services/{name}: {line}"), r.shell(line, &env, &t)),
            };
            let reqs: String = [&llm, &comfy]
                .iter()
                .flat_map(|s| s.lock().unwrap().log.clone())
                .map(|l| l + "\n")
                .collect();
            r.check(&label, &t, o, &reqs);
        }
    }
    assert!(
        r.failures.is_empty(),
        "{} of {} cases differ:\n\n{}",
        r.failures.len(),
        r.seen.len(),
        r.failures.join("\n\n")
    );
}
