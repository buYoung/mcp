#!/usr/bin/env python3
"""Tier 2 codemap-only APFS clone smoke runner (answer accuracy + tokens).

Strictly obeys the benchmark indexing rule:
  - Reuses an already prepared codemap-search index via APFS clone (cp -cR).
  - Swaps ONLY the codemap-search binary (baseline A vs candidate B).
  - Never runs route_prepare prepare or indexes any comparison arm.
"""

from __future__ import annotations

import argparse
from concurrent.futures import ThreadPoolExecutor, as_completed
import hashlib
import json
import os
import pwd
import secrets
import shutil
import statistics
import subprocess
import sys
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


def wait_codemap_ready(binary: Path, source_dir: Path, timeout: float = 240.0) -> tuple[str, list[str]]:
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
                raise RuntimeError("codemap-search exited during readiness probe")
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
    observed_models = []
    for m in messages:
        if m.get("model") and m["model"] not in observed_models:
            observed_models.append(m["model"])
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
        "observed_models": observed_models,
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


def resolve_pi_tools(pi_root: Path | None) -> dict[str, str]:
    if pi_root is not None:
        root = pi_root.resolve()
        node = shutil.which("node")
        if not node:
            raise RuntimeError("node binary not found in PATH")
        return {
            "node": node,
            "pi_cli": str(root / "@earendil-works/pi-coding-agent/dist/cli.js"),
            "mcp_adapter_extension": str(root / "@buyong/pi-mcp-adapter"),
            "bridge_extension": str(root / "@buyong/pi-claude-bridge/src/index.ts"),
        }
    from benchmark.pi import tool_artifacts

    return tool_artifacts.pi_toolchain()


def get_openai_codex_token(tools: dict[str, str], tmp_dir: Path) -> str:
    home = Path(pwd.getpwuid(os.getuid()).pw_dir)
    env = {
        k: v
        for k, v in os.environ.items()
        if k in {"PATH", "USER", "LOGNAME", "LANG", "LC_ALL", "SSL_CERT_FILE", "SSL_CERT_DIR"}
    }
    env.update(
        HOME=str(home),
        TMPDIR=str(tmp_dir.resolve()),
        PI_CODING_AGENT_DIR=str(home / ".pi/agent"),
        PI_SKIP_VERSION_CHECK="1",
        PI_TELEMETRY="0",
    )
    res = subprocess.run(
        [tools["node"], tools["pi_cli"], "auth", "print-bearer-token", "--provider", "openai-codex", "--min-expiry", "30m"],
        env=env,
        capture_output=True,
        text=True,
        timeout=60,
    )
    if res.returncode != 0 or not res.stdout.strip():
        raise RuntimeError("Failed to obtain openai-codex bearer token via pi auth")
    return res.stdout.strip()


def run_one_solve(
    *,
    binary: Path,
    source_dir: Path,
    question: dict,
    slot_dir: Path,
    neutral_work_root: Path,
    provider: str,
    model: str,
    thinking: str,
    timeout_s: int,
    pi_root: Path | None = None,
) -> dict:
    from benchmark.pi import pi_client

    if slot_dir.exists():
        for sub in ("pi-agent", "tmp", "pi-session"):
            shutil.rmtree(slot_dir / sub, ignore_errors=True)
    slot_dir.mkdir(parents=True, exist_ok=True)
    opaque = secrets.token_hex(6)
    cloned_source = neutral_work_root / f"w_{opaque}"
    apfs_clone(source_dir, cloned_source)

    agent_dir = slot_dir / "pi-agent"
    tmp_dir = slot_dir / "tmp"
    sessions_dir = slot_dir / "pi-session"
    for p in (agent_dir, tmp_dir, sessions_dir):
        p.mkdir(parents=True, exist_ok=True, mode=0o700)

    try:
        instructions, tool_names = wait_codemap_ready(binary, cloned_source)
        tools = resolve_pi_tools(pi_root)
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

        extensions = [tools["mcp_adapter_extension"]]
        if provider == "openai-codex":
            pi_client.write_models(agent_dir, provider)
            token = get_openai_codex_token(tools, tmp_dir)
            env = pi_client.environment(agent_dir=agent_dir, tmp=tmp_dir, provider=provider, token=token)
        elif provider == "claude-bridge":
            extensions.insert(0, tools["bridge_extension"])
            allowed = {"PATH", "HOME", "USER", "LOGNAME", "SHELL", "LANG", "LC_ALL", "SSL_CERT_FILE", "SSL_CERT_DIR"}
            env = {k: v for k, v in os.environ.items() if k in allowed}
            env.update(
                TMPDIR=str(tmp_dir.resolve()),
                PI_CODING_AGENT_DIR=str(agent_dir.resolve()),
                PI_SKIP_VERSION_CHECK="1",
                PI_TELEMETRY="0",
                CLAUDE_CODE_DISABLE_CLAUDE_MDS="1",
                CLAUDE_CODE_DISABLE_AUTO_MEMORY="1",
                CLAUDE_CODE_DISABLE_BACKGROUND_TASKS="1",
                CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC="1",
                CLAUDE_CODE_DISABLE_OFFICIAL_MARKETPLACE_AUTOINSTALL="1",
                CLAUDE_CODE_DISABLE_TERMINAL_TITLE="1",
            )
        else:
            raise ValueError(f"Unsupported provider: {provider}")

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
        ]
        for ext in extensions:
            args += ["-e", ext]
        args += ["--tools", ",".join(product_tools)]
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


