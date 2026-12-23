# Update everything local-ai runs, then remove the old versions

## Goal
Omar, 2026-12-23: every provider behind `local-ai` on its latest release on this PC, working as well as before, and the
replaced versions gone. Supersedes the state of `basalt-080.md`.

## Scope
Basalt and its pack, ComfyUI with its Python environment, Firecrawl. All of it is machine-specific; this repo only holds
the record. Omar's settings stay (512k context, int8 KV, xhigh, vision, port 8080, model id).

## Versions
| Piece | Before | After |
|---|---|---|
| Basalt | 0.8.0 | 0.11.0 |
| Default pack | Unbound v1.2 | Unbound v2.0 |
| ComfyUI | 0.46.4 | 0.49.3 (patch tag of the 0.49 release, 2026-12-18) |
| torch / transformers (ComfyUI) | 2.15.0 / 5.24.1 | 2.16.0 / 5.27.1 |
| comfy-kitchen / comfy-aimdo | 0.2.41 / 0.6.0 | 0.2.44 / 0.6.2 |
| ComfyUI custom nodes | none installed | none installed |
| Firecrawl | v2.11.880 | v2.11.987 (newest tag; the last GitHub release, v2.11.0, is older than both) |

Later the same day Omar also had Strata, llama.cpp and the leftovers deleted, and this PR merged.

## Acceptance checks
1. [x] Basalt signature and checksums, pack checksum, `basalt doctor`, `--gpu-plan`.
2. [x] A/B of 0.8.0 + v1.2, 0.11.0 + v1.2, 0.11.0 + v2.0; functional set on the first and last: docs/BASALT.md.
3. [x] ComfyUI: the same renders before and after through `local-ai run --comfy --profile h3`, looked at 1:1.
4. [x] Firecrawl: scrape, plain and with the browser. Search: see "Open".
5. [x] `local-ai test` for llm, comfy and firecrawl; `cargo test`: 108 passed, 0 failed, 4 ignored (real-machine tests).
   With the LLM loaded, `tests/launch.rs` fails: the memory guard refuses its jobs. Run it after `local-ai unload`.
6. [x] Services restored to the state found (LLM loaded, ComfyUI down, Firecrawl up).

7. [x] Strata and llama.cpp removed: `llm-dispatch` reduced to Basalt, 32 checks against a fake engine, E2E on the real
   one before and after the deletion, a cold start, Claude Code through `/v1/messages`.

## Removed
- With the update: Basalt 0.7.1, 0.7.2 and 0.8.0, the v1.2 pack, the old ComfyUI environment and Firecrawl images.
- With Strata and llama.cpp (6.3 GiB): both engines, an incomplete pack download of 2026-12-08, the four `llm-rollback-*`
  scripts with the files they restored, and nine test renders. The setup notes are kept in
  `~/tools/llama.cpp/bench/STRATA-NOTES.md`, beside the measurements.

## ComfyUI before and after
Seconds are ComfyUI's own "Prompt executed"; peaks from `--stats` (card VRAM; the scope's RAM).

| Render, seed 1 (cold) / seed 2 (warm) | 0.46.4 | 0.49.3 |
|---|---|---|
| Z-Image 1024x1024, 8 steps | 10.1 / 6.9 s, 13.4 GB, 31.6 GiB | 7.6 / 7.0 s, 13.6 GB, 31.0 GiB |
| Ming 2048x2048, 12 steps | 20.4 / 15.9 s, 13.5 GB, 31.7 GiB | 20.6 / 15.9 s, 13.1 GB, 30.9 GiB |
| H3 480x832, 5 s, turbo 4 | 34.0 / 29.7 s, 13.7 GB, 31.6 GiB | 34.0 / 29.9 s, 13.5 GB, 31.8 GiB |
| H3 768x1344, 6 s, turbo 4 (one seed) | 168.9 s, 13.5 GB, 31.8 GiB | 169.9 s, 13.5 GB, 31.0 GiB |

Same seed, old against new: H3 is nearly identical (PSNR 45-48 dB, same length and audio level) and so is Z-Image
(37-40 dB). Ming keeps the composition and the quality but not the details (22-24 dB: a lamp, the number of loaves). The
new version repeats itself exactly in a fresh process, so an old Ming seed gives a slightly different picture now.

## Open
- Firecrawl search returns no results: its DuckDuckGo request times out. DuckDuckGo does not answer from this PC at all
  (host and container, connect timeout), and the old version failed the same way minutes before the update.
- Firecrawl's `nuq.sql` runs only on a new database, so the existing one keeps the old maintenance cron jobs.

- `tests/e2e_real.rs` waits for llama.cpp's timing lines, so it cannot pass on this PC now that Basalt is the only engine.

## Evidence
docs/BASALT.md "Basalt 0.11.0 and Unbound v2.0 (2026-12-23)"; `~/tools/bench/update-20261223/` (logs, renders, scripts).
