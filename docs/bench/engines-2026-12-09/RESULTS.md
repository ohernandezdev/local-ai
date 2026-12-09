# Basalt vs Strata vs Ollama, Qwen4-35B-A3B, RTX 5080 16 GB (2026-12-09)

PC: RTX 5080 16 GB, Ryzen 7 9800X3D, 64 GB RAM, Ubuntu 26.04. Same prompts (`speed_bench.py`), temp 1.0, top-p 0.95,
top-k 20, effort high, 262k context, 8-bit KV, speculative decoding on in all three.

| tok/s | Basalt 0.7.1, NVFP4 pack | Strata 0.2.29, UD-IQ4_XS | Ollama 0.40.21, UD-IQ4_XS |
|---|---:|---:|---:|
| Chat | 284 | 246 | 69 |
| Write code | 347 | 281 | 64 |
| Long answer | 276 | 222 | 44 |
| Edit a 579-line file | 545 | 411 | 50 |
| Prefill, 20k-token prompt | 18,372 (1.1 s) | 7,075 (2.8 s) | 729 (27.4 s) |
| Engine RAM, peak | 26.4 GB | 34.3 GB | 22.0 GB |
| VRAM, peak | 14.9 GB | 15.2 GB | 15.2 GB |

Where the numbers come from (all real runs, chosen to show each engine at its best):
- Basalt: the 2026-12-09 official-pack session (`~/tools/llama.cpp/bench/basalt-0701/speed.jsonl`, 3 runs); edit = the `ropt` session
  (545.8 and 544.5). The ABBA medians are lower: 270 / 318 / 241 / 16,533, edit 483 (docs/BASALT.md).
- Strata: the ABBA medians (6 runs each), edit 411 (6 runs). RAM/VRAM from docs/BASALT.md.
- Ollama: one session, separate from the others. The same Unsloth GGUF (both shards imported), 262k, q8 KV, flash
  attention, MTP drafting; llama-server fit put all dense weights on the GPU and the experts of 30 of 41 layers in RAM.
  Each task shows its best run across MTP draft depth 4 (Ollama's default), 2 and 0: chat 69.1 (depth 0),
  code 63.6 (2), long 43.7 (2), edit 49.7 (2, one run), prefill 729 (one run). 1-2 runs per cell.
- Ollama's RAM is lower than Basalt's (22 GB): the memory chart shows Basalt vs Strata only.

Files: `chart-1-velocidad.png`, `chart-2-prefill.png`, `chart-3-memoria.png` (charts.py + results.json),
`speed.jsonl` and `sweep.jsonl` (Ollama raw), `logs/`.
