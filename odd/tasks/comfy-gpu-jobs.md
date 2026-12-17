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

- [ ] local-ai: `run --comfy` + `--profile`, status/peaks/watchdog, help, README, skill, tests (tests/launch.rs)
- [ ] Omar's config: `[comfy.profiles.h3]` (lowram flags) for H3 renders
- [ ] h3_generate.py: re-exec under `local-ai run --comfy --profile h3 --name h3-<name>`; h3-video SKILL.md step 3-4
- [ ] Quickshell LocalAi.qml + Bar.qml + LocalModelPanel.qml (backups `.bak-20261217`)
- [ ] skills: installed local-ai skill, x-local-daily section 2
- [ ] live: one short H3 turbo render under the lock when free; status --json + bar state read
- [ ] PR, review, deploy to ~/src/local-ai

## Evidence

## Next step
