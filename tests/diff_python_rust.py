#!/usr/bin/env python3
"""Differential check: the Python CLI (taken from git, before the port) against the Rust binary.

Runs every command that needs no running service on the same fixture configs, with a fake nvidia-smi (fixed
readings) and with no nvidia-smi at all, and diffs exit codes, stdout and stderr. Live values that change between two
runs (RAM available, RSS, cgroup usage, the clock) are masked before the diff; nothing else is.

usage: tests/diff_python_rust.py [--rev REV] [--bin target/release/local-ai] [-v]
Exit 0 when stdout and exit codes match for every case. stderr differences are listed and do not fail the run when
they are the expected ones (a Python traceback against the binary's one-line error); anything else fails.
"""
import argparse
import difflib
import json
import os
import re
import subprocess
import sys
import tempfile
import textwrap
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
PY_REV = "0bc96ad"   # main with #3 merged: the Python implementation this port reproduces

MASKS = [
    (r'("(?:available_bytes|rss_bytes|current_bytes|swap_current_bytes)": )\d+', r"\1<N>"),
    (r'("time": )"\d\d:\d\d:\d\d"', r'\1"<T>"'),
    (r'("uptime_s": )[\d.e+-]+', r"\1<S>"),
    (r"\b\d+\.\d GiB( RSS| available|\s{2,}\S)", r"<G> GiB\1"),
    (r"RAM \[[█░]+\] [\d.]+/", "RAM [<bar>] <G>/"),
    (r"system\s+[\d.]+ of", "system <G> of"),
    (r"local-ai monitor   \d\d:\d\d:\d\d", "local-ai monitor   <T>"),
    (r"(\"cmd\": \"[^\"]*\")", r"\1"),
]


def mask(s):
    for pat, rep in MASKS:
        s = re.sub(pat, rep, s)
    return s


def fixtures(tmp):
    """{name: (env overrides)}: configs that cover the config keys, presets and model-file listings."""
    home = tmp / "home"
    (home / "llm").mkdir(parents=True)
    (home / "ComfyUI/models/checkpoints").mkdir(parents=True)
    (home / "ComfyUI/models/loras").mkdir(parents=True)
    (home / "ComfyUI/models/empty").mkdir(parents=True)
    (home / "ComfyUI/models/checkpoints/b.safetensors").write_bytes(b"\0" * 2_500_000)
    (home / "ComfyUI/models/checkpoints/a.gguf").write_bytes(b"\0" * 140_000_000)
    (home / "ComfyUI/models/checkpoints/notes.txt").write_text("x")
    (home / "ComfyUI/models/checkpoints/.pt").write_text("x")          # a dotfile, not a .pt
    (home / "ComfyUI/models/loras/x.pt").write_bytes(b"\0" * 10)
    (home / "ComfyUI/models/loras/y.ckpt").write_bytes(b"\0" * 51_000_000)
    (home / "ComfyUI/models/stray.safetensors").write_bytes(b"\0")      # a file at the top level is skipped
    (home / "m.gguf").write_bytes(b"\0" * 1024)
    ini = textwrap.dedent(f"""\
        version = 1
        [*]
        ctx-size = 4096
        [tiny]
        model = {home}/m.gguf
          [indented] # comment
        model = {home}/missing.gguf
        model=/not/read/without/the/space
        [empty-model]
        model =
        [other]
        mmproj = {home}/m.gguf
        """)
    (home / "llm/models.ini").write_text(ini)
    (tmp / "models.ini").write_text(ini)
    cfgs = {
        "basic": f"""\
            [llm]
            port = 18999
            unit = "local-ai-diff-llm.service"
            models_ini = "{tmp}/models.ini"
            [comfy]
            port = 18998
            unit = "local-ai-diff-comfy.service"
            models_dir = "~/ComfyUI/models"
            [[pipelines]]
            name = "img"
            kind = "image"
            model = "Test"
            run = "true"
            files = ["checkpoints/a.gguf"]
            [[pipelines]]
            name = "a-much-longer-name"
            kind = "video+audio"
            model = "Ünïcödé model ✓"
            run = "python gen.py --prompt '...'"
            files = ["checkpoints/a.gguf", "missing/x.safetensors"]
            extra = {{ nested = [1, 2.5, true] }}
            """,
        "firecrawl": f"""\
            [llm]
            port = "18999"
            unit = "local-ai-diff-llm.service"
            models_ini = "~/llm/models.ini"
            default_model = "tiny"
            health = "/v1/models"
            memory_max = " 20g "
            memory_swap_max = "infinity"
            min_available_gb = "0.5"
            [comfy]
            port = 18998
            unit = "local-ai-diff-comfy.service"
            models_dir = "~/ComfyUI/models"
            dir = "~/ComfyUI"
            health = "/"
            [firecrawl]
            enabled = true
            port = 18997
            dir = "{tmp}/fc"
            """,
        "badsize": '[llm]\nmemory_max = "lots"\n',
        "badswap": '[llm]\nmemory_swap_max = 12\nmemory_max = "1.5T"\n',
        "badmin": '[llm]\nmin_available_gb = "many"\n',
        "badtoml": "[llm\nport = 1\n",
    }
    (tmp / "fc").mkdir()
    out = {}
    for name, body in cfgs.items():
        p = tmp / f"{name}.toml"
        p.write_text(textwrap.dedent(body))
        out[name] = {"LOCAL_AI_CONFIG": str(p), "HOME": str(home)}
    return out


