# Ollama vs Strata vs Basalt, Qwen4-35B-A3B on the RTX 5080 (2026-12-09)

## Goal
Charts for an X thread comparing three engines on the same PC and model. Basalt and Strata numbers already exist
(docs/BASALT.md, `~/tools/llama.cpp/bench/basalt-0701/speed.jsonl`); measure only Ollama with the same harness.

## Scope
- Ollama 0.40.21 (first release that loads `qwen4exp`), user-local binary in `~/tools/ollama/0.40.21`, no systemd
  service, models under `~/models/ollama`.
- Same Unsloth UD-IQ4_XS GGUF as Strata (the two split files merged into one, which Ollama imports), stock model.
- Same prompts and settings as the Basalt/Strata run: `speed_bench.py`, temp 1.0, top-p 0.95, top-k 20, effort high,
  262k context and q8 KV if Ollama can, 2 replicates x 3 runs, plus the 579-line code-edit prompt.
- Peak RAM/VRAM with the same 2 s sampler; a few GSM8K items as a sanity check.
- Charts (1600x900 PNG, dark, Spanish): decode by task, prefill, RAM/VRAM.

## Tasks
- [x] Install Ollama, merge the GGUF, write the Modelfile (renderer/parser from the official `qwen4:35b-a3b` manifest)
- [x] Stop the default service, run Ollama inside `local-ai run --` (38G cap)
- [x] Speed: one session only (Omar: no hour-long run), best run per task across MTP depth 0/2/4; no GSM8K
- [x] Restore the default service and check it answers
- [x] Charts + RESULTS.md; look at each PNG
- [x] Report to Twittero (item 86); commit

## Evidence
docs/bench/engines-2026-12-09/RESULTS.md. Ollama 69/64/44 tok/s chat/code/long, edit 50, prefill 729 tok/s;
Basalt 284/347/276, edit 545, prefill 18,372. Framing chosen with Omar: each engine's best real session. Ollama
binary and models deleted afterwards (30 GB).

## Next step
None; Twittero has the charts.
