"""CLI tests that need no GPU and touch no running service (ports point at nothing)."""
import json
import os
import shutil
import socket
import subprocess
import sys
import tempfile
import textwrap
import time
import types
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
# The CLI under test: the Rust binary (cargo build --release), or another build through $LOCAL_AI_BIN.
CLI = Path(os.environ.get("LOCAL_AI_BIN") or ROOT / "target/release/local-ai")


class CliBase(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.tmp = tempfile.TemporaryDirectory()
        tmp = Path(cls.tmp.name)
        (tmp / "m.gguf").write_bytes(b"\0" * 1024)
        (tmp / "models.ini").write_text(textwrap.dedent(f"""\
            version = 1
            [*]
            ctx-size = 4096
            [tiny]
            model = {tmp}/m.gguf
            [other]
            model = {tmp}/missing.gguf
            """))
        (tmp / "comfy").mkdir()
        (tmp / "config.toml").write_text(textwrap.dedent(f"""\
            [llm]
            port = 18999
            unit = "local-ai-test-llm.service"
            models_ini = "{tmp}/models.ini"
            [comfy]
            port = 18998
            unit = "local-ai-test-comfy.service"
            models_dir = "{tmp}/comfy"
            [[pipelines]]
            name = "img"
            kind = "image"
            model = "Test"
            run = "true"
            files = ["x.safetensors"]
            """))
        cls.env = {**os.environ, "LOCAL_AI_CONFIG": str(tmp / "config.toml")}

    @classmethod
    def tearDownClass(cls):
        cls.tmp.cleanup()

    def run_cli(self, *args):
        return subprocess.run([str(CLI), *args], env=self.env, capture_output=True, text=True, timeout=60)


class CliTest(CliBase):
    def test_help_exits_zero(self):
        r = self.run_cli("help")
        self.assertEqual(r.returncode, 0)
        self.assertIn("USAGE", r.stdout)

    def test_no_args_prints_help(self):
        self.assertIn("COMMANDS", self.run_cli().stdout)

    def test_unknown_command_exits_two(self):
        r = self.run_cli("frobnicate")
        self.assertEqual(r.returncode, 2)
        self.assertIn("unknown command", r.stderr)

    def test_unknown_service_exits_two(self):
        r = self.run_cli("up", "nope")
        self.assertEqual(r.returncode, 2)
        self.assertIn("unknown service", r.stderr)

    def test_firecrawl_hidden_when_disabled(self):
        self.assertEqual(self.run_cli("up", "firecrawl").returncode, 2)

    def test_models_reads_preset_when_router_down(self):
        r = self.run_cli("models", "--json")
        self.assertEqual(r.returncode, 0, r.stderr)
        data = json.loads(r.stdout)
        ids = {m["id"]: m for m in data["llm"]}
        self.assertEqual(set(ids), {"tiny", "other"})
        self.assertEqual(ids["tiny"]["status"], "router down")
        self.assertIsNone(ids["other"]["size_gb"])
        self.assertEqual(data["comfy_pipelines"][0]["installed"], False)

    def test_status_json_shape(self):
        r = self.run_cli("status", "--json")
        self.assertEqual(r.returncode, 0, r.stderr)
        data = json.loads(r.stdout)
        self.assertEqual(set(data["services"]), {"llm", "comfy"})
        self.assertFalse(data["services"]["llm"]["running"])

    def test_test_with_nothing_running_fails_cleanly(self):
        r = self.run_cli("test")
        self.assertEqual(r.returncode, 1)
        self.assertIn("nothing is running", r.stderr)


class BinaryCli:
    """The CLI functions these tests call, evaluated by the binary under a test config.

    Pure decisions go through the hidden `__internal <name> <json-args>` subcommand. gpu_info() runs the real
    `gpu --json` path against a fake nvidia-smi on PATH that prints what `self.run(cmd)` returns for each query, so a
    test sets `cli.run` (and `cli.shutil.which`) exactly as it did against the Python module.
    """

    GPU_QUERIES = (["nvidia-smi", "--query-gpu=name,memory.used,memory.total,temperature.gpu,power.draw,utilization.gpu",
                    "--format=csv,noheader,nounits"],
                   ["nvidia-smi", "--query-compute-apps=pid,process_name,used_memory", "--format=csv,noheader,nounits"])

    def __init__(self, config):
        self.env = {**os.environ, "LOCAL_AI_CONFIG": str(config)}
        self.shutil = types.SimpleNamespace(which=shutil.which)   # a test may replace .which; never the real module
        self.run = None

    def _call(self, name, *args):
        r = subprocess.run([str(CLI), "__internal", name, json.dumps(args)], env=self.env, capture_output=True,
                           text=True, timeout=60)
        if r.returncode:
            raise RuntimeError(f"{name}{args}: exit {r.returncode}: {r.stderr}")
        return json.loads(r.stdout)

    def __getattr__(self, name):                 # MEMORY_MAX, MEMORY_SWAP_MAX, MIN_AVAILABLE_GB, GIB
        consts = self._call("constants")
        if name in consts:
            return consts[name]
        raise AttributeError(name)

    def service_kind(self, argv, cwd=None):
        return self._call("service_kind", list(argv), cwd)

    def listener_pid(self, ss_output, port):
        return self._call("listener_pid", ss_output, port)

    def may_stop(self, owner, force=False):
        return self._call("may_stop", owner, force)

    def foreign_msg(self, svc, owner):
        return self._call("foreign_msg", svc, owner)

    def size_bytes(self, value):
        return self._call("size_bytes", value)

    def gpu_info(self):
        with tempfile.TemporaryDirectory() as d:
            path = "/nonexistent"                    # no nvidia-smi anywhere on PATH
            if self.shutil.which("nvidia-smi"):
                script = ["#!/bin/sh", 'case "$1" in']
                for n, cmd in enumerate(self.GPU_QUERIES):
                    (Path(d) / f"{n}.out").write_text(self.run(cmd).stdout + "\n")
                    script.append(f'  {cmd[1].split("=")[0]}=*) cat "{d}/{n}.out";;')
                fake = Path(d) / "nvidia-smi"
                fake.write_text("\n".join(script + ["esac", ""]))
                fake.chmod(0o755)
                path = f"{d}:/usr/bin:/bin"
            r = subprocess.run([str(CLI), "gpu", "--json"], env={**self.env, "PATH": path}, capture_output=True,
                               text=True, timeout=60)
        if r.returncode == 1 and "nvidia-smi not found" in r.stderr:
            return None
        if r.returncode:
            raise RuntimeError(r.stderr)
        return json.loads(r.stdout)


def load_cli(config):
    """The CLI as an object with the functions the tests check, pointed at a test config (see BinaryCli)."""
    return BinaryCli(config)


class GpuInfoParseTest(unittest.TestCase):
    """nvidia-smi output parsing: newer drivers (e.g. 620.x) report some fields with decimals."""

    def test_decimal_fields_are_accepted(self):
        cli = load_cli(Path(tempfile.mkdtemp()) / "missing.toml")
        out = {"--query-gpu": "NVIDIA GeForce RTX 5070, 956, 12227, 35.97, 27.00, 5",
               "--query-compute-apps": "4242, /usr/bin/llama-server, 10470.0"}
        cli.shutil.which = lambda name: "/usr/bin/nvidia-smi"
        cli.run = lambda cmd, **kw: types.SimpleNamespace(
            stdout=next(v for k, v in out.items() if cmd[1].startswith(k)))
        g = cli.gpu_info()
        self.assertEqual((g["vram_used_mib"], g["vram_total_mib"], g["temp_c"], g["util_pct"]), (956, 12227, 36, 5))
        self.assertEqual(g["processes"], [{"pid": 4242, "process": "llama-server", "vram_mib": 10470}])


class PortOwnerDecisionTest(unittest.TestCase):
    """Which process on a service port may be stopped (pure logic, no processes)."""

    @classmethod
    def setUpClass(cls):
        cls.tmp = tempfile.TemporaryDirectory()
        tmp = Path(cls.tmp.name)
        (tmp / "ComfyUI" / "models").mkdir(parents=True)
        (tmp / "ComfyUI" / "main.py").write_text("")
        (tmp / "elsewhere").mkdir()
        (tmp / "elsewhere" / "main.py").write_text("")
        (tmp / "config.toml").write_text(f'[comfy]\nmodels_dir = "{tmp}/ComfyUI/models"\n')
        cls.dir = tmp
        cls.cli = load_cli(tmp / "config.toml")

    @classmethod
    def tearDownClass(cls):
        cls.tmp.cleanup()

    def owner(self, argv, cwd="/"):
        return {"pid": 4242, "cmd": " ".join(argv), "kind": self.cli.service_kind(argv, cwd)}

    def test_llama_server_is_stopped(self):
        o = self.owner(["/opt/llama.cpp/build/bin/llama-server", "--models-preset", "x.ini", "--port", "8080"])
        self.assertEqual(o["kind"], "llama-server")
        self.assertTrue(self.cli.may_stop(o))

    def test_comfyui_main_py_is_stopped(self):
        o = self.owner(["/usr/bin/python3", f"{self.dir}/ComfyUI/main.py", "--port", "8188"])
        self.assertEqual(o["kind"], "comfyui")
        self.assertTrue(self.cli.may_stop(o))

    def test_comfyui_relative_main_py_resolves_against_cwd(self):
        self.assertEqual(self.cli.service_kind(["python", "main.py"], f"{self.dir}/ComfyUI"), "comfyui")
        self.assertIsNone(self.cli.service_kind(["python", "main.py"], f"{self.dir}/elsewhere"))

    def test_unrelated_process_aborts(self):
        for argv in (["/usr/bin/python3", "-m", "http.server", "8080"],
                     ["node", "server.js"],
                     ["python", f"{self.dir}/elsewhere/main.py"],          # a main.py that is not ComfyUI's
                     ["/usr/bin/java", "-jar", "llama-server.jar"],         # the name only as an argument
                     []):
            o = self.owner(argv)
            self.assertIsNone(o["kind"], argv)
            self.assertFalse(self.cli.may_stop(o), argv)

    def test_force_stops_unrelated_process(self):
        o = self.owner(["/usr/bin/python3", "-m", "http.server", "8080"])
        self.assertTrue(self.cli.may_stop(o, force=True))

    def test_abort_message_names_pid_command_and_force(self):
        msg = self.cli.foreign_msg("llm", self.owner(["node", "server.js"]))
        for part in ("4242", "node server.js", "--force", "8080"):
            self.assertIn(part, msg)

    def test_only_loopback_and_wildcard_listeners_count(self):
        def line(addr):
            return f'LISTEN 0 4096 {addr}:8080 0.0.0.0:* users:(("x",pid=77,fd=3))\n'
        for addr in ("127.0.0.1", "[::1]", "0.0.0.0", "[::]", "*"):
            self.assertEqual(self.cli.listener_pid(line(addr), 8080), 77, addr)
        for addr in ("192.168.1.20", "172.17.0.1", "[fe80::1%eth0]", "10.0.0.5"):
            self.assertIsNone(self.cli.listener_pid(line(addr), 8080), addr)
        self.assertIsNone(self.cli.listener_pid(line("127.0.0.1"), 808))
        self.assertEqual(self.cli.listener_pid(line("192.168.1.20") + line("127.0.0.1").replace("77", "88"), 8080), 88)
        self.assertIsNone(self.cli.listener_pid('LISTEN 0 4096 127.0.0.1:8080 0.0.0.0:*\n', 8080))  # other user's


@unittest.skipUnless(shutil.which("ss") and shutil.which("systemctl"), "needs ss and systemctl")
class StrayProcessE2ETest(CliBase):
    """`down` against real processes listening on the test llm port (18999)."""
    PORT = 18999

    def listen(self, argv0=None):
        exe = os.path.realpath(sys.executable)
        if argv0:   # run the same interpreter under another name, so /proc/<pid>/cmdline starts with it
            link = Path(self.tmp.name) / argv0
            if not link.exists():
                link.symlink_to(exe)
            exe = str(link)
        proc = subprocess.Popen([exe, "-m", "http.server", str(self.PORT), "--bind", "127.0.0.1"],
                                stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        self.addCleanup(lambda: (proc.kill(), proc.wait()))
        for _ in range(100):
            with socket.socket() as s:
                if s.connect_ex(("127.0.0.1", self.PORT)) == 0:
                    return proc
            time.sleep(0.05)
        self.fail("test listener did not start")

    def test_unrelated_process_is_not_killed(self):
        proc = self.listen()
        r = self.run_cli("down", "llm")
        self.assertEqual(r.returncode, 1, r.stdout + r.stderr)
        self.assertIn(f"pid {proc.pid}", r.stderr)
        self.assertIn("http.server", r.stderr)
        self.assertIn("--force", r.stderr)
        time.sleep(0.5)
        self.assertIsNone(proc.poll(), "the unrelated process must survive")

    def test_up_aborts_on_unrelated_process(self):
        proc = self.listen()
        r = self.run_cli("up", "llm")
        self.assertEqual(r.returncode, 1, r.stdout + r.stderr)
        self.assertIn(f"pid {proc.pid}", r.stderr)
        self.assertNotIn("starting", r.stdout)
        self.assertIsNone(proc.poll())

    def test_force_stops_unrelated_process(self):
        proc = self.listen()
        r = self.run_cli("down", "llm", "--force")
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertIn(f"stopped unmanaged process pid {proc.pid}", r.stdout)
        self.assertEqual(proc.wait(timeout=5), -15)

    def test_llama_server_is_stopped_without_force(self):
        proc = self.listen(argv0="llama-server")
        r = self.run_cli("down", "llm")
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertIn(f"stopped unmanaged process pid {proc.pid}", r.stdout)
        self.assertEqual(proc.wait(timeout=5), -15)

    def test_status_reports_kind(self):
        proc = self.listen()
        data = json.loads(self.run_cli("status", "--json").stdout)
        st = data["services"]["llm"]["unmanaged_process"]
        self.assertEqual((st["pid"], st["kind"]), (proc.pid, None))
        self.assertIn("http.server", st["cmd"])


if __name__ == "__main__":
    unittest.main()
