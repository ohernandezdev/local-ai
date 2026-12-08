"""Monitor parsing tests with real llama.cpp router journal lines (Inkling 2 Mini, Unsloth b12776)."""
import sys
import types
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))
import local_ai_monitor as mon  # noqa: E402

P = "2026-11-28T17:46:30+01:00 host llm-server[1]: [55581] 19.25.765.940 I "
REQUEST = [
    P + "slot       select: id  0 | task -1 | selected slot by LCP similarity, f_sim_best = 0.972 (> 0.100 thold), f_keep = 1.000",
    P + "slot launch_slot_: id  0 | task 21016 | processing task, is_child = 0",
    P + "slot print_timing: id  0 | task 21016 | prompt processing, n_tokens =   4096, progress = 0.94, t =   3.12 s / 1313.08 tokens per second",
    P + "slot print_timing: id  0 | task 21016 | n_gen =    224, tg =  74.24 t/s, tg_3s =  74.57 t/s",
    P + "slot print_timing: id  0 | task 21016 | prompt eval time =    1512.00 ms /  1587 tokens (    0.95 ms per token,  1049.49 tokens per second)",
    P + "slot print_timing: id  0 | task 21016 |        eval time =   73259.00 ms /  5460 tokens (   13.42 ms per token,    74.52 tokens per second)",
    P + "slot print_timing: id  0 | task 21016 |       total time =   74771.12 ms /  7047 tokens",
]


class JournalTest(unittest.TestCase):
    def test_full_request_is_parsed(self):
        j = mon.Journal()
        for line in REQUEST[:4]:
            j.feed(line)
        self.assertEqual(j.live["phase"], "gen")
        self.assertEqual(j.live["n_gen"], 224)
        for line in REQUEST[4:]:
            j.feed(line)
        self.assertEqual(j.live, {})
        r = j.requests[-1]
        self.assertEqual(r["when"], "17:46:30")
        self.assertEqual(r["pp_tokens"], 1587)
        self.assertAlmostEqual(r["tg"], 74.52)
        self.assertEqual(r["gen"], 5460)
        # f_sim 0.972 of the prompt came from cache, 1587 tokens were processed -> ~56.7k prompt
        self.assertTrue(r["estimated"])
        self.assertAlmostEqual(r["prompt"], round(1587 / (1 - 0.972)), delta=1)
        self.assertEqual(r["cache"], r["prompt"] - 1587)

    def test_events_only_after_backlog(self):
        j = mon.Journal()
        for line in REQUEST:
            j.feed(line)
        self.assertEqual(len(j.events), 0)
        j.backlog_done = True
        for line in REQUEST:
            j.feed(line.replace("21016", "21017"))
        self.assertEqual([e["event"] for e in j.events], ["llm_request_done"])

    def test_moe_cache_and_comfy_lines(self):
        j = mon.Journal()
        j.feed(P + "common_params_fit_impl: moe cache auto: all routed experts in host RAM, cache 7759 MiB (margin 1024 MiB)")
        j.feed("2026-11-28T17:26:08+01:00 host comfyui[2]: [INFO] Prompt executed in 8.21 seconds")
        self.assertEqual(j.moe_cache_mib, 7759)
        self.assertAlmostEqual(j.comfy_last, 8.21)


class RenderTest(unittest.TestCase):
    def snapshot(self, **over):
        s = {"time": "12:00:00",
             "services": {"llm": {"state": "active", "healthy": True, "uptime_s": 90},
                          "comfy": {"state": "inactive", "healthy": False, "uptime_s": None}},
             "gpu": {"name": "RTX 5080", "util": 90, "used": 14000, "total": 16303, "temp": 60, "power": 300.0,
                     "sm": 2800, "mem": 15000},
             "llm": {"models": {"m": "loaded"}, "metrics": None,
                     "slot": {"is_processing": True, "id_task": 1, "n_ctx": 262144, "n_prompt_tokens": 50000,
                              "n_prompt_tokens_cache": 47000, "n_prompt_tokens_processed": 3000}},
             "comfy": None, "live": {"phase": "gen", "n_gen": 10, "tg": 80.0}, "requests": [], "log": ["a", "b"],
             "moe_cache_mib": 7759,
             "memory": {"llm": {"unit": "local-ai-llm.service", "active": True, "current_bytes": 31 * 2 ** 30,
                                "max_bytes": 38 * 2 ** 30, "swap_current_bytes": 0, "swap_max_bytes": 2 * 2 ** 30,
                                "description": "local-ai: LLM endpoint"},
                        "runs": [], "available_bytes": 20 * 2 ** 30, "total_bytes": 59 * 2 ** 30}}
        s.update(over)
        return s

    def test_renders_and_truncates_to_width(self):
        rows = mon.frame_lines(self.snapshot(), 60, 40, False)
        self.assertTrue(all(len(t) < 60 for t, _ in rows))
        text = "\n".join(t for t, _ in rows)
        self.assertIn("generating", text)
        self.assertIn("94%", text)  # 47000/50000 cache share

    def test_memory_row_shows_the_llm_cgroup_against_its_cap(self):
        text = "\n".join(t for t, _ in mon.frame_lines(self.snapshot(), 120, 40, False))
        self.assertIn("31.0/38.0 GiB cap · swap 0.0/2.0 GiB", text)
        self.assertIn("20.0 of 59.0 GiB available", text)
        mem = self.snapshot()["memory"]
        mem["llm"]["max_bytes"] = None
        self.assertIn("NO CAP", mon.fmt_mem(mem["llm"]))
        mem["llm"].update(active=False, current_bytes=None, max_bytes=38 * 2 ** 30)
        self.assertEqual(mon.fmt_mem(mem["llm"]), "RAM cap 38.0 GiB · swap cap 2.0 GiB")

    def test_everything_down(self):
        down = {"state": "inactive", "healthy": False, "uptime_s": None}
        rows = mon.frame_lines(self.snapshot(services={"llm": down, "comfy": down}, llm=None, gpu=None), 120, 30, False)
        self.assertIn("nvidia-smi", "\n".join(t for t, _ in rows))

    def test_big_log_mode(self):
        rows = mon.frame_lines(self.snapshot(), 120, 30, True)
        self.assertEqual(rows[-1][0].strip(), "b")


class GpuParseTest(unittest.TestCase):
    """nvidia-smi output parsing: newer drivers (e.g. 620.x) report some fields with decimals."""

    def test_decimal_fields_are_accepted(self):
        out = "NVIDIA GeForce RTX 5070, 5, 956.0, 12227, 35.97, 27.00, 2520, 14001"
        real = mon.subprocess.run
        mon.subprocess.run = lambda *a, **kw: types.SimpleNamespace(stdout=out)
        try:
            g = mon.gpu()
        finally:
            mon.subprocess.run = real
        self.assertEqual(g, {"name": "RTX 5070", "util": 5, "used": 956, "total": 12227, "temp": 36,
                             "power": 27.0, "sm": 2520, "mem": 14001})


if __name__ == "__main__":
    unittest.main()
