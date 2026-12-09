#!/bin/sh
# serve_ollama.sh LOG : Ollama 0.40.21 on 127.0.0.1:11434, settings matched to the Basalt/Strata run where Ollama allows
export OLLAMA_MODELS=$HOME/models/ollama OLLAMA_HOST=127.0.0.1:11434 OLLAMA_FLASH_ATTENTION=1 OLLAMA_KV_CACHE_TYPE=q8_0 \
  OLLAMA_CONTEXT_LENGTH=${CTX:-262144} OLLAMA_NUM_PARALLEL=1 OLLAMA_MAX_LOADED_MODELS=1 OLLAMA_KEEP_ALIVE=-1 OLLAMA_NOPRUNE=1
exec $HOME/tools/ollama/0.40.21/bin/ollama serve > "$1" 2>&1
