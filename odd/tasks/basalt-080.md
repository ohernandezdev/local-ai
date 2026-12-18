# Basalt 0.7.2 -> 0.8.0 for the default LLM

## Goal
Run the default route (`qwen4-35b-a3b-abliterated`, Unbound v1.2 pack) on Basalt 0.8.0 (released 2026-12-15).

## Scope
Omar (2026-12-18): adopt 0.8.0 without an A/B ("no gastes tokens probando a fondo"). Download + verify, `basalt doctor`,
`--gpu-plan` with the current flags, switch llm-dispatch (machine-specific, not in this repo) with dated backups, one
smoke test through `local-ai run --gpu`, short docs, restore the LLM state found (service off, :8080 held by an
unrelated process, ComfyUI up with profile h3). 0.7.2 stays on disk.

## Tasks
1. [x] Archive + release.json + minisig in ~/tools/basalt/dl; sha256 and size = manifest; signature verified.
2. [x] Unpack to ~/tools/basalt/basalt-v0.8.0-linux-x64; `uv sync --locked --no-config`; `basalt doctor` clean.
3. [x] `--gpu-plan` on the Unbound and stock packs with `--kv int8 --max-context 524288`: starts. No flag refused.
4. [x] llm-dispatch: BASALT_DIR -> 0.8.0, LD_LIBRARY_PATH dropped. Backups: llm-dispatch.bak-basalt072-20261218,
   config.toml.bak-20261218-basalt080 (config unchanged), skill SKILL.md.bak-20261218-basalt080. Rollback script
   ~/tools/bin/llm-rollback-basalt-080.
5. [x] Smoke under the GPU lock: ready 13 s, right answer, RSS 22.8 GB, VRAM 15.2 GB, clean stop.
6. [x] `local-ai restore` of the saved status: ComfyUI back on profile h3, LLM left off.
7. [x] docs/BASALT.md "Basalt 0.8.0"; installed local-ai skill updated.

## Evidence
docs/BASALT.md "Basalt 0.8.0 (2026-12-18)".

## Next step
None. Not measured: speed and quality against 0.7.2 (skipped by decision).
