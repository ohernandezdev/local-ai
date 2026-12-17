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

- [x] 1 comfy launch drop-in + profiles + status
- [x] 2-3 run --gpu/--name/--stats/--watchdog/caps
- [x] 4 lock: the GPU lock holder owns the GPU (up/restart/restore/load refuse while another session holds it;
      down always stops); holders from fdinfo; internal lock when none is configured
- [x] 5 restore
- [x] tests: tests/launch.rs (25, real systemd, test-only units and ports), snapshots changed only in help/usage
- [x] docs: README, config.example.toml, help.txt, skills/local-ai
- [x] review: twelve /code-review high rounds on PR #12, every finding fixed with a test
- [x] live e2e under /tmp/chroma-gpu.lock (real ComfyUI with a profile, status --json, run --gpu probe, restore)
- [ ] merge, deploy to ~/src/local-ai + install.sh, installed skill, Omar's config ([gpu] lock, lowram profile)

## Evidence

- `cargo test --release`: unit 29, cli 21, launch 25, memguard 18, snapshots 206: all pass; clippy -D warnings, fmt
  clean. Pre-existing flakes: snapshots list any real run scope on the PC; the `help | true` broken-pipe case.
- install.sh rendered into a temp dir gives units identical to the installed ones (no unit change on deploy).
- Live e2e (PR #12 description): /system_stats argv carries the profile and dirs; status --json shows comfy managed
  with `launch`; the GPU job showed name/pids/2364 MiB VRAM and held the lock; restore left the services as found.

## Next step

Merge, deploy, set `[gpu] lock` and a `lowram` profile in Omar's config, update the installed skill.