COMMANDS = [
    [], ["help"], ["-h"], ["--help"], ["help", "extra", "--json"],
    ["status"], ["status", "--json"], ["ps", "--json"], ["--json", "status"],
    ["models"], ["models", "--json"], ["ls"],
    ["gpu"], ["gpu", "--json"],
    ["frobnicate"], ["up", "nope"], ["up", "firecrawl"], ["down", "nope"], ["restart", "nope"], ["test", "nope"],
    ["load"], ["logs"], ["logs", "nope"], ["logs", "gpu"],
    ["test"], ["test", "--json"], ["test", "llm", "--json"], ["test", "gpu"], ["test", "all", "--json"],
    ["unload"], ["unload", "tiny"],
    ["down"], ["down", "llm"], ["stop", "comfy"], ["down", "all"],
    ["run"], ["run", "--nope", "true"], ["run", "--force"], ["run", "--"],
    ["monitor", "--once"], ["monitor", "--json"], ["top", "--once"],
]


def nvidia_dirs(tmp):
    fake = tmp / "fakebin"
    fake.mkdir(parents=True)
    (fake / "nvidia-smi").write_text(textwrap.dedent("""\
        #!/bin/sh
        case "$1" in
          --query-gpu=name,memory.used,memory.total,temperature.gpu,power.draw,utilization.gpu)
            echo "NVIDIA GeForce RTX 5080, 3636, 16303, 33.5, 44.98, 18";;
          --query-gpu=name,utilization.gpu,*)
            echo "NVIDIA GeForce RTX 5080, 18, 3636, 16303, 34.5, 44.98, 2700, 15001";;
          --query-compute-apps=*)
            printf '%s\\n' "543267, /home/u/strata, 2868" "1987530, gnome-text-editor, 16.4";;
        esac
        """))
    (fake / "nvidia-smi").chmod(0o755)
    nobin = tmp / "nobin"
    nobin.mkdir()
    for tool in ("systemctl", "ss", "journalctl", "docker", "systemd-run", "python3", "sh", "cat", "true"):
        src = subprocess.run(["sh", "-c", f"command -v {tool}"], capture_output=True, text=True).stdout.strip()
        if src:
            (nobin / tool).symlink_to(src)
    return {"fake-gpu": f"{fake}:/usr/bin:/bin", "no-gpu": str(nobin)}


