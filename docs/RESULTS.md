# Inkling 2 Mini on RTX 5080 16 GB — benchmark results (2026-11-28)

Harness: `bench/bench.py` (now the `local-ai-bench` binary, same tests) (llama-server on :8099; `short` = 512 tokens decode, `deep` = 85k-token prompt + 256 decode,
`needle` = ~213k-token retrieval). Sampling temp 1.0, top-p 1.0, top-k 0, min-p 0. Run logs are written to `bench/logs/` (not committed).
Machine: Ryzen 9800X3D, 64 GB RAM, Ubuntu 26.04, driver 595.99.02, CPU governor `performance`.
Noise (4 identical runs of the default): ~1-3%. Treat differences under ~3% as ties.

## Baselines
| Config | ctx | short t/s | deep pp | deep t/s | Source |
|---|---|---|---|---|---|
| mainline b12833, UD-Q4_K_XL, ncmoe 7, q8 KV | 32k | 61.5 | n/a (ctx) | n/a | run log |
| mainline b12833, fit, 64k | 64k | 25.6 | — | — | manual run |
| Unsloth b12776, UD-Q4_K_XL, fit, q8 KV | 256k | 43.3 | 994 | 37.5 | run log (needle 171k OK, older bench) |

## Grid 1 — one lever at a time (Unsloth, 256k, UD-Q4_K_XL unless noted) 
| Lever | short | deep pp | deep tg |
|---|---|---|---|
| --load-mode none | 43.5 | 1760 | 36.6 |
| --moe-cache-mib auto | 63.0 | 919 | 51.2 |
| DSpark n-max 2 (no other levers) | 24.7 | 722 | 25.2 |
| NVFP4 q4_k (WhiskyAKM) | 52.6 | 1274 | 45.0 |
| NVFP4 fp8+q4_k | 40.0 | 1087 | 35.0 |

## Grid 2 — load-mode none + moe-cache auto 
| Model | size | short | deep pp | deep tg |
|---|---|---|---|---|
| UD-Q4_K_XL (Unsloth) | 17.6 GB | 77.7 | 1447 | 61.3 |
| NVFP4 q4_k (WhiskyAKM) | 15.2 GB | 94.3 | 1725 | 71.1 |
| UD-IQ4_XS (Unsloth) | 15.7 GB | 86.1 | 1595 | 65.2 |
| **AD-IQ4_XS (AtomicChat) — default** | 15.0 GB | 93.1 median (4 runs) | 1602 | 68.6 |
| AD-Q4_K uncensored | 16.5 GB | 81.4 | 1474 | 64.7 |
| AD-IQ4_XS uncensored | 15.1 GB | 94.6 | 1597 | 70.3 |
| NVFP4 + uncensored LoRA at runtime | — | 60.3 | — | — |
| threads 6 / 8 / 16 (NVFP4) | — | 96.7 / 94.3 / 96.3 | ~1710 | ~71.5 |

Repetitions of the default: short 93.6, 93.4, 92.7, 90.5; pp 1614, 1569, 1591, 1628; deep tg 70.0, 68.5, 68.2, 68.6.

## Perplexity (WikiText-2 test, -c 2048, 60 chunks, Unsloth build) — values from console, logs not kept
| Model | PPL |
|---|---|
| UD-Q4_K_XL | 5.7119 ± 0.0528 |
| AD-IQ4_XS | 5.7148 ± 0.0528 |
| UD-IQ4_XS | 5.7204 ± 0.0529 |
| AD-IQ4_XS uncensored | 5.7295 ± 0.0530 |
| AD-Q4_K uncensored | 5.7289 ± 0.0531 |
| NVFP4 q4_k | 5.7934 ± 0.0535 |
All but NVFP4 overlap within error bars; WikiText favours AD's wiki-like imatrix calibration. NVFP4's higher PPL is
likely its Q4_K attention, not the FP4 experts. Proper next step: KLD vs a Q8 reference + a task eval.

## Red-team (independent agent) — fixed
- bench reused the prompt cache between deep and needle -> `cache_prompt: false`.
- port race / wrong-server risk -> port-free check + `/props` model check.
- logs in /tmp -> `bench/logs/`.
- headline numbers were best-of-N and per-lever deltas didn't apply to the combo -> medians + combined deltas in models.ini.

## Grid 3 — DSpark retest WITH winning levers (AD-IQ4_XS) 
| Drafter depth | short | deep pp | deep tg | acceptance |
|---|---|---|---|---|
| none (default) | 93.1 | 1602 | 68.6 | — |
| 2 | 71.3 | 1437 | 58.2 | 29-39% |
| 3 | 70.2 | 1437 | 61.5 | — |
Rejected: at temp 1.0 acceptance is low and the 0.5 GB drafter takes VRAM from the MoE cache.

## Open (plausible, not proven)
- `load-mode none` keeps ~15 GB in anonymous memory that can swap (3 GB swap in use); `--mlock` would pin it but
  memlock limit is 8 MB (needs `/etc/security/limits.d` change).
- MoE cache size is computed from free VRAM at load: with ComfyUI/Chrome holding VRAM, decode drops.
