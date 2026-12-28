#!/usr/bin/env python3
"""RhythmRouter public benchmark harness.

Everything is local and deterministic: the upstream is a mock OpenAI-compatible
server with a fixed delay, so any difference between "direct" and "through the
gateway" is what RhythmRouter itself adds.

What it measures
----------------
1. Gateway overhead (ms): the same chat completion sent directly to the mock
   upstream vs. through RhythmRouter (model "rhythm/auto"), interleaved.
2. Routing decisions: for a fixed set of typical coding-agent prompts, the
   intent / tier / thinking mode RhythmRouter picks (POST /api/routing/playground).
3. Illustrative cost index: USD per request for the chosen tiers against an
   "always flagship (C3)" baseline, using a stated token assumption and the
   list prices embedded in src/pricing.rs.

Usage
-----
    python bench/run_bench.py --bin target/release/rhythm.exe
    python bench/run_bench.py --bin target/release/rhythm --out docs/benchmark.md

The script starts its own gateway on a private port with a throw-away data
directory; it never touches ~/.rhythm-router or an already-running instance.
"""

from __future__ import annotations

import argparse
import datetime
import http.client
import json
import os
import platform
import shutil
import statistics
import subprocess
import sys
import tempfile
import threading
import time
import urllib.error
import urllib.request
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import mock_upstream  # noqa: E402

# ---------------------------------------------------------------------------
# Pool under test: four plans auto-assigned to C0..C3 by ascending weight.
# Model IDs are chosen so src/pricing.rs resolves their published list prices.
# ---------------------------------------------------------------------------
POOL = [
    ("bench-c0", "glm-4.7-flash", 0.09),
    ("bench-c1", "deepseek-v4-pro", 0.30),
    ("bench-c2", "claude-haiku-4-5", 0.60),
    ("bench-c3", "claude-opus-5", 1.00),
]

# Mirrors lookup_model_price() in src/pricing.rs (USD per 1M tokens: input, output).
PRICES = {
    "C0": ("glm-4.7-flash", 0.09, 0.30),
    "C1": ("deepseek-v4-pro", 0.50, 2.00),
    "C2": ("claude-haiku-4-5", 1.00, 5.00),
    "C3": ("claude-opus-5", 5.00, 25.00),
}
ASSUMED_INPUT_TOKENS = 2000
ASSUMED_OUTPUT_TOKENS = 500

# Typical coding-agent prompts. "scenario" describes the situation; it is not
# a claimed ground-truth label.
PROMPTS = [
    ("trivial edit", None, "fix typo in README: 'recieve' -> 'receive'"),
    ("trivial edit", None, "rename the variable `x` to `count` in this function"),
    ("trivial edit", None, "ok"),
    ("simple question", None, "What does `git stash pop` do?"),
    ("simple question", None, "Write a one-line shell command to count lines in all .rs files"),
    ("simple question", None, "Explain the difference between `let` and `const` in TypeScript in two sentences"),
    ("moderate coding", None, "Write a Python function that retries an HTTP request with exponential backoff and jitter"),
    ("moderate coding", None, "Add a pytest unit test for this function, covering the empty-input edge case"),
    ("moderate coding", None, "Refactor this React component to extract data fetching into a custom hook"),
    ("moderate coding", None, "Write a SQL query that finds the top 5 customers by total order value in the last 90 days"),
    ("architecture design", None, "Design a distributed rate limiter that supports multi-tenant sliding windows and token buckets, Redis cluster failover, and a canary rollout plan. Give the architecture, data structures and key code."),
    ("architecture design", None, "Profile and fix the memory leak in our async worker pool. It processes 10k jobs/min with tokio and RSS grows ~200MB per hour under load."),
    ("architecture design", None, "Plan a zero-downtime migration from a single Postgres instance to a sharded cluster with dual writes, backfill, and rollback strategy."),
    ("architecture design", None, "Review this 300-line Rust module for concurrency bugs and unsafe aliasing; propose a safer ownership design."),
    ("rework after failure", "C1", "That's still wrong - the tests fail with a borrow checker error."),
    ("rework after failure", "C1", "It doesn't work. Same error as before."),
    ("rework after failure", "C1", "不对，改错了，刚才的代码还是报错"),
    ("follow-up", "C1", "yes, go ahead"),
    ("follow-up", "C1", "继续"),
    ("follow-up", "C1", "Now add error handling to it"),
]

