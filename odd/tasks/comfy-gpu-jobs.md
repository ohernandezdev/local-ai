# ComfyUI renders as GPU jobs (follow-up to PR #12)

## Goal

Omar's rule: every model test goes through local-ai and is visible in `local-ai status` and in his Quickshell bar.
After PR #12, H3 renders were still invisible: `h3_generate.py` is a client of ComfyUI, and `run --gpu` stops ComfyUI,
so a render could not be wrapped in it.

## Design

`local-ai run --comfy [--profile NAME] [--name JOB] -- <client>`: a GPU job whose engine is the managed ComfyUI.
- Same as `--gpu` (waits for the GPU lock, watchdog, `down` stops it, peaks) except: it stops only the LLM and starts
  ComfyUI (`up comfy` with the profile; same launch = no restart) instead of stopping it.
- The scope has `Conflicts=` with the LLM unit only (with the ComfyUI unit it would stop the ComfyUI it uses).
- Its description says `--comfy`, so `status` reports `"comfy": true` and the job's VRAM / RAM include ComfyUI's
  processes. The peaks (`--stats`) count ComfyUI too.
- The watchdog also stops ComfyUI (the RAM is ComfyUI's, not the client's).
- When the client ends, ComfyUI stays up with its launch (managed, visible, cached weights for the next render);
  `local-ai up` / `restore` / `down` take the GPU back as usual.

Bar: `LocalAi.qml` keeps its 3 s systemd poll and adds two cheap reads to it: the active `local-ai-run-*.scope` units and
the ComfyUI drop-in's `# local-ai-launch:` line (profile). Only while a run scope is active does it call
`local-ai status --json` (every 5 s) for VRAM and elapsed. Bar shows a job chip; the panel lists jobs and the profile.

## Tasks

- [x] local-ai: `run --comfy` + `--profile`, status/peaks/watchdog, help, README, skill, tests (tests/launch.rs)
- [x] Omar's config: `[comfy.profiles.h3]` (lowram flags) for H3 renders
- [x] h3_generate.py: re-exec under `local-ai run --comfy --profile h3 --name h3-<name>`; h3-video SKILL.md step 3-4
- [x] Quickshell LocalAi.qml + Bar.qml + LocalModelPanel.qml (backups `.bak-20261217`)
- [x] skills: installed local-ai skill, x-local-daily section 2
- [x] live: one short H3 turbo render under the lock when free; status --json + bar state read
- [x] PR, review, deploy to ~/src/local-ai

## Evidence

- PR #13 (merged 42a9767, deployed: ~/src/local-ai + install.sh, units unchanged). `cargo test --release` green:
  launch 34 (+9: 3 own, 6 red-team repros), snapshots changed only in help/usage; clippy, fmt clean.
- Red-team agent: 6 CONFIRMED (guard counted kept ComfyUI as freed; lock released while ComfyUI still stopping after
  the watchdog; launch inherited from an earlier job; a refusal stopped the LLM; watchdog left the drop-in; false
  refusal of `up comfy` inside a comfy job), all fixed with a test. PLAUSIBLE left: Ctrl-C during ComfyUI start,
  `down comfy` mid-job, ram_peak includes ComfyUI page cache.
- Live (2026-12-17, lock free, managed LLM off): h3_generate.py 5 s 480x832 turbo 4 re-executed itself as
  `local-ai run --comfy --profile h3 --name h3-e2e-smoke`; status --json showed comfy launch profile h3 and the job
  (gpu, comfy, comfy_pids, 10276 MiB, elapsed) with the lock holder; the bar's process (quickshell) polled
  `status --json` during the job with no panel open; its systemd/drop-in read gave the job and `h3`. Stats: 70 s,
  job VRAM peak 10818 MiB, RAM 20.3 GiB, MemAvailable min 33.1 GiB, swap +0.8 GiB. Frame QA ok. Screen was off
  (grim gave black), so no screenshot. Another session took the lock right after; restore not run (nothing to bring
  back: the managed LLM was off).

## Next step

None. Bar files backed up as `*.bak-20261217` in ~/.config/quickshell (hot-reloaded, no errors).
