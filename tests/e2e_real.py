#!/usr/bin/env python3
"""Real end-to-end run of the binary on this machine: the real GPU, llama-server (through the configured LLM unit),
ComfyUI and the user's own config. NOT part of the unit suite: it stops and starts the real services.

Steps (each must exit 0): status --json (recorded) -> up llm -> load <preset> -> monitor --watch in the background
-> test llm --json (a real completion with tok/s) -> the watcher sees llm_request_done -> up comfy (the LLM stops)
-> test comfy --json -> down -> restore the recorded state. The restore runs even when a step fails. At the end it
checks that the services match the recording and that no llama-server/ComfyUI process was left outside its unit.

usage: tests/e2e_real.py [--preset inkling-2-mini] [--bin target/release/local-ai]
"""
import argparse
import json
import os
import signal
import subprocess
import sys
import threading
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
LOG = []


def say(obj):
    LOG.append(obj)
    print(json.dumps(obj, ensure_ascii=False), flush=True)


def step(bin_, *args, timeout=900, check=True):
    t0 = time.time()
    r = subprocess.run([bin_, *args], capture_output=True, text=True, timeout=timeout)
    say({"step": " ".join(args), "exit": r.returncode, "seconds": round(time.time() - t0, 1),
         "stdout": r.stdout.strip()[-1500:], "stderr": r.stderr.strip()[-800:]})
    if check and r.returncode != 0:
        raise SystemExit(f"step failed: local-ai {' '.join(args)} -> exit {r.returncode}")
    return r


def model_processes():
    """llama-server and ComfyUI processes of this user: {pid: (name, cgroup unit)}."""
    out = {}
    for pid in filter(str.isdigit, os.listdir("/proc")):
        try:
            argv = Path(f"/proc/{pid}/cmdline").read_bytes().split(b"\0")
            cg = Path(f"/proc/{pid}/cgroup").read_text().strip().rsplit("/", 1)[-1]
        except OSError:
            continue
        name = os.path.basename(argv[0].decode(errors="replace"))
        if name == "llama-server" or any(a.endswith(b"main.py") and b"ComfyUI" in a for a in argv):
            out[int(pid)] = (name, cg)
    return out


def summary(status):
    s = status["services"]
    return {k: {"running": v["running"], "loaded": sorted(v.get("loaded_models", []))} for k, v in s.items()}


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--preset", default="inkling-2-mini")
    ap.add_argument("--bin", default=str(ROOT / "target/release/local-ai"))
    a = ap.parse_args()
    b = a.bin
    before_procs = model_processes()
    before = json.loads(step(b, "status", "--json").stdout)
    say({"recorded": summary(before), "model_processes": {str(k): v for k, v in before_procs.items()}})
    failed = None
    try:
        step(b, "up", "llm")
        step(b, "load", a.preset)
        watch = subprocess.Popen([b, "monitor", "--watch"], stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
        events = []
        reader = threading.Thread(target=lambda: events.extend(json.loads(l) for l in watch.stdout), daemon=True)
        reader.start()
        time.sleep(4)                                   # past the 1.5 s backlog replay
        r = step(b, "test", "llm", "--json")
        res = json.loads(r.stdout)["results"]["llm"]
        assert res["ok"] and res["tok_per_s"] > 0, res
        deadline = time.time() + 60
        while time.time() < deadline and not any(e["event"] == "llm_request_done" for e in events):
            time.sleep(1)
        watch.send_signal(signal.SIGINT)
        rc = watch.wait(30)
        reader.join(5)
        done = [e for e in events if e["event"] == "llm_request_done"]
        say({"step": "monitor --watch", "exit": rc, "events": [e["event"] for e in events], "llm_request_done": done})
        assert rc == 0 and done, "no llm_request_done event"
        r = step(b, "up", "comfy")
        assert "llm: stopping (shares the GPU with comfy)" in r.stdout, r.stdout
        st = json.loads(step(b, "status", "--json").stdout)
        assert not st["services"]["llm"]["running"] and st["services"]["comfy"]["running"], summary(st)
        say({"check": "llm stopped automatically when comfy started", "services": summary(st)})
        r = step(b, "test", "comfy", "--json")
        assert json.loads(r.stdout)["results"]["comfy"]["ok"]
        step(b, "down")
    except (AssertionError, SystemExit, subprocess.TimeoutExpired) as e:
        failed = str(e) or type(e).__name__
        say({"failed": failed})
    finally:
        rec = summary(before)
        if not rec["llm"]["running"] and not rec["comfy"]["running"]:
            step(b, "down", check=False)
        if rec["comfy"]["running"]:
            step(b, "up", "comfy", check=False)
        if rec["llm"]["running"]:
            step(b, "up", "llm", check=False)
            loaded_now = summary(json.loads(step(b, "status", "--json").stdout))["llm"]["loaded"]
            for m in loaded_now:
                if m not in rec["llm"]["loaded"]:
                    step(b, "unload", m, check=False)
            for m in rec["llm"]["loaded"]:
                if m not in loaded_now:
                    step(b, "load", m, check=False)
        after = json.loads(step(b, "status", "--json").stdout)
        time.sleep(2)
        after_procs = model_processes()
        stray = {str(p): v for p, v in after_procs.items()
                 if p not in before_procs and not v[1].startswith(("local-ai-llm.service", "local-ai-comfy.service"))}
        same = summary(after) == rec
        say({"restored": same, "after": summary(after), "new_model_processes_outside_units": stray})
    ok = failed is None and same and not stray
    say({"e2e": "PASS" if ok else "FAIL"})
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())
