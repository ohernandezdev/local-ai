# Model tests through local-ai

## Goal

Every model test on this PC runs through `local-ai`, so it shows in `local-ai status` (and the desktop bar) and
`local-ai down` gives the GPU back. Today tests start ComfyUI and venv scripts by hand because local-ai cannot take
their flags, cap or watchdog.

## Survey (~/tools/local-daily, 2026-12-14 .. 12-17, 10 test dirs)

| Need | Tests | Count |
|---|---|---|
| Hand-written RAM/swap watchdog (kill if MemAvailable < 8 GiB or swap +2 GiB) | Direct3D, Magenta, premium, Irodori, Nemotron, DWD r1, DWD r2, Valdelena (ACE reported the same numbers) | 8-9 |
| Hand-written VRAM/RAM peak sampler (nvidia-smi loop, peaks.py) | Kandinsky, Direct3D, premium, Irodori, Nemotron, DWD r1, DWD r2, Valdelena | 8 |
| `local-ai status` before, restore by hand after | 12-14 batch (4), premium, Irodori, Nemotron, DWD r1, DWD r2, Valdelena | 8 runs |
| GPU job that is not ComfyUI (venv script / server) run by hand | ACE, Direct3D, Kandinsky, Magenta, Irodori, Nemotron (only one under `local-ai run`), premium | 7 |
| Serialize on `flock /tmp/chroma-gpu.lock` / wait-for-free-VRAM loops | Nemotron, DWD r1, DWD r2, Valdelena (+ VRAM-wait loops in r2, Valdelena) | 4 |
| ComfyUI with per-test flags, dirs, extra models, node pack | DWD r1, DWD r2, Valdelena | 3 |
| Cgroup cap wrong for the job (Orca 36 GiB scope killed ComfyUI; `run` refused while ComfyUI held RAM) | DWD r1, Nemotron | 2 |

## Scope

1. `local-ai up comfy [--profile NAME] [-- ARGS...]`: same unit, a runtime drop-in overrides ExecStart (+ optional
   MemoryMax). Profiles `[comfy.profiles.NAME]` with `args`, `memory_max`, `memory_swap_max`. `status` shows `launch`.
   `down comfy` and plain `up comfy` remove the drop-in.
2. `local-ai run --gpu --name N`: stops llm/comfy first (then the RAM check), takes the GPU lock, scope gets
   `Conflicts=` with both units; `down` (gpu/all) stops it; status lists it with name, PIDs, VRAM, elapsed.
3. `run` watchdog + peaks: kill when MemAvailable < 8 GiB or swap grows > 2 GiB (config `[run]`); summary line with peak
   VRAM, peak cgroup RAM, min MemAvailable, swap growth; `--stats FILE` JSON. `--memory-max/--memory-swap-max` per run.
4. GPU lock: `[gpu] lock` path; `status` shows the holder; `run --gpu` waits for it.
5. `local-ai restore FILE`: bring llm/comfy/firecrawl back to a saved `status --json`.

Out of scope: the quickshell bar (Omar's config, reads unit states only); comfy profiles show there already.

## Tasks

- [ ] 1 comfy launch drop-in + profiles + status
- [ ] 2-3 run --gpu/--name/--stats/watchdog/caps
- [ ] 4 lock
- [ ] 5 restore
- [ ] tests (cli, memguard-style real systemd), snapshots unchanged
- [ ] docs: README, config.example.toml, help.txt, skills/local-ai, installed skill
- [ ] live e2e under the GPU lock (real ComfyUI with a profile, status --json, restore)
- [ ] PR, review, merge, deploy to ~/src/local-ai + install.sh

## Evidence

## Next step
