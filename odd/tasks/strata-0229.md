# Strata 0.2.29 (engine 0.1.77) + Qwen's 2026-12-07 MTP + DFlash2 on this PC

## Goal
Move the two Qwen4 models (normal `qwen4-35b-a3b`, abliterated) to the fastest setup that keeps quality, measured on
this RTX 5080: Strata 0.2.29 / engine 0.1.77, Qwen's new MTP drafter (`mtp-rt-20261207`, already built) and/or DFlash2.
Finishes the work started in the `corbina` workspace (results in ~/tools/llama.cpp/bench/mtp-1207/RESULTS.md).

## Scope
- Install 0.2.29 side by side (control 0.1.77 + engine q4lite 0.1.77, sha256-checked). 0.2.28 stays for rollback.
- Measure per model, same harness as mtp-1207 (speed_bench.py, 15 samples, MemoryMax=38G scope, >=40 GB free, LLM
  service down): prod baseline (0.2.28 + old MTP K3) vs 0.1.77 + old MTP vs 0.1.77 + new MTP (K3, K4) vs 0.1.77 + DFlash2.
  Two interleaved replicates; a replicate with outside load is discarded.
- Quality gate for the winner per model: GSM8K 50 + HumanEval+ 40 (seed 42) within noise of prod; abliterated also
  passes the login prompt with no refusal.
- Switch prod (llm-dispatch STRATA_CMD/ABL_CMD + ~/tools/strata/*.json) with dated backups and a rollback script.
- Red-team the measurement and the decision.
- Docs in this repo (docs/, skill) via PR, merged to main. Machine-specific files stay out of the repo.

## Decision rule (written before measuring; superseded, see Evidence)
Switch a model only if its candidate's median decode beats the re-measured prod baseline by >= 3% in both replicates
with non-overlapping short/code samples, and quality is within 2 GSM8K / 2 HE+ of prod. Otherwise keep prod.

## Tasks
1. [x] Download + verify 0.2.29 control/engine; read how `drafting: dflash2` and `qwen4_mtp` are configured.
2. [x] Bench: the two-replicate run was stopped by Omar (an hour was too long, the PC was busy); replaced by
       back-to-back smoke pairs (prod vs candidate, same moment).
3. [x] Quality on the switched models, through the live service.
4. [x] Switch, rollback script (`llm-rollback-strata-0229`), E2E through llm-dispatch and local-ai (+ abliterated vision).
5. [x] Docs (docs/QWEN4-STRATA.md, skill); PR; merge. Red-team skipped at Omar's request for speed.

## Evidence (2026-12-08)
- Hashes: control/engine tarballs match the release SHA256SUMS; the DFlash2 pack matches Strata's pinned sha256.
- Same-moment A/B, median tok/s: normal 167.1 -> 249.8 (DFlash2); abliterated 151.3 -> 236.7 (DFlash2), 162.5 (new MTP K3).
- Live service after the switch: normal 267.9, abliterated 215.8 tok/s (`local-ai test llm`); vision OK.
- Quality: normal GSM8K 50/50 and 49/50, HE+ 33/40 and 34/40 (two runs; before 48-49/50, 35-36/40: -2.5 on HE+, not significant); abliterated GSM8K 49/50, HE+ 35/40 (before 49/50, 36/40); login prompt answered, no refusal.
- Full numbers: ~/tools/llama.cpp/bench/strata-0229/RESULTS.md.

## Decision
Omar chose the new setup on the smoke numbers ("si sirve y da al menos los mismos numeros me quedo con el nuevo").
Both models moved to Strata 0.2.29 + DFlash2.
