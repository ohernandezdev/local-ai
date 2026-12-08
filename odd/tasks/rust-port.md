# Rust port of the local-ai CLI

## Goal
Replace `local-ai` (Python, 830 lines after #3) and `local_ai_monitor.py` (513 lines) with one Rust binary with
1:1 behavior: same commands, aliases, flags, exit codes (0/1/2/3/130, `run` passes the command's code), byte-identical
`--json`, same NDJSON events, same text, same config keys/defaults, same side effects (systemctl, journalctl,
nvidia-smi, docker compose, ss, systemd-run, /proc). Monitor TUI with ratatui (same panels/fields/keys).

Scope grew mid-task: PR #3 (memory guard, `local-ai run`, exit 3) merged into main on 2026-12-08 and is ported too.

## Decisions
- No clap: the Python parser accepts flags anywhere, ignores extra args, and prints its own messages and exit codes;
  clap cannot reproduce that byte for byte. Hand parser, as in Python.
- Deps: serde_json (preserve_order), toml (preserve_order), ureq 3 (no default features: plain HTTP to 127.0.0.1),
  regex (the monitor's journal patterns), libc (kill, signals, localtime, getuid, clock_gettime, oom_score_adj),
  ratatui (+ its crossterm).
- Own JSON printer that reproduces `json.dumps(indent=2, ensure_ascii=False)` and Python float repr.
- Hidden subcommands (not in `help`): `__read-config <file> <section> <key> <default>` for install.sh, and
  `__internal <fn> <json-args>` so test_cli.py / test_memguard.py can call the pure functions they test
  (service_kind, listener_pid, may_stop, foreign_msg, size_bytes, constants) against the binary.
- bench/bench.py stays Python but must call the binary for `run` (it called `python local-ai run`).

## Tasks
1. [ ] Cargo crate: py-compat helpers, config, http, sys/proc, commands, memory guard, run, monitor (journal,
       snapshot, frame_lines, watch, TUI).
2. [ ] Rust unit tests: every test_monitor.py case with the same journal lines.
3. [ ] tests/test_cli.py + tests/test_memguard.py run the binary from `LOCAL_AI_BIN` (default target/release/local-ai).
4. [ ] Differential script tests/diff_python_rust.sh (Python taken from git at the pre-port commit): help, status,
       models, gpu (fake + missing nvidia-smi), bad usage, monitor --once/--json with services down.
5. [ ] install.sh: cargo build --release, link binary, read config via hidden subcommand, no Python check.
6. [ ] Real E2E (tests/e2e_real.py): status → up llm → load → test llm → monitor --watch (llm_request_done) →
       up comfy → test comfy → down → restore; no orphans.
7. [ ] clippy -D warnings, fmt --check. Red-team subagent.
8. [ ] Delete Python implementation; docs (README, SKILL.md, bench/README); PR.

## Evidence
(filled as tasks finish)

## Next step
Task 1.
