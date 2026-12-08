"""local-ai monitor — live terminal dashboard for the local AI services.

Stdlib only (curses). Called by `local-ai monitor`; reads the service map from the CLI config.
Data: nvidia-smi, llama.cpp router (/models, /slots, /metrics), ComfyUI (/queue, /system_stats),
systemd journal of local-ai-llm / local-ai-comfy (timings, progress, load events), systemd's view of the LLM
cgroup's RAM and cap (and of `local-ai run` scopes), /proc/meminfo.
"""
import collections
import curses
import json
import re
import subprocess
import threading
import time
import urllib.request

# Defaults; local-ai passes its configured service map to main(), which overrides these.
LLM = "http://127.0.0.1:8080"
COMFY = "http://127.0.0.1:8188"
UNITS = {"llm": "local-ai-llm.service", "comfy": "local-ai-comfy.service"}
PORTS = {"llm": 8080, "comfy": 8188}
GIB = 1024 ** 3
RUN_PREFIX = "local-ai-run-"     # transient scopes made by `local-ai run`


def get(url, timeout=1.5):
    try:
        with urllib.request.urlopen(url, timeout=timeout) as r:
            body = r.read()
            try:
                return json.loads(body)
            except ValueError:
                return body.decode(errors="replace")
    except Exception:
        return None


def fmt_k(n):
    if n is None:
        return "-"
    n = float(n)
    return f"{n / 1e6:.1f}M" if n >= 1e6 else f"{n / 1e3:.1f}K" if n >= 1e3 else f"{n:.0f}"


def bar(frac, width):
    frac = max(0.0, min(1.0, frac or 0))
    full = int(round(frac * width))
    return "█" * full + "░" * (width - full)


# ---------------- journal tail ----------------

