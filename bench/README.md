# bench

`local-ai-bench` (`bench/main.rs`) starts its own `llama-server` on port 8099 with the flags you pass and measures, through the real HTTP API:

| test | what | why |
|---|---|---|
| `short` | 512 generated tokens from a short prompt | decode speed at depth ~0 |
| `deep` | ~85k-token prompt, 256 generated tokens | prefill speed and decode at depth |
| `needle` | ~213k-token prompt with one hidden fact; checks the answer | long context actually works |

```
cargo build --release   # builds local-ai and local-ai-bench
target/release/local-ai-bench --bin ~/llama.cpp --model model.gguf --label my-run --tests short,deep -- \
  -c 262144 -fa on -ctk q8_0 -ctv q8_0 --load-mode none --moe-cache-mib auto
```

`llama-server` runs through `local-ai run`: its own systemd scope under the LLM RAM cap ([llm] memory_max), and it
refuses to start while another LLM runs or RAM is short (`--force` overrides the refusal, never the cap). That is the
repo's binary, `target/release/local-ai`: build it first with `./install.sh` or `cargo build --release`
(`$LOCAL_AI_BIN` may name another build).
`--libs DIR` adds a directory to `LD_LIBRARY_PATH` (a CUDA runtime, for example). One JSON line per run on stdout,
server log in `bench/logs/<label>.log`. Prompt caching is disabled per request so tests don't reuse each other.
Run-to-run noise on our box was 1-3%: repeat each config 3+ times and compare medians, change one flag at a time,
and check quality separately (perplexity or KLD) before trusting a faster quant.
