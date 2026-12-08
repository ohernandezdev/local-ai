# Basalt v0.7.1 for Qwen4-35B-A3B on this PC

## Goal
Try [Basalt](https://github.com/jesdga95/basalt) (MIT fork of Strata, Blackwell-only) serving Qwen4-35B-A3B on the
RTX 5080 16 GB + 64 GB RAM, and compare it with prod (Strata 0.2.29 + DFlash2, Unsloth UD-IQ4_XS, 256k ctx).

## Scope
- Release archive `basalt-v0.7.1-linux-x64.tar.gz` (sha256 checked against the GitHub asset digest) under
  `~/tools/basalt/`, a Python 3.12 venv in it, CUDA 13 runtime libs reused from Strata's `q4lite-0.1.77`.
- Pack `jesdga/Qwen4-35B-A3B-Basalt` `Qwen4-35B-A3B-NVFP4.basalt` (34.4 GB, sha256 checked against the HF LFS oid)
  under `~/models/llm/qwen4-35b-a3b-basalt/`. Built from Qwen's BF16, NVFP4 experts + DFlash2 drafter inside.
- Run only under `local-ai run` (38G cap), LLM service down while measuring, restored afterwards.
- Settings: `--kv int8 --max-context 262144` (prod parity), drafter default (DFlash2), `--ple-io direct` first.
- Prod default does not change in this task; wiring a 4th id into llm-dispatch only if Basalt wins.

## Decision rule (before measuring)
Basalt is "worth switching" only if, same moment, same prompts: median decode >= +10% over prod on short chat / code /
long answer, prefill not worse, it fits the 38G cap with 256k context, and GSM8K 50 + HumanEval+ 40 are within
2 / 2 of prod. Otherwise report and leave it installed side by side.

## Tasks
1. [x] Download + verify archive and pack; venv.
2. [x] Start under `local-ai run`, smoke test (chat + thinking; image not tried).
3. [x] Speed A/B vs prod (decode 3 prompt types, ~20k prefill), RAM/VRAM; plus Basalt's community preset.
4. [ ] Quality GSM8K 50 + HE+ 40: not run, the speed rule did not pass (below).
5. [x] Report; docs (docs/BASALT.md) + PR. Also: the memory guard now counts `basalt`/`basalt-vision` as LLMs.

## Evidence (2026-12-08)
- sha256: archive = GitHub asset digest; pack = HF LFS oid 09bc931b...
- ABBA, 6 samples per cell, medians, prod -> Basalt: chat 245.6 -> 269.7 (+9.8%), code 280.7 -> 318.1 (+13.3%),
  long 222.5 -> 241.2 (+8.4%), prefill 20k 7,075 -> 16,533 (x2.34); engine RSS peak 34.3 -> 26.4 GB; VRAM 15.2 both.
- Community preset (temp 0) on this PC: decode_tps 510.4 (conv 299, struct 673, prose 249), in the 417-648 range of
  the other 5080 rows. That is where the "450-600 tok/s" figure comes from.
- Guard E2E with the real engine running: new binary refuses `run -- true` (exit 3, names pid + `basalt`), the
  installed one let it through (exit 0).
- Code-edit prompt (return a 579-line file with doc comments): 545.8 / 544.5 tok/s average, default settings.
  `--ple-io ram` and a 64k context did not beat the default (docs/BASALT.md).
- Raw data: ~/tools/llama.cpp/bench/basalt-0701/ (speed.jsonl, logs/, community/).

## Decision
The written rule (>= +10% decode on all three prompts) fails narrowly: chat +9.8%, long answer +8.4%. Prefill (x2.3) and
RAM (-8 GB) are clear wins. Production stays on Strata; Basalt stays installed side by side. Switching is Omar's call.

## Next step
If Omar wants it: quality gate (GSM8K 50 + HE+ 40) on Basalt, then a 4th id `qwen4-35b-a3b-basalt` in llm-dispatch.
