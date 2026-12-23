# local-ai

A small CLI to run a local LLM and ComfyUI on **one** consumer GPU without fighting over VRAM: start, stop, switch,
test and watch them, with machine-readable output so coding agents (Claude Code, pi, ...) can drive it too.

```
local-ai up              # start the llama.cpp router and wait until it answers
local-ai load my-model   # load a model now instead of on first request
local-ai up comfy        # switch the GPU to image/video: the LLM stops automatically
local-ai monitor         # live dashboard: prompt size, cache hit %, tok/s per request, GPU, logs
local-ai status --json   # state for agents
local-ai run -- llama-server -m model.gguf   # a model by hand, under the same RAM cap as the service
local-ai run --gpu --name sr -- .venv/bin/python sr.py   # a model test: owns the GPU, watched, shown in status
local-ai up comfy --profile lowram -- --input-directory /work/in   # ComfyUI with a test's own flags
local-ai restore before.json   # back to a saved `status --json`
local-ai down            # free the GPU
```

A single Rust binary (no Python anywhere: CLI, monitor, bench and tests are Rust). Linux with systemd (user units) and an NVIDIA GPU
(`nvidia-smi`). Building needs a Rust toolchain (stable, edition 2024: https://rustup.rs).

## Why

On a 16 GB card a long-context LLM and a video model each want almost all the VRAM. Running them by hand ends in
OOMs, orphaned servers and "which one is up?". `local-ai` makes each a systemd user unit with `Conflicts=` on the
other, so exactly one owns the GPU, and gives humans a dashboard and agents a JSON/NDJSON interface.

## Install

```
git clone https://github.com/ohernandezdev/local-ai && cd local-ai
./install.sh                         # cargo build --release, links ~/.local/bin/local-ai -> target/release/local-ai,
                                     # creates ~/.config/local-ai/config.toml, renders units
$EDITOR ~/.config/local-ai/config.toml
local-ai help
```

Nothing starts at boot; nothing needs root. After a `git pull`, re-run `./install.sh` (or `cargo build --release`):
the link points at the build in `target/release`.

## What you configure

`config.example.toml` documents every key. In short:

- `[llm]` the command that runs `llama-server` in **router mode** (`--models-preset`), its port, and the preset file.
  `presets/models.ini` is a measured example (Inkling 2 Mini, 256k context, 16 GB). Also the memory guard:
  `memory_max`, `memory_swap_max`, `min_available_gb` (below).
- `[comfy]` the command that runs ComfyUI and its models folder; `[comfy.profiles.NAME]` launch profiles for tests.
- `[firecrawl]` optional self-hosted Firecrawl (Docker Compose).
- `[[pipelines]]` the image/video scripts you use, so `local-ai models` can list them with the exact command.
- `[run]` the watchdog of GPU jobs; `[gpu]` the lock file GPU jobs serialize on.

## Commands

| Command | Does |
|---|---|
| `up / down / restart [svc]` | lifecycle; `svc` = `llm`, `comfy`, `firecrawl`, `gpu` (llm+comfy), `all`. A `llama-server` or ComfyUI started by hand on the service port is stopped too; any other program there makes the command fail (exit 1) unless you pass `--force`. `down`, `down gpu` and `down all` also stop GPU jobs (`run --gpu`) |
| `up comfy [--profile NAME] [-- ARGS...]` | ComfyUI with a launch profile and/or extra ComfyUI arguments (see "Model tests") |
| `restore <file>` | bring llm, comfy (with its launch) and firecrawl back to a saved `status --json`; only managed services are stopped or started |
| `status [--json]` | services, URLs, loaded model, GPU summary |
| `models [--json]` | router presets with size and state, pipelines, model files |
| `load <model>` / `unload [model]` | router model control (waits for the async unload before loading the next) |
| `run [options] [--] <cmd...>` | run a model by hand (a bench, `strata`, `llama-server`, a test's script) in its own systemd scope under the LLM RAM cap, with a watchdog and a line of peaks at the end; exit code is the command's. `--gpu`, `--name`, `--memory-max`, `--memory-swap-max`, `--stats`, `--force`: see "Model tests" |
| `test [svc] [--json]` | end-to-end: a real completion with tok/s, ComfyUI stats, a Firecrawl scrape; exit 1 on failure |
| `gpu [--json]` | VRAM, temperature, power, GPU processes |
| `logs <svc> [-f]` | journal / docker compose logs |
| `monitor` | terminal dashboard (q quits, l toggles the log); `--once`, `--json` snapshot, `--watch` NDJSON events for agents |

Exit codes: 0 ok, 1 failure, 2 bad usage, 3 refused by the memory guard, 130 interrupted (Ctrl-C);
`run` exits with the command's own code.

## Memory guard

A big MoE model keeps most of its experts in system RAM (Qwen4-35B-A3B on Strata: ~29-33 GB of 64). Two of them, or
one started next to a busy desktop, push the machine into swap until the kernel or systemd-oomd kills something, and
that something can be your terminal or IDE. The rule: **one LLM at a time, always inside a RAM cap**.

| Layer | What it does | Default |
|---|---|---|
| Cap | The LLM service and everything it starts (llama.cpp router children, Strata engines) share one cgroup with `MemoryMax`, `MemorySwapMax` and `OOMScoreAdjust=800`; `local-ai run` gives a manual command its own transient scope with the same caps. Past the cap the kernel kills a process **in that cgroup only**. `--force` never lifts it. | `memory_max = "38G"`, `memory_swap_max = "2G"` |
| One LLM | `up llm`, `load` and `run` refuse to start a model while a `llama-server`, `strata`, `strata-host`, `strata-vision`, `basalt` or `basalt-vision` of yours runs outside the service, in any cgroup. `run` also refuses while the service itself has a model loaded. The refusal names each PID, its cgroup or workspace, and the command that stops it. | always on |
| Free RAM | The same commands refuse when `MemAvailable` is below the threshold, showing the numbers and the top three RAM users. | `min_available_gb = 40` (GiB; `0` turns it off) |

`status` and `monitor` show the LLM cgroup's RAM against its cap, each `local-ai run` scope, LLMs running outside
the service, and the RAM available. A cap of `infinity` (or no drop-in) shows as `NO CAP`.

```
local-ai run -- ~/llama.cpp/llama-server -m model.gguf --port 8099   # by hand, capped
local-ai run --force -- ...      # start despite a refusal (warns); the cap still applies
local-ai load my-model --force   # same for the service
```

The service's cap is a drop-in that `install.sh` renders from the config:
`~/.config/systemd/user/local-ai-llm.service.d/memory-guard.conf`. Change the config and re-run `./install.sh`.
`local-ai status` reads the cap in force from the kernel (`memory.max` of the running cgroup) and says when it differs
from the config; `local-ai restart llm` applies a new cap for sure.

**Override or roll back**

- One start despite a refusal: add `--force`.
- Turn the free-RAM check off: `min_available_gb = 0`.
- Lift the cap: `memory_max = "infinity"` and `memory_swap_max = "infinity"`, then `./install.sh`. To drop it right
  away instead: `rm ~/.config/systemd/user/local-ai-llm.service.d/memory-guard.conf && systemctl --user daemon-reload`
  (the next `./install.sh` puts it back from the config).
- A model started without `local-ai run` (a plain shell, an agent's terminal) has no cap and lives in that terminal's
  cgroup: if it exhausts RAM, systemd-oomd may kill the whole terminal or IDE with it. Start models by hand only with
  `local-ai run`.

### The monitor

Reads the router's `/slots` and `/metrics` and follows the journal, so it shows what the model is doing right now
(reading the prompt at N t/s, generating at N t/s), how much of each prompt was served from the prompt cache, the
MoE expert cache size, and a table of recent requests (prompt, cache %, prefill t/s, generated tokens, decode t/s).
`--watch` emits `state`, `llm_model_log`, `llm_request_done`, `comfy_prompt_done` and `heartbeat` events.

## Model tests

Trying a new model used to mean starting it by hand: a venv script or server holding the GPU, or ComfyUI with flags
`up comfy` could not take. Nothing showed in `status`, each test wrote its own RAM watchdog and VRAM sampler, and
the cgroup of whatever terminal started it set the RAM limit (an Orca terminal's 36 GiB scope killed a ComfyUI at
30 GiB). These commands cover what ten such tests did by hand:

```
local-ai status --json > before.json
local-ai run --gpu --name sr --stats sr.json -- .venv/bin/python sr.py --input a.png
local-ai run --comfy --profile lowram --name h3-demo -- python h3_generate.py ...   # a render through ComfyUI
local-ai up comfy --profile lowram -- --input-directory /work/in --output-directory /work/out \
  --extra-model-paths-config /work/extra_model_paths.yaml
local-ai restore before.json
```

**`run --gpu`** makes the command a GPU job. It waits for the `[gpu] lock` file (the `flock` the tests already
use; a script that holds it itself is recognised, and a job whose own script takes it makes local-ai let go instead
of deadlocking, with a warning: an outside script queued on the same lock may then start, so a job should not take
the lock it runs under), stops the LLM and ComfyUI services, then
runs the memory guard, so a ComfyUI holding 23 GB no longer makes it refuse. Its scope has `Conflicts=` on both
units: `up llm` or `up comfy` stops it (their memory guard runs first and counts the job as gone, so a refusal
leaves it running), as they stop each other, and `down`
(gpu/all) stops it too. The scope is stopped when the command ends: a server it left in the background would hold
the GPU with nobody owning it. A command stopped by the watchdog never exits 0.

**The GPU lock holder owns the GPU.** While another session holds the `[gpu] lock` (a GPU job holds it for its whole
run; a test script holds it with `exec 9>LOCK; flock 9`), `up`, `restart`, `restore` and a `load` that has to start
the LLM refuse (exit 1) to change the GPU services, unless what they ask for is already there. `--force`
overrides, and `local-ai down` always stops: it is the human's way back. When the lock is free, anyone may switch.
Without a `[gpu] lock` there are no sessions to tell apart and nothing is refused. A llama-server
or ComfyUI started by hand on a service port may be another test's render: the job refuses (exit 1) instead of
killing it, unless `--force`. `--name NAME` names the scope `local-ai-run-NAME.scope`. A GPU job is marked with
the service ports it shares the GPU with, so another setup (a test config with its own ports) never stops it.
Without a `[gpu] lock` (or when the caller holds it), GPU jobs still queue on an internal lock of this setup
(`$XDG_RUNTIME_DIR/local-ai-gpu-<llm port>-<comfy port>.lock`), so two never run at once. The memory guard runs before
any service is stopped, counting the services about to stop as gone, so a refusal stops nothing. Inside a GPU job, `up llm|comfy` is
refused: it would stop the job itself. A ComfyUI test uses `up comfy --profile` or `run --comfy`
instead of `run --gpu`.

**`run --comfy`** is a GPU job whose engine is the ComfyUI service, for a render script that is only a client of
ComfyUI (an H3 render, a test's workflow): `run --gpu` would stop the ComfyUI it talks to. It waits for the lock like
`--gpu`, stops only the LLM, starts ComfyUI with `--profile NAME` (the same launch does not restart it; without
`--profile` it keeps the launch ComfyUI runs with only when the caller holds the `[gpu] lock`, i.e. set it itself
under that lock, else the default command: a launch left by an earlier job is not this one's), then runs the command.
The memory guard counts a ComfyUI it keeps as in use, and a program that is not ComfyUI on ComfyUI's port makes it
refuse before the LLM is stopped. Its scope
conflicts with the LLM unit only. `status` lists it with `"comfy": true`, ComfyUI's pids in `comfy_pids` and
ComfyUI's VRAM in `vram_mib`; the peaks count ComfyUI's VRAM and RAM; the watchdog stops ComfyUI too, since the
memory is ComfyUI's, and ComfyUI (and its launch) is gone before the lock is released. ComfyUI stays up after the job with its launch (its cache serves the next render); `up llm`,
`restore` or `down` take the GPU back. A test that also needs its own ComfyUI dirs holds the lock across both steps:
`flock LOCK bash -c 'local-ai up comfy --profile lowram -- --input-directory ... && local-ai run --comfy --name t -- python render.py'`.

**A GPU job has a watchdog** (a plain `run` gets it with `--watchdog`; a server left running for hours does not
want one that reacts to the whole system). It stops the command (SIGTERM, then SIGKILL after 10 s) when
MemAvailable drops below `[run] watchdog_min_available_gb` (8) or the system's swap grows by more than
`watchdog_swap_growth_gb` (2) since the start, the rule the tests used; `0` turns either off. A run that starts
below the MemAvailable line (`--force` past the guard) keeps only the swap check. **Every `run`** reports peaks:
at the end it prints the peak VRAM of the card
and of the job's own processes (nvidia-smi every second), the scope's peak RAM (`memory.peak`), the lowest
MemAvailable and the swap growth; `--stats FILE` writes them, the exit code and the watchdog's verdict as JSON.
`--memory-max` / `--memory-swap-max` give one run its own cap.

**`up comfy --profile NAME -- ARGS`** keeps ComfyUI in its unit and overrides only the start command, with a runtime
drop-in (`$XDG_RUNTIME_DIR/systemd/user/<comfy unit>.d/local-ai-launch.conf`) that appends the profile's `args` and
the arguments after `--` to `[comfy] command` (which must accept extra ComfyUI arguments at the end, as both
`python main.py ...` and a wrapper ending in `"$@"` do). A profile can set `memory_max` / `memory_swap_max` for the
unit. `status` lists the unit as managed with `launch` (profile, args, cap); the LLM's `Conflicts=` and anything that
watches the unit (a desktop bar) work as before. A different launch restarts a running ComfyUI; the same one does
nothing. `up comfy` without flags, `down comfy` and a reboot return to the default command (while another session
holds the GPU lock, `up` refuses: see "The GPU lock holder owns the GPU"). `--port` and
`--listen` are refused: local-ai waits on the configured port. Use absolute paths: the unit does not run in your
directory, and an argument that is a relative path there (`raw`, `./out`) is refused. A node pack or weights kept in the test's folder go in an `extra_model_paths.yaml`
(`custom_nodes:` and model folders), so nothing is cloned or linked into the ComfyUI install.

```toml
[comfy.profiles.lowram]          # what the DWD UltraFrame tests needed for repeated H3 renders
args = ["--disable-pinned-memory", "--cache-ram", "18", "24"]
# memory_max = "48G"             # optional cap for the unit while this profile runs
```

**`status`** shows the GPU lock (`gpu_lock`: held, holders) and each run scope with its name, whether it owns the
GPU, its PIDs, VRAM and elapsed time. **`restore FILE`** puts llm, comfy (with the launch it had) and firecrawl back
as a saved `status --json` had them, with the model the LLM had loaded (or none); it only stops or starts services
local-ai manages and says so for the rest. While the GPU is someone else's (another session holds the GPU lock, a
GPU job runs, or a ComfyUI or llama-server started by hand that the saved state did not have holds a port) it
leaves llm and comfy as they are, says why and exits 1: run it again later (`--force` overrides).

## For agents

`skills/local-ai/SKILL.md` is an Agent Skill (Claude Code: `~/.claude/skills/`, pi: `~/.agents/skills/`). It tells the
agent that the GPU has one owner, to check `status --json` before switching, to restore the previous state, and to
start any model by hand only through `local-ai run`.

## Benchmarks behind the preset

`local-ai-bench` (`bench/main.rs`) measures through the real API, its `llama-server` running under `local-ai run`:
short decode, 85k-token prefill + decode, a 213k-token needle test.
Results for Inkling 2 Mini on an RTX 5080 16 GB + Ryzen 7 9800X3D + 64 GB RAM are in `docs/RESULTS.md`. Headline:
**~93 tok/s decode on a short prompt with the 256k context loaded** (~69 tok/s at 85k tokens of depth), ~1600 tok/s
prefill, needle retrieved at 213k tokens. Mainline llama.cpp
managed 61.5 tok/s at 32k on the same box; the Unsloth build's banded flash attention for Inkling is what makes
256k fit.

`docs/QWEN4-STRATA.md`: Qwen4-35B-A3B (and an abliterated build) on Strata 0.2.29 with the DFlash2 drafter on the same
PC, ~1.5x the decode speed of Strata 0.2.28 + MTP (about 250 and 237 tok/s against 167 and 151, measured back to back).
It also covers serving a third build, sergiogmn's Qwen4-35B-A3B-Cyber, after converting its GGUF with Strata's own tools.

`docs/BASALT.md`: the same model on [Basalt](https://github.com/jesdga95/basalt) 0.7.1 with its NVFP4 pack, against
production Strata: +8 to +13% decode at temperature 1.0, 2.3x prefill, ~8 GB less RAM. An abliterated Basalt pack
measured the same as the official one (0 refusals of 18, GSM8K 48/50), and on this PC it is now the default model. It runs on
Basalt 0.11.0 with Unbound v2.0 since 2026-12-23: +16 to +18% decode over 0.8.0 with v1.2. Strata and llama.cpp were
removed from this PC that day; the CLI still supports both.

## Tests

```
cargo test --release                        # everything below except the real-service run
cargo clippy --all-targets -- -D warnings && cargo fmt --check
cargo test --release --test e2e_real -- --ignored --nocapture   # by hand: drives the real services (see below)
```

Run it with no LLM loaded (`local-ai unload`): the memory guard sees a real engine and refuses the test jobs.

- Unit tests: output formats, the monitor's parser on real llama.cpp journal lines, its rendering, HTTP error wording.
- `tests/cli.rs`: the binary against a temporary config: usage errors, presets, a fake `nvidia-smi` on `PATH`, which
  process on a service port may be stopped, and `down`/`up`/`status` against real processes listening on a test port.
- `tests/memguard.rs`: the memory guard on the real mechanisms with a systemd user manager. A memory hog is
  OOM-killed inside its `local-ai run` scope while the shell that started it survives; a process named `llama-server`
  triggers the duplicate refusal; a threshold above the real free RAM triggers the RAM refusal; the bench starts its
  server inside a capped scope; `install.sh` renders the drop-in in a throwaway `$HOME`. Test-only unit names, their own
  `$LOCAL_AI_CONFIG`; they never load a model or touch the real service. The helper processes are the test binary itself.
- `tests/launch.rs`: model-test launches on systemd with test-only units under `$XDG_RUNTIME_DIR`: a profile and
  arguments reach the ComfyUI unit and its cgroup cap, `status` shows them, `up comfy`/`down comfy` restore the
  default, the LLM still stops it; `run --gpu` stops the services, holds the lock, shows in `status`, is stopped by
  `up` and `down`, waits for a lock held elsewhere and not for one its caller holds, leaves an unmanaged ComfyUI
  alone; `--stats`, per-run caps, the watchdog and `restore`.
- `tests/snapshots.rs`: 206 cases (every no-service command on fixture configs, with and without `nvidia-smi`, bad
  configs, and the service commands against a fake router and ComfyUI: redirects, malformed data, `2>&1` ordering, a
  closed pipe). Exit code, stdout, stderr and the HTTP requests are compared with `tests/snapshots/`. They are the
  outputs the original Python CLI gave (checked case by case before it was removed); `UPDATE_SNAPSHOTS=1` rewrites them.
- `tests/e2e_real.rs` (ignored by default): records `status`, loads a model, a real completion with tok/s, the
  monitor's `llm_request_done`, the switch to ComfyUI, `down`, then puts the services back the way it found them.

## License

MIT
