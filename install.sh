#!/usr/bin/env bash
# Install local-ai for the current user: CLI link, config, systemd --user units. Idempotent, no sudo.
set -euo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
BIN="${LOCAL_AI_BIN:-$HOME/.local/bin}"
CONF_DIR="$HOME/.config/local-ai"
UNIT_DIR="${LOCAL_AI_UNIT_DIR:-$HOME/.config/systemd/user}"

command -v cargo >/dev/null || { echo "local-ai is built with Rust: install a toolchain (https://rustup.rs) and re-run"; exit 1; }
cargo build --release --manifest-path "$HERE/Cargo.toml"
LOCAL_AI="$HERE/target/release/local-ai"

mkdir -p "$BIN" "$CONF_DIR" "$UNIT_DIR"
ln -sf "$LOCAL_AI" "$BIN/local-ai"
[ -f "$CONF_DIR/config.toml" ] || { cp "$HERE/config.example.toml" "$CONF_DIR/config.toml"; echo "created $CONF_DIR/config.toml — edit it"; }

# Read the unit names and commands from the config (with ~ expanded) and render the unit templates.
read_cfg() { "$LOCAL_AI" __read-config "$CONF_DIR/config.toml" "$1" "$2" "$3"; }
LLM_UNIT=$(read_cfg llm unit local-ai-llm.service)
COMFY_UNIT=$(read_cfg comfy unit local-ai-comfy.service)
LLM_COMMAND=$(read_cfg llm command "$HOME/llm/llm-server")
COMFY_COMMAND=$(read_cfg comfy command "$HOME/ComfyUI/.venv/bin/python $HOME/ComfyUI/main.py --listen 127.0.0.1 --port 8188")
LLM_COMMAND=${LLM_COMMAND//\~/$HOME}; COMFY_COMMAND=${COMFY_COMMAND//\~/$HOME}
# systemd reads size suffixes in uppercase only: "38g" would be dropped and leave the LLM with no cap
size() { if [[ "${1,,}" == infinity ]]; then echo infinity; else echo "${1^^}"; fi; }
MEMORY_MAX=$(size "$(read_cfg llm memory_max 38G)")
MEMORY_SWAP_MAX=$(size "$(read_cfg llm memory_swap_max 2G)")
for v in "$MEMORY_MAX" "$MEMORY_SWAP_MAX"; do
  [[ "$v" =~ ^([0-9]+(\.[0-9]+)?[KMGTkmgt]?|infinity)$ ]] \
    || { echo "[llm] memory_max / memory_swap_max: '$v' is not a systemd size (38G, 512M, 0, infinity)"; exit 1; }
done

render() { sed -e "s|@LLM_UNIT@|$LLM_UNIT|g" -e "s|@COMFY_UNIT@|$COMFY_UNIT|g" \
               -e "s|@LLM_COMMAND@|$LLM_COMMAND|g" -e "s|@COMFY_COMMAND@|$COMFY_COMMAND|g" "$1" > "$2"; }
render "$HERE/systemd/local-ai-llm.service.in" "$UNIT_DIR/$LLM_UNIT"
render "$HERE/systemd/local-ai-comfy.service.in" "$UNIT_DIR/$COMFY_UNIT"
# The LLM's RAM cap: a drop-in, so it applies whatever command the unit runs (and every child it starts).
mkdir -p "$UNIT_DIR/$LLM_UNIT.d"
sed -e "s|@MEMORY_MAX@|$MEMORY_MAX|g" -e "s|@MEMORY_SWAP_MAX@|$MEMORY_SWAP_MAX|g" \
  "$HERE/systemd/memory-guard.conf.in" > "$UNIT_DIR/$LLM_UNIT.d/memory-guard.conf"
[ -n "${LOCAL_AI_SKIP_RELOAD:-}" ] || systemctl --user daemon-reload

case ":$PATH:" in *":$BIN:"*) ;; *) echo "add $BIN to your PATH";; esac
echo "installed: $BIN/local-ai, units $LLM_UNIT and $COMFY_UNIT (not enabled at boot). Try: local-ai help"
echo "LLM RAM cap: MemoryMax=$MEMORY_MAX MemorySwapMax=$MEMORY_SWAP_MAX ($UNIT_DIR/$LLM_UNIT.d/memory-guard.conf);" \
     "a running LLM service gets it now, see: local-ai status"
