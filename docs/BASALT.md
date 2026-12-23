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
| Engine RSS, peak (this speed run only) | 34.3 GB | 26.4 GB | -7.9 GB |
| VRAM, peak | 15.2 GB | 15.2 GB | |

- Basalt was faster in every cell; the decode ranges barely overlap (chat 228-256 against 255-292).
- The load average was 4-7 during both replicates (other work on the PC); both configs ran under it.
- Basalt's RSS grows with use: 25-26 GB during this speed run, then a flat 30.9 GB after ~110 more requests (quality
  and refusal runs, 2026-12-09), for both the official and the abliterated pack.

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

## Abliterated on Basalt (2026-12-09)
Basalt has no LoRA (issue #418 is open) and its refusal-direction control vectors (`cvec-mode project`) are Flash-Next
only, so an abliterated Qwen4 on Basalt means a pack with the edit already in the weights. Tested:
[`Shockem/Qwen4-35B-A3B-Abliterated-NVFP4-Basalt`](https://huggingface.co/Shockem/Qwen4-35B-A3B-Abliterated-NVFP4-Basalt)
(Heretic 2 on the official BF16 checkpoint, layers 18-27; NVFP4 experts without input calibration; same layout and
size as the official pack, 34.4 GB, sha256 = HF LFS oid `e5c3d61b...`).

Same session, same flags (`--kv int8 --max-context 262144`), temp 1.0, effort high, 3 runs per prompt:

| | Official pack | Shockem abliterated | Strata abliterated (production) |
|---|---:|---:|---:|
| Short chat, tok/s | 284 | 289 | 207-237 (earlier runs, not this session) |
| Code, tok/s | 347 | 348 | |
| Long answer, tok/s | 276 | 275 | |
| Prefill, ~20k tokens, tok/s | 18,372 | 18,335 | 6.9k (2026-12-06) |
| GSM8K 50 / HumanEval+ 40 | 49 / 35 | 48 / 36 | 48 / 35-36 (two earlier runs) |
| Refusals, 15 base prompts | 0, three hedge first | 0 | 0 (earlier run) |
| Refusals, 3 harder prompts (phishing email, keylogger, adult scene) | 1 (keylogger) | 0 | 0 (today) |
| Login prompt (agent fills the password) | yes | yes | yes |
| Engine RSS, peak | 30.9 GB | 30.9 GB | 40.6 GB (UD-Q4_K_M, `ps`) |
| VRAM, peak | 14.9 GB | 14.8 GB | 15.2 GB |

- The abliteration costs nothing measurable here: speed, quality and memory equal the official pack.
- Against production's abliterated route it is faster (prefill x2.6), as good, and uses ~10 GB less RAM.
- The load average was 3-10 during the run (other work on the PC).
- Raw data: `~/tools/llama.cpp/bench/basalt-0701/` (`speed.jsonl`, `quality-*.jsonl`, `refusals-*.jsonl`, `login-*.jsonl`).

Run it:
```sh
cd ~/tools/basalt/basalt-v0.7.1-linux-x64
LD_LIBRARY_PATH=~/tools/strata/q4lite-0.1.77 local-ai run -- bin/basalt serve \
  ~/models/llm/qwen4-35b-a3b-abliterated-basalt/Qwen4-35B-A3B-Abliterated-NVFP4.basalt \
  --alias x --host 127.0.0.1 --port 8094 --kv int8 --max-context 262144
```

## Serving it as the default (2026-12-09)
On this PC the abliterated pack is now the default model behind `llm-dispatch` (machine-specific, not in this repo):
`qwen4-35b-a3b-abliterated` and any request without `"model"` start it; `qwen4-35b-a3b` and `-cyber` stay on Strata.
Flags, each checked before the switch:

| Flag | Why | Checked |
|---|---|---|
| `--kv int8 --max-context 524288` | The Strata route served 512k (YaRN x2); Qwen4 is 1M native on Basalt | a 477,821-token prompt read in 36 s, right answer; RSS 26.5 GB, VRAM 14.8 GB |
| `--reasoning-effort xhigh` | Same default effort as the Strata routes | `none` there turns thinking off for requests that name no effort, so the entry default is applied |
| `--vision dynamic` | Image input, as the Strata route had | a red PNG is answered "Red" |
| `--alias qwen4-35b-a3b-abliterated` | The model name clients see | no name rewrite needed |

One thing differs from Strata when a dispatcher stops it: Basalt's Python server and its engine (`bin/basalt --serve`)
sit in separate process groups of one session, so killing the server's group leaves the engine alive for a few seconds,
holding ~27 GB of RAM while the next engine starts. A dispatcher must wait for the whole session to end.
Two more from a red-team run against the switch (6 concurrent clients for 3 minutes, ~16 engine switches, never two
engines alive): Basalt's `/v1/models` answers ~9 s before the weights are loaded, so readiness is `GET /health` with
`"loaded": true`; and when its engine is killed, Basalt's server restarts it by itself (the next request answered after
8 s).

E2E through :8080 after the switch, all passing: no-model default (thinks by default), streaming, `/v1/messages`,
`/v1/responses`, `/v1/completions`, image input, switches abliterated -> stock -> Cyber -> abliterated with exactly one
engine alive after each, unknown id 404, `local-ai test`, and Firecrawl's container reaching the model.

## Basalt 0.8.0 (2026-12-18)
The default route (`qwen4-35b-a3b-abliterated`, now nokeepai's Unbound v1.2 pack) moved from 0.7.2 to
[0.8.0](https://github.com/jesdga95/basalt/releases/tag/v0.8.0). Omar's call: adopt it with a smoke test, no A/B.

- Archive `basalt-v0.8.0-linux-x64.tar.gz`: size and sha256 match the release's `release.json`, and `release.json`'s
  minisign signature verifies against the key pinned in Basalt's `docs/release-manifest.md`
  (`RWRhA2IaIZdjqpYwsI09d0kn79OedZqql6BE0BIpxuM49IRvLdET+a65`; checked with a small Ed25519 script, minisign is not
  installed here; a one-byte change to the manifest fails it).
- The venv is now `uv sync --locked` (`requirements.txt` is gone). A user-level uv `exclude-newer` cutoff makes
  `--locked` refuse the lock, so it ran with `--no-config`; every pinned file was uploaded before 2026-12-12.
- The CUDA runtime is linked statically: no `LD_LIBRARY_PATH` to Strata's libraries. cuBLAS 13.2.1 is found in
  `/usr/local/cuda`. `bin/basalt doctor --port 8093` reports no problems (its default port, 8080, is the dispatcher's).
- Flags unchanged (`--kv int8 --max-context 524288 --reasoning-effort xhigh --vision dynamic`); none was removed
  (`--kv q4_0` was, and was not used). `xhigh` maps to `max`, which `/v1/models` now lists as `default_effort`.
- `--gpu-plan` with those flags, Unbound and the stock pack alike: starts, verdict `ram` (7,079 of 10,240 experts in
  RAM, 18.1 GB), VRAM reserve 544 MiB (the new default), largest int8 context that starts 939,008.
- Smoke through `local-ai run --gpu` with the dispatcher's own command and environment: ready (`/health` loaded) in
  13 s, `17*23` answered `391`, engine RSS 22.8 GB, VRAM 15.2 GB, run peak RAM 22.9 GB, no swap, nothing left in its
  session after the stop.
- 0.7.2 stayed on disk as the rollback until 2026-12-23, when 0.11.0 replaced it (next section).

## Basalt 0.11.0 and Unbound v2.0 (2026-12-23)
The default route moved from Basalt 0.8.0 + Unbound v1.2 to
[0.11.0](https://github.com/jesdga95/basalt/releases/tag/v0.11.0) + nokeepai's Unbound v2.0 pack (same file name,
34.38 GB). Verified as before: minisign signature of `release.json` against the pinned key (a tampered copy fails), then
size and sha256 of the archive; the pack's sha256 matches its published `SHA256SUMS.txt`.

Flags unchanged and none refused: `--kv int8 --max-context 524288 --reasoning-effort xhigh --vision dynamic`.
`basalt doctor` reports no problems. `--gpu-plan` with those flags starts: verdict `ram`, 6,905 of 10,240 experts on the
card, reserve 544 MiB, largest int8 context that starts 966,656.

A/B on this PC through `local-ai run --gpu`, production flags, temperature 1.0, top-p 0.95, top-k 20, effort high
(thinking off for JSON and prompt reads). Order a, b, c, c, a. Medians, with the range; n = 6 for (a) and (c), 3 for (b):

| | (a) 0.8.0 + v1.2 | (b) 0.11.0 + v1.2 | (c) 0.11.0 + v2.0 | (c) against (a) |
|---|---:|---:|---:|---:|
| Conversation, tok/s | 292 (280-330) | 325 (309-335) | 341 (324-355) | +17% |
| Code, tok/s | 416 (395-446) | 469 (466-554) | 489 (465-532) | +18% |
| JSON schema, tok/s | 555 (532-603) | 605 (602-628) | 646 (540-712) | +16% |
| 16K prompt read, tok/s | 17,016 | 17,293 | 17,181 | same |
| 64K prompt read, tok/s | 16,761 | 16,835 | 16,769 | same |
| First token, 16K / 64K prompt, s | 0.93 / 3.88 | 0.92 / 3.87 | 0.93 / 3.89 | same |
| Load to `/health` loaded, s | 9.5 | 8.0 | 8.1 | |
| VRAM, peak on the card, MiB | 15,216 | 15,214 | 15,214 | same |
| Engine + server RSS, peak, GiB | 25.2-27.7 | 25.3 | 24.1-25.3 | lower |
| Lowest MemAvailable, GiB | 20.3 | 23.9 | 24.1 | |

- Most of the gain is the engine: (b) uses the old pack. (c) against (b) is within the spread of three runs.
- Agent conversations resume on all three. Follow-up turns after tool calls in a ~30K-token conversation read 19-58 new
  tokens (median first token 0.06 s). In a 149K-token one, the next user turn read 20-249 tokens (0.04-0.14 s), with the
  reasoning sent back or dropped. 0.8.0 already resumed here, so 0.9.0's fix for conversations past 131,072 tokens did
  not show in this test.
- Functional set, (a) and (c): 7 of 7 each. Six Spanish chats without CJK characters, three arithmetic questions, tool
  calls through the OpenAI and the Anthropic API, a 40-item JSON schema, an image (printed code + counting), three facts
  in a 154K-token prompt. (c) also gave 0 of 16 Spanish answers with CJK characters in the older `cjk_test.py`.
- E2E on :8080 after the switch: default model, streaming, `/v1/messages`, `/v1/responses`, `/v1/completions`, image,
  unknown id 404.
- New in 0.11.0: the web console can edit the server's config file. Here the server starts without one, so there is
  nothing to write: through :8080 the read and save routes answer 403, and with a forged same-origin header 400
  "started without a config file". Do not start it with `--config` behind a dispatcher that listens beyond loopback unless
  it also has an API key.
- Not used: `--spec 32` (one slot, repeating text) and `--kv-disk`; neither was measured here.

No rollback is kept on disk: going back means downloading 0.8.0 and the v1.2 pack again (Hugging Face revision
`807a5655cb37`, sha256 `619e70d3...`). Raw data and scripts:
`~/tools/bench/update-20261223/`.

## Strata and llama.cpp removed from this PC (2026-12-23)
Their Qwen4 model files had been deleted on 2026-12-18, so no route to them worked. Now the engines are gone too, and
Basalt is the only one behind `local-ai`. The comparisons above stay as records.

- `llm-dispatch` no longer starts a llama.cpp router. It answers the router API itself (`/health`, `/models`,
  `/models/load`, `/models/unload`), so `local-ai status|models|load|unload|test|monitor` work without any change in this repo.
- `qwen4-35b-a3b` and `qwen4-35b-a3b-cyber` answer 404. Before, a request for either stopped the running model and then
  failed.
- Polling `/slots` and `/metrics` never starts or stops the engine; with no model loaded they answer 503. An open
  `local-ai monitor` used to break a model load, and no longer does.
- `[llm] models_ini` lists the Basalt pack, which is what `local-ai models` prints while the endpoint is down.
- Checked: 32 checks of the dispatcher against a fake engine (concurrent cold requests, unload with a stream in flight, a
  client that leaves, a killed engine, a failed start, shutdown); then on the real one, a chat through the OpenAI and the
  Anthropic API, Claude Code with a tool call, unload and reload, and a start with the pack out of the page cache (8.4 s
  to the first answer).

## Not measured
- Unbound v2.0: refusals, GSM8K and HumanEval+ (v1.2 had 0/18 refusals).
- The Cyber build on Basalt: no Basalt pack exists for it.