class Journal(threading.Thread):
    """Follows the llm/comfy units' journal and turns lines into events."""

    RE_FINAL_PP = re.compile(r"task (\d+) \| prompt eval time =\s*([\d.]+) ms /\s*(\d+) tokens.*?([\d.]+) tokens per second")
    RE_FINAL_TG = re.compile(r"task (\d+) \|\s+eval time =\s*([\d.]+) ms /\s*(\d+) tokens.*?([\d.]+) tokens per second")
    RE_TOTAL = re.compile(r"task (\d+) \|\s+total time =\s*([\d.]+) ms")
    RE_PROGRESS = re.compile(r"task (\d+) \| prompt processing, n_tokens =\s*(\d+), progress = ([\d.]+), t =\s*([\d.]+) s /\s*([\d.]+)")
    RE_GEN = re.compile(r"task (\d+) \| n_gen =\s*(\d+), tg =\s*([\d.]+) t/s")
    RE_COMFY_DONE = re.compile(r"Prompt executed in ([\d.]+) seconds")
    RE_MOECACHE = re.compile(r"moe cache auto: .*?cache (\d+) MiB")
    RE_SELECT = re.compile(r"selected slot by LCP similarity, f_sim_best = ([\d.]+)")
    RE_LAUNCH = re.compile(r"task (\d+) \| processing task")
    RE_PREFIX = re.compile(r"^\d{4}-\d\d-\d\dT(\d\d:\d\d:\d\d)\S*\s+\S+\s+[^:]+:\s?")

    def __init__(self):
        super().__init__(daemon=True)
        self.lines = collections.deque(maxlen=400)
        self.requests = collections.deque(maxlen=200)   # finished LLM requests
        self.partial = {}                               # task id -> request being built
        self.live = {}                                  # latest progress for the running task
        self.comfy_last = None
        self.pending_sim = None                         # cache share announced for the next task
        self.moe_cache_mib = None
        self.events = collections.deque(maxlen=1000)    # for --watch (agents)
        self.backlog_done = False                       # journal history replayed; only new lines become events
        self.lock = threading.Lock()

    def run(self):
        cmd = ["journalctl", "--user", "-f", "-n", "600", "-o", "short-iso"]
        for u in UNITS.values():
            cmd += ["-u", u]
        p = subprocess.Popen(cmd, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True, bufsize=1)
        for line in p.stdout:
            self.feed(line.rstrip("\n"))

    def feed(self, raw):
        m = self.RE_PREFIX.match(raw)
        when, line = (m.group(1), raw[m.end():]) if m else (time.strftime("%H:%M:%S"), raw)
        with self.lock:
            self.lines.append(line)
            m = self.RE_MOECACHE.search(line)
            if m:
                self.moe_cache_mib = int(m[1])
                return
            m = self.RE_SELECT.search(line)
            if m:
                self.pending_sim = float(m[1])
                return
            m = self.RE_LAUNCH.search(line)
            if m:
                if self.pending_sim is not None:
                    self.partial.setdefault(int(m[1]), {})["sim"] = self.pending_sim
                self.pending_sim = None
                return
            m = self.RE_PROGRESS.search(line)
            if m:
                self.live = {"task": int(m[1]), "phase": "prompt", "progress": float(m[3]), "pp": float(m[5]),
                             "t": time.time()}
                return
            m = self.RE_GEN.search(line)
            if m:
                self.live = {"task": int(m[1]), "phase": "gen", "n_gen": int(m[2]), "tg": float(m[3]), "t": time.time()}
                return
            m = self.RE_FINAL_PP.search(line)
            if m:
                self.partial.setdefault(int(m[1]), {})["pp_tokens"], self.partial[int(m[1])]["pp"] = int(m[3]), float(m[4])
                return
            m = self.RE_FINAL_TG.search(line)
            if m:
                self.partial.setdefault(int(m[1]), {})["gen"], self.partial[int(m[1])]["tg"] = int(m[3]), float(m[4])
                return
            m = self.RE_TOTAL.search(line)
            if m:
                req = self.partial.pop(int(m[1]), {})
                req.update(task=int(m[1]), total_s=float(m[2]) / 1000, when=when)
                # prompt/cache from the log when the monitor did not see the slot live:
                # f_sim = share of the new prompt reused from cache; processed tokens = the rest
                if "prompt" not in req and "pp_tokens" in req:
                    sim = req.get("sim", 0.0)
                    total = round(req["pp_tokens"] / (1 - sim)) if sim < 0.999 else req["pp_tokens"]
                    req.update(prompt=total, cache=total - req["pp_tokens"], estimated=True)
                if self.backlog_done:
                    self.events.append({"event": "llm_request_done", **req})
                self.requests.append(req)
                self.live = {}
                return
            m = self.RE_COMFY_DONE.search(line)
            if m:
                self.comfy_last = float(m[1])
                if self.backlog_done:
                    self.events.append({"event": "comfy_prompt_done", "when": when, "seconds": float(m[1])})
                return
            if self.backlog_done and re.search(r"load_model: loading model|server_run_i: model loaded|"
                                               r"exiting due to model loading error|failed to load", line):
                self.events.append({"event": "llm_model_log", "when": when, "line": line[:200]})


# ---------------- data collection ----------------

def unit_state(unit):
    out = subprocess.run(["systemctl", "--user", "show", unit, "-p", "ActiveState", "-p", "ActiveEnterTimestampMonotonic"],
                         capture_output=True, text=True).stdout
    vals = dict(l.split("=", 1) for l in out.strip().splitlines() if "=" in l)
    state = vals.get("ActiveState", "unknown")
    up_s = None
    try:
        mono = int(vals.get("ActiveEnterTimestampMonotonic", "0")) / 1e6
        if mono:
            up_s = time.monotonic() - mono
    except ValueError:
        pass
    return state, up_s


def unit_memory(unit):
    """RAM of a systemd user unit's cgroup and its cap (bytes; None = not set / infinity). While the unit runs, the
    numbers come from the kernel's cgroup files (the cap in force); otherwise from the unit's configured properties."""
    out = subprocess.run(["systemctl", "--user", "show", unit, "-p", "ActiveState", "-p", "ControlGroup",
                          "-p", "MemoryCurrent", "-p", "MemoryMax", "-p", "MemorySwapCurrent", "-p", "MemorySwapMax",
                          "-p", "Description"], capture_output=True, text=True).stdout
    vals = dict(l.split("=", 1) for l in out.splitlines() if "=" in l)
    cg = vals.get("ControlGroup")
    files = {"MemoryCurrent": "memory.current", "MemoryMax": "memory.max", "MemorySwapCurrent": "memory.swap.current",
             "MemorySwapMax": "memory.swap.max"}
    if vals.get("ActiveState") == "active" and cg:
        for key, name in files.items():
            try:
                with open(f"/sys/fs/cgroup{cg}/{name}") as f:
                    vals[key] = f.read().strip()
            except OSError:
                pass

    def num(key):
        v = vals.get(key, "")
        return int(v) if v.isdigit() and int(v) < 2 ** 63 else None
    return {"unit": unit, "active": vals.get("ActiveState") == "active", "current_bytes": num("MemoryCurrent"),
            "max_bytes": num("MemoryMax"), "swap_current_bytes": num("MemorySwapCurrent"),
            "swap_max_bytes": num("MemorySwapMax"), "description": vals.get("Description", "")}