FAKE_SERVER = r"""
import json, sys, socketserver
from http import HTTPStatus
from http.server import BaseHTTPRequestHandler
port, routes_file = int(sys.argv[1]), sys.argv[2]
class H(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    def log_message(self, *a): pass
    def handle_any(self):
        n = int(self.headers.get("Content-Length") or 0)
        if n:
            self.rfile.read(n)
        with open(routes_file + ".log", "a") as f:     # the requests, compared between both CLIs
            f.write(f"{port} {self.command} {self.path} Connection: {self.headers.get('Connection')} "
                    f"Content-Type: {self.headers.get('Content-Type')} body: {n > 0}\n")
        routes = json.load(open(routes_file))
        r = (routes.get(self.command + " " + self.path) or routes.get(self.path) or routes.get(self.path.split("?")[0])
             or {"status": 404, "body": "not found"})
        if isinstance(r, list):          # a sequence: one entry per call, the last one repeats
            cf = f"{routes_file}.{self.command}{self.path.replace('/', '_')}.n"
            try: i = int(open(cf).read())
            except OSError: i = 0
            open(cf, "w").write(str(i + 1))
            r = r[min(i, len(r) - 1)]
        body = r.get("body", "")
        body = body.encode() if isinstance(body, str) else json.dumps(body).encode()
        status = r.get("status", 200)   # standard reason phrases, as llama-server and ComfyUI send
        head = f"HTTP/1.1 {status} {r.get('reason') or HTTPStatus(status).phrase}\r\n"
        head += "".join(f"{k}: {v}\r\n" for k, v in r.get("headers", {}).items())
        head += f"Content-Length: {len(body)}\r\nConnection: close\r\n\r\n"
        self.wfile.write(head.encode() + body)
        self.close_connection = True
    do_GET = do_POST = handle_any
class S(socketserver.ThreadingMixIn, socketserver.TCPServer):
    allow_reuse_address = True
    daemon_threads = True
S(("127.0.0.1", port), H).serve_forever()
"""

LLM_PORT, COMFY_PORT = 19681, 19682


def models(*pairs):
    return {"body": {"data": [{"id": i, "status": {"value": v, "args": ["--models-preset", "x.ini"]}} for i, v in pairs]}}


def scenarios(home):
    """(name, llm routes, comfy routes, commands). Commands are argv lists, or shell lines run with bash where
    "$LAI" is the CLI under test."""
    slots = {"body": [{"is_processing": False, "id_task": 5.0, "n_ctx": 4096, "n_prompt_tokens": 100,
                       "n_prompt_tokens_cache": 50, "n_prompt_tokens_processed": 50}]}
    metrics = {"body": "# HELP x\nllamacpp:prompt_tokens_total 1234\nllamacpp:tokens_predicted_total 99\n"
                       "llamacpp:n_decode_total 7\nllamacpp:requests_deferred nan\nllamacpp:bad x\n"}
    chat = {"body": {"choices": [{"message": {"content": "hi"}}], "timings": {"predicted_n": 600,
                                                                              "predicted_per_second": 91.2345}}}
    stats = {"body": {"system": {"comfyui_version": "0.3.1"}, "devices": [{"name": "cuda:0 RTX", "vram_free": 12345678901}]}}
    queue = {"body": {"queue_running": [[1]], "queue_pending": []}}
    up = {"/health": {"body": {"status": "ok"}}, "/slots": slots, "/metrics": metrics, "POST /v1/chat/completions": chat}
    comfy = {"/system_stats": stats, "/queue": queue}
    loaded = models(("tiny", "loaded"), ("other", "unloaded"))
    return [
        ("services-up", {**up, "/models": {**loaded, "body": {"data": [
            {"id": "tiny", "status": {"value": "loaded", "args": ["--model", f"{home}/m.gguf"]}},
            {"id": "other", "status": {"value": "unloaded"}}]}}}, comfy,
         [["status"], ["status", "--json"], ["models", "--json"], ["models"], ["test", "--json"], ["test"],
          ["test", "llm"], ["monitor", "--json"], ["monitor", "--once"], ["load", "nope"]]),
        ("comfy-queue-html", up | {"/models": loaded}, {**comfy, "/queue": {"body": "<html>busy</html>"}},
         [["monitor", "--json"]]),
        ("comfy-vram-null", up | {"/models": loaded}, {**comfy, "/system_stats": {"body": {"devices": [{"vram_free": None}]}}},
         [["monitor", "--json"], ["test", "comfy", "--json"]]),
        ("router-data-null", up | {"/models": {"body": {"data": None}}}, {}, [["monitor", "--json"], ["models", "--json"]]),
        ("slots-not-dicts", up | {"/models": loaded, "/slots": {"body": ["x"]}}, {}, [["monitor", "--json"]]),
        ("comfy-html-stats", {}, {"/system_stats": {"body": "<html>"}}, [["test", "comfy", "--json"], ["status"]]),
        ("chat-redirect-307", up | {"/models": loaded, "POST /v1/chat/completions": {
            "status": 307, "reason": "Temporary Redirect", "headers": {"Location": "/v1/other"}}}, {},
         [["test", "llm", "--json"]]),
        ("health-redirect-loop", {"/health": {"status": 302, "reason": "Found", "headers": {"Location": "/health"}}},
         {"/system_stats": {"status": 301, "reason": "Moved Permanently", "headers": {"Location": "/s2"}},
          "/s2": stats}, [["status", "--json"], ["test", "--json"]]),
        ("http-500-on-load", up | {"/models": [loaded, loaded, models(("tiny", "unloaded"), ("other", "unloaded"))],
                                   "POST /models/unload": {"body": {}},
                                   "POST /models/load": {"status": 500, "reason": "Internal Server Error",
                                                         "body": "boom"}},
         {}, ["\"$LAI\" load other --force 2>&1 | cat"]),
        ("load-flow", up | {"/models": [loaded, loaded, models(("tiny", "unloaded"), ("other", "unloaded")),
                                        models(("tiny", "unloaded"), ("other", "loaded"))],
                            "POST /models/unload": {"body": {}}, "POST /models/load": {"body": {"success": True}}},
         {}, [["load", "other", "--force"]]),
        ("unload-flow", up | {"/models": [loaded, loaded, models(("tiny", "unloaded"), ("other", "unloaded"))],
                              "POST /models/unload": {"body": ""}}, {}, [["unload"]]),
        ("broken-pipe", {}, {}, ["\"$LAI\" help | true; echo rc=${PIPESTATUS[0]}",
                                 "\"$LAI\" status --json | true; echo rc=${PIPESTATUS[0]}"]),
    ]