HISTORY_USER = ["Write a Python function that retries an HTTP request with exponential backoff"]
PREVIOUS_ANSWER = "Here is a retry helper using urllib3 with exponential backoff."


# ---------------------------------------------------------------------------
# Small HTTP helpers
# ---------------------------------------------------------------------------
def http_json(method: str, url: str, payload: dict | None = None, timeout: float = 60.0):
    data = json.dumps(payload).encode("utf-8") if payload is not None else None
    req = urllib.request.Request(
        url, data=data, headers={"Content-Type": "application/json"}, method=method
    )
    try:
        with urllib.request.urlopen(req, timeout=timeout) as resp:
            return resp.status, json.loads(resp.read().decode("utf-8") or "{}")
    except urllib.error.HTTPError as e:
        body = e.read().decode("utf-8", "replace")
        try:
            return e.code, json.loads(body)
        except Exception:
            return e.code, {"raw": body}


class KeepAlive:
    """One persistent HTTP/1.1 connection so TCP setup is not part of the timing."""

    def __init__(self, host: str, port: int):
        self.host = host
        self.port = port
        self.conn: http.client.HTTPConnection | None = None

    def post(self, path: str, body: dict, timeout: float = 120.0) -> float:
        data = json.dumps(body).encode("utf-8")
        headers = {"Content-Type": "application/json", "Content-Length": str(len(data))}
        last_err: Exception | None = None
        for attempt in range(2):
            try:
                if self.conn is None:
                    self.conn = http.client.HTTPConnection(self.host, self.port, timeout=timeout)
                t0 = time.perf_counter()
                self.conn.request("POST", path, body=data, headers=headers)
                resp = self.conn.getresponse()
                payload = resp.read()
                dt_ms = (time.perf_counter() - t0) * 1000.0
                if resp.status != 200:
                    raise RuntimeError(
                        f"POST {path} -> HTTP {resp.status}: {payload[:300]!r}"
                    )
                return dt_ms
            except (http.client.HTTPException, ConnectionError, OSError) as e:
                last_err = e
                try:
                    if self.conn is not None:
                        self.conn.close()
                except Exception:
                    pass
                self.conn = None
                if attempt == 1:
                    raise
        raise RuntimeError(f"unreachable: {last_err}")

    def close(self) -> None:
        if self.conn is not None:
            try:
                self.conn.close()
            except Exception:
                pass
            self.conn = None


def wait_for_health(base: str, timeout_s: float = 90.0) -> None:
    deadline = time.time() + timeout_s
    while time.time() < deadline:
        try:
            status, _ = http_json("GET", base + "/health", timeout=3.0)
            if status == 200:
                return
        except Exception:
            pass
        time.sleep(0.3)
    raise RuntimeError(f"gateway did not become healthy within {timeout_s}s")


# ---------------------------------------------------------------------------
# Benchmark steps
# ---------------------------------------------------------------------------
def seed_plans(base: str, mock_port: int) -> dict:
    plans = []
    for order, (pid, model, weight) in enumerate(POOL):
        plans.append(
            {
                "id": pid,
                "name": f"Bench {pid[-2:].upper()} ({model})",
                "vendor": "Bench",
                "protocol": "openai_chat",
                "base_url": f"http://127.0.0.1:{mock_port}/v1",
                "api_key": "sk-bench",
                "model_id": model,
                "kind": "token_plan",
                "weight": weight,
                "cache_ttl_sec": 3600,
                "enabled": True,
                "sort_order": order,
                "limits": {"context_window": 128000, "max_output_tokens": 8192},
            }
        )
    status, body = http_json(
        "POST",
        base + "/api/plans/batch",
        {
            "plans": plans,
            "remove_ids": [],
            "sync_endpoint_credentials": False,
            "auto_assign_tiers": True,
        },
    )
    if status != 200:
        raise RuntimeError(f"seed plans failed: HTTP {status} {body}")

    status, cfg = http_json("GET", base + "/api/routing/config")
    if status != 200:
        raise RuntimeError(f"get routing config failed: HTTP {status} {cfg}")
    cfg["active_mode"] = "smart"
    cfg["shadow_mode"] = False
    status, saved = http_json("PUT", base + "/api/routing/config", cfg)
    if status != 200:
        raise RuntimeError(f"set routing config failed: HTTP {status} {saved}")
    return cfg


