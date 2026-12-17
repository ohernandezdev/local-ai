---
name: local-ai
description: Start, stop, switch and inspect the local AI services on this machine with the `local-ai` CLI - a llama.cpp model router (OpenAI-compatible API), ComfyUI for local image and video generation, and optionally self-hosted Firecrawl. Use when a task needs a local model, local image or video generation, the GPU freed, or when the user asks which local models exist or what is running on the GPU.
---

# local-ai

`local-ai help` is the full reference and matches the installed version. Read commands take `--json`.

## Facts that shape every decision

- The GPU holds either the LLM router or ComfyUI, never both: `local-ai up comfy` stops the LLM and `local-ai up llm`
  stops ComfyUI. That can interrupt someone else's work, so run `local-ai status --json` first and tell the user
  before stopping a service you did not start.
- Leave the machine as you found it: restore the state from that first `status --json` when your task is done.
- The router loads a model on first request; `local-ai load <model>` loads it ahead of time. Model ids come from
  `local-ai models`.
- RAM is the other shared resource: one LLM at a time, always under a cap. Never start `llama-server`, `strata`, `basalt` or a
  benchmark that loads a model straight from your shell: a model outside a cap lives in your terminal's cgroup, and
  if it exhausts RAM systemd-oomd kills that whole cgroup, which is the user's IDE and every agent in it. Use
  `local-ai run -- <command>` (its own systemd scope with the service's RAM cap; past it only that command dies).
- To stop a model you started that way, stop its scope (`systemctl --user stop local-ai-run-...scope`, named in
  `local-ai status`). Do not `pkill -f` part of its command line: the pattern also matches the shell that runs pkill.
- `up llm`, `load` and `run` refuse (exit 3) while another LLM process runs or free RAM is below `min_available_gb`.
  The message names the process and the command that stops it. Do not stop a process you did not start, and do not
  add `--force` on your own: report the refusal to the user. `local-ai status --json` shows `memory` (RAM available,
  `local-ai run` scopes, LLMs outside the service) and the service's RAM against its cap.

## Model tests: run everything through local-ai

A test of a new model (a venv script, a server, ComfyUI with its own flags) runs through `local-ai`, never by hand,
so the user sees it in `local-ai status` and `local-ai down` gives the GPU back.

```
local-ai status --json > before.json        # 1. the state to restore
# 2a. a Python/venv script or server on the GPU:
local-ai run --gpu --name kandinsky --stats logs/sr.json -- .venv/bin/python sr.py ...
# 2b. a render through ComfyUI (the script is a ComfyUI client: H3, Ming, Z-Image, a test's workflow):
local-ai run --comfy --profile lowram --name h3-demo --stats logs/h3.json -- python render.py ...
# 2c. ComfyUI with the test's own dirs and extra models (absolute paths), then renders: hold the lock across both
flock /tmp/chroma-gpu.lock bash -c 'local-ai up comfy --profile lowram -- --input-directory "$PWD/input" \
    --output-directory "$PWD/raw" --extra-model-paths-config "$PWD/extra_model_paths.yaml" &&
  local-ai run --comfy --name dwd-t2v --stats logs/t2v.json -- python render.py ...'
local-ai restore before.json                # 3. back to what you found
```

- Never start ComfyUI by hand (`~/tools/bin/comfyui`, `main.py`) and never render against a bare `up comfy` from a
  loose shell: a render that is not a `run --comfy` job is invisible in `status` and in Omar's bar.
- `run --comfy` is a GPU job whose engine is the ComfyUI service: it waits for the GPU lock, stops the LLM, starts
  ComfyUI with `--profile` (same launch: no restart; without `--profile` it keeps the launch ComfyUI runs with only
  when your shell holds the GPU lock, as in 2c, else it starts the default), then runs the client. `status --json` shows it in `memory.runs` with `"comfy": true` and
  ComfyUI's VRAM; the watchdog stops ComfyUI too. ComfyUI stays up after the job (cached weights for the next
  render); `local-ai restore before.json` takes the GPU back. Inside it, never `up comfy` (refused).

- `run --gpu` waits for the GPU lock (`[gpu] lock`; a script that already holds it with `exec 9>LOCK; flock 9` is
  recognised, and a job script that takes it itself makes local-ai let go), stops the LLM and ComfyUI services first, then checks RAM. Its scope conflicts with both services:
  `down` stops it, and so does `up llm|comfy` while nobody else holds the lock. The scope ends with its command. It refuses (exit 1) when a ComfyUI or llama-server started by hand holds a
  service port, which may be another test's render: wait for it; `--force` stops it.
- A GPU job has a watchdog (stops the command when MemAvailable < 8 GiB or swap grows > 2 GiB; `[run]` in the
  config; `--watchdog` for a plain `run`), and every `run` ends with one line of peaks: card and job VRAM, the
  scope's RAM, lowest MemAvailable, swap growth.
  `--stats FILE` writes them as JSON. Do not write your own memory watcher or nvidia-smi sampler.
- `--memory-max 48G` (and `--memory-swap-max`) give one run its own RAM cap instead of the LLM's 38G.
- `up comfy --profile NAME` takes `[comfy.profiles.NAME]` (args, memory_max) from the config; arguments after `--`
  are appended. It is the same unit, so it is "managed" in `status` (`services.comfy.launch` shows the profile and
  args) and the LLM still stops it. `up comfy` without flags, `down comfy` and a reboot go back to the default.
  `--port` and `--listen` can't change.
- A custom node pack or weights stored in the test's folder: list them in an `extra_model_paths.yaml`
  (`custom_nodes:` and model folders work there) instead of cloning or linking into the ComfyUI install.
- `status --json` shows each GPU job in `memory.runs` (name, gpu, comfy, pids, vram_mib, elapsed_s) and the lock
  holder in `gpu_lock` (holders, waiting).
- The GPU lock holder owns the GPU: while another session holds `/tmp/chroma-gpu.lock` (`status` shows who),
  `up`, `restart`, `restore` and a `load` that must start the LLM refuse (exit 1). Wait; never `--force` your way
  over another test, and do not run `local-ai down` then (it always stops: it is Omar's way back). A test script
  holds the lock for its whole session (`exec 9>/tmp/chroma-gpu.lock; flock 9`); an agent whose shell calls are
  separate can wrap the whole sequence in one call: `flock /tmp/chroma-gpu.lock bash test.sh`.
- Inside `run --gpu`, `local-ai up llm|comfy` is refused (it would stop your own job).

## Typical flows

```
local-ai status --json                  # what is up, loaded model, VRAM
local-ai up llm && local-ai load <model>
curl -s 127.0.0.1:8080/v1/chat/completions -H 'Content-Type: application/json' \
  -d '{"model":"<model>","messages":[{"role":"user","content":"..."}]}'
local-ai up comfy                       # then run a pipeline command from `local-ai models`
local-ai test --json                    # end-to-end check of whatever is running
local-ai monitor --watch                # NDJSON: state changes, model loads, each finished request
local-ai down                           # free the GPU
local-ai run -- llama-server -m M.gguf --port 8099   # a model by hand, capped (local-ai-bench does it for you)
local-ai restore before.json            # back to a saved `status --json`
```

If a command fails, `local-ai logs <service>` shows why; report the error line instead of retrying blindly.
Exit codes: 0 ok, 1 failure, 2 bad usage, 3 refused by the memory guard, 130 interrupted; `run` returns the
command's own code (137 after an OOM kill).
