# Remove the last Python from the repo

## Goal
No Python file in the repo (Omar, 2026-12-08): the CLI was already Rust (#4); the test suites, the differential check,
the real-service E2E and the llama.cpp bench were still Python.

## What replaced what
- tests/test_cli.py -> tests/cli.rs; tests/test_memguard.py -> tests/memguard.rs. Same cases on the same real
  mechanisms; helper processes (listener, fake llama-server, memory hog) are the test binary run again.
- tests/diff_python_rust.py -> tests/snapshots.rs: 206 snapshots (exit, stdout, stderr, HTTP requests) taken from the
  binary, then checked against the original Python CLI from git with LOCAL_AI_SNAPSHOT_CMD: 206/206 equal on exit,
  stdout and requests, before any Python was deleted.
- tests/e2e_real.py -> tests/e2e_real.rs (ignored by default).
- bench/bench.py -> bench/main.rs, the local-ai-bench binary (same flags, same JSON line).

## Evidence
- cargo test --release: see the PR. Snapshots stable over 3 runs.
- Real E2E (Rust): every step exit 0 (inkling-2-mini 71.5 tok/s, llm_request_done, LLM stopped by `up comfy`, test
  comfy, down). The restore's `up llm` was refused (exit 3) by the memory guard: another agent's llama-server from the
  Orca workspace qwen4-ipad-engine/qwen4-ipad was running uncapped. Left down on purpose (one LLM at a time).
