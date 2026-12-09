#!/bin/bash
# bench_ollama.sh REP : one replicate of Ollama under `local-ai run --force` (38G cap): fresh server, load, speed (RUNS x
# short/code/long + ~20k prefill), the 579-line edit prompt (RUNS), optional GSM8K sanity (Q=1, NG items), then stop.
# Same prompts and sampling as ../basalt-0701 (speed_bench.py there; this copy also counts Ollama's `reasoning` deltas).
B=/home/omar/tools/llama.cpp/bench/engines-3way; cd $B; R=$1; RUNS=${RUNS:-3}; M=qwen4-ud-iq4xs; N=ollama-262k
pkill -f '[t]ools/ollama/0.40.21'; sleep 2
setsid local-ai run --force -- ./serve_ollama.sh $B/logs/server-$N-r$R.log > logs/run-$N-r$R.out 2>&1 &
./memsample.sh $B/logs/mem-$N-r$R.log & MP=$!
until curl -sf 127.0.0.1:11434/api/version >/dev/null; do sleep 1; done
t0=$(date +%s)
curl -s 127.0.0.1:11434/v1/chat/completions -H 'Content-Type: application/json' -d "{\"model\":\"$M\",\"messages\":[{\"role\":\"user\",\"content\":\"hi\"}],\"max_tokens\":64,\"reasoning_effort\":\"low\"}" | cut -c1-200; echo
echo "$N r$R loaded+warm in $(( $(date +%s) - t0 ))s"
OLLAMA_HOST=127.0.0.1:11434 $HOME/tools/ollama/0.40.21/bin/ollama ps | tee logs/ps-$N-r$R.txt
X='{"reasoning_effort":"high"}'
python3 speed_bench.py --url http://127.0.0.1:11434 --model $M --config $N@r$R --temp 1.0 --runs $RUNS --out speed.jsonl --extra "$X" | cut -c1-200
EDIT=only python3 speed_bench.py --url http://127.0.0.1:11434 --model $M --config $N@redit$R --temp 1.0 --runs $RUNS --out speed.jsonl --no-prefill --extra "$X" | cut -c1-200
if [ "$Q" = 1 ]; then URL=http://127.0.0.1:11434 NG=${NG:-10} NH=0 EFFORT=high /home/omar/tools/llama.cpp/bench/q4bench/.venv/bin/python run_q.py $M quality-$N.jsonl > logs/quality-$N.out 2>&1; tail -1 logs/quality-$N.out; fi
pkill -f '[t]ools/ollama/0.40.21'; for i in $(seq 1 30); do pgrep -f '[t]ools/ollama/0.40.21' >/dev/null || break; sleep 1; done
sleep 3; kill $MP
pgrep -f '[t]ools/ollama/0.40.21' >/dev/null && echo "WARNING: Ollama still running" || echo "$N r$R stopped clean"
