# Qwen4-35B-A3B on Strata 0.2.29 + DFlash2, RTX 5080 16 GB (2026-12-08)

The LLM behind `local-ai` on the author's PC is Qwen4-35B-A3B, served by [Strata](https://github.com/Niko1221/Strata)
through a small dispatcher in front of the llama.cpp router (machine-specific, not in this repo). This is what moving it
from Strata 0.2.28 + the MTP drafter to Strata 0.2.29 (engine 0.1.77) + the DFlash2 drafter measured.
RTX 5080 16 GB, Ryzen 7 9800X3D, 64 GB RAM.

## What changed
- Strata 0.2.29: control and engine 0.1.77 (CUDA 13 build), sha256-checked against the release.
- Drafting: `"drafting": "dflash2"` (opt-in in 0.2.29). The drafter is RadixArk/Qwen4-35B-A3B-Dflash2, fetched with
  `strata drafting fetch` and packed to 0.22 GB. Strata runs one drafter at a time, so the MTP layer is not loaded.
- Qwen's 2026-12-07 MTP weights are built too and named by the config. They only matter with `"drafting": "mtp"`.
- Both models: the Unsloth UD-IQ4_XS build (256k context) and SC117's abliterated UD-Q4_K_M (512k via YaRN x2).

## Speed
Decode tok/s, median of short chat / code / long answer at temp 1.0, effort high. The production config and the candidate
ran back to back on the same busy PC, so the absolute numbers are low but the pair is comparable:

| Model | 0.2.28 + MTP (before) | 0.2.29 + new MTP | 0.2.29 + DFlash2 (now) |
|---|---|---|---|
| Qwen4-35B-A3B UD-IQ4_XS | 167 | - | **250 (+49%)** |
| Qwen4-35B-A3B abliterated UD-Q4_K_M | 151 | 163 (+7%) | **237 (+56%)** |

- Every DFlash2 sample beat every MTP sample.
- On a quieter moment, through the live service (`local-ai test llm`, 600 tokens): 268 and 216 tok/s. The same command on
  0.2.28 gave 207 and 157 earlier the same day.
- DFlash2 was trained on base Qwen4, but it accepts as many of its drafts on the abliterated model as on the base one
  (0.57 vs 0.58-0.60). It drafts 6 tokens and accepts fewer of them than the MTP does, but it commits more tokens per
  verify step (2.2 vs 1.8).

## Quality
GSM8K 50 + HumanEval+ 40 (seed 42), temp 1.0, effort high, through the live service:

| Model | Config | GSM8K | HumanEval+ |
|---|---|---|---|
| normal | 0.2.28 + MTP, earlier runs (12-06, 12-08) | 48-49/50 | 35-36/40 |
| normal | **0.2.29 + DFlash2**, two runs | **50/50, 49/50** | **33/40, 34/40** |
| abliterated | 0.2.28 + MTP (12-08) | 49/50 | 36/40 |
| abliterated | **0.2.29 + DFlash2** | **49/50** | **35/40** |

- The abliterated also passed the login prompt (Local bot style): finish=stop, no refusal words, fills the password.
- Normal HE+ averages 33.5/40 against 35-36 before. That is within sampling noise at temp 1.0 on 40 problems (a
  two-proportion z of about 1.1), and the failures are mostly the same hard problems as before (HumanEval/116, 141, 151,
  97 failed in earlier MTP runs too). It is flagged here rather than called equal. The rollback is one command.

Speculative decoding verifies every drafted token with the main model, so a drafter changes speed, not answers; the scores
above are a check that the new engine did not break anything.

## Caveats
- A planned two-replicate bench (15 samples per config) was cut short in favour of back-to-back smoke pairs. Decode at
  long context depth was not measured.
- DFlash2's draft vocabulary follows the system language (here `es`, so `draft_vocab_latin.bin`).
- The 0.2.29 release notes say DFlash2 can be a little slower than MTP on free-form chat for Strata's own Compact,
  Balanced and Ultra builds. On these two GGUF builds it was faster on all three prompt types.
