# Qwen4-35B-A3B on Basalt 0.7.1, RTX 5080 16 GB (2026-12-08)

[Basalt](https://github.com/jesdga95/basalt) (MIT) is a fork of Strata for Blackwell GPUs (sm_120). It serves its own
`.basalt` packs; the Qwen4 one ([jesdga/Qwen4-35B-A3B-Basalt](https://huggingface.co/jesdga/Qwen4-35B-A3B-Basalt),
`Qwen4-35B-A3B-NVFP4.basalt`, 34.4 GB) is built from Qwen's BF16 checkpoint: NVFP4 experts, int8 dense projections, and
the DFlash 2 drafter inside. This page compares it with production (Strata 0.2.29 + DFlash2, Unsloth UD-IQ4_XS,
[QWEN4-STRATA.md](QWEN4-STRATA.md)) on the same PC: RTX 5080 16 GB, Ryzen 7 9800X3D, 64 GB RAM, Ubuntu 26.04,
driver 595.112.07.

## Setup
- Release archive `basalt-v0.7.1-linux-x64.tar.gz` (sha256 matches the GitHub asset digest), a Python 3.12 venv
  (`.venv` at the archive's top, which `bin/basalt serve` uses). The CUDA 13 runtime (cudart, cuBLAS) is not in the
  archive: Strata's engine folder has the same libraries, so `LD_LIBRARY_PATH` points there.
- The pack's sha256 matches its Hugging Face LFS oid.
- Run by hand only through the memory guard:

```
cd basalt-v0.7.1-linux-x64
LD_LIBRARY_PATH=<cuda13 libs> local-ai run -- bin/basalt serve <pack> --alias qwen4 --port 8094 --kv int8 --max-context 262144
```

- `local-ai` counts `basalt` and `basalt-vision` as LLM processes, so `up llm`, `load` and `run` refuse to start a
  second model while one runs (checked against the real engine: exit 3 with the change, exit 0 without it).

## Speed: what you get in use
Same harness as the Strata move: short chat (512 tokens), code (2048), long answer (3000), and a ~20k-token prompt,
temperature 1.0, top-p 0.95, top-k 20, effort high, 262k context, KV int8, DFlash2 on both, each server alone on the
GPU under the 38G cap. Two replicates in ABBA order (Basalt, Strata, Strata, Basalt), 6 samples per cell, medians:

| | Strata 0.2.29, UD-IQ4_XS | Basalt 0.7.1, NVFP4 | |
|---|---:|---:|---:|
| Short chat, tok/s | 245.6 | 269.7 | +9.8% |
| Code, tok/s | 280.7 | 318.1 | +13.3% |
| Long answer, tok/s | 222.5 | 241.2 | +8.4% |
| Prefill, ~20k-token prompt, tok/s | 7,075 | 16,533 | x2.34 |
| Engine RSS, peak | 34.3 GB | 26.4 GB | -7.9 GB |
| VRAM, peak | 15.2 GB | 15.2 GB | |

- Basalt was faster in every cell; the decode ranges barely overlap (chat 228-256 against 255-292).
- The load average was 4-7 during both replicates (other work on the PC); both configs ran under it.

## Speed: the numbers people quote
Basalt's community table reports `decode_tps`, 417-648 tok/s for single RTX 5080 rows. That is the community preset
(`basalt-bench --community`): **temperature 0**, 66k context, and a token-weighted sum over three prompts where the
structured-output prompt (drafter acceptance ~95%) dominates. The same preset on this PC:

| decode_tps | conversation | structured | prose | prefill 16k | prefill 64k |
|---:|---:|---:|---:|---:|---:|
| 510.4 | 299.3 | 673.2 | 249.1 | 14,784 | 16,489 |

So the 450-600 claim reproduces, but for chat at temperature 1.0 expect ~270 tok/s on this card.

## Editing code: where the 500+ shows up
Rewriting a file the prompt already holds (here `src/text.rs`, 579 lines: add doc comments, return the whole file,
6000 tokens) is where the drafter accepts nearly everything (95-99%, ~7 tokens a step). Same settings as above,
temperature 1.0, two runs: **545.8 and 544.5 tok/s** on average over the whole reply. A YouTube test of the same
setup (Basalt 0.7.1, this pack, RTX 5080 on Windows) reported a 566.5 tok/s peak and a 409.2 average while fixing a
game, with 167.8 on long prose and 240-326 writing new code.

Strata 0.2.29 (production) on the same edit prompt, ABBA (Strata, Basalt, Basalt, Strata), 6 runs each: Strata
395-429 tok/s (median 411), Basalt 447-543 (median 483), **+18%**. The load average was 0.7-8 during the four blocks;
Basalt's spread was wider under load (447 at the busiest).

Two documented tuning knobs, same session (one replicate each, load average 0.5-7):

| | chat | code | long answer | edit | prefill 20k |
|---|---:|---:|---:|---:|---:|
| default (`--ple-io direct`, 262k) | 241-297 | 330-334 | 239-245 | 544-546 | 14.4k-16.9k |
| `--ple-io ram`, 262k | 254-266 | 308-309 | 247-258 | 426-459 | 16.8k-16.9k |
| `--ple-io direct`, 64k context | 279-282 | 310-348 | 246-254 | 520-529 | 13.7k-17.0k |

Neither beats the default here: the expert cache hit rate is already 91-97% at 262k, and the n-gram reads from the
NVMe are not the bottleneck. Keep the default.

## Not measured
- Quality (GSM8K / HumanEval+) on the Basalt pack. Basalt's own precision page reports KLD 0.071 against BF16.
- The abliterated and Cyber builds: Basalt runs its own packs, and those builds exist only as GGUF here.
- Vision, tools and long context past the 20k prefill on Basalt.
- Production still runs on Strata; Basalt is installed alongside it.
