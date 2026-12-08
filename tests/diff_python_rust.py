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
import os
import re
import subprocess
import sys
import tempfile
import textwrap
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
        cases = ok = 0
        stdout_fail, stderr_notes = [], []
        for cname, cenv in fixtures(tmp).items():
            for pname, path in nvidia_dirs(tmp / cname).items():
                for cmd in COMMANDS if cname in ("basic", "firecrawl") or pname == "fake-gpu" else [[]]:
                    if cname.startswith("bad") and cmd not in ([], ["status", "--json"]):
                        continue
                    env = {**os.environ, **cenv, "PATH": path}
                    env.pop("LOCAL_AI_BIN", None)
                    pc, po, pe = run(py + cmd, env, tmp)
                    rc, ro, re_ = run(rs + cmd, env, tmp)
                    cases += 1
                    label = f"{cname}/{pname}: local-ai {' '.join(cmd)}"
                    if pc != rc or mask(po) != mask(ro):
                        diff = "".join(difflib.unified_diff(mask(po).splitlines(True), mask(ro).splitlines(True),
                                                            "python", "rust", n=1))
                        stdout_fail.append(f"{label}\n  exit python={pc} rust={rc}\n{diff}")
                        continue
                    ok += 1
                    if mask(pe) != mask(re_):
                        expected = stderr_expected(pe, re_)
                        stderr_notes.append((expected, f"{label} (exit {pc})\n  python: {pe.strip()[-300:]!r}\n"
                                                       f"  rust:   {re_.strip()!r}"))
                    if a.v:
                        print(f"ok   {label}  (exit {pc})")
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
