"""Memory guard tests on the real mechanisms: systemd user scopes and services, the kernel's cgroup OOM killer,
/proc. A small Python memory hog stands in for a model; a renamed `sleep` stands in for llama-server.

They never load a model and never touch local-ai-llm.service or ~/.config/local-ai: every run uses its own config
through $LOCAL_AI_CONFIG and test-only unit names, and leaves no process or scope behind. Other LLMs running on the
machine (another agent's benchmark) do not change the outcome: tests that are not about the duplicate check pass
--force or only assert on their own fake process.
"""
import json
import os
import re
import shutil
import signal
import subprocess
import sys
import tempfile
import textwrap
import time
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
CLI = Path(os.environ.get("LOCAL_AI_BIN") or ROOT / "target/release/local-ai")   # the Rust binary
GIB = 1024 ** 3
UNIT = "local-ai-test-memguard-llm"          # never the real local-ai-llm.service
# uutils coreutils (Ubuntu 25.10+) is one multicall binary that picks its program from the file name, so a copy named
# llama-server would not sleep; the GNU build stays available as gnusleep. Resolved at import: another test module
# may replace shutil.which while the suite runs.
SLEEP = shutil.which("gnusleep") or shutil.which("sleep")
HOG = """\
import sys, time
print(open("/proc/self/cgroup").read().strip(), flush=True)
cg = "/sys/fs/cgroup" + open("/proc/self/cgroup").read().split("::", 1)[1].strip()
print("memory.max", open(cg + "/memory.max").read().strip(), flush=True)
print("oom_score_adj", open("/proc/self/oom_score_adj").read().strip(), flush=True)
chunks = []
for _ in range(int(float(sys.argv[1]) * 16)):
    chunks.append(bytearray(64 * 2 ** 20))     # zero-filled: every page is touched
print("allocated", sys.argv[1], "GiB", flush=True)
time.sleep(float(sys.argv[2]))
"""

need_systemd = unittest.skipUnless(
    shutil.which("systemd-run") and subprocess.run(["systemctl", "--user", "is-system-running"],
                                                   capture_output=True).returncode in (0, 1),
    "needs a systemd user manager")


def mem_available():
    return int(re.search(r"MemAvailable:\s+(\d+)", Path("/proc/meminfo").read_text())[1]) * 1024