def build_citation_corpus(citations: list[dict], source_root: Path) -> dict:
    files = {}
    root_resolved = source_root.resolve()
    for c in citations:
        rel = c["path"]
        fp = source_root / rel
        if rel not in files and fp.is_file():
            try:
                if fp.resolve().is_relative_to(root_resolved):
                    files[rel] = {"sha256": hashlib.sha256(fp.read_bytes()).hexdigest()}
            except OSError:
                pass
    return {"files": files}


def execute_pi_grader_standalone(grade_folder: Path, prompt: str, tools: dict[str, str], timeout_s: int = 300) -> str:
    from benchmark.pi import pi_client

    grade_folder.mkdir(parents=True, exist_ok=True)
    agent = grade_folder / "pi-agent"
    tmp = grade_folder / "tmp"
    ws = grade_folder / "workspace"
    for p in (agent, tmp, ws):
        p.mkdir(parents=True, exist_ok=True, mode=0o700)
    (agent / "settings.json").write_text("{}", encoding="utf-8")
    (agent / "mcp.json").write_text('{"mcpServers":{},"autoEnableCodemode":false}', encoding="utf-8")
    pi_client.write_models(agent, "openai-codex")
    token = get_openai_codex_token(tools, tmp)
    env = pi_client.environment(agent_dir=agent, tmp=tmp, provider="openai-codex", token=token)
    args = [
        tools["node"],
        tools["pi_cli"],
        *pi_client.PRIVATE_FLAGS,
        "--provider",
        "openai-codex",
        "--model",
        "gpt-6.2-astra",
        "--thinking",
        "high",
        "--no-tools",
        "--no-mcp",
        "--no-session",
    ]
    events_path = grade_folder / "events.jsonl"
    stderr_path = grade_folder / "stderr.log"
    with events_path.open("wb") as out_fh, stderr_path.open("wb") as err_fh:
        proc = subprocess.Popen(args, cwd=str(ws), env=env, stdin=subprocess.PIPE, stdout=out_fh, stderr=err_fh)
        assert proc.stdin is not None
        proc.stdin.write(prompt.encode("utf-8"))
        proc.stdin.close()
        rc = proc.wait(timeout=timeout_s)
    obs = parse_pi_events(events_path)
    if rc != 0 or not obs["answer"].strip():
        err_tail = stderr_path.read_text(encoding="utf-8", errors="replace")[-400:]
        raise RuntimeError(f"standalone pi grader failed rc={rc} stderr={err_tail}")
    return obs["answer"]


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
    pi_root: Path | None = None,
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
        sources = route_grading.citation_sources(citations, baseline_source, build_citation_corpus(citations, baseline_source))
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
        ident_pre, masked_pre, _, _, _ = support.mask_answer(run_obj, baseline_source, grade_dir, seed=seed)
        cits_pre = route_grading.citation_index(masked_pre)
        corpus = build_citation_corpus(cits_pre, baseline_source)
        pkt, registry, _warnings = route_grading.packet(
            question, [run_obj], baseline_source, grade_dir, seed, corpus=corpus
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
    if pi_root is not None:
        tools = resolve_pi_tools(pi_root)
        raw_judgment = execute_pi_grader_standalone(grade_dir / "grader", prompt, tools, timeout_s=300)
    else:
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
        raw_judgment = res["answer"]
    judgment = route_grading.parse_judgment(raw_judgment)
    validated = route_grading.validate_judgment(question, judgment, blind_id, record)
    (grade_dir / "judgment.json").write_text(json.dumps(validated, indent=2, ensure_ascii=False), encoding="utf-8")
    return summarize_judgment(validated)


def aggregate_results(results: list[dict], arms: list[tuple[str, Path, Path]], repeats: int) -> dict:
    totals = {}
    mean_per_repeat = {}
    by_repeat = {}
    by_question_mean = {}

    for label, _, _ in arms:
        rows = [r for r in results if r["arm"] == label]
        totals[label] = {
            "slots": len(rows),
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
        rep_sums = []
        rep_map = {}
        for rep in range(1, repeats + 1):
            rr = [r for r in rows if r["repeat"] == rep]
            if not rr:
                continue
            entry = {
                "fulfilled": sum(r["grade"]["fulfilled"] for r in rr),
                "total_facts": sum(r["grade"]["total_facts"] for r in rr),
                "core_fulfilled": sum(r["grade"]["core_fulfilled"] for r in rr),
                "core_total": sum(r["grade"]["core_total"] for r in rr),
                "extended_fulfilled": sum(r["grade"]["extended_fulfilled"] for r in rr),
                "extended_total": sum(r["grade"]["extended_total"] for r in rr),
                "total_tokens": sum(r["solve"]["total_tokens"] for r in rr),
                "non_cache_tokens": sum(r["solve"]["non_cache_tokens"] for r in rr),
                "turns": sum(r["solve"]["turns"] for r in rr),
                "tool_calls": sum(r["solve"]["tool_calls"] for r in rr),
                "tool_errors": sum(r["solve"]["tool_errors"] for r in rr),
                "wall_seconds": round(sum(r["solve"]["wall_seconds"] for r in rr), 2),
            }
            rep_map[str(rep)] = entry
            rep_sums.append(entry)
        by_repeat[label] = rep_map
        if rep_sums:
            mean_per_repeat[label] = {
                "repeats_completed": len(rep_sums),
                "fulfilled": round(statistics.mean(e["fulfilled"] for e in rep_sums), 2),
                "fulfilled_sd": round(statistics.stdev(e["fulfilled"] for e in rep_sums), 2) if len(rep_sums) > 1 else 0.0,
                "total_facts": rep_sums[0]["total_facts"],
                "core_fulfilled": round(statistics.mean(e["core_fulfilled"] for e in rep_sums), 2),
                "core_total": rep_sums[0]["core_total"],
                "extended_fulfilled": round(statistics.mean(e["extended_fulfilled"] for e in rep_sums), 2),
                "extended_total": rep_sums[0]["extended_total"],
                "total_tokens": round(statistics.mean(e["total_tokens"] for e in rep_sums), 1),
                "non_cache_tokens": round(statistics.mean(e["non_cache_tokens"] for e in rep_sums), 1),
                "turns": round(statistics.mean(e["turns"] for e in rep_sums), 2),
                "tool_calls": round(statistics.mean(e["tool_calls"] for e in rep_sums), 2),
                "tool_errors": round(statistics.mean(e["tool_errors"] for e in rep_sums), 2),
                "wall_seconds": round(statistics.mean(e["wall_seconds"] for e in rep_sums), 2),
            }

        q_ids = sorted({r["question_id"] for r in rows})
        q_map = {}
        for qid in q_ids:
            qr = [r for r in rows if r["question_id"] == qid]
            q_map[qid] = {
                "n": len(qr),
                "fulfilled": round(statistics.mean(r["grade"]["fulfilled"] for r in qr), 2),
                "total_facts": qr[0]["grade"]["total_facts"],
                "core_fulfilled": round(statistics.mean(r["grade"]["core_fulfilled"] for r in qr), 2),
                "core_total": qr[0]["grade"]["core_total"],
                "total_tokens": round(statistics.mean(r["solve"]["total_tokens"] for r in qr), 1),
                "non_cache_tokens": round(statistics.mean(r["solve"]["non_cache_tokens"] for r in qr), 1),
                "turns": round(statistics.mean(r["solve"]["turns"] for r in qr), 2),
                "tool_errors": sum(r["solve"]["tool_errors"] for r in qr),
            }
        by_question_mean[label] = q_map

    return {
        "totals": totals,
        "mean_per_repeat": mean_per_repeat,
        "by_repeat": by_repeat,
        "by_question_mean": by_question_mean,
    }


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--target", choices=("grafana", "zed", "custom"), default="grafana")
    parser.add_argument("--dataset", type=Path, help="Explicit dataset JSON (for ktor/godot/bevy/custom)")
    parser.add_argument("--cache", type=Path, help="Prepared benchmark cache (optional when --pi-root and --baseline-source are set)")
    parser.add_argument("--baseline-source", type=Path, help="Prepared codemap-search source dir for arm A (and default for B)")
    parser.add_argument("--candidate-source", type=Path, help="Optional separate prepared source dir for arm B (indexed with candidate binary)")
    parser.add_argument("--baseline-bin", type=Path, required=True)
    parser.add_argument("--candidate-bin", type=Path, required=True)
    parser.add_argument("--work-dir", type=Path, required=True, help="Neutral work dir on same APFS volume as source dirs")
    parser.add_argument("--questions", help="Comma-separated question IDs (default: all)")
    parser.add_argument("--repeats", type=int, default=1)
    parser.add_argument("--provider", default="openai-codex")
    parser.add_argument("--model", default="gpt-6.2-sol")
    parser.add_argument("--thinking", default="medium")
    parser.add_argument("--pi-root", type=Path, help="Standalone node_modules dir for pi/claude-bridge/mcp-adapter (no cache toolchain needed)")
    parser.add_argument("--concurrency", type=int, default=1, help="Parallel worker threads across slots")
    parser.add_argument("--retries", type=int, default=1, help="Retries on transient solve/grade error")
    parser.add_argument("--timeout", type=int, default=600)
    parser.add_argument("--skip-baseline", action="store_true")
    parser.add_argument("--resume", action="store_true", help="Reuse completed answer.txt / judgment.json in --work-dir")
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()

    if args.cache is not None:
        os.environ["CODEMAP_BENCH_CACHE"] = str(args.cache.resolve())
    elif args.pi_root is None:
        raise SystemExit("Pass either --cache or --pi-root")

    if args.target in ("grafana", "zed"):
        os.environ["BENCH_TARGET"] = args.target
        os.environ["CODEMAP_BENCH_TARGET"] = args.target
    dataset, _ = load_dataset(args.target, args.dataset)
    custom_evidence = dataset.get("evidence") if args.target == "custom" else None
    custom_source_commit = (dataset.get("source") or {}).get("commit") if args.target == "custom" else None
    baseline_source = args.baseline_source or (
        args.cache / "route-preparation/baselines/codemap-search/source" if args.cache else None
    )
    if baseline_source is None or not baseline_source.is_dir():
        raise SystemExit(f"Prepared baseline source not found: {baseline_source}")
    candidate_source = args.candidate_source or baseline_source
    if not candidate_source.is_dir():
        raise SystemExit(f"Prepared candidate source not found: {candidate_source}")

    q_filter = set(args.questions.split(",")) if args.questions else None
    questions = [q for q in dataset["questions"] if not q_filter or q["id"] in q_filter]
    if not questions:
        raise SystemExit("No matching questions selected")

    args.work_dir.mkdir(parents=True, exist_ok=True)
    neutral_root = args.work_dir / "s"
    neutral_root.mkdir(parents=True, exist_ok=True)

    arms = (
        [("B", args.candidate_bin, candidate_source)]
        if args.skip_baseline
        else [("A", args.baseline_bin, baseline_source), ("B", args.candidate_bin, candidate_source)]
    )
    jobs = []
    for rep in range(1, args.repeats + 1):
        for q in questions:
            for label, binary, src_dir in arms:
                jobs.append((rep, q, label, binary, src_dir))

    lock = threading.Lock()
    results: list[dict] = []
    failures: list[dict] = []

    def write_checkpoint() -> None:
        ordered = sorted(results, key=lambda r: (r["repeat"], r["question_id"], r["arm"]))
        agg = aggregate_results(ordered, arms, args.repeats)
        out = {
            "target": args.target,
            "provider": args.provider,
            "model": args.model,
            "thinking": args.thinking,
            "repeats": args.repeats,
            "pi_root": str(args.pi_root) if args.pi_root else None,
            **agg,
            "failures": failures,
            "results": ordered,
        }
        args.output.parent.mkdir(parents=True, exist_ok=True)
        tmp_out = args.output.with_suffix(".json.tmp")
        tmp_out.write_text(json.dumps(out, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
        tmp_out.replace(args.output)

    def run_slot(job: tuple[int, dict, str, Path, Path]) -> dict:
        rep, q, label, binary, src_dir = job
        slot_name = f"r{rep}-{q['id']}-{label}"
        slot_dir = args.work_dir / "slots" / slot_name
        answer_file = slot_dir / "answer.txt"
        events_file = slot_dir / "events.jsonl"
        solve_file = slot_dir / "solve.json"
        judgment_file = slot_dir / "grade" / "judgment.json"

        solve = None
        if args.resume and answer_file.is_file() and events_file.is_file() and answer_file.stat().st_size > 0:
            with lock:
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
            last_err = None
            for attempt in range(1, args.retries + 2):
                try:
                    with lock:
                        tag = f" (retry {attempt - 1})" if attempt > 1 else ""
                        print(f"[variant_smoke] running {slot_name}{tag}...", flush=True)
                    solve = run_one_solve(
                        binary=binary,
                        source_dir=src_dir,
                        question=q,
                        slot_dir=slot_dir,
                        neutral_work_root=neutral_root,
                        provider=args.provider,
                        model=args.model,
                        thinking=args.thinking,
                        timeout_s=args.timeout,
                        pi_root=args.pi_root,
                    )
                    if solve["exit_code"] == 0 and solve["answer"].strip():
                        break
                    last_err = RuntimeError(
                        f"empty/failed solve rc={solve['exit_code']} len={len(solve['answer'].strip())}"
                    )
                except Exception as exc:
                    last_err = exc
                if attempt <= args.retries:
                    time.sleep(5 * attempt)
            if solve is None or not solve["answer"].strip():
                raise RuntimeError(f"solve failed for {slot_name}: {last_err}")

        grade = None
        if args.resume and judgment_file.is_file():
            with lock:
                print(f"[variant_smoke] reusing grade {slot_name}...", flush=True)
            grade = summarize_judgment(json.loads(judgment_file.read_text(encoding="utf-8")))
        else:
            last_err = None
            for attempt in range(1, args.retries + 2):
                try:
                    grade = grade_answer(
                        question=q,
                        answer_text=solve["answer"],
                        baseline_source=baseline_source,
                        grade_dir=slot_dir / "grade",
                        seed=20260907 + rep,
                        answer_id=slot_name,
                        custom_evidence=custom_evidence,
                        custom_source_commit=custom_source_commit,
                        pi_root=args.pi_root,
                    )
                    break
                except Exception as exc:
                    last_err = exc
                    if attempt <= args.retries:
                        time.sleep(5 * attempt)
            if grade is None:
                raise RuntimeError(f"grade failed for {slot_name}: {last_err}")

        row = {
            "repeat": rep,
            "question_id": q["id"],
            "arm": label,
            "binary": str(binary),
            "solve": {k: v for k, v in solve.items() if k != "answer"},
            "grade": grade,
        }
        with lock:
            results.append(row)
            write_checkpoint()
            print(
                f"[variant_smoke] {slot_name} ({len(results)}/{len(jobs)}): "
                f"fulfilled={grade['fulfilled']}/{grade['total_facts']} "
                f"(core {grade['core_fulfilled']}/{grade['core_total']}) "
                f"total_tok={solve['total_tokens']} non_cache={solve['non_cache_tokens']} "
                f"turns={solve['turns']} calls={solve['tool_calls']} err={solve['tool_errors']} "
                f"wall={solve['wall_seconds']}s models={solve.get('observed_models')} missed={grade['missed_ids']}",
                flush=True,
            )
        return row

    workers = max(1, min(args.concurrency, len(jobs)))
    if workers == 1:
        for job in jobs:
            try:
                run_slot(job)
            except Exception as exc:
                rep, q, label, _, _ = job
                with lock:
                    failures.append({"slot": f"r{rep}-{q['id']}-{label}", "error": str(exc)})
                    write_checkpoint()
                    print(f"[variant_smoke] FAILED r{rep}-{q['id']}-{label}: {exc}", flush=True)
    else:
        with ThreadPoolExecutor(max_workers=workers) as pool:
            fut_map = {pool.submit(run_slot, job): job for job in jobs}
            for fut in as_completed(fut_map):
                job = fut_map[fut]
                try:
                    fut.result()
                except Exception as exc:
                    rep, q, label, _, _ = job
                    with lock:
                        failures.append({"slot": f"r{rep}-{q['id']}-{label}", "error": str(exc)})
                        write_checkpoint()
                        print(f"[variant_smoke] FAILED r{rep}-{q['id']}-{label}: {exc}", flush=True)

    write_checkpoint()
    final_data = json.loads(args.output.read_text(encoding="utf-8"))
    print(json.dumps({"mean_per_repeat": final_data["mean_per_repeat"], "failures": len(failures)}, indent=2, ensure_ascii=False))
    return 1 if failures else 0


if __name__ == "__main__":
    raise SystemExit(main())