def run_scopes():
    """Active `local-ai run` scopes with their RAM and cap."""
    out = subprocess.run(["systemctl", "--user", "list-units", "--type=scope", "--state=active", "--plain",
                          "--no-legend", f"{RUN_PREFIX}*"], capture_output=True, text=True).stdout
    return [unit_memory(line.split()[0]) for line in out.splitlines() if line.strip()]


def system_memory():
    vals = {}
    with open("/proc/meminfo") as f:
        for line in f:
            k, _, v = line.partition(":")
            vals[k] = int(v.split()[0]) * 1024
    return {"available_bytes": vals.get("MemAvailable", 0), "total_bytes": vals.get("MemTotal", 0)}


def fmt_mem(m, width=16):
    """One line: a cgroup's RAM against its cap."""
    g = lambda n: f"{n / GIB:.1f}"
    cur, cap, scur, scap = m["current_bytes"], m["max_bytes"], m["swap_current_bytes"], m["swap_max_bytes"]
    swap = f" · swap {g(scur or 0)}/{g(scap)} GiB" if scap is not None and m["active"] else \
        f" · swap cap {g(scap)} GiB" if scap is not None else ""
    if m["active"] and cur is not None:
        if cap is None:
            return f"RAM {g(cur)} GiB, NO CAP (run install.sh)"
        return f"RAM [{bar(cur / cap, width)}] {g(cur)}/{g(cap)} GiB cap{swap}"
    return f"RAM cap {g(cap)} GiB{swap}" if cap is not None else "no RAM cap (run install.sh)"


def gpu():
    try:
        q = subprocess.run(["nvidia-smi", "--query-gpu=name,utilization.gpu,memory.used,memory.total,temperature.gpu,"
                            "power.draw,clocks.sm,clocks.mem", "--format=csv,noheader,nounits"],
                           capture_output=True, text=True, timeout=3).stdout.strip().split(", ")
        num = lambda x: int(round(float(x)))  # newer drivers report e.g. temperature as "35.97"
        return {"name": q[0].replace("NVIDIA GeForce ", ""), "util": num(q[1]), "used": num(q[2]), "total": num(q[3]),
                "temp": num(q[4]), "power": float(q[5]), "sm": num(q[6]), "mem": num(q[7])}
    except Exception:
        return None


def metrics(model):
    txt = get(f"{LLM}/metrics?model={model}")
    if not isinstance(txt, str) or "llamacpp" not in txt:
        return None
    out = {}
    for line in txt.splitlines():
        if line.startswith("llamacpp:"):
            k, _, v = line.partition(" ")
            try:
                out[k.split(":", 1)[1]] = float(v)
            except ValueError:
                pass
    return out


