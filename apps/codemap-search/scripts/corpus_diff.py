#!/usr/bin/env python3
"""Tier 0 real-OSS relationship & declaration diff (baseline vs candidate binary)."""

from __future__ import annotations

import argparse
import hashlib
import json
import re
import shutil
import subprocess
import sys
import time
from pathlib import Path

from replay_diff import TRAILER_HEADERS, ReplayClient, apfs_clone, parse_trailers, percentile

DECL_RE = re.compile(r"^\s*-\s+(.+?)\s+\[([^\]]+)\]\s+—\s+L(\d+)-(\d+)$", re.M)


def sample_files(repo: Path, extensions: list[str], count: int) -> list[str]:
    exts = {e if e.startswith(".") else f".{e}" for e in extensions}
    git_bin = "/Library/Developer/CommandLineTools/usr/bin/git" if Path("/Library/Developer/CommandLineTools/usr/bin/git").exists() else "git"
    proc = subprocess.run(
        [git_bin, "-C", str(repo), "ls-files"],
        capture_output=True,
        text=True,
    )
    if proc.returncode == 0 and proc.stdout.strip():
        candidates = [p for p in proc.stdout.splitlines() if Path(p).suffix.lower() in exts]
    else:
        candidates = [
            str(p.relative_to(repo))
            for p in repo.rglob("*")
            if p.is_file() and p.suffix.lower() in exts and ".git" not in p.parts and ".codemap" not in p.parts
        ]
    filtered = []
    for rel in candidates:
        low = rel.lower()
        if any(seg in low for seg in ("/test/", "/tests/", "/__tests__/", "_test.", ".test.", ".spec.", "/testdata/", "/vendor/", "/node_modules/")):
            continue
        full = repo / rel
        if full.is_file() and 200 <= full.stat().st_size <= 250_000:
            filtered.append(rel)
    filtered.sort(key=lambda rel: hashlib.sha256(f"corpus-diff-v1:{rel}".encode()).digest())
    return filtered[:count]


def count_relation_lines(text: str) -> dict[str, int]:
    counts = {
        "confirmed_callers": 0,
        "unconfirmed_callers": 0,
        "resolved_callees": 0,
        "unresolved_callees": 0,
        "implementations": 0,
    }
    section = None
    for line in text.splitlines():
        s = line.strip()
        if s.startswith("- _callers ("):
            section = "callers"
            continue
        if s.startswith("- _calls ("):
            section = "callees"
            continue
        if "callee(s) unresolved" in s:
            section = "unresolved_callees"
            continue
        if s.startswith("- _implementations") or "implementation candidate:" in s:
            if "implementation candidate:" in s:
                counts["implementations"] += 1
            continue
        if (
            s.startswith("### ")
            or s.startswith("## ")
            or s.startswith("#### ")
            or s.startswith("- _")
            or s.startswith("- Symbol:")
            or s.startswith("- Event")
            or s.startswith("- conditions:")
            or DECL_RE.match(line)
        ):
            section = ""
            continue
        if s.startswith("- "):
            if "(unresolved)" in s:
                counts["unresolved_callees"] += 1
            elif section == "callers":
                if "unconfirmed" in s:
                    counts["unconfirmed_callers"] += 1
                elif not s.startswith("- _") and "(" in s and ":" in s:
                    counts["confirmed_callers"] += 1
            elif section == "callees":
                if not s.startswith("- _") and " — " in s:
                    counts["resolved_callees"] += 1
    return counts