def measure_overhead(base: str, port: int, mock_port: int, n: int, warmup: int) -> dict:
    gw = KeepAlive("127.0.0.1", port)
    direct = KeepAlive("127.0.0.1", mock_port)
    prompt = "fix typo in README: 'recieve' -> 'receive'"
    gw_body = {
        "model": "rhythm/auto",
        "messages": [{"role": "user", "content": prompt}],
        "max_tokens": 32,
    }
    direct_body = {
        "model": "mock-c0",
        "messages": [{"role": "user", "content": prompt}],
        "max_tokens": 32,
    }
    try:
        for _ in range(warmup):
            direct.post("/v1/chat/completions", direct_body)
            gw.post("/v1/chat/completions", gw_body)

        direct_ms: list[float] = []
        gateway_ms: list[float] = []
        for _ in range(n):
            direct_ms.append(direct.post("/v1/chat/completions", direct_body))
            gateway_ms.append(gw.post("/v1/chat/completions", gw_body))
    finally:
        gw.close()
        direct.close()

    added = [g - d for g, d in zip(gateway_ms, direct_ms)]

    def stats(xs: list[float]) -> dict:
        s = sorted(xs)
        p95 = s[min(len(s) - 1, int(round(0.95 * (len(s) - 1))))]
        return {
            "median": statistics.median(xs),
            "p95": p95,
            "min": s[0],
            "max": s[-1],
            "mean": statistics.fmean(xs),
        }

    return {
        "n": n,
        "direct": stats(direct_ms),
        "gateway": stats(gateway_ms),
        "added": stats(added),
    }


def run_playground(base: str) -> list[dict]:
    rows = []
    for scenario, prev_tier, prompt in PROMPTS:
        payload: dict = {"query": prompt}
        if prev_tier:
            payload["prev_tier"] = prev_tier
            payload["history_user"] = HISTORY_USER
            payload["previous_answer"] = PREVIOUS_ANSWER
        status, body = http_json("POST", base + "/api/routing/playground", payload)
        if status != 200:
            raise RuntimeError(f"playground failed: HTTP {status} {body}")
        v = body.get("verdict") or {}
        rows.append(
            {
                "scenario": scenario,
                "prompt": prompt,
                "intent": v.get("intent", "?"),
                "raw_tier": v.get("raw_tier", "?"),
                "final_tier": v.get("final_tier", "?"),
                "thinking": v.get("thinking_mode", "?"),
                "engine": v.get("engine", "?"),
                "confidence": v.get("confidence"),
                "latency_ms": v.get("latency_ms"),
                "reason": v.get("reason", ""),
            }
        )
    return rows


def cost_per_request(tier: str) -> float:
    _, inp, out = PRICES[tier]
    return (inp * ASSUMED_INPUT_TOKENS + out * ASSUMED_OUTPUT_TOKENS) / 1_000_000.0


def cost_index(rows: list[dict]) -> dict:
    chosen = sum(cost_per_request(r["final_tier"]) for r in rows if r["final_tier"] in PRICES)
    baseline = sum(cost_per_request("C3") for _ in rows)
    tier_counts = {t: sum(1 for r in rows if r["final_tier"] == t) for t in PRICES}
    return {
        "chosen_usd": chosen,
        "baseline_usd": baseline,
        "savings_pct": (1.0 - chosen / baseline) * 100.0 if baseline else 0.0,
        "tier_counts": tier_counts,
    }


