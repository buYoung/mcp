#!/usr/bin/env python3
"""Tier 2 codemap-only APFS clone smoke runner (answer accuracy + tokens).

Strictly obeys the benchmark indexing rule:
  - Reuses an already prepared codemap-search index via APFS clone (cp -cR).
  - Swaps ONLY the codemap-search binary (baseline A vs candidate B).
  - Never runs route_prepare prepare or indexes any comparison arm.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import secrets
import shutil
import subprocess
import sys
import tempfile
import threading
import time
from pathlib import Path

REPO = Path(os.environ.get("CODEMAP_BENCH_REPO") or Path(__file__).resolve().parents[2])
sys.path.insert(0, str(REPO))


def apfs_clone(src: Path, dst: Path) -> None:
    if dst.exists():
        shutil.rmtree(dst)
    dst.parent.mkdir(parents=True, exist_ok=True)
    if sys.platform == "darwin":
        res = subprocess.run(["cp", "-cR", str(src), str(dst)], capture_output=True, text=True)
        if res.returncode == 0:
            return
    shutil.copytree(src, dst, symlinks=True)


def load_dataset(target: str, dataset_path: Path | None) -> tuple[dict, dict | None]:
    if dataset_path is not None:
        raw = json.loads(dataset_path.read_text(encoding="utf-8"))
        return raw, None
    if target == "grafana":
        base = REPO / "benchmark/pi/data/grafana-routes-v6"
        return json.loads((base / "dataset.json").read_text(encoding="utf-8")), json.loads(
            (base / "grading.json").read_text(encoding="utf-8")
        )
    if target == "zed":
        base = REPO / "benchmark/data/zed-routes-v1"
        return json.loads((base / "dataset.json").read_text(encoding="utf-8")), json.loads(
            (base / "grading.json").read_text(encoding="utf-8")
        )
    raise ValueError(f"Unknown target '{target}'; pass --dataset for custom datasets (e.g., ktor/godot/bevy)")


def wait_codemap_ready(binary: Path, source_dir: Path, timeout: float = 180.0) -> tuple[str, list[str]]:
    """Probe the binary on source_dir to verify semantic readiness and obtain server instructions/tools."""
    proc = subprocess.Popen(
        [str(binary), "mcp"],
        cwd=str(source_dir),
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.DEVNULL,
        text=True,
        bufsize=1,
    )
    req_id = 0

    def rpc(method: str, params: dict) -> dict:
        nonlocal req_id
        req_id += 1
        assert proc.stdin is not None and proc.stdout is not None
        proc.stdin.write(json.dumps({"jsonrpc": "2.0", "id": req_id, "method": method, "params": params}) + "\n")
        proc.stdin.flush()
        while True:
            line = proc.stdout.readline()
            if not line:
                raise RuntimeError(f"codemap-search exited during readiness probe: {proc.stderr.read() if proc.stderr else ''}")
            msg = json.loads(line)
            if msg.get("id") == req_id:
                return msg

    try:
        init = rpc(
            "initialize",
            {
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": {"name": "variant-smoke-probe", "version": "1"},
            },
        )
        instructions = init.get("result", {}).get("instructions", "")
        assert proc.stdin is not None
        proc.stdin.write(json.dumps({"jsonrpc": "2.0", "method": "notifications/initialized"}) + "\n")
        proc.stdin.flush()
        tools_resp = rpc("tools/list", {})
        tool_names = [t["name"] for t in tools_resp.get("result", {}).get("tools", [])]
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            r = rpc("tools/call", {"name": "search", "arguments": {"query": "codemap_ready_probe_xyz"}})
            txt = "\n".join(c.get("text", "") for c in r.get("result", {}).get("content", []) if c.get("type") == "text")
            low = txt.lower()
            if "warming up" not in low and "still indexing" not in low:
                return instructions, tool_names
            time.sleep(0.4)
        raise TimeoutError("codemap-search did not finish warm-up")
    finally:
        try:
            if proc.stdin:
                proc.stdin.close()
            proc.wait(timeout=10)
        except Exception:
            proc.kill()


def parse_pi_events(events_path: Path) -> dict:
    events = []
    for raw in events_path.read_text(encoding="utf-8", errors="replace").splitlines():
        raw = raw.strip()
        if not raw:
            continue
        try:
            events.append(json.loads(raw))
        except ValueError:
            continue
    messages = [
        e["message"]
        for e in events
        if e.get("type") == "message_end" and e.get("message", {}).get("role") == "assistant"
    ]
    answer = "\n".join(c["text"] for c in (messages[-1].get("content", []) if messages else []) if c.get("type") == "text")
    inp = out = cache_r = cache_w = total = 0
    tool_calls = 0
    rejections = 0
    for m in messages:
        u = m.get("usage") or {}
        inp += int(u.get("input", 0) or 0)
        out += int(u.get("output", 0) or 0)
        cache_r += int(u.get("cacheRead", 0) or 0)
        cache_w += int(u.get("cacheWrite", 0) or 0)
        total += int(u.get("totalTokens", 0) or 0)
        for c in m.get("content", []):
            if c.get("type") == "toolCall":
                tool_calls += 1
    for e in events:
        if e.get("type") == "tool_execution_end" and e.get("isError"):
            rejections += 1
    non_cache = total - cache_r if total else (inp + out + cache_w)
    return {
        "answer": answer,
        "turns": len(messages),
        "tool_calls": tool_calls,
        "tool_errors": rejections,
        "input_tokens": inp,
        "output_tokens": out,
        "cache_read_tokens": cache_r,
        "cache_write_tokens": cache_w,
        "total_tokens": total,
        "non_cache_tokens": non_cache,
    }


def run_one_solve(
    *,
    binary: Path,
    baseline_source: Path,
    question: dict,
    slot_dir: Path,
    neutral_work_root: Path,
    provider: str,
    model: str,
    thinking: str,
    timeout_s: int,
) -> dict:
    from benchmark.pi import pi_client, tool_artifacts

    slot_dir.mkdir(parents=True, exist_ok=True)
    # Neutral solver-visible path (no product/arm words)
    opaque = secrets.token_hex(6)
    cloned_source = neutral_work_root / f"w_{opaque}"
    apfs_clone(baseline_source, cloned_source)

    agent_dir = slot_dir / "pi-agent"
    tmp_dir = slot_dir / "tmp"
    sessions_dir = slot_dir / "pi-session"
    for p in (agent_dir, tmp_dir, sessions_dir):
        p.mkdir(parents=True, exist_ok=True, mode=0o700)

    try:
        instructions, tool_names = wait_codemap_ready(binary, cloned_source)
        tools = tool_artifacts.pi_toolchain()
        server_cfg = {
            "command": str(binary.resolve()),
            "args": ["mcp"],
            "cwd": str(cloned_source.resolve()),
            "timeout": 300,
            "exposure": "direct",
            "maxOutputBytes": 1_048_576,
        }
        (agent_dir / "mcp.json").write_text(
            json.dumps(
                {
                    "autoEnableCodemode": False,
                    "maxOutputBytes": 1_048_576,
                    "mcpServers": {"navigation": server_cfg},
                },
                indent=2,
            ),
            encoding="utf-8",
        )
        (agent_dir / "settings.json").write_text("{}", encoding="utf-8")
        pi_client.write_models(agent_dir, provider)
        token = pi_client.operator_token(provider)
        env = pi_client.environment(agent_dir=agent_dir, tmp=tmp_dir, provider=provider, token=token)

        product_tools = [f"mcp__navigation__{name}" for name in tool_names]
        args = [
            tools["node"],
            tools["pi_cli"],
            *pi_client.PRIVATE_FLAGS,
            "--provider",
            provider,
            "--model",
            model,
            "--thinking",
            thinking,
            "--session-dir",
            str(sessions_dir),
            "-e",
            tools["mcp_adapter_extension"],
            "--tools",
            ",".join(product_tools),
        ]
        if instructions.strip():
            prompt_file = agent_dir / "server-instructions.md"
            prompt_file.write_text(pi_client.server_instructions_prompt(instructions), encoding="utf-8")
            args += ["--append-system-prompt", str(prompt_file)]

        t0 = time.monotonic()
        events_path = slot_dir / "events.jsonl"
        stderr_path = slot_dir / "stderr.log"
        with events_path.open("wb") as out_fh, stderr_path.open("wb") as err_fh:
            proc = subprocess.Popen(
                args,
                cwd=str(cloned_source),
                env=env,
                stdin=subprocess.PIPE,
                stdout=out_fh,
                stderr=err_fh,
            )
            assert proc.stdin is not None
            proc.stdin.write(question["prompt"].encode("utf-8"))
            proc.stdin.close()
            rc = proc.wait(timeout=timeout_s)
        wall_s = round(time.monotonic() - t0, 2)
        obs = parse_pi_events(events_path)
        (slot_dir / "answer.txt").write_text(obs["answer"], encoding="utf-8")
        obs["exit_code"] = rc
        obs["wall_seconds"] = wall_s
        (slot_dir / "solve.json").write_text(
            json.dumps({k: v for k, v in obs.items() if k != "answer"}, indent=2, ensure_ascii=False) + "\n",
            encoding="utf-8",
        )
        return obs
    finally:
        shutil.rmtree(cloned_source, ignore_errors=True)


def summarize_judgment(validated: dict) -> dict:
    core = [f for f in validated["facts"] if f["level"] == "core"]
    ext = [f for f in validated["facts"] if f["level"] == "extended"]
    return {
        "core_fulfilled": sum(1 for f in core if f["state"] == "fulfilled"),
        "core_total": len(core),
        "extended_fulfilled": sum(1 for f in ext if f["state"] == "fulfilled"),
        "extended_total": len(ext),
        "fulfilled": sum(1 for f in validated["facts"] if f["state"] == "fulfilled"),
        "correct": sum(1 for f in validated["facts"] if f["correct"]["value"] is True),
        "supported": sum(1 for f in validated["facts"] if f["supported"]["value"] is True),
        "total_facts": len(validated["facts"]),
        "core_complete": validated["core_complete"],
        "missed_ids": [f["fact_id"] for f in validated["facts"] if f["state"] != "fulfilled"],
    }


def grade_answer(
    *,
    question: dict,
    answer_text: str,
    baseline_source: Path,
    grade_dir: Path,
    seed: int,
    answer_id: str,
    custom_evidence: dict | None = None,
    custom_source_commit: str | None = None,
) -> dict:
    from benchmark.pi import grading_support as support, pi_grader, route_grading

    grade_dir.mkdir(parents=True, exist_ok=True)
    shutil.rmtree(grade_dir / "grader", ignore_errors=True)
    run_obj = {
        "id": answer_id,
        "answer": answer_text,
        "conditions_valid": True,
        "answer_eligible": True,
    }
    if custom_evidence is not None:
        ident, masked, replacements, positions, _flags = support.mask_answer(
            run_obj, baseline_source, grade_dir, seed=seed
        )
        units = support.units(masked)
        citations = route_grading.citation_index(masked)
        custom_files = {}
        for c in citations:
            rel = c["path"]
            fp = baseline_source / rel
            if rel not in custom_files and fp.is_file():
                try:
                    if fp.resolve().is_relative_to(baseline_source.resolve()):
                        custom_files[rel] = {"sha256": hashlib.sha256(fp.read_bytes()).hexdigest()}
                except OSError:
                    pass
        sources = route_grading.citation_sources(citations, baseline_source, {"files": custom_files})
        record = {
            "run_id": answer_id,
            "question_id": question["id"],
            "answer": answer_text,
            "blinded_answer": masked,
            "blinding": replacements,
            "positions": positions,
            "units": units,
            "citation_index": sources,
        }
        blind_id = ident
        rubric = json.loads((REPO / "benchmark/pi/data/grafana-routes-v6/grading.json").read_text(encoding="utf-8"))
        ev_map = custom_evidence.get("evidence", custom_evidence) if isinstance(custom_evidence, dict) else {}
        pkt = {
            "schema_version": 1,
            "question_id": question["id"],
            "prompt": question["prompt"],
            "source_commit": custom_source_commit or "custom",
            "facts": question["facts"],
            "rubric": rubric,
            "private_evidence": {key: ev_map[key] for key in question.get("evidence_ids", []) if key in ev_map},
            "non_scoring_notes": {key: question.get(key, []) for key in ("context_notes", "claim_review_notes")},
            "wrong_claim_examples": question.get("wrong_claims", []),
            "answers": [
                {
                    "answer_id": ident,
                    "answer": masked,
                    "answer_units": [{"id": u["id"], "text": u["text"]} for u in units],
                    "citation_index": sources,
                }
            ],
            "citation_index_role": "advisory source navigation; the LLM judges the original answer against fixed-source evidence",
        }
    else:
        pkt, registry, _warnings = route_grading.packet(
            question, [run_obj], baseline_source, grade_dir, seed, corpus=None
        )
        blind_id, record = next(iter(registry.items()))

    schema = route_grading.judgment_schema(
        question,
        [u["id"] for u in record["units"]],
        [c["id"] for c in record["citation_index"]],
    )
    prompt = (
        route_grading.INSTRUCTIONS
        + "추가 설명 없이 JSON object 하나만 응답한다. 다음 judgment schema를 반드시 따른다.\n"
        + "judgment_schema:\n"
        + route_grading.canonical(schema)
        + "\ngrading_packet:\n"
        + route_grading.canonical(pkt)
    )
    settings = {
        "preparation_only": False,
        "grader_backend": "pi",
        "grader_model": "gpt-6.2-astra",
        "grader_reasoning_effort": "high",
        "grader_timeout_seconds": 300,
    }
    res = pi_grader.execute(grade_dir / "grader", prompt, settings=settings, output_schema=schema)
    if res.get("status") != "completed" or not res.get("answer"):
        raise RuntimeError(
            f"pi_grader failed for {answer_id}: status={res.get('status')} "
            f"error={res.get('error')} condition_errors={res.get('condition_errors')}"
        )
    judgment = route_grading.parse_judgment(res["answer"])
    validated = route_grading.validate_judgment(question, judgment, blind_id, record)
    (grade_dir / "judgment.json").write_text(json.dumps(validated, indent=2, ensure_ascii=False), encoding="utf-8")
    return summarize_judgment(validated)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--target", choices=("grafana", "zed", "custom"), default="grafana")
    parser.add_argument("--dataset", type=Path, help="Explicit dataset JSON (for ktor/godot/bevy/custom)")
    parser.add_argument("--cache", type=Path, required=True, help="Prepared benchmark cache containing pi-toolchain (e.g., /Volumes/Samsung_990_PRO/wsg11)")
    parser.add_argument("--baseline-source", type=Path, help="Prepared codemap-search source dir (defaults to <cache>/route-preparation/baselines/codemap-search/source)")
    parser.add_argument("--baseline-bin", type=Path, required=True)
    parser.add_argument("--candidate-bin", type=Path, required=True)
    parser.add_argument("--work-dir", type=Path, required=True, help="Neutral work dir on same APFS volume as --baseline-source")
    parser.add_argument("--questions", help="Comma-separated question IDs (default: all)")
    parser.add_argument("--repeats", type=int, default=1)
    parser.add_argument("--provider", default="openai-codex")
    parser.add_argument("--model", default="gpt-6.2-sol")
    parser.add_argument("--thinking", default="medium")
    parser.add_argument("--timeout", type=int, default=600)
    parser.add_argument("--skip-baseline", action="store_true")
    parser.add_argument("--resume", action="store_true", help="Reuse completed answer.txt / judgment.json in --work-dir")
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()

    os.environ["CODEMAP_BENCH_CACHE"] = str(args.cache.resolve())
    if args.target in ("grafana", "zed"):
        os.environ["BENCH_TARGET"] = args.target
        os.environ["CODEMAP_BENCH_TARGET"] = args.target
    dataset, _ = load_dataset(args.target, args.dataset)
    custom_evidence = dataset.get("evidence") if args.target == "custom" else None
    custom_source_commit = (dataset.get("source") or {}).get("commit") if args.target == "custom" else None
    baseline_source = args.baseline_source or (args.cache / "route-preparation/baselines/codemap-search/source")
    if not baseline_source.is_dir():
        raise SystemExit(f"Prepared baseline source not found: {baseline_source}")

    q_filter = set(args.questions.split(",")) if args.questions else None
    questions = [q for q in dataset["questions"] if not q_filter or q["id"] in q_filter]
    if not questions:
        raise SystemExit("No matching questions selected")

    args.work_dir.mkdir(parents=True, exist_ok=True)
    neutral_root = args.work_dir / "s"
    neutral_root.mkdir(parents=True, exist_ok=True)

    arms = [("B", args.candidate_bin)] if args.skip_baseline else [("A", args.baseline_bin), ("B", args.candidate_bin)]
    results = []
    for rep in range(1, args.repeats + 1):
        for q in questions:
            for label, binary in arms:
                slot_name = f"r{rep}-{q['id']}-{label}"
                slot_dir = args.work_dir / "slots" / slot_name
                answer_file = slot_dir / "answer.txt"
                events_file = slot_dir / "events.jsonl"
                solve_file = slot_dir / "solve.json"
                judgment_file = slot_dir / "grade" / "judgment.json"
                if args.resume and answer_file.is_file() and events_file.is_file() and answer_file.stat().st_size > 0:
                    print(f"[variant_smoke] reusing solve {slot_name}...", flush=True)
                    solve = parse_pi_events(events_file)
                    solve["answer"] = answer_file.read_text(encoding="utf-8")
                    if solve_file.is_file():
                        saved = json.loads(solve_file.read_text(encoding="utf-8"))
                        solve["exit_code"] = saved.get("exit_code", 0)
                        solve["wall_seconds"] = saved.get("wall_seconds", 0.0)
                    else:
                        solve["exit_code"] = 0
                        solve["wall_seconds"] = 0.0
                else:
                    print(f"[variant_smoke] running {slot_name}...", flush=True)
                    solve = run_one_solve(
                        binary=binary,
                        baseline_source=baseline_source,
                        question=q,
                        slot_dir=slot_dir,
                        neutral_work_root=neutral_root,
                        provider=args.provider,
                        model=args.model,
                        thinking=args.thinking,
                        timeout_s=args.timeout,
                    )
                if args.resume and judgment_file.is_file():
                    print(f"[variant_smoke] reusing grade {slot_name}...", flush=True)
                    grade = summarize_judgment(json.loads(judgment_file.read_text(encoding="utf-8")))
                else:
                    grade = grade_answer(
                        question=q,
                        answer_text=solve["answer"],
                        baseline_source=baseline_source,
                        grade_dir=slot_dir / "grade",
                        seed=20260907 + rep,
                        answer_id=slot_name,
                        custom_evidence=custom_evidence,
                        custom_source_commit=custom_source_commit,
                    )
                row = {
                    "repeat": rep,
                    "question_id": q["id"],
                    "arm": label,
                    "binary": str(binary),
                    "solve": {k: v for k, v in solve.items() if k != "answer"},
                    "grade": grade,
                }
                results.append(row)
                print(
                    f"[variant_smoke] {slot_name}: fulfilled={grade['fulfilled']}/{grade['total_facts']} "
                    f"(core {grade['core_fulfilled']}/{grade['core_total']}) "
                    f"total_tok={solve['total_tokens']} non_cache={solve['non_cache_tokens']} "
                    f"turns={solve['turns']} calls={solve['tool_calls']} err={solve['tool_errors']} "
                    f"wall={solve['wall_seconds']}s missed={grade['missed_ids']}",
                    flush=True,
                )

    totals = {}
    for label, _ in arms:
        rows = [r for r in results if r["arm"] == label]
        totals[label] = {
            "fulfilled": sum(r["grade"]["fulfilled"] for r in rows),
            "total_facts": sum(r["grade"]["total_facts"] for r in rows),
            "core_fulfilled": sum(r["grade"]["core_fulfilled"] for r in rows),
            "core_total": sum(r["grade"]["core_total"] for r in rows),
            "extended_fulfilled": sum(r["grade"]["extended_fulfilled"] for r in rows),
            "extended_total": sum(r["grade"]["extended_total"] for r in rows),
            "total_tokens": sum(r["solve"]["total_tokens"] for r in rows),
            "non_cache_tokens": sum(r["solve"]["non_cache_tokens"] for r in rows),
            "turns": sum(r["solve"]["turns"] for r in rows),
            "tool_calls": sum(r["solve"]["tool_calls"] for r in rows),
            "tool_errors": sum(r["solve"]["tool_errors"] for r in rows),
            "wall_seconds": round(sum(r["solve"]["wall_seconds"] for r in rows), 2),
        }

    out = {"target": args.target, "model": args.model, "thinking": args.thinking, "totals": totals, "results": results}
    args.output.parent.mkdir(parents=True, exist_ok=True)
    args.output.write_text(json.dumps(out, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
    print(json.dumps(totals, indent=2, ensure_ascii=False))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