def services_phase(tmp, py, rs, rec):
    home = tmp / "svc-home"
    home.mkdir()
    (home / "m.gguf").write_bytes(b"\0" * 3_000_000)
    (home / "models.ini").write_text("[tiny]\nmodel = /x\n[other]\nmodel = /y\n")
    (tmp / "fake_server.py").write_text(FAKE_SERVER)
    cfg = tmp / "svc.toml"
    cfg.write_text(f'[llm]\nport = {LLM_PORT}\nunit = "local-ai-diff-llm.service"\nmodels_ini = "{home}/models.ini"\n'
                   f'min_available_gb = 0\n[comfy]\nport = {COMFY_PORT}\nunit = "local-ai-diff-comfy.service"\n'
                   f'models_dir = "{home}/comfy"\n')
    fake_gpu = nvidia_dirs(tmp / "svc")["fake-gpu"]
    procs = []
    try:
        for name, llm, comfy, cmds in scenarios(home):
            for f in tmp.glob("routes-*"):
                f.unlink()
            for port, routes in ((LLM_PORT, llm), (COMFY_PORT, comfy)):
                rf = tmp / f"routes-{port}.json"
                rf.write_text(json.dumps(routes))
                if not any(p.args[2] == str(port) for p in procs):
                    procs.append(subprocess.Popen([sys.executable, str(tmp / "fake_server.py"), str(port), str(rf)]))
            time.sleep(0.5)
            env = {**os.environ, "LOCAL_AI_CONFIG": str(cfg), "HOME": str(home), "PATH": fake_gpu}
            env.pop("LOCAL_AI_BIN", None)
            env.pop("http_proxy", None)
            for cmd in cmds:
                out = []
                for impl in (py, rs):
                    for f in [*tmp.glob("routes-*.n"), *tmp.glob("routes-*.log")]:
                        f.unlink()
                    if isinstance(cmd, str):
                        lai = " ".join(f"'{x}'" for x in impl)
                        code, so, se = run(["bash", "-c", cmd.replace('"$LAI"', lai)], env, tmp)
                    else:
                        code, so, se = run(impl + cmd, env, tmp)
                    # the HTTP requests it made (method, path, headers that matter) are part of the comparison
                    # GET / never comes from the CLI here (Firecrawl is off): it is a desktop tool probing new ports
                    reqs = "".join(line for f in sorted(tmp.glob("routes-*.log"))
                                   for line in f.read_text().splitlines(True) if " GET / " not in line)
                    out.append((code, f"{so}--- requests\n{reqs}", se))
                rec(f"services/{name}: {cmd if isinstance(cmd, str) else 'local-ai ' + ' '.join(cmd)}", *out[0], *out[1])
    finally:
        for p in procs:
            p.kill()
            p.wait()