# ---------------------------------------------------------------------------
# Report
# ---------------------------------------------------------------------------
def fmt_ms(v: float) -> str:
    return f"{v:.1f}"


def render_markdown(meta: dict, overhead: dict, rows: list[dict], index: dict) -> str:
    out: list[str] = []
    out.append("# RhythmRouter benchmark")
    out.append("")
    out.append(
        f"_Generated by `bench/run_bench.py` on {meta['date']} — "
        f"{meta['os']}, Python {meta['python']}, binary `{meta['bin']}`._"
    )
    out.append("")
    out.append("## Setup")
    out.append("")
    out.append(
        f"- **Upstream**: local mock OpenAI-compatible server (`bench/mock_upstream.py`) "
        f"with a fixed **{meta['delay_ms']:.0f} ms** delay per chat completion, "
        f"128 prompt / 32 completion tokens."
    )
    out.append(
        "- **Pool**: 4 plans auto-assigned to tiers by ascending weight — "
        + ", ".join(f"C{i} `{m}`" for i, (_, m, _) in enumerate(POOL))
        + "."
    )
    out.append(
        f"- **Overhead run**: {overhead['n']} interleaved direct/gateway requests after "
        f"{meta['warmup']} warm-up requests per side, non-streaming, HTTP/1.1 keep-alive."
    )
    out.append(
        "- **Routing run**: each prompt is sent to `POST /api/routing/playground` as an "
        "independent first turn (rework / follow-up prompts carry `prev_tier` = C1 and a "
        "one-message history)."
    )
    out.append("")
    out.append("## 1. Gateway overhead")
    out.append("")
    out.append("| Path | median (ms) | p95 (ms) | min | max |")
    out.append("| --- | ---: | ---: | ---: | ---: |")
    for label, key in (
        ("Direct to upstream", "direct"),
        ("Through RhythmRouter (`rhythm/auto`)", "gateway"),
        ("Added by RhythmRouter", "added"),
    ):
        s = overhead[key]
        out.append(
            f"| {label} | {fmt_ms(s['median'])} | {fmt_ms(s['p95'])} | "
            f"{fmt_ms(s['min'])} | {fmt_ms(s['max'])} |"
        )
    out.append("")
    out.append("## 2. Routing decisions")
    out.append("")
    out.append("| # | Scenario | Prompt | Intent | Tier | Thinking | Engine | Router ms |")
    out.append("| ---: | --- | --- | --- | --- | --- | --- | ---: |")
    for i, r in enumerate(rows, 1):
        prompt = r["prompt"].replace("|", "\\|")
        if len(prompt) > 72:
            prompt = prompt[:69].rstrip() + "…"
        tier = r["final_tier"]
        if r["raw_tier"] != r["final_tier"]:
            tier = f"{r['raw_tier']} → {r['final_tier']}"
        lat = r["latency_ms"]
        lat_s = f"{lat:.2f}" if isinstance(lat, (int, float)) else "?"
        out.append(
            f"| {i} | {r['scenario']} | {prompt} | {r['intent']} | {tier} | "
            f"{r['thinking']} | {r['engine']} | {lat_s} |"
        )
    out.append("")
    out.append("## 3. Illustrative cost index")
    out.append("")
    out.append(
        f"Assumption: every request uses {ASSUMED_INPUT_TOKENS:,} input + "
        f"{ASSUMED_OUTPUT_TOKENS:,} output tokens with no cache hits, priced at the "
        "list prices embedded in `src/pricing.rs`."
    )
    out.append("")
    out.append("| Tier | Model | $/request | Requests routed |")
    out.append("| --- | --- | ---: | ---: |")
    for tier, (model, _, _) in PRICES.items():
        out.append(
            f"| {tier} | `{model}` | ${cost_per_request(tier):.5f} | "
            f"{index['tier_counts'][tier]} |"
        )
    out.append("")
    out.append(
        f"- Total for this prompt set: **${index['chosen_usd']:.5f}** vs. "
        f"**${index['baseline_usd']:.5f}** if every request went to the C3 flagship — "
        f"**{index['savings_pct']:.1f}% lower**."
    )
    out.append("")
    out.append("> Caveat: the prompt set is a fixed demo set, not a labeled accuracy benchmark; "
               "routing quality depends on your own pool and prompts. Reproduce with "
               "`python bench/run_bench.py`.")
    out.append("")
    return "\n".join(out)


