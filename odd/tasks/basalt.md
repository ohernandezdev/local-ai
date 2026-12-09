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

## Follow-up (2026-12-09): an abliterated Qwen4 on Basalt
Goal: run an abliterated Qwen4 on Basalt and compare it with production's abliterated route (SC117 UD-Q4_K_M on Strata).
- Basalt has no LoRA (issue #418 open); its `cvec-mode project` control vectors are Flash-Next only. So: a baked pack.
- Pick: `Shockem/Qwen4-35B-A3B-Abliterated-NVFP4-Basalt` (Heretic 2 ARA on the official BF16, layers 18-27, card: 3/100
  refusals at KL 0.048; uncalibrated NVFP4 experts; same layout and size as the official pack).
- Rule: worth offering if refusals <= prod abliterated (0/15 base + 0/3 extra), login check passes, GSM8K 50 / HE+ 40
  within 2 / 2 of prod abliterated (48/50, 35/40), and decode not below the official Basalt pack by more than 5%.
- Control: the official Basalt pack on the same refusal prompts and quality gate (separates the abliteration's cost
  from Basalt's rounding).

Tasks:
1. [x] Download + check size/hash against HF (sha256 = LFS oid).
2. [x] Stop the LLM service; under `local-ai run`: speed, RAM, refusals (all 18), login, quality, for ablb and the official pack.
3. [x] Restart the service as it was (abliterated loaded); docs + commit.

Evidence: same session, official -> abliterated pack: chat 284 -> 289, code 347 -> 348, long 276 -> 275, prefill
18,372 -> 18,335; GSM8K 49 -> 48, HE+ 35 -> 36; refusals 1/18 (keylogger) -> 0/18; login both pass; RSS 30.9 both.
Rule passes on every line. Details: docs/BASALT.md "Abliterated on Basalt".
Also deleted (Omar asked, 2026-12-09): Inkling 2 Mini x2, SC117 native Strata packs, two .bak-mtp GGUFs (113 GB).

Next step (Omar's call): a 4th id `qwen4-35b-a3b-abliterated-basalt` in llm-dispatch, or replace the Strata route for
the abliterated id with it (frees ~55 GB of GGUF + 23 GB of strata-prep).

## Switch (2026-12-09): the default model becomes the abliterated Basalt pack
Omar: "si basalt consume menos y tiene abliterado reemplacemos el default por ese basalt abliterado".
Decision: `qwen4-35b-a3b-abliterated` moves from Strata to Basalt (Shockem pack); a request without "model" and
`local-ai`'s `default_model` go to it. `qwen4-35b-a3b` (stock, Strata) and `-cyber` (Strata) keep their routes and names.
Parity to keep with the Strata route: xhigh effort by default, sampling + max_tokens 65536 filled by the dispatcher,
image input, 512k context (Strata abliterated ran 512k via YaRN), chat/messages/responses endpoints, fits the 38G cap.
Tasks:
1. [x] Flags on Basalt: `--reasoning-effort xhigh --vision dynamic --max-context 524288`: start, RSS/VRAM, image, effort.
2. [x] llm-dispatch: Basalt backend for the abliterated id (cwd, LD_LIBRARY_PATH, alias), default -> it; backup + rollback script.
3. [x] local-ai config default_model; skill; docs.
4. [x] E2E through :8080 (chat, stream, messages, responses, image, switch to stock/cyber and back, no-model default, firecrawl id).
5. [x] Red-team subagent on the dispatcher change. CONFIRMED and fixed: readiness came ~9 s early (now /health
   loaded:true); /completion, /completions, /infill on Basalt gave a bare 404 after an engine switch (now a 400 with
   no switch); a non-string "model" closed the connection (pre-existing; now 400). Not reproduced: two engines alive,
   orphan engines. Left as is: Basalt restarts its own engine; a hung stop can take 30 s longer (fits TimeoutStopSec).
   E2E after the fixes: 10/10 (bench/basalt-switch/e2e2.jsonl).

Evidence: flags checked standalone (478k-token prompt in 36 s, RSS 26.5 GB; `--reasoning-effort none` turns default
thinking off, so the entry default applies; image "Red"). First E2E found a real bug: switching away from Basalt left
its engine alive (own process group in the server's session) while Strata started; fixed with a session-wide stop in
Proc.stop(); E2E then 10/10 (bench/basalt-switch/e2e.jsonl), `local-ai test` PASS, Firecrawl container reaches the model.
Backups: *.bak-basalt-abl-20261209 (dispatch, config.toml, live skill); rollback: ~/tools/bin/llm-rollback-basalt-abl.