def run(argv, env, cwd):
    try:
        r = subprocess.run(argv, env=env, capture_output=True, text=True, timeout=120, cwd=cwd)
        return r.returncode, r.stdout, r.stderr
    except subprocess.TimeoutExpired:
        return "timeout", "", ""


def stderr_expected(py_err, rs_err):
    """A Python traceback against the binary's one-line `<Class>: <message>` with the same error class."""
    if "Traceback (most recent call last)" not in py_err:
        return False
    py_class = py_err.strip().splitlines()[-1].split(":", 1)[0].rsplit(".", 1)[-1]
    rs_class = (rs_err.strip().splitlines() or [""])[-1].split(":", 1)[0].rsplit(".", 1)[-1]
    return py_class == rs_class


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--rev", default=PY_REV)
    ap.add_argument("--bin", default=str(ROOT / "target/release/local-ai"))
    ap.add_argument("-v", action="store_true")
    a = ap.parse_args()
    with tempfile.TemporaryDirectory(prefix="local-ai-diff-") as d:
        tmp = Path(d)
        pydir = tmp / "py"
        pydir.mkdir()
        for f in ("local-ai", "local_ai_monitor.py"):
            (pydir / f).write_text(subprocess.run(["git", "-C", str(ROOT), "show", f"{a.rev}:{f}"], check=True,
                                                  capture_output=True, text=True).stdout)
        py = [sys.executable, str(pydir / "local-ai")]
        rs = [a.bin]
        counts = {"cases": 0, "ok": 0}
        stdout_fail, stderr_notes = [], []

        def rec(label, pc, po, pe, rc, ro, re_):
            counts["cases"] += 1
            if pc != rc or mask(po) != mask(ro):
                diff = "".join(difflib.unified_diff(mask(po).splitlines(True), mask(ro).splitlines(True),
                                                    "python", "rust", n=1))
                stdout_fail.append(f"{label}\n  exit python={pc} rust={rc}\n{diff}")
                return
            counts["ok"] += 1
            if mask(pe) != mask(re_):
                stderr_notes.append((stderr_expected(pe, re_), f"{label} (exit {pc})\n  python: {pe.strip()[-300:]!r}\n"
                                                               f"  rust:   {re_.strip()!r}"))
            if a.v:
                print(f"ok   {label}  (exit {pc})")

        for cname, cenv in fixtures(tmp).items():
            for pname, path in nvidia_dirs(tmp / cname).items():
                for cmd in COMMANDS if cname in ("basic", "firecrawl") or pname == "fake-gpu" else [[]]:
                    if cname.startswith("bad") and cmd not in ([], ["status", "--json"]):
                        continue
                    env = {**os.environ, **cenv, "PATH": path}
                    env.pop("LOCAL_AI_BIN", None)
                    rec(f"{cname}/{pname}: local-ai {' '.join(cmd)}", *run(py + cmd, env, tmp), *run(rs + cmd, env, tmp))
        services_phase(tmp, py, rs, rec)
        ok, cases = counts["ok"], counts["cases"]
        print(f"\n{ok}/{cases} cases: same exit code and stdout")
        for f in stdout_fail:
            print(f"\nSTDOUT/EXIT DIFF  {f}")
        unexpected = [n for e, n in stderr_notes if not e]
        print(f"\nstderr: {len(stderr_notes)} differ, {len(stderr_notes) - len(unexpected)} of them a Python "
              f"traceback against the binary's one-line error with the same error class")
        for e, n in stderr_notes:
            print(f"\n{'expected' if e else 'UNEXPECTED'} stderr diff  {n}")
        return 0 if not stdout_fail and not unexpected else 1


if __name__ == "__main__":
    sys.exit(main())