# ---------------------------------------------------------------------------
def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    default_bin = "target/release/rhythm.exe" if os.name == "nt" else "target/release/rhythm"
    parser.add_argument("--bin", default=default_bin, help="path to the rhythm binary")
    parser.add_argument("--port", type=int, default=3451, help="gateway port")
    parser.add_argument("--mock-port", type=int, default=3452, help="mock upstream port")
    parser.add_argument("--requests", type=int, default=40, help="measured requests per side")
    parser.add_argument("--warmup", type=int, default=5)
    parser.add_argument("--delay-ms", type=float, default=200.0, help="mock upstream delay")
    parser.add_argument("--data-dir", default=None, help="gateway data dir (default: temp dir)")
    parser.add_argument("--out", default=None, help="write the Markdown report to this path")
    parser.add_argument("--json", default=None, help="also write raw results JSON here")
    args = parser.parse_args()

    bin_path = Path(args.bin)
    if not bin_path.exists():
        print(f"error: binary not found: {bin_path}", file=sys.stderr)
        return 2

    if args.data_dir:
        data_dir = Path(args.data_dir)
        if data_dir.exists():
            shutil.rmtree(data_dir, ignore_errors=True)
    else:
        # Keep the default under target/ (gitignored): on some Windows setups the
        # system temp directory is not writable, which redb reports as os error 5.
        data_dir = Path(__file__).resolve().parent.parent / "target" / "bench-data"
        shutil.rmtree(data_dir, ignore_errors=True)
    data_dir.mkdir(parents=True, exist_ok=True)
    log_path = data_dir / "gateway.log"
    base = f"http://127.0.0.1:{args.port}"

    mock = mock_upstream.serve(args.mock_port, args.delay_ms)
    mock_thread = threading.Thread(target=mock.serve_forever, daemon=True)
    mock_thread.start()

    env = os.environ.copy()
    env["RHYTHM_DATA_DIR"] = str(data_dir)
    env.setdefault("RUST_LOG", "warn")
    log_file = open(log_path, "w", encoding="utf-8")
    proc = subprocess.Popen(
        [str(bin_path), "serve", "--addr", f"127.0.0.1:{args.port}", "--no-open"],
        env=env,
        stdout=log_file,
        stderr=subprocess.STDOUT,
    )
    try:
        wait_for_health(base)
        seed_plans(base, args.mock_port)
        overhead = measure_overhead(base, args.port, args.mock_port, args.requests, args.warmup)
        rows = run_playground(base)
    finally:
        proc.terminate()
        try:
            proc.wait(timeout=10)
        except subprocess.TimeoutExpired:
            proc.kill()
        log_file.close()
        mock.shutdown()
        mock.server_close()

    index = cost_index(rows)
    meta = {
        "date": datetime.date.today().isoformat(),
        "os": f"{platform.system()} {platform.release()} ({platform.machine()})",
        "python": platform.python_version(),
        "bin": bin_path.as_posix(),
        "delay_ms": args.delay_ms,
        "warmup": args.warmup,
    }
    report = render_markdown(meta, overhead, rows, index)
    print(report)
    if args.out:
        Path(args.out).write_text(report, encoding="utf-8")
        print(f"\nwrote {args.out}", file=sys.stderr)
    if args.json:
        Path(args.json).write_text(
            json.dumps(
                {"meta": meta, "overhead": overhead, "routes": rows, "cost_index": index},
                indent=2,
                ensure_ascii=False,
            ),
            encoding="utf-8",
        )
    if not args.data_dir:
        shutil.rmtree(data_dir, ignore_errors=True)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
