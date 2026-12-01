# Claude Code CLI Benchmark Harness (`benchmark/claude`)

Direct-mode benchmark harness for `claude -p` (`@anthropic-ai/claude-code@2.1.332`, `claude-opus-5-5`, reasoning effort `medium`) with shared 6-arm index reuse (`codemap-search 1.1.0`, `codegraph 1.6.2`, `zvec-grep 0.2.2`, `graphify 0.9.95`, `codebase-memory-mcp 0.12.1`, `rg 15.2.0`) and fixed blind grading (`pi` `1.7.0` / `gpt-6.2-astra` `high`).

## Design

- **Shared index cache**: Uses the exact same `workspace_root`, `ZVEC_PORT=19700`, `CBM_UI_PORT=19701`, `artifacts/`, `corpus.json`, `prepared-index.json`, and `baselines/` layout as `benchmark/pi` and `benchmark/codex`. Preparation reuses already-built 6-arm indexes without re-indexing third-party MCP servers.
- **Unified outer boundary on all 6 arms**: Every arm (all 5 product arms and `rg`) runs `claude -p` inside one outer macOS Seatbelt profile (`claude-outer.sb`) + local PID-authenticated CONNECT proxy (one dedicated localhost port per arm, `19560..19565`) + `CLAUDE_CODE_SHELL` (`cli_shell.wrapper` + `ShellMonitor` authenticated via Darwin `LOCAL_PEERPID`), with `cwd` bound to the arm's read-only source checkout and pinned `rg 15.2.0` on `PATH`.
- **Auxiliary tools on product arms**: Product arms expose both `mcp__navigation__*` (+ `ListMcpResourcesTool`/`ReadMcpResourceTool` when advertised) and Claude's native `Bash`/`Read`/`Glob`/`Grep` as auxiliary tools (`auxiliary:Bash`, `auxiliary:Read`, `auxiliary:Glob`, `auxiliary:Grep` in `tool_call_counts`).
- **Zero-repository MCP bridge**: Product arms attach to the already-warm `warm_host` Unix socket via a standalone stdlib `mcp-shim` inside `private_root/bin` (`-I`, zero `PYTHONPATH`, zero read access to the benchmark repository).
- **Targets**: Select target via `BENCH_TARGET` (`grafana` default, `grafana-routes-v6`, `evidence/`, configured via `benchmark/target_specs.py`).

## Commands

```bash
# Offline unit and CUI checks (no model calls)
BENCH_TARGET=grafana python3 -m unittest benchmark.claude.checks benchmark.claude.cui_checks
node --check benchmark/claude/start.mjs

# Prepare & verify on a shared neutral cache (reuses existing 6-arm indexes)
BENCH_CLIENT=claude BENCH_TARGET=grafana BENCH_ALLOW_SHARED_CACHE=1 \
  benchmark/ops/bench_prepare.sh wsg11 all 49bf5d5bd6eed02696c8d9e1ceb8309e101671bb
```