def snapshot(journal):
    s = {"time": time.strftime("%H:%M:%S"), "services": {}, "gpu": gpu(), "llm": None, "comfy": None,
         "memory": {"llm": unit_memory(UNITS["llm"]), "runs": run_scopes(), **system_memory()}}
    for svc in ("llm", "comfy"):
        state, up_s = unit_state(UNITS[svc])
        healthy = get(f"http://127.0.0.1:{PORTS[svc]}/{'health' if svc == 'llm' else 'system_stats'}") is not None
        s["services"][svc] = {"state": state, "healthy": healthy, "uptime_s": up_s}
    if "firecrawl" in PORTS:
        s["services"]["firecrawl"] = {"state": "docker", "healthy": get(f"http://127.0.0.1:{PORTS['firecrawl']}/", 1) is not None,
                                      "uptime_s": None}

    if s["services"]["llm"]["healthy"]:
        models = (get(f"{LLM}/models") or {}).get("data", [])
        mstate = {m["id"]: m.get("status", {}).get("value") for m in models}
        loaded = [k for k, v in mstate.items() if v in ("loaded", "loading", "sleeping")]
        llm = {"models": mstate, "slot": None, "metrics": None}
        if loaded and mstate[loaded[0]] == "loaded":
            slots = get(f"{LLM}/slots?model={loaded[0]}")
            if isinstance(slots, list) and slots:
                llm["slot"] = {k: slots[0].get(k) for k in ("is_processing", "id_task", "n_ctx", "n_prompt_tokens",
                                                             "n_prompt_tokens_cache", "n_prompt_tokens_processed")}
                # remember prompt/cache size per task to join with the finished-request timings
                sl = llm["slot"]
                if sl["is_processing"] and sl["id_task"] is not None:
                    with journal.lock:
                        journal.partial.setdefault(sl["id_task"], {}).update(
                            prompt=sl["n_prompt_tokens"], cache=sl["n_prompt_tokens_cache"])
            llm["metrics"] = metrics(loaded[0])
        s["llm"] = llm

    if s["services"]["comfy"]["healthy"]:
        q = get(f"{COMFY}/queue") or {}
        st = get(f"{COMFY}/system_stats") or {}
        dev = (st.get("devices") or [{}])[0]
        s["comfy"] = {"running": len(q.get("queue_running", [])), "pending": len(q.get("queue_pending", [])),
                      "vram_free_gb": round(dev.get("vram_free", 0) / 1e9, 1), "last_s": journal.comfy_last}
    with journal.lock:
        s["live"] = dict(journal.live)
        s["requests"] = list(journal.requests)
        s["moe_cache_mib"] = journal.moe_cache_mib
        s["log"] = list(journal.lines)[-60:]
    return s


# ---------------- rendering ----------------