def probe_binary(binary: Path, workspace: Path, files: list[str], reindex: bool) -> dict:
    index_s = 0.0
    if reindex:
        codemap_dir = workspace / ".codemap"
        if codemap_dir.exists():
            shutil.rmtree(codemap_dir)
        t0 = time.monotonic()
        subprocess.run(
            [str(binary), "index"],
            cwd=str(workspace),
            check=True,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            timeout=600,
        )
        index_s = round(time.monotonic() - t0, 3)
    client = ReplayClient(binary, workspace, timeout=180.0)
    per_file = {}
    latencies = []
    try:
        ready_s = client.wait_ready(timeout=600.0)
        for rel in files:
            def_text, def_ms, def_err, _ = client.call_tool("read", {"file_path": rel, "view": "definitions", "include_seen": True})
            rel_text, rel_ms, rel_err, _ = client.call_tool("read", {"file_path": rel, "view": "relations", "include_seen": True})
            src_text, src_ms, src_err, _ = client.call_tool("read", {"file_path": rel, "view": "source", "offset": 1, "limit": 200, "include_seen": True})
            latencies.extend([def_ms, rel_ms, src_ms])
            decls = sorted({f"{m.group(1)}[{m.group(2)}]:L{m.group(3)}-{m.group(4)}" for m in DECL_RE.finditer(def_text)}) if not def_err else []
            per_file[rel] = {
                "errors": int(def_err) + int(rel_err) + int(src_err),
                "declarations": decls,
                "relations": count_relation_lines(rel_text) if not rel_err else {},
                "trailers": parse_trailers(src_text) if not src_err else {h: [] for h in TRAILER_HEADERS},
                "bytes": len(def_text.encode()) + len(rel_text.encode()) + len(src_text.encode()),
                "ms": round(def_ms + rel_ms + src_ms, 2),
            }
    finally:
        client.close()
    return {
        "index_seconds": index_s,
        "ready_seconds": ready_s,
        "cpu_user_s": client.cpu_user_s,
        "cpu_sys_s": client.cpu_sys_s,
        "max_rss_kb": client.max_rss_kb,
        "p50_ms": percentile(latencies, 50),
        "p95_ms": percentile(latencies, 95),
        "files": per_file,
    }


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--baseline-bin", type=Path, required=True)
    parser.add_argument("--candidate-bin", type=Path, required=True)
    parser.add_argument("--repo", type=Path, required=True)
    parser.add_argument("--ext", action="append", required=True)
    parser.add_argument("--sample", type=int, default=30)
    parser.add_argument("--work-dir", type=Path, required=True)
    parser.add_argument("--reindex", action="store_true")
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()

    files = sample_files(args.repo, args.ext, args.sample)
    if not files:
        raise SystemExit(f"No matching files found for {args.ext} in {args.repo}")

    work_a = args.work_dir / "corpus-a"
    work_b = args.work_dir / "corpus-b"
    apfs_clone(args.repo, work_a)
    apfs_clone(args.repo, work_b)

    try:
        res_a = probe_binary(args.baseline_bin, work_a, files, args.reindex)
        res_b = probe_binary(args.candidate_bin, work_b, files, args.reindex)
    finally:
        shutil.rmtree(work_a, ignore_errors=True)
        shutil.rmtree(work_b, ignore_errors=True)

    decl_added = decl_removed = 0
    rel_deltas = {k: [0, 0] for k in ("confirmed_callers", "unconfirmed_callers", "resolved_callees", "unresolved_callees", "implementations")}
    trailer_deltas = {h: {"added": 0, "removed": 0} for h in TRAILER_HEADERS}
    bytes_a = bytes_b = errors_a = errors_b = 0

    for rel in files:
        fa, fb = res_a["files"][rel], res_b["files"][rel]
        bytes_a += fa["bytes"]
        bytes_b += fb["bytes"]
        errors_a += fa["errors"]
        errors_b += fb["errors"]
        da, db = set(fa["declarations"]), set(fb["declarations"])
        decl_added += len(db - da)
        decl_removed += len(da - db)
        for k in rel_deltas:
            rel_deltas[k][0] += fa["relations"].get(k, 0)
            rel_deltas[k][1] += fb["relations"].get(k, 0)
        for h in TRAILER_HEADERS:
            ta, tb = set(fa["trailers"][h]), set(fb["trailers"][h])
            trailer_deltas[h]["added"] += len(tb - ta)
            trailer_deltas[h]["removed"] += len(ta - tb)

    summary = {
        "repo": str(args.repo),
        "extensions": args.ext,
        "sampled_files": len(files),
        "reindex": args.reindex,
        "errors": {"a": errors_a, "b": errors_b},
        "bytes": {"a": bytes_a, "b": bytes_b, "delta": bytes_b - bytes_a},
        "declarations": {"added": decl_added, "removed": decl_removed},
        "relations": {k: {"a": v[0], "b": v[1], "delta": v[1] - v[0]} for k, v in rel_deltas.items()},
        "trailers": trailer_deltas,
        "perf": {
            "ready_s_a": res_a["ready_seconds"],
            "ready_s_b": res_b["ready_seconds"],
            "p50_ms_a": res_a["p50_ms"],
            "p50_ms_b": res_b["p50_ms"],
            "p95_ms_a": res_a["p95_ms"],
            "p95_ms_b": res_b["p95_ms"],
            "cpu_user_s_a": res_a["cpu_user_s"],
            "cpu_user_s_b": res_b["cpu_user_s"],
        },
    }
    args.output.parent.mkdir(parents=True, exist_ok=True)
    args.output.write_text(json.dumps(summary, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
    print(json.dumps(summary, indent=2, ensure_ascii=False))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