@need_systemd
class MemGuardTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory(prefix="local-ai-memguard-")
        self.dir = Path(self.tmp.name)
        (self.dir / "hog.py").write_text(HOG)
        self.procs = []

    def tearDown(self):
        for p in self.procs:
            try:
                os.killpg(p.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
            p.wait()
        subprocess.run(["systemctl", "--user", "stop", f"{UNIT}.service"], capture_output=True)
        subprocess.run(["systemctl", "--user", "reset-failed", f"{UNIT}.service"], capture_output=True)
        time.sleep(0.3)
        self.assertEqual(self.our_scopes(), [], "a local-ai run scope was left behind")
        self.assertEqual(subprocess.run(["pgrep", "-f", str(self.dir)], capture_output=True).stdout, b"",
                         "a test process was left behind")
        self.tmp.cleanup()

    def our_scopes(self):
        out = subprocess.run(["systemctl", "--user", "list-units", "--all", "--plain", "--no-legend", "local-ai-run-*"],
                             capture_output=True, text=True).stdout
        return [line.split()[0] for line in out.splitlines() if str(self.dir) in line]

    def config(self, **llm):
        vals = {"port": 18997, "unit": f"{UNIT}.service", "memory_max": "1G", "memory_swap_max": "0",
                "min_available_gb": 0, **llm}
        body = "[llm]\n" + "".join(f"{k} = {json.dumps(v)}\n" for k, v in vals.items())
        body += f'[comfy]\nport = 18996\nunit = "local-ai-test-memguard-comfy.service"\nmodels_dir = "{self.dir}/comfy"\n'
        path = self.dir / "config.toml"
        path.write_text(body)
        return path

    def cli(self, *args, config=None, timeout=60):
        env = {**os.environ, "LOCAL_AI_CONFIG": str(config or self.config())}
        return subprocess.run([str(CLI), *args], env=env, capture_output=True, text=True,
                              timeout=timeout)

    def fake_llama_server(self):
        """A renamed sleep: its process name is llama-server, owned by this user, in this test's cgroup."""
        fake = self.dir / "llama-server"
        shutil.copy(SLEEP, fake)
        p = subprocess.Popen([str(fake), "300"], start_new_session=True)
        self.procs.append(p)
        for _ in range(50):
            if Path(f"/proc/{p.pid}/comm").read_text().strip() == "llama-server":
                time.sleep(0.2)
                self.assertIsNone(p.poll(), "fake llama-server exited")
                self.assertNotIn(b"State:\tZ", Path(f"/proc/{p.pid}/status").read_bytes())
                return p
            time.sleep(0.05)
        self.fail("fake llama-server did not start")

    # ---- the cap ----

    def test_hog_is_oom_killed_inside_its_scope_and_the_parent_shell_survives(self):
        config = self.config(memory_max="1G", memory_swap_max="0")
        script = (f'"{CLI}" run --force -- "{sys.executable}" "{self.dir}/hog.py" 3 0; '
                  f'echo "parent shell alive, rc=$?"')
        r = subprocess.run(["bash", "-c", script], env={**os.environ, "LOCAL_AI_CONFIG": str(config)},
                           capture_output=True, text=True, timeout=120)
        print(f"\n--- OOM test stdout ---\n{r.stdout}--- stderr ---\n{r.stderr}", file=sys.stderr)
        self.assertEqual(r.returncode, 0)
        self.assertIn("parent shell alive, rc=137", r.stdout)           # SIGKILL from the OOM killer
        self.assertRegex(r.stdout, r"0::/user\.slice/.*/local-ai-run-\d+-[0-9a-f]+\.scope")
        self.assertIn(f"memory.max {GIB}", r.stdout)
        self.assertIn("oom_score_adj 800", r.stdout)
        self.assertNotIn("allocated", r.stdout)                         # it never got its 3 GiB
        self.assertIn("the kernel OOM killer stopped python", r.stderr)  # systemd's Result=oom-kill for the scope
        self.assertIn("Only that scope was killed", r.stderr)

    def test_run_passes_the_exit_code_and_applies_the_caps(self):
        config = self.config(memory_max="768M", memory_swap_max="256M")
        r = self.cli("run", "--force", "--", "sh", "-c",
                     'cg=/sys/fs/cgroup$(cut -d: -f3 /proc/self/cgroup); cat /proc/self/oom_score_adj '
                     '$cg/memory.max $cg/memory.swap.max; exit 7', config=config)
        self.assertEqual(r.returncode, 7, r.stderr)
        self.assertEqual(r.stdout.split(), ["800", str(768 * 2 ** 20), str(256 * 2 ** 20)])

    def test_run_takes_the_command_flags_verbatim(self):
        r = self.cli("run", "--force", "--", "sh", "-c", 'echo "$@"', "sh", "--force", "-f", "--json")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(r.stdout.strip(), "--force -f --json")

    def test_run_without_a_command_is_bad_usage(self):
        self.assertEqual(self.cli("run").returncode, 2)
        self.assertEqual(self.cli("run", "--nope", "true").returncode, 2)

    # ---- one LLM at a time ----

    def test_duplicate_llm_is_refused_and_force_overrides(self):
        fake = self.fake_llama_server()
        pid = fake.pid
        for args in (["run", "--", "true"], ["up", "llm"], ["load", "tiny"]):
            r = self.cli(*args)
            self.assertEqual(r.returncode, 3, f"{args}: {r.stderr}")
            self.assertIn("another LLM is already running", r.stderr)
            self.assertRegex(r.stderr, rf"pid {pid}  llama-server  [\d.]+ GiB RSS  cgroup \S+\.scope")
            self.assertIn(f"stop it: kill {pid}", r.stderr)
            self.assertIn("--force", r.stderr)
        r = self.cli("run", "--force", "--", "true")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertIn("WARNING (--force)", r.stderr)
        self.assertIn(f"pid {pid}", r.stderr)
        r = self.cli("up", "llm", "--force")                 # passes the guard; the test unit does not exist
        self.assertIn("WARNING (--force)", r.stderr)
        self.assertIn("failed to start", r.stderr)
        self.assertEqual(r.returncode, 1)
        status = json.loads(self.cli("status", "--json").stdout)
        self.assertIn(pid, [p["pid"] for p in status["memory"]["llm_processes_outside_service"]])
        self.assertIsNone(fake.poll(), "the guard must never stop the other LLM itself")

    def test_a_dead_llm_process_is_not_a_duplicate(self):
        fake = self.fake_llama_server()
        fake.send_signal(signal.SIGKILL)
        time.sleep(0.2)                                       # not reaped yet: a zombie named llama-server
        self.assertIn(b"State:\tZ", Path(f"/proc/{fake.pid}/status").read_bytes())
        r = self.cli("run", "--", "true")
        self.assertNotIn(f"pid {fake.pid}", r.stderr)

    def test_processes_of_the_service_itself_are_not_duplicates(self):
        fake = self.dir / "llama-server"
        fake.write_text(f"#!{sys.executable}\nimport time\ntime.sleep(300)\n")
        fake.chmod(0o755)
        # the router holds no model: neither up/load nor run count it
        subprocess.run(["systemd-run", "--user", "--quiet", "--collect", f"--unit={UNIT}", "--",
                        str(fake), "--models-preset", "x.ini"], check=True)
        pid = self.service_pid()
        r = self.cli("run", "--", "true")
        self.assertNotIn(f"pid {pid}", r.stderr)
        status = json.loads(self.cli("status", "--json").stdout)
        self.assertNotIn(pid, [p["pid"] for p in status["memory"]["llm_processes_outside_service"]])
        subprocess.run(["systemctl", "--user", "stop", f"{UNIT}.service"], check=True)
        # a model loaded by the service: a manual `run` would be a second LLM
        subprocess.run(["systemd-run", "--user", "--quiet", "--collect", f"--unit={UNIT}", "--",
                        str(fake), "-m", "model.gguf"], check=True)
        pid = self.service_pid()
        r = self.cli("run", "--", "true")
        self.assertEqual(r.returncode, 3, r.stderr)
        self.assertIn(f"pid {pid}  llama-server", r.stderr)
        self.assertIn(f"inside {UNIT}.service", r.stderr)
        self.assertIn("stop it: local-ai unload", r.stderr)

    def service_pid(self):
        for _ in range(50):
            pid = subprocess.run(["systemctl", "--user", "show", f"{UNIT}.service", "-p", "MainPID", "--value"],
                                 capture_output=True, text=True).stdout.strip()
            if pid not in ("", "0") and Path(f"/proc/{pid}/comm").read_text().strip() == "llama-server":
                return int(pid)
            time.sleep(0.1)
        self.fail("test service did not start")

    # ---- RAM check ----

    def test_low_memavailable_is_refused_with_numbers_and_top_three(self):
        config = self.config(min_available_gb=100000)        # far above the real free memory
        before = mem_available()
        for args in (["run", "--", "true"], ["up", "llm"]):
            r = self.cli(*args, config=config)
            self.assertEqual(r.returncode, 3, r.stderr)
            m = re.search(r"only ([\d.]+) GiB of RAM available \(MemAvailable, of ([\d.]+) GiB total\), "
                          r"below min_available_gb = 100000 GiB\. Top RAM users:\n((?:  pid .*\n){3})", r.stderr)
            self.assertIsNotNone(m, r.stderr)
            self.assertLess(abs(float(m[1]) * GIB - before), 3 * GIB)
            for line in m[3].splitlines():
                self.assertRegex(line, r"^  pid \d+\s+\S+\s+[\d.]+ GiB  \S+")
        r = self.cli("run", "--force", "--", "true", config=config)
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertIn("WARNING (--force)", r.stderr)
        self.assertIn("min_available_gb = 100000", r.stderr)

    def test_zero_turns_the_ram_check_off(self):
        r = self.cli("run", "--force", "--", "true", config=self.config(min_available_gb=0))
        self.assertNotIn("RAM available", r.stderr)

    # ---- status / monitor ----

    def test_status_and_monitor_show_a_run_scope_against_its_cap(self):
        config = self.config(memory_max="1G")
        p = subprocess.Popen([str(CLI), "run", "--force", "--", sys.executable,
                              str(self.dir / "hog.py"), "0.3", "60"], env={**os.environ, "LOCAL_AI_CONFIG": str(config)},
                             stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True, start_new_session=True)
        self.procs.append(p)
        for line in p.stdout:
            if line.startswith("allocated"):
                break
        status = json.loads(self.cli("status", "--json", config=config).stdout)
        runs = [r for r in status["memory"]["runs"] if str(self.dir) in r["description"]]
        self.assertEqual(len(runs), 1, status["memory"])
        self.assertEqual(runs[0]["max_bytes"], GIB)
        self.assertGreater(runs[0]["current_bytes"], 0.25 * GIB)
        llm = status["services"]["llm"]["memory"]
        self.assertEqual((llm["config_max"], llm["config_swap_max"]), ("1G", "0"))
        text = self.cli("status", config=config).stdout
        self.assertRegex(text, r"run scope .*\] 0\.\d/1\.0 GiB cap")
        mon = json.loads(self.cli("monitor", "--json", config=config, timeout=30).stdout)
        self.assertIn(runs[0]["unit"], [r["unit"] for r in mon["memory"]["runs"]])
        self.assertGreater(mon["memory"]["available_bytes"], 0)
        p.send_signal(signal.SIGTERM)                            # forwarded to the command; the scope goes away
        self.assertEqual(p.wait(30), 128 + signal.SIGTERM)

    # ---- the bench goes through `local-ai run` ----

    def test_bench_starts_llama_server_inside_a_capped_scope(self):
        if subprocess.run(["ss", "-ltnH", "sport = :8099"], capture_output=True, text=True).stdout.strip():
            self.skipTest("port 8099 is busy (another bench)")
        bindir = self.dir / "bin"
        bindir.mkdir()
        out = self.dir / "seen.txt"
        (bindir / "llama-server").write_text(textwrap.dedent(f"""\
            #!{sys.executable}
            import os
            cg = open("/proc/self/cgroup").read().strip()
            mx = open("/sys/fs/cgroup" + cg.split("::", 1)[1] + "/memory.max").read().strip()
            open("{out}", "w").write(f"{{cg}}\\n{{mx}}\\n{{open('/proc/self/oom_score_adj').read().strip()}}\\n"
                                     f"{{os.environ.get('LD_LIBRARY_PATH', '')}}\\n")
            raise SystemExit(1)
            """))
        (bindir / "llama-server").chmod(0o755)
        label = f"memguard-test-{os.getpid()}"
        env = {**os.environ, "LOCAL_AI_CONFIG": str(self.config(memory_max="2G"))}
        try:
            r = subprocess.run([sys.executable, str(ROOT / "bench/bench.py"), "--bin", str(bindir), "--model", "x.gguf",
                                "--label", label, "--tests", "short", "--force"], env=env, capture_output=True,
                               text=True, timeout=120)
        finally:
            (ROOT / "bench/logs" / f"{label}.log").unlink(missing_ok=True)
        self.assertIn('"error": "load failed"', r.stdout, r.stderr)
        cg, mx, adj, ld = out.read_text().splitlines()
        self.assertRegex(cg, r"/local-ai-run-\d+-[0-9a-f]+\.scope$")
        self.assertEqual((mx, adj), (str(2 * GIB), "800"))
        self.assertTrue(ld.startswith(str(bindir)))


class SizeTest(unittest.TestCase):
    def test_systemd_sizes(self):
        sys.path.insert(0, str(ROOT / "tests"))
        from test_cli import load_cli
        cli = load_cli(Path(tempfile.mkdtemp()) / "missing.toml")
        self.assertEqual(cli.size_bytes("38G"), 38 * GIB)
        self.assertEqual(cli.size_bytes("512m"), 512 * 2 ** 20)
        self.assertEqual(cli.size_bytes("0"), 0)
        self.assertIsNone(cli.size_bytes("infinity"))
        self.assertIs(cli.size_bytes("lots"), False)
        self.assertEqual((cli.MEMORY_MAX, cli.MEMORY_SWAP_MAX, cli.MIN_AVAILABLE_GB), ("38G", "2G", 40))

    def test_bad_size_in_config_is_bad_usage(self):
        with tempfile.TemporaryDirectory() as d:
            (Path(d) / "c.toml").write_text('[llm]\nmemory_max = "lots"\n')
            r = subprocess.run([str(CLI), "help"], capture_output=True, text=True,
                               env={**os.environ, "LOCAL_AI_CONFIG": f"{d}/c.toml"})
            self.assertEqual(r.returncode, 2)
            self.assertIn("is not a systemd size", r.stderr)


class InstallRenderTest(unittest.TestCase):
    """install.sh in a throwaway $HOME: renders the drop-in from the config. No daemon-reload, no real units."""

    def install(self, llm_toml):
        d = Path(self.enterContext(tempfile.TemporaryDirectory()))
        (d / ".config/local-ai").mkdir(parents=True)
        (d / ".config/local-ai/config.toml").write_text(f'[llm]\ncommand = "~/bin/llm-server"\n{llm_toml}')
        r = subprocess.run(["bash", str(ROOT / "install.sh")], capture_output=True, text=True,
                           env={**os.environ, "HOME": str(d), "LOCAL_AI_BIN": str(d / "bin"), "LOCAL_AI_SKIP_RELOAD": "1",
                                # install.sh runs cargo: keep the real toolchain while $HOME is the throwaway one
                                "CARGO_HOME": os.environ.get("CARGO_HOME", str(Path.home() / ".cargo")),
                                "RUSTUP_HOME": os.environ.get("RUSTUP_HOME", str(Path.home() / ".rustup"))})
        units = d / ".config/systemd/user"
        return r, units

    def test_drop_in_takes_the_config_values(self):
        r, units = self.install('memory_max = "20G"\nmemory_swap_max = "1G"\n')
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        conf = (units / "local-ai-llm.service.d/memory-guard.conf").read_text()
        self.assertEqual([l for l in conf.splitlines() if l and not l.startswith("#")],
                         ["[Service]", "MemoryMax=20G", "MemorySwapMax=1G", "OOMScoreAdjust=800"])
        unit = (units / "local-ai-llm.service").read_text()
        self.assertIn(f"ExecStart={units.parent.parent.parent}/bin/llm-server", unit)
        self.assertIn("TimeoutStopSec=150", unit)
        self.assertIn("LimitRTTIME=infinity", unit)

    def test_defaults_match_the_stopgap(self):
        r, units = self.install("")
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        conf = (units / "local-ai-llm.service.d/memory-guard.conf").read_text()
        for line in ("MemoryMax=38G", "MemorySwapMax=2G", "OOMScoreAdjust=800"):
            self.assertIn(line, conf.splitlines())

    def test_bad_size_stops_the_install(self):
        r, units = self.install('memory_max = "38 gigs"\n')
        self.assertEqual(r.returncode, 1)
        self.assertIn("is not a systemd size", r.stdout)
        self.assertFalse((units / "local-ai-llm.service.d").exists())


if __name__ == "__main__":
    unittest.main()
