"""Offline execution checks for the Claude Code CLI benchmark harness; no hosted model requests."""
from __future__ import annotations

import copy
import datetime
import json
import os
import socket
import subprocess
import sys
import tempfile
import threading
import time
import unittest
from pathlib import Path
from unittest.mock import patch

from . import grading_support, pi_grader, resources, runner, settings
from .core import ContractError, digest, read_jsonl, write_json
from .responses import source_lines, text_result
from .usage import usage_metrics


def fixture_usage(input_tokens=100, output_tokens=20, cached_input_tokens=30):
    usage = {"input_tokens": input_tokens, "output_tokens": output_tokens, "cached_input_tokens": cached_input_tokens,
             "total_tokens": input_tokens + output_tokens}
    return [{"type": "token_usage_record", "payload": {"response_id": "r1", "usage": usage,
             "turn_id": "t1", "thread_id": "s1", "turn_token_usage": usage, "thread_token_usage": usage}},
            {"type": "event_msg", "payload": {"type": "token_count", "info": {"total_token_usage": usage}}}]


class BenchChecks(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory()
        self.root = Path(self.temporary.name).resolve()
        self.cache_patch = patch("benchmark.claude.settings.CACHE", self.root)
        self.cache_patch.start()
        self.addCleanup(self.cache_patch.stop)
        self.spec = settings.execution_settings()
        self.spec["preparation_only"] = False
        self.defaults = patch("benchmark.claude.runner.default_settings", side_effect=lambda: copy.deepcopy(self.spec))
        self.defaults.start()
        self.addCleanup(self.defaults.stop)

    def tearDown(self):
        self.temporary.cleanup()

    def test_subject_pin_and_claude_solver_contract(self):
        from . import route_contract as routes
        subject = routes.arm_contracts()[0]
        self.assertEqual((subject["version"], subject["git_ref"], subject["commit"]),
                         ("1.3.0", "codemap-v1.3.0", "dab5aba9bcfb86743d2cc7b7606a7cdfbd7f3453"))
        profile = routes.load_profile()
        self.assertEqual(routes.solver_measurement_modes(), ("direct",))
        self.assertEqual(routes.solver_measurement_modes("claude-opus-5-6"), ("direct",))
        self.assertEqual(len(routes.schedule("claude-opus-5-6")), 54)
        self.assertEqual(len(routes.schedule()), 54)
        self.assertEqual([s["backend"] for s in profile["solver_choices"]], ["claude_code"])
        self.assertEqual(settings.execution_settings()["grader_backend"], "pi")
        self.assertEqual(settings.execution_settings()["grader_model"], "gpt-6.2-astra")
        self.assertEqual(settings.execution_settings()["grader_reasoning_effort"], "high")
        self.assertTrue(all("-direct-" in row["id"] for row in routes.schedule()))
        pins = routes.frozen_inputs()["lock"]
        self.assertEqual(pins["revision"], 13)
        self.assertEqual(pins["cli_toolchain"]["versions"], {"codex": "0.180.0", "claude_code": "2.1.352"})
        self.assertIn("pi_toolchain", pins)

    def test_measurement_modes_schedule_and_report_are_separate(self):
        from . import route_contract as routes, route_metrics
        rows = routes.schedule()
        expected = len(routes.QUESTION_IDS) * len(routes.ARM_IDS) * routes.REPETITIONS * len(routes.solver_measurement_modes())
        self.assertEqual(len(rows), expected)
        self.assertEqual(len({row["id"] for row in rows}), expected)
        self.assertEqual([row["attempt"] for row in rows], sorted(row["attempt"] for row in rows))
        for row in rows:
            self.assertIn(f"-{row['mode']}-", row["id"])
        report = route_metrics.report(self.root, {}, [], {})
        self.assertEqual(report["schema_version"], 4)
        self.assertIsNone(report["solver_limits"])
        self.assertTrue(all(row["solver_limits"] is None for row in report["rows"]))
        self.assertIn("풀이 제한 없음", (self.root / "report/results.md").read_text())
        self.assertNotIn("budget", report["rows"][0])
        self.assertNotIn("quality", report)
        self.assertNotIn("arms", report)
        for mode in routes.solver_measurement_modes():
            for arm in routes.ARM_IDS:
                self.assertEqual(report["modes"][mode]["arms"][arm]["planned"], len(routes.QUESTION_IDS) * routes.REPETITIONS)
        models = {"solver": routes.solver_model(),
                  "grader": {"model": "fixture", "reasoning_effort": "high"}}
        observed = {**rows[0], "model": "claude-opus-5-6", "backend": "claude_code", "status": "completed",
                    "observations": {"turns": 2},
                    "claude_persisted_tool_results": {"count": 1, "bytes": 85592}}
        report = route_metrics.report(self.root, {"models": models}, [observed], {})
        self.assertEqual(report["rows"][0]["claude_persisted_tool_results"], {"count": 1, "bytes": 85592})
        self.assertIn('"bytes": 85592', (self.root / "report/results.md").read_text())

    def test_client_delivery_converts_reference_bytes_once_and_leaves_rg_defaults(self):
        from .client_delivery import output_limits
        self.assertEqual(output_limits("codemap-search"), {"reference_text_bytes": 100000, "codex_tokens": 100000, "claude_tokens": 50000})
        for arm in ("codegraph", "zvec-grep", "graphify", "codebase-memory-mcp"):
            self.assertEqual(output_limits(arm), {"reference_text_bytes": 1048576, "codex_tokens": 262144, "claude_tokens": 524288})
        self.assertTrue(all(value is None for value in output_limits("rg").values()))

    def test_per_arm_proxy_ports_are_unique(self):
        from . import isolation, route_contract as routes
        self.assertEqual(set(isolation.CLAUDE_PROXY_PORTS), set(routes.ARM_IDS))
        self.assertEqual(len(set(isolation.CLAUDE_PROXY_PORTS.values())), len(routes.ARM_IDS))

    def test_claude_permission_denial_and_explicit_private_token_file(self):
        from .claude_client import operator_token, tool_items
        events = [{"type": "system", "subtype": "permission_denied", "message": "Permission denied"},
                  {"type": "assistant", "message": {"content": [{"type": "tool_use", "id": "t1", "name": "Bash", "input": {"command": "false"}}]}},
                  {"type": "user", "message": {"content": [{"type": "tool_result", "tool_use_id": "t1", "content": "Permission denied", "is_error": True}]},
                   "tool_result_meta": [{"id": "t1", "non_execution_kind": "permission-rule"}]}]
        self.assertFalse(tool_items(events)[0]["dispatched"])
        path = self.root / "local-token"; path.write_text("local-fixture-value\n"); path.chmod(0o644)
        with patch.dict(os.environ, {"CODEMAP_BENCH_CLAUDE_TOKEN_FILE": str(path)}, clear=True):
            with self.assertRaises(ContractError):
                operator_token()
            path.chmod(0o600)
            self.assertEqual(operator_token(), ("local-fixture-value", "oauth_file"))

    def test_relay_client_metadata_preserves_native_and_fills_only_absent_budget(self):
        from .route_transport import client_tool_metadata
        native = {"name": "read", "_meta": {"anthropic/maxResultSizeChars": 100000, "other": "original"}}
        self.assertIs(client_tool_metadata(native), native)
        without = {"name": "graph_stats", "_meta": {"other": "original"}}
        result = client_tool_metadata(without)
        self.assertEqual(result["_meta"], {"other": "original", "anthropic/maxResultSizeChars": 500000})
        self.assertNotIn("anthropic/maxResultSizeChars", without["_meta"])

    def test_claude_product_and_baseline_launch_use_outer_seatbelt_and_standalone_shim(self):
        from . import claude_client, isolation
        from .pi_client import private_root
        source = self.root / "product" / "source"
        (source / ".codemap").mkdir(parents=True)
        rg_bin = self.root / "rg"
        rg_bin.write_bytes(b"rg")
        sock = self.root / "w" / "gen1" / "s"
        sock.parent.mkdir(parents=True)
        relay = {"arm": "codemap-search", "enabled_tools": ["search", "read"], "source": str(source), "rg_binary": str(rg_bin)}
        server = {"socket_path": str(sock), "instructions": "Read source."}

        # Local loopback launch for a product arm
        folder = self.root / "launch-product"; folder.mkdir()
        with patch("benchmark.claude.claude_client.executable", return_value="/usr/bin/false"), \
                patch("benchmark.claude.claude_client.managed_policy", return_value={}):
            args, cwd, env = claude_client.launch(folder, settings.execution_settings("claude-opus-5-6"), relay,
                server=server, local_endpoint="http://127.0.0.1:20752")
        self.assertEqual(cwd, source.resolve())
        self.assertEqual(args[args.index("--setting-sources") + 1], "")
        self.assertEqual(set(args[args.index("--tools") + 1].split(",")),
                         {*claude_client.NATIVE_TOOLS, *claude_client.RESOURCE_TOOLS})
        self.assertEqual(set(args[args.index("--allowedTools") + 1].split(",")),
                         {*claude_client.NATIVE_TOOLS, *claude_client.RESOURCE_TOOLS, "mcp__navigation__search", "mcp__navigation__read"})
        self.assertIn("--restricted", args)
        self.assertIn("benchmark.claude.isolation", args[2])
        self.assertEqual(env["MAX_MCP_OUTPUT_TOKENS"], "50000")
        self.assertEqual(env["ENABLE_TOOL_SEARCH"], "false")
        self.assertEqual(env["HOME"], str(private_root(folder) / "home"))
        self.assertEqual(env["TMPDIR"], str(private_root(folder) / "home/tmp"))
        self.assertEqual(env["ANTHROPIC_BASE_URL"], f"http://127.0.0.1:{isolation.CLAUDE_PROXY_PORTS['codemap-search']}")
        self.assertTrue(Path(env["CLAUDE_CODE_SHELL"]).is_file())
        mcp_cfg = json.loads((folder / "mcp-config.json").read_text())["mcpServers"]["navigation"]
        self.assertEqual(mcp_cfg["command"], str(private_root(folder) / "bin" / "mcp-shim"))
        self.assertEqual(mcp_cfg["args"], [str(sock)])
        self.assertEqual(mcp_cfg["env"], {})
        sb_text = (folder / "claude-outer.sb").read_text()
        self.assertNotIn(str(settings.REPOSITORY.resolve()), sb_text)
        self.assertIn(str(sock.parent.resolve()), sb_text)
        self.assertIn("(deny process-info*)", sb_text)
        self.assertIn("(deny signal)", sb_text)
        self.assertTrue(claude_client.cleanup_private(folder, cwd, env)["complete"])

        # Production product launch refuses missing token and refuses missing socket_path
        folder = self.root / "launch-no-token"; folder.mkdir()
        with patch("benchmark.claude.claude_client.executable", return_value="/usr/bin/false"), \
                patch("benchmark.claude.claude_client.managed_policy", return_value={}), \
                patch("benchmark.claude.claude_client.operator_token", return_value=(None, "missing")):
            with self.assertRaisesRegex(ContractError, "All Claude arms require"):
                claude_client.launch(folder, settings.execution_settings("claude-opus-5-6"), relay, server=server)
        folder = self.root / "launch-no-socket"; folder.mkdir()
        with patch("benchmark.claude.claude_client.executable", return_value="/usr/bin/false"), \
                patch("benchmark.claude.claude_client.managed_policy", return_value={}), \
                patch("benchmark.claude.claude_client.operator_token", return_value=("fixture-value", "oauth_env")):
            with self.assertRaisesRegex(ContractError, "isolated Unix socket shim"):
                claude_client.launch(folder, settings.execution_settings("claude-opus-5-6"), relay,
                                     server={"command": "/usr/bin/false", "args": [], "env": {}})

        # Production product launch succeeds with socket_path and operator token
        folder = self.root / "launch-prod"; folder.mkdir()
        with patch("benchmark.claude.claude_client.executable", return_value="/usr/bin/false"), \
                patch("benchmark.claude.claude_client.managed_policy", return_value={}), \
                patch("benchmark.claude.claude_client.operator_token", return_value=("fixture-value", "oauth_env")):
            args, cwd, env = claude_client.launch(folder, settings.execution_settings("claude-opus-5-6"), relay, server=server)
        self.assertEqual(env["CLAUDE_CODE_OAUTH_TOKEN"], "fixture-value")
        self.assertEqual(env["HTTPS_PROXY"], f"http://127.0.0.1:{isolation.CLAUDE_PROXY_PORTS['codemap-search']}")
        self.assertNotIn("ANTHROPIC_BASE_URL", env)
        self.assertTrue(claude_client.cleanup_private(folder, cwd, env)["complete"])

        # Baseline rg arm uses port 19565 and native tools only
        rg_source = self.root / "rgarm" / "source"
        rg_source.mkdir(parents=True)
        rg_spec = settings.execution_settings("claude-opus-5-6")
        rg_spec["native_agent"] = claude_client.configuration(rg_source, rg_bin)
        folder = self.root / "launch-rg"; folder.mkdir()
        with patch("benchmark.claude.claude_client.executable", return_value="/usr/bin/false"), \
                patch("benchmark.claude.claude_client.managed_policy", return_value={}):
            args, cwd, env = claude_client.launch(folder, rg_spec, None, local_endpoint="http://127.0.0.1:20753")
        self.assertEqual(cwd, rg_source.resolve())
        self.assertEqual(set(args[args.index("--tools") + 1].split(",")), set(claude_client.NATIVE_TOOLS))
        self.assertEqual(env["ANTHROPIC_BASE_URL"], f"http://127.0.0.1:{isolation.CLAUDE_PROXY_PORTS['rg']}")
        self.assertEqual(json.loads((folder / "mcp-config.json").read_text()), {"mcpServers": {}})
        self.assertTrue(claude_client.cleanup_private(folder, cwd, env)["complete"])

    def test_claude_operator_token_errors_hide_paths_and_env_is_consumed(self):
        from . import claude_client, core
        with patch.object(claude_client, "_ENV_TOKEN", None), patch.dict(os.environ, {}, clear=True):
            missing = self.root / "sensitive-location"
            os.environ["CODEMAP_BENCH_CLAUDE_TOKEN_FILE"] = str(missing)
            with self.assertRaises(ValueError) as error:
                claude_client.operator_token()
            self.assertNotIn(str(missing), str(error.exception))
            self.assertIsNone(error.exception.__cause__)
            linked = self.root / "linked-token"
            linked.symlink_to(missing)
            os.environ["CODEMAP_BENCH_CLAUDE_TOKEN_FILE"] = str(linked)
            with self.assertRaises(ValueError) as error:
                claude_client.operator_token()
            self.assertNotIn(str(linked), str(error.exception))
            os.environ.pop("CODEMAP_BENCH_CLAUDE_TOKEN_FILE")
            os.environ["CLAUDE_CODE_OAUTH_TOKEN"] = "fixture-value"
            self.assertEqual(core.command([sys.executable, "-c", "import os; print('CLAUDE_CODE_OAUTH_TOKEN' in os.environ)"]).strip(), "False")
            self.assertEqual(claude_client.operator_token(), ("fixture-value", "oauth_env"))
            self.assertNotIn("CLAUDE_CODE_OAUTH_TOKEN", os.environ)
            self.assertEqual(claude_client.environment()["CLAUDE_CODE_OAUTH_TOKEN"], "fixture-value")
            self.assertEqual(claude_client.operator_token(), ("fixture-value", "oauth_env"))

    def test_claude_cleanup_removes_all_private_home_residue_without_reading_it(self):
        from . import claude_client
        from .pi_client import private_root, claude_project_slug
        folder = self.root / "private"; folder.mkdir()
        workspace = private_root(folder) / "work"; workspace.mkdir()
        home = private_root(folder) / "home"; home.mkdir()
        env = {"HOME": str(home)}
        claude_client.prepare_private(folder, workspace, env)
        project = home / ".claude/projects" / claude_project_slug(workspace)
        project.mkdir(parents=True)
        (project / "session.jsonl").write_text(json.dumps({"cwd": str(workspace), "type": "user"}) + "\n")
        output = project / "session/tool-results/result.txt"; output.parent.mkdir(parents=True); output.write_text("a" * 600000)
        for name in (".claude/backups/backup", "Library/Caches/claude-cli-nodejs/local/mcp-logs-navigation/log", ".claude.json"):
            path = home / name; path.parent.mkdir(parents=True, exist_ok=True); path.write_bytes(b"\xff")
        result = claude_client.cleanup_private(folder, workspace, env)
        self.assertTrue(result["complete"])
        self.assertTrue(result["operator_home_observation"]["passed"])
        self.assertFalse(home.exists())
        self.assertEqual(result["claude_persisted_tool_results"], {"count": 1, "bytes": 600000})
        self.assertEqual(result["private_home_residue"]["files"], 5)
        self.assertEqual(result["private_home_residue"]["categories"][".claude/backups"]["files"], 1)

    def test_claude_operator_home_observation_fails_only_on_harness_related_entries(self):
        from .claude_client import operator_home_observation, operator_home_state
        from .pi_client import claude_project_slug
        home, cache = self.root / "operator-home", self.root / "cache"
        workspace = cache / "0123456789abcdef/work"
        def write(relative, text="x"):
            path = home / relative; path.parent.mkdir(parents=True, exist_ok=True); path.write_text(text); return path
        own = ".claude/projects/" + claude_project_slug(workspace)
        older_slug = claude_project_slug(cache / "fedcba9876543210/source")
        older = "Library/Caches/claude-cli-nodejs/" + older_slug + "/mcp-logs-navigation/old.jsonl"
        write(older)
        other = write(".claude/projects/-unrelated-work/b.jsonl")
        with patch.object(settings, "CACHE", cache), patch("pathlib.Path.home", return_value=home):
            before = operator_home_state([workspace])
            self.assertNotIn("-unrelated-work", json.dumps(before))
            other.write_text("xy"); write(".claude/projects/-unrelated-work/new.jsonl"); write(".claude.json", "{}")
            observed = operator_home_observation(before, [workspace])
            self.assertTrue(observed["passed"])
            self.assertEqual(observed["harness_related_preexisting"], [older_slug])
            self.assertTrue(observed["concurrent_session_changes"]["changed"])
            self.assertTrue(observed["concurrent_session_changes"]["claude_json_changed"])
            self.assertNotIn("-unrelated-work", json.dumps(observed))
            write(own + "/leak.jsonl")
            leaked = operator_home_observation(before, [workspace])
            self.assertFalse(leaked["passed"])
            self.assertIn(own + "/leak.jsonl", leaked["harness_related_changes"]["new"])
            before = operator_home_state([workspace])
            write(older, "changed")
            self.assertEqual(operator_home_observation(before, [workspace])["harness_related_changes"]["changed"], [older])
            real_lstat = os.lstat
            def vanishing(path, *args, **kwargs):
                if str(path).endswith("new.jsonl"):
                    raise FileNotFoundError(path)
                return real_lstat(path, *args, **kwargs)
            with patch("benchmark.claude.claude_client.os.lstat", side_effect=vanishing):
                self.assertTrue(operator_home_observation(before, [workspace])["harness_related_changes"]["changed"])

    def test_claude_context_audit_tools_and_replay_socket_server_discover(self):
        from . import claude_client, cli_audit
        spec = {"solver_backend": "claude_code"}
        native_only = {"tools": [{"name": name} for name in claude_client.NATIVE_TOOLS]}
        self.assertEqual(cli_audit.audit_tools(native_only, spec, None, {}), [])
        product_no_res = {"tools": [{"name": name} for name in (*claude_client.NATIVE_TOOLS, "mcp__navigation__read")]}
        self.assertEqual(cli_audit.audit_tools(product_no_res, spec, {"enabled_tools": ["read"]}, {}), [])
        product_with_res = {"tools": [{"name": name} for name in (*claude_client.NATIVE_TOOLS, *claude_client.RESOURCE_TOOLS, "mcp__navigation__read")]}
        self.assertEqual(cli_audit.audit_tools(product_with_res, spec, {"enabled_tools": ["read"]},
                         {"initialize": {"capabilities": {"resources": {}}}}), [])
        # Extra resource tools when server does not advertise resources are rejected.
        self.assertTrue(cli_audit.audit_tools(product_with_res, spec, {"enabled_tools": ["read"]}, {}))
        # Missing native tools on product arm is rejected.
        self.assertTrue(cli_audit.audit_tools({"tools": [{"name": "mcp__navigation__read"}]}, spec, {"enabled_tools": ["read"]}, {}))
        # Disallowed Edit tool is rejected.
        self.assertTrue(cli_audit.audit_tools({"tools": [*product_no_res["tools"], {"name": "Edit"}]}, spec, {"enabled_tools": ["read"]}, {}))

        # ReplaySocketServer responds cleanly to pre-init server/discover with -32601.
        with tempfile.TemporaryDirectory(dir="/private/tmp") as td:
            sock_path = Path(td) / "m"
            req_log = Path(td) / "reqs.jsonl"
            replay_data = {"initialize": {"protocolVersion": "2025-03-26", "capabilities": {}, "serverInfo": {"name": "demo"}},
                           "tools": [{"name": "search"}]}
            server = cli_audit.ReplaySocketServer(sock_path, replay_data, req_log)
            try:
                with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as conn:
                    conn.settimeout(5)
                    conn.connect(str(sock_path))
                    conn.sendall(b'{"jsonrpc":"2.0","id":0,"method":"server/discover","params":{}}\n')
                    conn.sendall(b'{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}\n')
                    conn.sendall(b'{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}\n')
                    conn.shutdown(socket.SHUT_WR)
                    lines = [json.loads(line) for line in conn.makefile("rb").read().splitlines()]
                self.assertEqual(lines[0]["error"]["code"], -32601)
                self.assertEqual(lines[1]["result"]["serverInfo"]["name"], "demo")
                self.assertEqual(lines[2]["result"]["tools"], [{"name": "search"}])
            finally:
                server.close()
            self.assertFalse(sock_path.exists())

    def test_claude_product_arm_metrics_record_auxiliary_native_tools_and_mcp_calls(self):
        from . import route_metrics
        folder = self.root / "claude-product-metrics"; folder.mkdir()
        write_json(folder / "runtime.json", {"backend": "claude_code", "record_collection_complete": True,
            "exit_code": 0, "started_monotonic": 10.0, "model_exited_monotonic": 15.0,
            "shutdown": {"relay_cleanup": {"complete": True}, "partial_jsonl_files": []}})
        write_json(folder / "relay-settings.json", {"arm": "codemap-search", "source": str(self.root),
            "enabled_tools": ["search"], "auxiliaries": []})
        relay_rows = [
            {"event": "attempt", "id": "call-1", "client_request_id": "1", "arm": "codemap-search",
             "tool": "search", "arguments": {"query": "foo"}, "is_auxiliary": False, "started_monotonic": 11.0},
            {"event": "request", "id": "call-1", "client_request_id": "1", "arm": "codemap-search",
             "tool": "search", "arguments": {"query": "foo"}, "is_auxiliary": False, "started_monotonic": 11.0},
            {"event": "result", "id": "call-1", "raw_result": {"content": [{"type": "text", "text": "hit"}]},
             "relay_result": {"content": [{"type": "text", "text": "hit"}]}, "raw_json_bytes": 40, "relay_json_bytes": 40,
             "finished_monotonic": 11.4},
            {"event": "terminal", "id": "call-1", "status": "success", "dispatched": True, "budget_consumed": True,
             "finished_monotonic": 11.4},
            {"event": "budget", "id": "call-1", "count": 1},
        ]
        (folder / "relay.jsonl").write_text("".join(json.dumps(r) + "\n" for r in relay_rows))
        events = [
            {"type": "system", "subtype": "init", "model": "claude-opus-5-6"},
            {"type": "assistant", "message": {"id": "m1", "model": "claude-opus-5-6",
             "usage": {"input_tokens": 100, "output_tokens": 20, "cache_read_input_tokens": 0, "cache_creation_input_tokens": 0},
             "content": [
                 {"type": "tool_use", "id": "tu_mcp", "name": "mcp__navigation__search", "input": {"query": "foo"}},
                 {"type": "tool_use", "id": "tu_bash", "name": "Bash", "input": {"command": "rg foo"}},
                 {"type": "tool_use", "id": "tu_read", "name": "Read", "input": {"file_path": "a.go"}},
             ]}},
            {"type": "user", "message": {"role": "user", "content": [
                {"type": "tool_result", "tool_use_id": "tu_mcp", "content": "hit"},
                {"type": "tool_result", "tool_use_id": "tu_bash", "content": "a.go:1:foo"},
                {"type": "tool_result", "tool_use_id": "tu_read", "content": "package a"},
            ]}},
            {"type": "result", "subtype": "success", "is_error": False, "result": "Done",
             "usage": {"input_tokens": 100, "output_tokens": 20, "cache_read_input_tokens": 0, "cache_creation_input_tokens": 0}},
        ]
        (folder / "events.jsonl").write_text("".join(json.dumps(e) + "\n" for e in events))
        (folder / "claude-session-1.jsonl").write_text(json.dumps(
            {"type": "cost-state", "totalAPIDuration": 1200, "totalToolDuration": 900}) + "\n")
        calls, complete, host_calls, violations = route_metrics.normalize_claude_calls(folder)
        self.assertTrue(complete)
        self.assertEqual(violations, [])
        self.assertEqual(host_calls, 3)
        summary = route_metrics.finish_execution(folder, {"id": "slot-1"}, {"status": "completed", "conditions_valid": True, "elapsed_seconds": 5.0})
        self.assertEqual(summary["tool_call_counts"], {"native:search": 1, "auxiliary:Bash": 1, "auxiliary:Read": 1})
        self.assertEqual(summary["exploration_attempts"]["total"], 3)
        self.assertEqual(summary["observations"]["model_seconds"], 1.2)
        self.assertEqual(summary["observations"]["tool_seconds"], 0.9)
        self.assertAlmostEqual(summary["observations"]["observed_tool_seconds"], 0.4)

        # Unapproved Edit tool produces a violation.
        events[1]["message"]["content"].append({"type": "tool_use", "id": "tu_edit", "name": "Edit", "input": {}})
        events[2]["message"]["content"].append({"type": "tool_result", "tool_use_id": "tu_edit", "content": "denied", "is_error": True})
        (folder / "events.jsonl").write_text("".join(json.dumps(e) + "\n" for e in events))
        _, _, _, violations = route_metrics.normalize_claude_calls(folder)
        self.assertEqual(len(violations), 1)
        self.assertEqual(violations[0]["name"], "Edit")

    def test_proxy_peer_pid_matches_client_endpoint_not_server_or_ambiguous_owner(self):
        from .isolation import proxy_peer_pid
        output = "p21\nn127.0.0.1:20798->127.0.0.1:51000\np22\nn127.0.0.1:51000->127.0.0.1:20798\n"
        with patch("benchmark.claude.isolation.subprocess.run", return_value=subprocess.CompletedProcess([], 0, output)):
            self.assertEqual(proxy_peer_pid(("127.0.0.1", 51000), ("127.0.0.1", 20798)), 22)
        output += "p23\nn127.0.0.1:51000->127.0.0.1:20798\n"
        with patch("benchmark.claude.isolation.subprocess.run", return_value=subprocess.CompletedProcess([], 0, output)):
            self.assertIsNone(proxy_peer_pid(("127.0.0.1", 51000), ("127.0.0.1", 20798)))
        with patch("benchmark.claude.isolation.subprocess.run", side_effect=subprocess.TimeoutExpired("lsof", 5)):
            self.assertIsNone(proxy_peer_pid(("127.0.0.1", 51000), ("127.0.0.1", 20798)))

    @unittest.skipUnless(sys.platform == "darwin", "TCP owner verification uses Darwin lsof")
    def test_claude_proxy_allows_only_authenticated_cli_socket_owner(self):
        import selectors
        import socketserver
        class Echo(socketserver.BaseRequestHandler):
            def handle(self):
                self.request.settimeout(5)
                self.request.sendall(self.request.recv(16))
        class Local(socketserver.TCPServer):
            allow_reuse_address = True
        with Local(("127.0.0.1", 20797), Echo) as upstream:
            upstream.timeout = 5
            thread = threading.Thread(target=upstream.handle_request); thread.start()
            log = self.root / "proxy.jsonl"
            code = ("import socket; from pathlib import Path; from benchmark.claude.isolation import _serve_proxy; "
                    "original=socket.create_connection; "
                    "socket.create_connection=lambda target,timeout: original(('127.0.0.1',20797),timeout) "
                    "if target==('api.anthropic.com',443) else (_ for _ in ()).throw(ValueError('unexpected upstream')); "
                    f"_serve_proxy(20798,Path({str(log)!r}),{os.getpid()})")
            proxy = subprocess.Popen([sys.executable, "-c", code], stdout=subprocess.PIPE, stderr=subprocess.PIPE)
            try:
                with selectors.DefaultSelector() as selector:
                    selector.register(proxy.stdout, selectors.EVENT_READ)
                    self.assertTrue(selector.select(5), "proxy did not start")
                    self.assertEqual(proxy.stdout.readline(), b"ready\n")
                with socket.create_connection(("127.0.0.1", 20798), timeout=5) as connection:
                    connection.sendall(b"CONNECT api.anthropic.com:443 HTTP/1.1\r\n\r\n")
                    self.assertIn(b"200 Connection Established", connection.recv(4096))
                    connection.sendall(b"echo")
                    self.assertEqual(connection.recv(16), b"echo")
                for request in ("CONNECT api.anthropic.com:443 HTTP/1.1\r\n\r\n", "GET / HTTP/1.1\r\n\r\n"):
                    child_code = ("import socket; s=socket.create_connection(('127.0.0.1',20798),timeout=5); "
                                  f"s.sendall({request.encode()!r}); print(s.recv(4096).decode())")
                    child = subprocess.run([sys.executable, "-c", child_code], capture_output=True, text=True, timeout=10)
                    self.assertEqual(child.returncode, 0, child.stderr)
                    self.assertIn("403 Forbidden", child.stdout)
                rows = read_jsonl(log)
                self.assertTrue(rows[0]["permitted"])
                self.assertEqual(rows[0]["peer_pid"], os.getpid())
                self.assertEqual(len(rows), 3)
                self.assertTrue(all(not row["permitted"] and row["reason"] == "not_cli_socket_owner" for row in rows[1:]))
            finally:
                proxy.terminate()
                try:
                    proxy.communicate(timeout=5)
                except subprocess.TimeoutExpired:
                    proxy.kill(); proxy.communicate(timeout=5)
                thread.join(timeout=6)
            self.assertFalse(thread.is_alive())

    def test_cli_context_audit_covers_native_instructions_and_every_snapshot(self):
        from . import cli_audit, route_contract as routes
        inventory = {"initialize": {"instructions": "Use codemap for source."}, "tools": [{"name": "read", "description": "codemap source read"}]}
        request = {"system": "Use codemap for source.", "tools": [{"name": "mcp__navigation__read", "description": "codemap source read"}],
                   "messages": [{"role": "user", "content": "Inspect source."}]}
        self.assertEqual(cli_audit.audit_request(request, inventory), [])
        request["messages"][0]["content"] = "Use codemap for source."
        self.assertTrue(cli_audit.audit_request(request, inventory))
        self.assertTrue(cli_audit.audit_request({"messages": [{"role": "user", "content": str(Path.home())}]}, {}))
        folder = self.root / "session"; folder.mkdir(parents=True)
        rows = [{"type": "attachment", "attachment": {"type": "prompt_snapshot", "systemPrompt": ["Use codemap for source."]}},
                {"type": "user", "message": {"role": "user", "content": "Inspect source."}},
                {"type": "user", "message": {"role": "user", "content": [{"type": "tool_result", "content": f"{routes.TARGET_FORBIDDEN_WORD} source body"}]}}]
        path = folder / "claude-session-local.jsonl"
        path.write_text("".join(json.dumps(r) + "\n" for r in rows))
        self.assertTrue(cli_audit.audit_session(folder, inventory, "claude_code")["passed"])
        rows.append({"type": "attachment", "attachment": {"type": "prompt_snapshot", "systemPrompt": [f"{routes.TARGET_FORBIDDEN_WORD} hint"]}})
        path.write_text("".join(json.dumps(r) + "\n" for r in rows))
        self.assertFalse(cli_audit.audit_session(folder, inventory, "claude_code")["passed"])

    def test_schedule_workers_serializes_arms_and_rounds(self):
        from . import execution, route_contract as routes
        from types import SimpleNamespace
        lock = threading.Lock()
        active, finished, maximum = set(), [], [0]
        rows = routes.schedule()
        def worker(row):
            with lock:
                self.assertNotIn(row["arm"], active)
                self.assertTrue(all(r in finished for r in [s["id"] for s in rows if s["attempt"] < row["attempt"]]))
                active.add(row["arm"])
                maximum[0] = max(maximum[0], len(active))
            time.sleep(.002)
            with lock:
                active.remove(row["arm"])
                finished.append(row["id"])
        coordinator = SimpleNamespace(drain=lambda: None, fatal=False, ledger={})
        execution.schedule_workers(rows, coordinator, threading.Event(), worker, solver_rounds=True)
        self.assertNotIn("error", coordinator.ledger)
        self.assertEqual(len(finished), len(rows))
        self.assertLessEqual(maximum[0], 4)

    def test_pi_audit_native_provenance_never_exempts_user_or_paths(self):
        from . import pi_audit, pi_client
        native = {"initialize": {"instructions": "Use CodeGraph to inspect source."}, "tools": []}
        body = {"instructions": pi_client.server_instructions_prompt(native["initialize"]["instructions"]),
                "input": [{"role": "user", "content": "Inspect source."}]}
        self.assertEqual(pi_audit.audit_request(body, native), [])
        self.assertTrue(pi_audit.audit_system({"sections": {"preamble": "Use CodeGraph to inspect source."}}, native))
        body["input"][0]["content"] = "Use CodeGraph to inspect source."
        self.assertTrue(pi_audit.audit_request(body, native))
        from . import route_contract as routes
        self.assertTrue(pi_audit.audit_text(f"SMOKE {routes.TARGET_FORBIDDEN_WORD} alerting-alertmanager"))
        text = "Source: file:///tmp/%62ench/private.txt"
        native["initialize"]["instructions"] = text
        self.assertTrue(any(v["kind"] == "absolute_path" for v in pi_audit.audit_text(text, inventory=native, product_owned=True)))
        body = {"instructions": "neutral", "metadata": {"path": "/tmp/graphify/data"}}
        self.assertTrue(pi_audit.audit_request(body, {}))

    def test_read_ranges_policy_uses_each_advertised_path_without_rewriting(self):
        from .isolation import RelayPolicy
        source = self.root / "source"
        source.mkdir()
        (source / "a.py").write_text("pass\n")
        schema = {"name": "read", "inputSchema": {"properties": {"file_path": {"type": "string"},
                  "ranges": {"type": "array", "minItems": 1, "maxItems": 20}}}}
        policy = RelayPolicy("codemap-search", {"source": str(source)}, [schema], tracked=["a.py"])
        for alias in ("file_path", "filePath", "file-path", "FilePath", "path", "file", "query"):
            args = {"ranges": [{alias: "a.py", "offset": 1, "limit": 1}, {alias: (source / "a.py").as_uri()}]}
            original = copy.deepcopy(args)
            policy.validate("read", args)
            self.assertEqual(args, original)
            for bad in ("../private", ".git/config", "/tmp/private"):
                with self.assertRaises(ContractError):
                    policy.validate("read", {"ranges": [{alias: "a.py"}, {alias: bad}]})
        for args in ({"ranges": []}, {"ranges": [{"file_path": "a.py"}] * 21},
                     {"ranges": [{"file_path": "a.py"}], "file_path": "a.py"},
                     {"ranges": [{"path": "a.py", "file": "../private"}]}):
            with self.assertRaises(ContractError):
                policy.validate("read", args)
        for window in ({"start_line": "1", "end_line": "2"}, {"startLine": "1", "end-line": "2"},
                       {"start": 1, "end": 2}, {"offset": "1", "limit": "2"}):
            for args in ({"filePath": "a.py", **window}, {"ranges": [{"file-path": "a.py", **window}]}):
                before = copy.deepcopy(args)
                policy.validate("read", args)
                self.assertEqual(args, before)
        for args in ({"file_path": "a.py", "filePath": "../private"}, {"filePath": "a.py", "unknownWindow": 1},
                     {"ranges": [{"filePath": "a.py", "unknownWindow": 1}]}):
            with self.assertRaises(ContractError):
                policy.validate("read", args)
        nullable = {"file_path": "a.py", "ranges": None}
        policy.validate("read", nullable)
        self.assertEqual(nullable, {"file_path": "a.py", "ranges": None})
        with self.assertRaises(ContractError):
            policy.validate("read", {"file_path": "../private", "ranges": None})
        schema["inputSchema"]["properties"].pop("ranges")
        with self.assertRaises(ContractError):
            policy.validate("read", {"ranges": [{"file_path": "a.py"}]})

    def test_snapshot_tracks_dirty_new_deleted_and_git_reference(self):
        repo = self.root / "repo"
        crate = repo / "apps/codemap-search"
        crate.mkdir(parents=True)
        (crate / "Cargo.toml").write_text('[package]\nname="codemap-search"\nversion="1.0.0"\n')
        (crate / "Cargo.lock").write_text("version = 3\n")
        (crate / "old.rs").write_text("old\n")
        def git(*args):
            return subprocess.check_output(["git", *args], cwd=repo, stderr=subprocess.DEVNULL, text=True)
        git("init", "-q")
        git("add", ".")
        git("-c", "user.name=fixture", "-c", "user.email=fixture@example.invalid", "commit", "-qm", "fixture")
        (crate / "old.rs").unlink()
        (crate / "new.rs").write_text("new\n")
        (crate / "target").mkdir()
        (crate / "target/cache").write_text("ignored")
        with patch.object(settings, "REPOSITORY", repo):
            current = resources.snapshot_product({"path": "apps/codemap-search"}, self.root / "snapshot")
            frozen = resources.snapshot_product({"git_ref": "HEAD"}, self.root / "git-snapshot")
        self.assertTrue(current["dirty"])
        self.assertIn("new.rs", current["files"])
        self.assertNotIn("old.rs", current["files"])
        self.assertNotIn("target/cache", current["files"])
        self.assertNotEqual(current["source_sha256"], frozen["source_sha256"])
        self.assertIn("old.rs", frozen["files"])

    def test_solver_contract_prompt_and_readiness_require_unlimited_execution(self):
        from . import execution, route_contract as routes, route_prepare
        profile = routes.load_profile()
        self.assertIsNone(profile["limits"])
        self.assertNotIn("token_limit_basis", profile)
        self.assertIsNone(settings.execution_settings()["limits"])
        self.assertEqual(profile["grader_timeout_seconds"], 300)
        question = routes.solver_questions()[0]
        prompt = execution.answer_prompt(profile, question)
        self.assertEqual(prompt, runner.ANSWER_PROMPT + "\n" + question["prompt"])
        self.assertNotIn("실행 제한은", prompt)
        old = {**profile, "limits": {"elapsed_seconds": 300, "exploration_calls": 80, "total_tokens": 500000},
               "token_limit_basis": "input_excluding_cache_reads_plus_output"}
        path = self.root / "old-profile.json"
        write_json(path, old)
        with patch.object(routes, "PROFILE_PATH", path), self.assertRaises(ContractError):
            routes.load_profile()
        condition = {"contract_hash": "old-contract"}
        record = {**condition, "plan_id": digest(condition)[:32], "status": "prepared_not_executed",
                  "technical_ready": True, "execution_authorized": False}
        with patch.object(route_prepare, "plan_condition", return_value=condition):
            with self.assertRaisesRegex(ContractError, "route 실행 계약 변경"):
                route_prepare.verify_readiness(record)

    def test_authorize_run_keeps_grader_timeout_separate_from_solver_limits(self):
        from . import execution, route_contract as routes, route_prepare
        from .core import file_digest, read_json
        condition = {"contract_hash": routes.contract()["contract_hash"]}
        planned = routes.schedule()
        prepared = {"plan_id": digest(condition)[:32], "models": {"solver": routes.solver_model()},
                    "planned_runs": planned,
                    "execution_specs": {routes.execution_key(arm, mode): settings.execution_settings()
                                        for arm in routes.ARM_IDS for mode in routes.solver_measurement_modes()},
                    "solver_inputs": {row["id"]: {"sha256": "fixture"} for row in planned}}
        path = self.root / "readiness.json"
        write_json(path, prepared)
        approval = {"confirmed": True, "actor": "offline fixture", "plan_id": prepared["plan_id"],
                    "readiness_sha256": file_digest(path), "solver_model": prepared["models"]["solver"]["model"]}
        with patch.object(route_prepare, "plan_condition", return_value=condition), \
                patch.object(routes, "PREPARATION", self.root / "preparation"):
            root, manifest = execution.authorize_run(prepared, path, approval)
        self.assertEqual(manifest["grader_timeout_seconds"], 300)
        self.assertTrue(all(spec["limits"] is None and not spec["preparation_only"] for spec in manifest["run_specs"].values()))
        self.assertTrue(all(spec["preparation_only"] for spec in prepared["execution_specs"].values()))
        self.assertTrue(all(row["solver_limits"] is None for row in read_json(root / "ledger.json")["slots"]))

    def test_native_relay_counts_over_80_calls_and_still_honors_stop(self):
        from .route_transport import NativeRelay, append_jsonl
        relay = NativeRelay({"arm": "codemap-search", "source": str(self.root), "log": str(self.root / "relay.jsonl")})
        for ident in range(82):
            request = relay.admit(ident, "tools/call", {"name": "read", "arguments": {}}, lambda: None)
            append_jsonl(relay.log, {**request, "event": "terminal", "status": "completed"})
        self.assertEqual(relay.count, 82)
        self.assertEqual(relay.dispatched, 82)
        self.assertFalse((self.root / "stop.json").exists())
        write_json(self.root / "stop.json", {"reason": "interrupted"})
        with self.assertRaisesRegex(ContractError, "실행 중단 이후"):
            relay.admit(83, "tools/call", {"name": "read"}, lambda: None)
        self.assertEqual(relay.dispatched, 82)
        self.assertFalse(any("limit_calls" in row or row.get("event") == "limit" for row in read_jsonl(relay.log)))

    def test_pi_grader_retains_its_separate_timeout(self):
        spec = settings.execution_settings()
        spec.update(preparation_only=False, grader_timeout_seconds=.2)
        cli = self.root / "slow_pi.py"
        cli.write_text("import sys, time\nsys.stdin.read()\ntime.sleep(10)\n")
        tools = {"node": sys.executable, "pi_cli": str(cli), "versions": {"pi": "fixture"}}
        with patch.object(pi_grader.tool_artifacts, "pi_toolchain", return_value=tools), \
                patch.object(pi_grader.pi_client, "operator_token", return_value="fixture-token"):
            result = runner.execute_model(self.root / "grader-timeout", "fixture", settings=spec,
                                          grading=True, output_schema={})
        self.assertEqual(result["status"], "timeout")
        self.assertFalse(result["conditions_valid"])
        self.assertLess(result["elapsed_seconds"], 5)

    def test_explicit_settings_version_and_usage_reach_execution(self):
        spec = settings.execution_settings("claude-opus-5-6")
        spec["preparation_only"] = False
        spec["grader_timeout_seconds"] = 3
        cli = self.root / "fake_pi.py"
        cli.write_text('''import json, sys
sys.stdin.read()
print(json.dumps({"type":"message_end", "message":{"role":"assistant", "provider":"openai-codex",
    "model":"gpt-6.2-astra", "stopReason":"stop", "content":[{"type":"text", "text":"{}"}],
    "usage":{"input":70, "output":20, "cacheRead":30, "cacheWrite":0, "totalTokens":120}}}))
print(json.dumps({"type":"agent_settled", "aborted":False}))
''')
        tools = {"node": sys.executable, "pi_cli": str(cli), "versions": {"pi": "pi fixture-1.7.0"}}
        with patch.object(pi_grader.tool_artifacts, "pi_toolchain", return_value=tools, create=True), \
                patch.object(pi_grader.pi_client, "operator_token", return_value="fixture-token"):
            result = runner.execute_model(self.root / "session", "fixture", settings=spec, grading=True,
                                          output_schema={}, usage_drain_seconds=0, agent_version="claude fixture")
        self.assertTrue(result["conditions_valid"])
        self.assertEqual(result["status"], "completed")
        self.assertEqual(result["model"], "gpt-6.2-astra")
        self.assertEqual(result["backend"], "pi")
        self.assertEqual(result["provider"], "openai-codex")
        self.assertEqual(result["agent_version"], "pi fixture-1.7.0")
        self.assertEqual(result["harness_attempts"], 1)
        self.assertEqual(result["usage_collection"]["drain_seconds"], 0)
        self.assertEqual(result["usage"]["total_tokens"]["value"], 120)

    def test_masking_keeps_original(self):
        source = self.root / "source"
        (source / "pkg").mkdir(parents=True)
        (source / "pkg/gold.go").write_text("gold\n")
        (source / "pkg/other.go").write_text("\n".join(map(str, range(100))))
        raw = f"근거 [{source}/pkg/other.go:10-20]({source}/pkg/other.go:10)"
        run = {"id": "sample", "answer": raw, "source_snapshot": str(source)}
        _, masked, replacements, _, flags = grading_support.mask_answer(run, source, self.root, seed=self.spec["seed"])
        restored = masked
        for original, anonymous in reversed(replacements):
            restored = restored.replace(anonymous, original)
        self.assertEqual(raw, restored)
        self.assertFalse(flags)

    def test_source_inventory_rejects_untracked_and_ignored_before_indexing(self):
        from . import execution, tool_indexes
        source = self.root / "grafana"
        source.mkdir()
        (source / "tracked.py").write_text("pass\n")
        (source / ".gitignore").write_text(".codemap/\nignored.txt\n")
        def git(*args):
            return subprocess.check_output(["git", *args], cwd=source, stderr=subprocess.DEVNULL, text=True)
        git("init", "-q")
        git("add", ".")
        git("-c", "user.name=fixture", "-c", "user.email=fixture@example.invalid", "commit", "-qm", "fixture")
        inventory = tool_indexes.tracked_manifest(source)
        corpus = {"source": str(source), "files": inventory, "source_sha256": digest(inventory)}
        state = {"id": "codemap-search", "source": str(source)}
        for name in ("untracked.txt", "ignored.txt", ".codemap/config.toml"):
            path = source / name
            path.parent.mkdir(exist_ok=True)
            path.write_text("fixture")
            with self.assertRaisesRegex(ContractError, name):
                tool_indexes.tracked_manifest(source)
            with self.assertRaisesRegex(ContractError, name):
                execution.verify_source(state, corpus)
            with patch.object(tool_indexes.settings, "CACHE", self.root), \
                 patch.object(tool_indexes.routes, "PREPARATION", self.root / "preparation"), \
                 patch.object(tool_indexes.routes, "SOURCE_COMMIT", git("rev-parse", "HEAD").strip()), \
                 patch.object(tool_indexes.routes, "SOURCE_DIR_NAME", "grafana"), \
                 patch.object(tool_indexes.routes, "contract", return_value={"contract_hash": "fixture"}), \
                 patch.object(tool_indexes, "read_json", return_value={"contract_hash": "fixture"}):
                with self.assertRaisesRegex(ContractError, name):
                    tool_indexes.prepare_source(emit=lambda _: None)
            with patch.object(tool_indexes, "workspace_root", return_value=self.root / "copy"):
                with self.assertRaisesRegex(ContractError, name):
                    tool_indexes.workspace("codemap-search", corpus)
                self.assertFalse((self.root / "copy/source").exists())
            if name.startswith(".codemap/"):
                self.assertEqual(tool_indexes.tracked_manifest(source, allowed_metadata={".codemap"}), inventory)
            path.unlink()
        tool_indexes.verify_source_inventory(source, inventory)
        destination = self.root / "copy/source"
        runner.copy_source(source, destination)
        (destination / "ignored.txt").write_text("contaminated work copy")
        with patch.object(tool_indexes, "workspace_root", return_value=destination.parent):
            with self.assertRaisesRegex(ContractError, "ignored.txt"):
                tool_indexes.workspace("codemap-search", corpus)

    def test_pi_audit_includes_runtime_errors_and_fstrings(self):
        from . import pi_audit, route_contract as routes, route_transport
        messages = pi_audit.model_error_messages()
        for message in ("MCP 응답 형식 오류", "source 경로가 없습니다", "잘못된 read 범위", "도구 인자 타입 오류: {}"):
            self.assertIn(message, messages)
        original = pi_audit.inspect.getsource
        injected = f'def injected():\n    raise ValueError(f"{routes.TARGET_FORBIDDEN_WORD} {{key}}")\n'
        for target in (route_transport.MCPClient, route_transport.auxiliary_call, route_transport.source_path):
            with patch.object(pi_audit.inspect, "getsource", side_effect=lambda obj: injected if obj is target else original(obj)):
                self.assertTrue(pi_audit.audit_text(pi_audit.model_error_messages()))

    def test_schedule_workers_grading_has_no_round_barrier(self):
        from . import execution
        from types import SimpleNamespace
        later = threading.Event()
        rows = [{"id": "a1", "arm": "a", "attempt": 1}, {"id": "b1", "arm": "b", "attempt": 1},
                {"id": "b2", "arm": "b", "attempt": 2}]
        def worker(row):
            if row["id"] == "a1":
                self.assertTrue(later.wait(2), "grader incorrectly waited for the previous round")
            elif row["id"] == "b2":
                later.set()
        coordinator = SimpleNamespace(drain=lambda: None, fatal=False, ledger={})
        execution.schedule_workers(rows, coordinator, threading.Event(), worker)
        self.assertNotIn("error", coordinator.ledger)


class RuntimeChecks(unittest.TestCase):
    def test_model_content_field_is_not_mcp_content_array(self):
        from .runner import delivered_leaves
        self.assertEqual(delivered_leaves('{"file":"demo.ts","content":"demo.ts:1:answer"}'), ["demo.ts", "demo.ts:1:answer"])
        self.assertEqual(delivered_leaves('{"content":["one", "two"]}'), ["one", "two"])

    def test_truncated_serialized_source_prefix(self):
        from .runner import delivered_leaves
        raw = json.dumps(text_result("demo.ts:1:const delay = 5000;\ndemo.ts:2:setTimeout(work, delay);"))
        clipped = raw[:raw.index("setTimeout") + 3]
        leaves = delivered_leaves(clipped)
        prefix = next(leaf for leaf in leaves if leaf.startswith("demo.ts:1:"))
        lines = source_lines("read", {"file_path": "demo.ts"}, prefix, partial=True)
        self.assertEqual(lines, [{"path": "demo.ts", "line": 1, "text": "const delay = 5000;"}])

    def test_duplicate_usage_cache_and_cumulative(self):
        rows = fixture_usage()
        result = usage_metrics(rows + rows, terminal_complete=True, evidence="fixture")
        self.assertEqual(result["total_tokens"]["value"], 120)
        self.assertEqual(result["cached_input_ratio"]["value"], .3)
        self.assertEqual(result["model_responses"]["value"], 1)
        conflict = copy.deepcopy(rows[0]); conflict["payload"]["usage"]["input_tokens"] = 101
        self.assertIsNone(usage_metrics(rows + [conflict], terminal_complete=True, evidence="fixture")["total_tokens"]["value"])
        self.assertIsNone(usage_metrics(rows[1:], terminal_complete=True, evidence="fixture")["total_tokens"]["value"])

    def test_stop_latches_cutoff_and_escalates_after_three_seconds(self):
        from unittest.mock import Mock
        from .runner import ExecutionStop
        with tempfile.TemporaryDirectory() as temporary:
            folder = Path(temporary); process = Mock(pid=12345); process.poll.return_value = None
            with patch("benchmark.claude.runner.time.monotonic") as clock, patch("benchmark.claude.runner.signal_target", return_value=True) as send:
                clock.return_value = 10
                stop = ExecutionStop(folder, process, 0); stop.request("interrupted", {"total_tokens": 504000})
                stop.request("timeout", {"total_tokens": 900000})
                clock.return_value = 12.99; stop.advance(); self.assertEqual(send.call_count, 1)
                clock.return_value = 13; stop.advance()
                clock.return_value = 15.99; stop.advance(); self.assertEqual(send.call_count, 2)
                clock.return_value = 16; stop.advance()
                self.assertEqual([s["signal"] for s in stop.steps], ["SIGINT", "SIGTERM", "SIGKILL"])
                self.assertEqual(stop.cutoff["observed_usage"]["total_tokens"], 504000)
                self.assertEqual(stop.cutoff["reason"], "interrupted")

    def test_relay_cleanup_finishes(self):
        from .runner import cleanup_relay
        with tempfile.TemporaryDirectory() as temporary:
            folder = Path(temporary)
            child = subprocess.Popen([sys.executable, "-c", "import time; time.sleep(30)"], start_new_session=True)
            try:
                write_json(folder / "relay-runtime.json", {"pid": child.pid, "pgid": child.pid})
                def pump():
                    child.poll()
                    time.sleep(.01)
                result = cleanup_relay(folder, pump)
                self.assertTrue(result["complete"])
                self.assertIsNotNone(child.poll())
                write_json(folder / "run.json", {"status": "interrupted"})
            finally:
                if child.poll() is None:
                    child.kill()
                child.wait()


if __name__ == "__main__":
    unittest.main()
