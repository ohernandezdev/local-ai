#!/usr/bin/env python3
"""Server-level LLM benchmark for llama.cpp on this workstation.

Starts llama-server with a given binary/model/flags, then measures:
  short : 512 generated tokens from a short prompt (decode speed at depth ~0)
  deep  : ~100k-token prompt, 256 generated tokens (prefill speed + decode at depth)
  needle: ~200k-token prompt with one hidden fact; checks the answer (long-context correctness)
Prints one JSON line per run. Exits non-zero if the server fails to load.

usage: bench.py --bin DIR --model GGUF --label NAME [--tests short,deep,needle] [--force] -- <extra llama-server args>

llama-server runs through `local-ai run` (the repo's CLI): its own systemd scope under the LLM RAM cap, refused while
another LLM runs or RAM is short (--force overrides the refusal, not the cap).
"""
import argparse, json, os, signal, subprocess, sys, time, urllib.request

PORT = 8099
# The repo's CLI binary (built by install.sh / cargo build --release). $LOCAL_AI_BIN may name another build; install.sh
# reads the same variable as its link directory, so only a file counts here.
LOCAL_AI = os.environ.get("LOCAL_AI_BIN", "")
if not os.path.isfile(LOCAL_AI):
    LOCAL_AI = os.path.join(os.path.dirname(os.path.dirname(os.path.abspath(__file__))), "target", "release", "local-ai")


def post(body, timeout=1800):
    body = {**body, "cache_prompt": False}  # never reuse a previous test's prompt prefix
    req = urllib.request.Request(f"http://127.0.0.1:{PORT}/v1/chat/completions",
                                 json.dumps(body).encode(), {"Content-Type": "application/json"})
    return json.load(urllib.request.urlopen(req, timeout=timeout))


def filler(n_lines, needle_at=None):
    out = []
    for i in range(n_lines):
        if needle_at is not None and i == needle_at:
            out.append("IMPORTANT: the secret vault code is 7391-QX-42.")
        out.append(f"Record {i}: sensor {i % 97} reported {((i * 7919) % 1000) / 10:.1f} units at station {i % 13}.")
    return "\n".join(out)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--bin", required=True)
    ap.add_argument("--model", required=True)
    ap.add_argument("--label", required=True)
    ap.add_argument("--libs", default="")
    ap.add_argument("--tests", default="short,deep,needle")
    ap.add_argument("--force", action="store_true", help="start even if local-ai run's guard refuses")
    ap.add_argument("extra", nargs=argparse.REMAINDER)
    a = ap.parse_args()
    extra = [x for x in a.extra if x != "--"]

    env = dict(os.environ)
    env["LD_LIBRARY_PATH"] = ":".join(x for x in [a.bin, a.libs, env.get("LD_LIBRARY_PATH", "")] if x)
    logdir = os.path.join(os.path.dirname(os.path.abspath(__file__)), "logs")
    os.makedirs(logdir, exist_ok=True)
    log = open(os.path.join(logdir, f"{a.label}.log"), "w")
    # Refuse to start if something already listens on the port: otherwise /health could answer from it.
    try:
        urllib.request.urlopen(f"http://127.0.0.1:{PORT}/health", timeout=1)
        print(json.dumps({"label": a.label, "error": f"port {PORT} already in use"})); sys.exit(1)
    except urllib.error.URLError:
        pass
    cmd = [f"{a.bin}/llama-server", "-m", a.model, "--host", "127.0.0.1", "--port", str(PORT),
           "--jinja", "-np", "1", "--temp", "1.0", "--top-p", "1.0", "--top-k", "0", "--min-p", "0.0"] + extra
    cmd = [LOCAL_AI, "run"] + (["--force"] if a.force else []) + ["--"] + cmd
    p = subprocess.Popen(cmd, stdout=log, stderr=subprocess.STDOUT, env=env, start_new_session=True)
    res = {"label": a.label, "args": " ".join(extra)}
    try:
        for _ in range(240):
            if p.poll() is not None:
                res["error"] = "refused by local-ai run (see the log)" if p.returncode == 3 else "load failed"
                print(json.dumps(res)); sys.exit(1)
            try:
                if json.load(urllib.request.urlopen(f"http://127.0.0.1:{PORT}/health", timeout=2)).get("status") == "ok":
                    break
            except Exception:
                pass
            time.sleep(1)
        res["vram_mib"] = int(round(float(subprocess.check_output(
            ["nvidia-smi", "--query-gpu=memory.used", "--format=csv,noheader,nounits"]).split()[0])))
        if res["vram_mib"] < 8000:
            res["error"] = "model not on GPU (CUDA backend missing?)"; print(json.dumps(res)); sys.exit(1)
        props = json.load(urllib.request.urlopen(f"http://127.0.0.1:{PORT}/props", timeout=5))
        if os.path.basename(a.model) not in json.dumps(props):
            res["error"] = "server on port is not serving the requested model"; print(json.dumps(res)); sys.exit(1)
        tests = a.tests.split(",")
        if "short" in tests:
            post({"messages": [{"role": "user", "content": "Hi"}], "max_tokens": 16})  # warm-up
            r = post({"messages": [{"role": "user", "content": "Write a detailed 600-word essay about the history of the printing press."}],
                      "max_tokens": 512, "ignore_eos": True})
            res["short_tg"] = round(r["timings"]["predicted_per_second"], 1)
        if "deep" in tests:
            r = post({"messages": [{"role": "user", "content": filler(4300) + "\n\nIn two sentences, what kind of data is listed above?"}],
                      "max_tokens": 256, "ignore_eos": True})
            t = r["timings"]
            res.update(deep_prompt_tok=t["prompt_n"], deep_pp=round(t["prompt_per_second"]), deep_tg=round(t["predicted_per_second"], 1))
        if "needle" in tests:
            r = post({"messages": [{"role": "user", "content": filler(10700, needle_at=3900) +
                                    "\n\nWhat is the secret vault code mentioned in the text? Reply with the code only."}],
                      "max_tokens": 2048})
            t = r["timings"]
            ans = (r["choices"][0]["message"].get("content") or "").strip()
            res.update(needle_prompt_tok=t["prompt_n"], needle_pp=round(t["prompt_per_second"]),
                       needle_ok="7391-QX-42" in ans, needle_answer=ans[:60])
    except Exception as e:
        res["error"] = f"{type(e).__name__}: {e}"[:200]
    finally:
        try:  # the server may already have exited (bad flag, OOM): still print the result line
            os.killpg(p.pid, signal.SIGTERM)
            p.wait(30)
        except ProcessLookupError:
            pass
        except subprocess.TimeoutExpired:
            os.killpg(p.pid, signal.SIGKILL)
    print(json.dumps(res), flush=True)


if __name__ == "__main__":
    main()
