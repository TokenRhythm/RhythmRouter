# RhythmRouter benchmark

A local, deterministic benchmark for the two things RhythmRouter adds to every
request:

1. **Gateway overhead** — how many milliseconds the gateway adds on top of the
   upstream round trip.
2. **Routing decisions** — which intent / tier / thinking mode the semantic
   router picks for a fixed set of typical coding-agent prompts, and what that
   implies for cost against an "always flagship" baseline.

The latest results are in [`docs/benchmark.md`](../docs/benchmark.md).

## How it works

- `mock_upstream.py` is a minimal OpenAI-compatible server that sleeps a fixed
  `--delay-ms` (default 200 ms) and returns deterministic usage. Because the
  upstream delay is constant, any difference between direct and routed requests
  is the gateway's own cost.
- `run_bench.py` starts the mock upstream and a private RhythmRouter instance
  (throw-away data directory under `target/bench-data`, gateway on `:3451`,
  mock on `:3452`), seeds four plans auto-assigned to `C0`–`C3`, then:
  - sends 40 interleaved direct / gateway requests after 5 warm-up requests per
    side, non-streaming, HTTP/1.1 keep-alive, and reports median / p95 / min / max;
  - sends each prompt of a fixed 20-prompt set to `POST /api/routing/playground`
    and records the verdict (intent, raw → final tier, thinking mode, engine,
    router latency);
  - computes an illustrative USD-per-request index from the list prices embedded
    in `src/pricing.rs`, assuming 2,000 input + 500 output tokens, no cache hits,
    compared with routing everything to the C3 flagship.

It never reads or writes `~/.rhythm-router` and never connects to an
already-running instance.

## Run it

```bash
# build a release binary first
cargo build --release

# then (Windows: target/release/rhythm.exe)
python bench/run_bench.py --bin target/release/rhythm.exe
python bench/run_bench.py --bin target/release/rhythm --out docs/benchmark.md
```

Options: `--requests`, `--warmup`, `--delay-ms`, `--port`, `--mock-port`,
`--data-dir`, `--json <file>` (raw results).

## What it does not measure

- **Routing accuracy.** The prompt set is a demo set, not labeled ground truth;
  whether C1 vs. C2 is "right" for a given prompt is a judgement call. Treat the
  table as a description of behavior, not a score.
- **Upstream / network latency.** Only the local mock is used.
- **Streaming TTFT or throughput under concurrency.** Requests are sequential
  and non-streaming by design, to isolate per-request gateway cost.
- **Cache-aware savings.** The cost index assumes no prompt-cache hits.

Numbers depend on your machine (the router runs on-device ONNX inference on the
CPU), so run it yourself before quoting them.
