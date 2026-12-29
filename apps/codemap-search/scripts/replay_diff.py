#!/usr/bin/env python3
"""Tier 1 deterministic MCP replay & guardrail checker (APFS clone, baseline vs candidate).

Measures:
  - Priority 1: 5-trailer non-truncation (0-drop for [Outside callees]/[Outside callers]/[Implementations]),
    source-line content preservation, protocol errors/rejections (-32602), degradation notices, total/per-tool bytes.
  - Priority 2: ready_seconds, warm & optional cold-cache p50/p95/max latency (ms), child CPU time & max RSS.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import queue
import re
import shutil
import statistics
import subprocess
import sys
import threading
import time
from collections import defaultdict
from pathlib import Path

TRAILER_HEADERS = (
    "[Outside callers]",
    "[Outside callees]",
    "[Implementations]",
    "[Shared keys]",
    "[Importers]",
)
DEGRADATION_PATTERNS = (
    "[Symbol index unavailable",
    "Codemap is warming up",
    "index is warming up",
    "timed out",
)
PARTIAL_PATTERNS = (
    "partial",
    "not all ",
    "more not shown",
    "more omitted",
)
SOURCE_LINE_RE = re.compile(r"^(?:\s*(\d+)→|(\d+)\|)(.*)$")


def apfs_clone(src: Path, dst: Path) -> None:
    if dst.exists():
        shutil.rmtree(dst)
    dst.parent.mkdir(parents=True, exist_ok=True)
    if sys.platform == "darwin":
        res = subprocess.run(["cp", "-cR", str(src), str(dst)], capture_output=True, text=True)
        if res.returncode == 0:
            return
    shutil.copytree(src, dst, symlinks=True)


def load_requests(paths: list[Path], max_calls: int | None = None) -> list[dict]:
    requests: list[dict] = []
    for path in paths:
        with path.open("r", encoding="utf-8") as fh:
            for raw in fh:
                raw = raw.strip()
                if not raw:
                    continue
                row = json.loads(raw)
                if row.get("event") == "request" and row.get("method") == "tools/call":
                    tool = row.get("tool") or row.get("params", {}).get("name")
                    arguments = row.get("arguments")
                    if arguments is None:
                        arguments = row.get("params", {}).get("arguments", {})
                    if tool and tool != "initial_instructions":
                        requests.append(
                            {
                                "source": path.name,
                                "id": row.get("id"),
                                "tool": tool,
                                "arguments": arguments,
                            }
                        )
                elif "tool" in row and "arguments" in row and "event" not in row:
                    if row["tool"] != "initial_instructions":
                        requests.append(
                            {
                                "source": path.name,
                                "id": row.get("id"),
                                "tool": row["tool"],
                                "arguments": row["arguments"],
                            }
                        )
                if max_calls is not None and len(requests) >= max_calls:
                    return requests
    return requests


def parse_trailers(text: str) -> dict[str, list[str]]:
    sections: dict[str, list[str]] = {h: [] for h in TRAILER_HEADERS}
    current: str | None = None
    for line in text.splitlines():
        stripped = line.strip()
        if stripped in sections:
            current = stripped
            continue
        if current is not None:
            if not stripped:
                current = None
                continue
            if stripped.startswith("[") and stripped.endswith("]"):
                current = stripped if stripped in sections else None
                continue
            sections[current].append(stripped)
    return sections


def extract_normalized_source_lines(text: str) -> list[tuple[int, str]]:
    lines: list[tuple[int, str]] = []
    for line in text.splitlines():
        m = SOURCE_LINE_RE.match(line)
        if m:
            lineno = int(m.group(1) or m.group(2))
            lines.append((lineno, m.group(3)))
    return lines


def has_degradation(text: str) -> list[str]:
    low = text.lower()
    return [pat for pat in DEGRADATION_PATTERNS if pat.lower() in low]


def has_partial(text: str) -> list[str]:
    low = text.lower()
    return [pat for pat in PARTIAL_PATTERNS if pat.lower() in low]


class ReplayClient:
    def __init__(self, binary: Path, root: Path, timeout: float = 120.0):
        self.binary = Path(binary)
        self.root = Path(root)
        self.timeout = timeout
        self.request_id = 0
        self.responses: queue.Queue = queue.Queue()
        self.stderr_chunks: list[str] = []
        self.cpu_user_s: float = 0.0
        self.cpu_sys_s: float = 0.0
        self.max_rss_kb: int = 0
        self.started = time.monotonic()
        self.process = subprocess.Popen(
            [str(self.binary), "mcp"],
            cwd=str(self.root),
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            bufsize=1,
        )
        threading.Thread(target=self._read_stdout, daemon=True).start()
        threading.Thread(target=self._read_stderr, daemon=True).start()
        resp, _ = self.rpc(
            "initialize",
            {
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": {"name": "codemap-replay-diff", "version": "1"},
            },
        )
        if "error" in resp:
            self.close()
            raise RuntimeError(f"MCP initialize failed: {resp['error']}")
        self.process.stdin.write(json.dumps({"jsonrpc": "2.0", "method": "notifications/initialized"}) + "\n")
        self.process.stdin.flush()

    def _read_stdout(self) -> None:
        try:
            assert self.process.stdout is not None
            for line in self.process.stdout:
                line = line.strip()
                if line:
                    self.responses.put(json.loads(line))
        except Exception as exc:
            self.responses.put(exc)
        finally:
            self.responses.put(EOFError("MCP stdout closed"))

    def _read_stderr(self) -> None:
        assert self.process.stderr is not None
        for line in self.process.stderr:
            if len(self.stderr_chunks) < 200:
                self.stderr_chunks.append(line.rstrip("\n"))

    def rpc(self, method: str, params: dict) -> tuple[dict, float]:
        self.request_id += 1
        req = {"jsonrpc": "2.0", "id": self.request_id, "method": method, "params": params}
        t0 = time.monotonic()
        assert self.process.stdin is not None
        self.process.stdin.write(json.dumps(req, ensure_ascii=False) + "\n")
        self.process.stdin.flush()
        deadline = t0 + self.timeout
        while True:
            rem = max(0.001, deadline - time.monotonic())
            try:
                msg = self.responses.get(timeout=rem)
            except queue.Empty as exc:
                raise TimeoutError(f"MCP timeout ({self.timeout}s) on {method}") from exc
            if isinstance(msg, Exception):
                raise msg
            if msg.get("id") == self.request_id:
                return msg, (time.monotonic() - t0) * 1000.0

    def wait_ready(self, timeout: float = 180.0) -> float:
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            text, _, err, _ = self.call_tool("search", {"query": "main", "caller_context": False})
            if not err and "warming up" not in text.lower() and "still indexing" not in text.lower():
                return round(time.monotonic() - self.started, 3)
            time.sleep(0.3)
        raise TimeoutError("codemap-search did not finish warm-up in time")

    def call_tool(self, name: str, arguments: dict) -> tuple[str, float, bool, int | None]:
        resp, ms = self.rpc("tools/call", {"name": name, "arguments": arguments})
        if "error" in resp:
            err = resp["error"]
            return json.dumps(err, ensure_ascii=False), ms, True, err.get("code")
        result = resp.get("result", {})
        text = "\n".join(
            item.get("text", "") for item in result.get("content", []) if item.get("type") == "text"
        )
        return text, ms, bool(result.get("isError")), None

    def close(self) -> None:
        pid = self.process.pid
        if self.process.poll() is None:
            try:
                assert self.process.stdin is not None
                self.process.stdin.close()
            except OSError:
                pass
            deadline = time.monotonic() + 10.0
            while time.monotonic() < deadline:
                try:
                    waited_pid, _status, rusage = os.wait4(pid, os.WNOHANG)
                    if waited_pid == pid:
                        self._record_rusage(rusage)
                        return
                except ChildProcessError:
                    return
                time.sleep(0.05)
            self.process.terminate()
            try:
                _, _, rusage = os.wait4(pid, 0)
                self._record_rusage(rusage)
            except ChildProcessError:
                pass
        else:
            try:
                _, _, rusage = os.wait4(pid, 0)
                self._record_rusage(rusage)
            except ChildProcessError:
                pass

    def _record_rusage(self, rusage: os.struct_rusage) -> None:
        self.cpu_user_s = round(rusage.ru_utime, 4)
        self.cpu_sys_s = round(rusage.ru_stime, 4)
        # On macOS ru_maxrss is in bytes; on Linux in KiB.
        self.max_rss_kb = int(rusage.ru_maxrss // 1024) if sys.platform == "darwin" else int(rusage.ru_maxrss)


def run_sequence(binary: Path, workspace: Path, requests: list[dict], cold_per_read: bool = False) -> dict:
    records = []
    ready_s = 0.0
    cpu_user_total = 0.0
    cpu_sys_total = 0.0
    max_rss_kb = 0

    if not cold_per_read:
        client = ReplayClient(binary, workspace)
        try:
            ready_s = client.wait_ready()
            for idx, req in enumerate(requests):
                text, ms, is_err, err_code = client.call_tool(req["tool"], req["arguments"])
                records.append(_record_result(idx, req, text, ms, is_err, err_code))
        finally:
            client.close()
            cpu_user_total = client.cpu_user_s
            cpu_sys_total = client.cpu_sys_s
            max_rss_kb = client.max_rss_kb
    else:
        for idx, req in enumerate(requests):
            client = ReplayClient(binary, workspace)
            try:
                r = client.wait_ready()
                ready_s += r
                text, ms, is_err, err_code = client.call_tool(req["tool"], req["arguments"])
                records.append(_record_result(idx, req, text, ms, is_err, err_code))
            finally:
                client.close()
                cpu_user_total += client.cpu_user_s
                cpu_sys_total += client.cpu_sys_s
                max_rss_kb = max(max_rss_kb, client.max_rss_kb)

    return {
        "binary": str(binary),
        "ready_seconds": round(ready_s, 3),
        "cpu_user_s": round(cpu_user_total, 4),
        "cpu_sys_s": round(cpu_sys_total, 4),
        "max_rss_kb": max_rss_kb,
        "records": records,
    }


def _record_result(idx: int, req: dict, text: str, ms: float, is_err: bool, err_code: int | None) -> dict:
    norm_lines = extract_normalized_source_lines(text)
    norm_hash = hashlib.sha256(
        "\n".join(f"{n}:{c}" for n, c in norm_lines).encode("utf-8")
    ).hexdigest()[:16]
    return {
        "index": idx,
        "source": req["source"],
        "tool": req["tool"],
        "arguments": req["arguments"],
        "ms": round(ms, 3),
        "bytes": len(text.encode("utf-8")),
        "sha256": hashlib.sha256(text.encode("utf-8")).hexdigest()[:16],
        "is_error": is_err,
        "error_code": err_code,
        "degradations": has_degradation(text),
        "partials": has_partial(text),
        "source_line_count": len(norm_lines),
        "source_line_sha": norm_hash,
        "source_lines": norm_lines,
        "trailers": parse_trailers(text),
    }


def percentile(values: list[float], pct: float) -> float:
    if not values:
        return 0.0
    ordered = sorted(values)
    k = max(0, min(len(ordered) - 1, int(round((pct / 100.0) * (len(ordered) - 1)))))
    return round(ordered[k], 3)


def summarize_comparison(run_a: dict, run_b: dict) -> dict:
    recs_a, recs_b = run_a["records"], run_b["records"]
    assert len(recs_a) == len(recs_b)

    by_tool_bytes_a: dict[str, int] = defaultdict(int)
    by_tool_bytes_b: dict[str, int] = defaultdict(int)
    by_tool_ms_a: dict[str, list[float]] = defaultdict(list)
    by_tool_ms_b: dict[str, list[float]] = defaultdict(list)

    trailer_stats = {
        h: {"added": 0, "removed": 0, "requests_with_drops": [], "requests_with_adds": []}
        for h in TRAILER_HEADERS
    }
    source_line_drops = []
    degradations_a = 0
    degradations_b = 0
    errors_a = 0
    errors_b = 0
    rejections_a = 0
    rejections_b = 0

    for ra, rb in zip(recs_a, recs_b):
        tool = ra["tool"]
        by_tool_bytes_a[tool] += ra["bytes"]
        by_tool_bytes_b[tool] += rb["bytes"]
        by_tool_ms_a[tool].append(ra["ms"])
        by_tool_ms_b[tool].append(rb["ms"])
        if ra["is_error"]:
            errors_a += 1
        if rb["is_error"]:
            errors_b += 1
        if ra["error_code"] == -32602:
            rejections_a += 1
        if rb["error_code"] == -32602:
            rejections_b += 1
        if ra["degradations"]:
            degradations_a += 1
        if rb["degradations"]:
            degradations_b += 1

        if not ra["is_error"] and not rb["is_error"]:
            set_a = set(ra["source_lines"])
            set_b = set(rb["source_lines"])
            dropped_lines = len(set_a - set_b)
            if dropped_lines > 0:
                source_line_drops.append(
                    {
                        "index": ra["index"],
                        "tool": tool,
                        "arguments": ra["arguments"],
                        "dropped_lines": dropped_lines,
                    }
                )
            for h in TRAILER_HEADERS:
                ta = [x for x in ra["trailers"][h] if not x.startswith("- ... ") and not x.startswith("- _")]
                tb = [x for x in rb["trailers"][h] if not x.startswith("- ... ") and not x.startswith("- _")]
                sa, sb = set(ta), set(tb)
                removed = sorted(sa - sb)
                added = sorted(sb - sa)
                if removed:
                    trailer_stats[h]["removed"] += len(removed)
                    trailer_stats[h]["requests_with_drops"].append(
                        {"index": ra["index"], "arguments": ra["arguments"], "removed": removed[:8]}
                    )
                if added:
                    trailer_stats[h]["added"] += len(added)
                    trailer_stats[h]["requests_with_adds"].append(
                        {"index": ra["index"], "arguments": ra["arguments"], "added": added[:8]}
                    )

    total_bytes_a = sum(by_tool_bytes_a.values())
    total_bytes_b = sum(by_tool_bytes_b.values())
    latency_summary = {}
    for tool in sorted(set(by_tool_ms_a) | set(by_tool_ms_b)):
        ma, mb = by_tool_ms_a[tool], by_tool_ms_b[tool]
        latency_summary[tool] = {
            "count": len(ma),
            "bytes_a": by_tool_bytes_a[tool],
            "bytes_b": by_tool_bytes_b[tool],
            "bytes_delta_pct": round(((by_tool_bytes_b[tool] - by_tool_bytes_a[tool]) / by_tool_bytes_a[tool]) * 100, 2)
            if by_tool_bytes_a[tool]
            else 0.0,
            "p50_ms_a": percentile(ma, 50),
            "p50_ms_b": percentile(mb, 50),
            "p95_ms_a": percentile(ma, 95),
            "p95_ms_b": percentile(mb, 95),
            "sum_ms_a": round(sum(ma), 2),
            "sum_ms_b": round(sum(mb), 2),
        }

    return {
        "requests": len(recs_a),
        "bytes": {
            "a": total_bytes_a,
            "b": total_bytes_b,
            "delta": total_bytes_b - total_bytes_a,
            "delta_pct": round(((total_bytes_b - total_bytes_a) / total_bytes_a) * 100, 2)
            if total_bytes_a
            else 0.0,
        },
        "errors": {
            "a": errors_a,
            "b": errors_b,
            "rejections_32602_a": rejections_a,
            "rejections_32602_b": rejections_b,
            "degradations_a": degradations_a,
            "degradations_b": degradations_b,
        },
        "source_line_drops": source_line_drops,
        "trailers": trailer_stats,
        "by_tool": latency_summary,
        "process": {
            "ready_s_a": run_a["ready_seconds"],
            "ready_s_b": run_b["ready_seconds"],
            "cpu_user_s_a": run_a["cpu_user_s"],
            "cpu_user_s_b": run_b["cpu_user_s"],
            "cpu_sys_s_a": run_a["cpu_sys_s"],
            "cpu_sys_s_b": run_b["cpu_sys_s"],
            "max_rss_kb_a": run_a["max_rss_kb"],
            "max_rss_kb_b": run_b["max_rss_kb"],
        },
    }


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--baseline-bin", type=Path, required=True)
    parser.add_argument("--candidate-bin", type=Path, required=True)
    parser.add_argument("--baseline-workspace", type=Path, required=True)
    parser.add_argument("--transcript", type=Path, action="append", required=True)
    parser.add_argument("--work-dir", type=Path, required=True)
    parser.add_argument("--max-calls", type=int)
    parser.add_argument("--cold-reads", type=int, default=0, help="Also run first N read calls on cold server processes")
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--keep-clones", action="store_true")
    parser.add_argument("--fail-on-callee-drop", action="store_true")
    parser.add_argument("--fail-on-source-drop", action="store_true")
    parser.add_argument("--fail-on-degradation", action="store_true")
    args = parser.parse_args()

    requests = load_requests(args.transcript, args.max_calls)
    if not requests:
        raise SystemExit("No tool calls found in transcript(s)")

    work_a = args.work_dir / "slot-baseline"
    work_b = args.work_dir / "slot-candidate"
    apfs_clone(args.baseline_workspace, work_a)
    apfs_clone(args.baseline_workspace, work_b)

    try:
        run_a = run_sequence(args.baseline_bin, work_a, requests, cold_per_read=False)
        run_b = run_sequence(args.candidate_bin, work_b, requests, cold_per_read=False)
        warm = summarize_comparison(run_a, run_b)

        cold = None
        if args.cold_reads > 0:
            read_reqs = [r for r in requests if r["tool"] == "read"][: args.cold_reads]
            if read_reqs:
                cold_a = run_sequence(args.baseline_bin, work_a, read_reqs, cold_per_read=True)
                cold_b = run_sequence(args.candidate_bin, work_b, read_reqs, cold_per_read=True)
                cold = summarize_comparison(cold_a, cold_b)
    finally:
        if not args.keep_clones:
            shutil.rmtree(work_a, ignore_errors=True)
            shutil.rmtree(work_b, ignore_errors=True)

    report = {
        "baseline_bin": str(args.baseline_bin),
        "candidate_bin": str(args.candidate_bin),
        "baseline_workspace": str(args.baseline_workspace),
        "transcripts": [str(p) for p in args.transcript],
        "warm": warm,
        "cold": cold,
    }
    args.output.parent.mkdir(parents=True, exist_ok=True)
    args.output.write_text(json.dumps(report, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")

    print(
        json.dumps(
            {
                "requests": warm["requests"],
                "bytes": warm["bytes"],
                "errors": warm["errors"],
                "source_line_drops": len(warm["source_line_drops"]),
                "outside_callees_removed": warm["trailers"]["[Outside callees]"]["removed"],
                "outside_callees_added": warm["trailers"]["[Outside callees]"]["added"],
                "outside_callers_removed": warm["trailers"]["[Outside callers]"]["removed"],
                "outside_callers_added": warm["trailers"]["[Outside callers]"]["added"],
                "implementations_removed": warm["trailers"]["[Implementations]"]["removed"],
                "implementations_added": warm["trailers"]["[Implementations]"]["added"],
                "by_tool": warm["by_tool"],
                "process": warm["process"],
                "cold_outside_callees_removed": cold["trailers"]["[Outside callees]"]["removed"] if cold else None,
            },
            indent=2,
            ensure_ascii=False,
        )
    )

    failed = False
    if args.fail_on_callee_drop:
        if warm["trailers"]["[Outside callees]"]["removed"] > 0:
            failed = True
        if cold and cold["trailers"]["[Outside callees]"]["removed"] > 0:
            failed = True
    if args.fail_on_source_drop and warm["source_line_drops"]:
        failed = True
    if args.fail_on_degradation and warm["errors"]["degradations_b"] > warm["errors"]["degradations_a"]:
        failed = True
    return 1 if failed else 0


if __name__ == "__main__":
    raise SystemExit(main())