def frame_lines(s, width, height, big_log):
    """Return [(text, style)] rows; style in {'title','ok','warn','bad','dim',None}."""
    rows = []
    add = lambda t, st=None: rows.append((t[:width - 1], st))
    add(f" local-ai monitor   {s['time']}   q quit · l logs", "title")
    add("")
    if not big_log:
        add("SERVICES", "title")
        for svc, e in s["services"].items():
            if e["healthy"]:
                mark, st, word = "●", "ok", "up"
            elif e["state"] in ("activating", "reloading"):
                mark, st, word = "◐", "warn", "starting"
            elif e["state"] == "active":
                mark, st, word = "◐", "warn", "starting"
            else:
                mark, st, word = "○", "bad", "down"
            up = ""
            if e["uptime_s"] and e["healthy"]:
                m = int(e["uptime_s"] // 60)
                up = f"{m // 60}h{m % 60:02d}m" if m >= 60 else f"{m}m"
            extra = ""
            if svc == "llm" and s["llm"]:
                act = [f"{k} ({v})"
                       for k, v in s["llm"]["models"].items() if v in ("loaded", "loading", "sleeping")]
                extra = "  " + (", ".join(act) if act else "no model loaded (loads on first request)")
            add(f"  {mark} {svc:<10} {word:<10} {up:>6}  :{PORTS[svc]}{extra}", st)
        add("")
        g = s["gpu"]
        add("GPU", "title")
        if g:
            add(f"  {g['name']}  util {g['util']:>3}%  VRAM [{bar(g['used'] / g['total'], 18)}] "
                f"{g['used'] / 1024:.1f}/{g['total'] / 1024:.1f} GB  {g['temp']}°C  {g['power']:.0f} W  "
                f"core {g['sm']} MHz  memory {g['mem']} MHz",
                "warn" if g["temp"] >= 80 else None)
        else:
            add("  nvidia-smi not available", "bad")
        add("")
        mem = s.get("memory")
        if mem:
            add("MEMORY", "title")
            lm = mem["llm"]
            near = lm["active"] and lm["max_bytes"] and (lm["current_bytes"] or 0) >= 0.9 * lm["max_bytes"]
            add(f"  llm cgroup   {fmt_mem(lm, 18)}", "bad" if near or (lm["active"] and lm["max_bytes"] is None) else None)
            for r in mem["runs"]:
                add(f"  run scope    {fmt_mem(r, 18)}  {r['unit']}: {r['description'][len('local-ai run: '):][:60]}", "warn")
            avail = mem["available_bytes"]
            add(f"  system       {avail / GIB:.1f} of {mem['total_bytes'] / GIB:.1f} GiB available",
                "bad" if avail < 8 * GIB else None)
            add("")
        if s["llm"]:
            add("LLM NOW", "title")
            sl, live = s["llm"]["slot"], s["live"]
            if not sl:
                add("  no model loaded", "dim")
            else:
                if sl["is_processing"] and live.get("phase") == "gen":
                    state, st = f"generating · {live['n_gen']} tokens at {live['tg']:.1f} t/s", "warn"
                elif sl["is_processing"] and live.get("phase") == "prompt":
                    state, st = f"reading prompt · {live['progress'] * 100:.0f}% at {live['pp']:.0f} t/s", "warn"
                elif sl["is_processing"]:
                    state, st = "processing", "warn"
                else:
                    state, st = "idle", "ok"
                add(f"  state: {state}", st)
                p, c = sl.get("n_prompt_tokens") or 0, sl.get("n_prompt_tokens_cache") or 0
                ctx = sl.get("n_ctx") or 1
                hit = f"{c / p * 100:.0f}%" if p else "-"
                if sl["is_processing"]:
                    add(f"  prompt {fmt_k(p)} tok · cache {fmt_k(c)} ({hit}) · processed "
                        f"{fmt_k(sl.get('n_prompt_tokens_processed'))} · context [{bar(p / ctx, 16)}] {fmt_k(p)}/{fmt_k(ctx)}",
                        "ok" if p and c / p >= 0.5 else None)
                else:
                    # idle: the slot keeps the last conversation (prompt + reply) for prefix reuse
                    add(f"  cached context ready for reuse: {fmt_k(p)} tok · [{bar(p / ctx, 16)}] {fmt_k(p)}/{fmt_k(ctx)}", "dim")
                if s.get("moe_cache_mib"):
                    add(f"  MoE expert cache in VRAM: {s['moe_cache_mib'] / 1024:.1f} GB (more cache = more t/s)", "dim")
                m = s["llm"]["metrics"]
                if m:
                    add(f"  server: {fmt_k(m.get('prompt_tokens_total'))} tok read · {fmt_k(m.get('tokens_predicted_total'))} "
                        f"generated · {m.get('n_decode_total', 0):.0f} decodes · requests in progress "
                        f"{m.get('requests_processing', 0):.0f}, queued {m.get('requests_deferred', 0):.0f}", "dim")
                else:
                    add("  server metrics: disabled until the next `local-ai restart llm`", "dim")
            add("")
            reqs = [r for r in s["requests"] if "tg" in r or "pp" in r]
            add("RECENT REQUESTS (~ = estimated from the log)", "title")
            add(f"  {'time':<9}{'prompt':>8}{'cache':>8}{'prefill t/s':>13}{'gen':>7}{'gen t/s':>9}{'total':>8}", "dim")
            room = max(1, height - len(rows) - (14 if s["comfy"] else 10))
            for r in reqs[-room:]:
                p, c = r.get("prompt"), r.get("cache")
                hit = f"{c / p * 100:.0f}%" if p and c is not None else "-"
                ptxt = ("~" if r.get("estimated") else "") + fmt_k(p)
                add(f"  {r['when']:<9}{ptxt:>8}{hit:>8}{r.get('pp', 0):>13.0f}{r.get('gen', 0):>7}"
                    f"{r.get('tg', 0):>9.1f}{r.get('total_s', 0):>7.1f}s", "ok" if p and c and c / p >= 0.5 else None)
            if reqs:
                n = len(reqs)
                read = sum(r.get("pp_tokens", 0) for r in reqs)
                cached = sum(r.get("cache", 0) or 0 for r in reqs)
                gen = sum(r.get("gen", 0) for r in reqs)
                avg = sum(r.get("tg", 0) for r in reqs) / n
                add(f"  total: {n} requests · {fmt_k(read)} tok read · {fmt_k(cached)} from cache · "
                    f"{fmt_k(gen)} generated · avg {avg:.1f} t/s", "dim")
            else:
                add("  none yet: they show up here as each request finishes", "dim")
            add("")
        if s["comfy"]:
            c = s["comfy"]
            add("COMFYUI", "title")
            last = f"{c['last_s']:.1f} s" if c["last_s"] else "-"
            add(f"  queue: {c['running']} running, {c['pending']} pending · last: {last} · "
                f"VRAM free {c['vram_free_gb']} GB", "warn" if c["running"] else None)
            add("")
    add("LOG", "title")
    room = max(1, height - len(rows) - 1)
    for line in s["log"][-room:]:
        add("  " + re.sub(r"^\[\d+\] [\d.]+ [IWE] ", "", line), "dim")
    return rows


def draw(scr, journal, interval):
    curses.curs_set(0)
    curses.use_default_colors()
    pairs = {"title": (curses.COLOR_CYAN, curses.A_BOLD), "ok": (curses.COLOR_GREEN, 0),
             "warn": (curses.COLOR_YELLOW, 0), "bad": (curses.COLOR_RED, 0), "dim": (-1, curses.A_DIM)}
    attr = {}
    for i, (k, (fg, extra)) in enumerate(pairs.items(), start=1):
        curses.init_pair(i, fg, -1)
        attr[k] = curses.color_pair(i) | extra
    scr.timeout(int(interval * 1000))
    big_log = False
    while True:
        s = snapshot(journal)
        h, w = scr.getmaxyx()
        scr.erase()
        for y, (text, st) in enumerate(frame_lines(s, w, h, big_log)[:h]):
            try:
                scr.addstr(y, 0, text, attr.get(st, 0))
            except curses.error:
                pass
        scr.refresh()
        k = scr.getch()
        if k in (ord("q"), ord("Q"), 27):
            return
        if k in (ord("l"), ord("L")):
            big_log = not big_log


def watch(journal, heartbeat=10.0):
    """NDJSON event stream for agents: one JSON object per line, flushed immediately."""
    def out(obj):
        print(json.dumps(obj, ensure_ascii=False), flush=True)
    time.sleep(1.5)
    with journal.lock:
        journal.backlog_done = True
    prev = None
    last_beat = 0.0
    while True:
        s = snapshot(journal)
        state = {k: v["healthy"] for k, v in s["services"].items()}
        if s["llm"]:
            state["llm_loaded"] = sorted(k for k, v in s["llm"]["models"].items() if v == "loaded")
        if state != prev:
            out({"event": "state", "time": s["time"], **state})
            prev = state
        with journal.lock:
            evs = list(journal.events)
            journal.events.clear()
        for e in evs:
            out(e)
        if time.time() - last_beat >= heartbeat:
            g = s["gpu"] or {}
            sl = (s["llm"] or {}).get("slot") or {}
            out({"event": "heartbeat", "time": s["time"], "gpu_util": g.get("util"), "vram_used_mib": g.get("used"),
                 "llm_ram_bytes": s["memory"]["llm"]["current_bytes"], "llm_ram_max_bytes": s["memory"]["llm"]["max_bytes"],
                 "mem_available_bytes": s["memory"]["available_bytes"], "runs": len(s["memory"]["runs"]),
                 "llm_processing": sl.get("is_processing"), "live": s["live"] or None})
            last_beat = time.time()
        time.sleep(1)


def configure(services):
    global LLM, COMFY
    for name, svc in services.items():
        PORTS[name] = svc["port"]
        if svc.get("unit"):
            UNITS[name] = svc["unit"]
    LLM = f"http://127.0.0.1:{PORTS['llm']}"
    COMFY = f"http://127.0.0.1:{PORTS['comfy']}"


def main(args, services=None):
    if services:
        configure(services)
    journal = Journal()
    journal.start()
    if "--watch" in args:
        try:
            watch(journal)
        except (KeyboardInterrupt, BrokenPipeError):
            pass
        return
    if "--once" in args or "--json" in args:
        time.sleep(1.5)  # let the journal backlog arrive
        s = snapshot(journal)
        if "--json" in args:
            s.pop("log", None)
            print(json.dumps(s, indent=2, ensure_ascii=False))
        else:
            for text, _ in frame_lines(s, 160, 60, False):
                print(text)
        return
    interval = 1.0
    if "--interval" in args:
        try:
            interval = max(0.3, float(args[args.index("--interval") + 1]))
        except (IndexError, ValueError):
            pass
    curses.wrapper(draw, journal, interval)
