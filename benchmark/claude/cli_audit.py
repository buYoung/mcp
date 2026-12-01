"""First-request wire and post-slot context audits for the pinned Claude Code CLI solver."""
from __future__ import annotations

import json
import os
import re
import shutil
import signal
import socket
import subprocess
import threading
from pathlib import Path

from . import claude_client, pi_audit, route_contract as routes, settings
from .core import append_jsonl, digest, file_digest, read_json, require, write_json
from .pi_client import private_root


def native_text(inventory: dict) -> dict:
    # MCP clients use their own namespace spelling; the identifier itself remains product-owned.
    result = {**inventory, "tools": []}
    for tool in inventory.get("tools", []):
        result["tools"].extend([tool, {"name": "mcp__navigation__" + tool["name"]},
                                {"name": "mcp__navigation." + tool["name"]}])
    return result


def skill_context(value) -> tuple[list[dict], list[dict]]:
    """Only the pinned client's private built-in skill root may supply skill entries."""
    entries, errors = [], []
    system_root = re.compile(re.escape(str(settings.CACHE.resolve())) + r"/[0-9a-f]{16}/codex-home/skills/\.system")
    for location, text in pi_audit.strings(value):
        for section in re.findall(r"<skills_instructions>([\s\S]*?)</skills_instructions>", text):
            roots = dict(re.findall(r"^- `([^`]+)` = `([^`]+)`$", section, re.MULTILINE))
            for alias, root in roots.items():
                if not system_root.fullmatch(root):
                    errors.append({"kind": "user_skill_root", "location": location, "root": root})
            for name, path in re.findall(r"^- ([^:\n]+):[^\n]*\(file: ([^)]+)\)$", section, re.MULTILINE):
                alias, _, relative = path.partition("/")
                root = roots.get(alias, "")
                if not system_root.fullmatch(root) or ".." in Path(relative).parts:
                    errors.append({"kind": "user_skill_entry", "location": location, "name": name, "file": path})
                else:
                    entry = {"name": name, "root": root, "file": relative}
                    if entry not in entries:
                        entries.append(entry)
            listed = re.findall(r"^- [^`][^\n]+", section, re.MULTILINE)
            parsed = re.findall(r"^- ([^:\n]+):[^\n]*\(file: ([^)]+)\)$", section, re.MULTILINE)
            if len(listed) != len(parsed):
                errors.append({"kind": "unrecognized_skill_entry", "location": location})
    return entries, errors


def private_context_violations(value) -> list[dict]:
    errors = skill_context(value)[1]
    for location, text in pi_audit.strings(value):
        if str(Path.home()) in text:
            errors.append({"kind": "operator_home_in_context", "location": location})
        if re.search(r"(?:~|\$HOME|/[^\s`<>\"']*)/\.(?:agents|claude|codex)/skills(?!/\.system)", text):
            errors.append({"kind": "user_skill_path", "location": location})
    return errors


def audit_system(value, inventory: dict) -> list[dict]:
    errors = private_context_violations(value)
    instructions = inventory.get("initialize", {}).get("instructions", "")
    for location, original in pi_audit.strings(value):
        errors += pi_audit.path_violations(original, location)
        text = original.replace(instructions, "[native instructions]") if instructions else original
        if instructions.strip():
            # Claude trims instructions and can render a bounded native prefix. Exempt only an exact proven prefix.
            text = text.replace(instructions.strip(), "[native instructions]")
            for match in re.finditer(re.escape(instructions[:64]) + r"[\s\S]*?… \[truncated\]", text):
                prefix = match.group().removesuffix("… [truncated]")
                if instructions.startswith(prefix):
                    text = text.replace(match.group(), "[native instructions prefix]")
        errors += pi_audit.audit_text(text)
    return errors


def denied_product_state(folder: Path) -> list[str]:
    policy = folder / "cli-policy.json"
    return read_json(policy).get("denied_product_state", []) if policy.exists() else []


def without_denied_state(value, paths: list[str]):
    if not paths:
        return value
    if isinstance(value, str):
        for path in paths:
            value = re.sub(re.escape(path) + r"(?![\w./-])", str(Path(path).parent / "[product-state]"), value)
        return value
    if isinstance(value, dict):
        return {key: without_denied_state(item, paths) for key, item in value.items()}
    if isinstance(value, list):
        return [without_denied_state(item, paths) for item in value]
    return value


def audit_request(body: dict, inventory: dict, denied_state: list[str] | None = None) -> list[dict]:
    body = without_denied_state(body, denied_state or [])
    errors = private_context_violations(body)
    errors += pi_audit.path_violations(json.dumps(body, ensure_ascii=False), "request")
    errors += audit_system(body.get("instructions", body.get("system", "")), inventory)
    errors += pi_audit.audit_text(body.get("tools", []), inventory=native_text(inventory), product_owned=True)
    for item in body.get("input", body.get("messages", [])):
        if item.get("type") == "additional_tools":
            errors += pi_audit.audit_text(item, inventory=native_text(inventory), product_owned=True)
            continue
        errors += (audit_system(item, inventory) if item.get("role") in {"system", "developer"} else pi_audit.audit_text(item))
    return errors


def declared_tools(body: dict) -> set[str]:
    declarations = list(body.get("tools", []))
    declarations.extend(tool for item in body.get("input", []) if item.get("type") == "additional_tools" for tool in item.get("tools", []))
    result = set()
    for tool in declarations:
        if tool.get("type") == "namespace":
            result.update(tool["name"] + "." + (child.get("name") or child.get("type", "unknown")) for child in tool["tools"])
        else:
            result.add(tool.get("name") or tool.get("type", "unknown"))
    return result


def audit_tools(body: dict, spec: dict, relay: dict | None, inventory: dict) -> list[dict]:
    declared = declared_tools(body)
    require(spec["solver_backend"] == "claude_code", "unsupported solver backend in Claude CLI audit")
    expected = set(claude_client.NATIVE_TOOLS)
    if relay:
        expected |= {"mcp__navigation__" + name for name in relay["enabled_tools"]}
        if "resources" in inventory.get("initialize", {}).get("capabilities", {}):
            expected |= set(claude_client.RESOURCE_TOOLS)
    allowed = expected
    if not expected <= declared or declared - allowed:
        return [{"kind": "unexpected_declared_tools", "expected": sorted(expected), "allowed": sorted(allowed), "actual": sorted(declared)}]
    return []


def audit_session(folder: Path, inventory: dict, backend: str = "claude_code") -> dict:
    from .runner import read_jsonl_prefix
    require(backend == "claude_code", "unsupported session audit backend")
    paths = sorted(folder.glob("claude-session-*.jsonl"))
    errors, files, systems, users, system_skills = [], [], 0, 0, []
    denied_state = denied_product_state(folder)
    for path in paths:
        rows, state = read_jsonl_prefix(path)
        rows = without_denied_state(rows, denied_state)
        if not state["complete"]:
            errors.append({"kind": "incomplete_session", "path": str(path)})
        if path.is_file():
            files.append({"path": str(path), "sha256": file_digest(path)})
        for row in rows:
            for skill in skill_context(row)[0]:
                if skill not in system_skills:
                    system_skills.append(skill)
            message = row.get("message", {})
            if not isinstance(message, dict):
                message = {}
            attachment = row.get("attachment", {})
            if attachment.get("type") == "prompt_snapshot":
                systems += 1
                errors += audit_system(attachment.get("systemPrompt", []), inventory)
            elif row.get("type") == "api-request-shape":
                errors += audit_request(row["shape"], inventory)
            elif row.get("type") == "attachment" and row.get("rendered"):
                errors += audit_system(row["rendered"], inventory)
            if message.get("type") == "additional_tools":
                errors += pi_audit.audit_text(message, inventory=native_text(inventory), product_owned=True)
            elif message.get("role") in {"system", "developer"}:
                systems += 1
                errors += audit_system(message, inventory)
            elif message.get("role") == "user":
                # Tool results are product/source content, not harness-owned instructions.
                content = message.get("content", [])
                if isinstance(content, list):
                    content = [block for block in content if block.get("type") != "tool_result"]
                if content:
                    users += 1
                    errors += private_context_violations(content)
                    errors += pi_audit.audit_text(content)
    if not files or not systems or not users:
        errors.append({"kind": "missing_system_or_user_session", "systems": systems, "users": users})
    result = {"passed": not errors, "violations": errors, "files": files, "system_messages_including_patches": systems,
              "user_messages": users, "system_skills": system_skills}
    write_json(folder / "context-audit.json", result)
    return result


class ReplaySocketServer:
    """In-process Unix socket replay MCP server so audited Claude runs under the exact outer Seatbelt."""
    def __init__(self, socket_path: Path, data: dict, request_log: Path):
        self.socket_path = socket_path
        self.data = data
        self.request_log = request_log
        self.stop_event = threading.Event()
        require(len(os.fsencode(socket_path)) < 104, "replay MCP socket path too long")
        self.listener = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        self.listener.bind(str(socket_path))
        socket_path.chmod(0o600)
        self.listener.listen(4)
        self.listener.settimeout(0.1)
        self.thread = threading.Thread(target=self._serve, name="claude-audit-replay", daemon=True)
        self.thread.start()

    def _serve(self):
        while not self.stop_event.is_set():
            try:
                conn, _ = self.listener.accept()
            except socket.timeout:
                continue
            except OSError:
                break
            with conn:
                try:
                    with conn.makefile("rb") as stream:
                        for line in stream:
                            request = json.loads(line)
                            append_jsonl(self.request_log, request)
                            if "id" not in request:
                                continue
                            method = request["method"]
                            if method == "initialize":
                                response = {"jsonrpc": "2.0", "id": request["id"], "result": self.data["initialize"]}
                            elif method == "tools/list":
                                response = {"jsonrpc": "2.0", "id": request["id"], "result": {"tools": self.data["tools"]}}
                            elif method in {"resources/list", "resources/templates/list", "prompts/list"}:
                                response = {"jsonrpc": "2.0", "id": request["id"], "result": {
                                    "resources": [], "prompts": [], "resourceTemplates": []}}
                            else:
                                response = {"jsonrpc": "2.0", "id": request["id"],
                                            "error": {"code": -32601, "message": "Method not found"}}
                            conn.sendall((json.dumps(response) + "\n").encode())
                except (OSError, ValueError):
                    pass

    def close(self):
        self.stop_event.set()
        try:
            self.listener.close()
        except OSError:
            pass
        self.thread.join(timeout=5)
        self.socket_path.unlink(missing_ok=True)


def capture(folder: Path, state: dict, spec: dict, prompt: str, *, port=0) -> dict:
    from .cli_shell import ShellMonitor
    from .route_transport import READ_TOOL, client_tool_metadata
    folder.mkdir(parents=True, exist_ok=False)
    require(spec["solver_backend"] == "claude_code", "Claude CLI audit requires claude_code solver backend")
    inventory = read_json(Path(state["native_inventory"]))
    require(file_digest(Path(state["native_inventory"])) == state["native_inventory_sha256"], "audit inventory changed")
    relay, server, replay_server = state.get("relay_settings"), None, None
    selected = []
    root = private_root(folder)
    if relay:
        selected = [tool for tool in inventory["tools"] if tool["name"] in relay["enabled_tools"]]
        if "read" in relay.get("auxiliaries", []):
            selected.append(READ_TOOL)
        replay_data = {"initialize": inventory["initialize"], "tools": [client_tool_metadata(t) for t in selected]}
        write_json(folder / "inventory.json", replay_data)
        replay_server = ReplaySocketServer(root / "m", replay_data, folder / "inventory.requests.jsonl")
        server = {"socket_path": str(replay_server.socket_path), "required": True,
                  "startup_timeout_sec": 120, "tool_timeout_sec": 300,
                  "enabled_tools": relay["enabled_tools"],
                  "instructions": inventory["initialize"].get("instructions", "")}
    provider = pi_audit.CaptureProvider(shutil.which("node"), port=port, inspect_codex_tools=False)
    home = root / "home"
    process = cwd = env = monitor = None
    try:
        args, cwd, env = claude_client.launch(folder, spec, relay, server=server,
                                              local_endpoint=provider.endpoint, local_home=home)
        monitor = ShellMonitor(folder)
        process = subprocess.Popen(args, cwd=cwd, env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                   stderr=subprocess.PIPE, start_new_session=True)
        monitor.started(process)
        try:
            stdout, stderr = process.communicate(prompt.encode(), timeout=120)
        except subprocess.TimeoutExpired:
            os.killpg(process.pid, signal.SIGKILL)
            stdout, stderr = process.communicate()
        (folder / "events.jsonl").write_bytes(stdout)
        (folder / "stderr.log").write_bytes(stderr)
        write_json(folder / "request.json", provider.requests)
        write_json(folder / "command.json", {"args": args, "cwd": str(cwd)})
        require(process.returncode == 0 and len(provider.requests) == 1 and not provider.errors, f"local request capture failed: {folder}")
        from .runner import cleanup_solver
        cleanup = cleanup_solver(process, lambda: None)
        native_cleanup = monitor.close(lambda: None)
        cleanup["native_shell_groups"] = native_cleanup
        cleanup["complete"] = cleanup["complete"] and native_cleanup["complete"]
        write_json(folder / "capture-cleanup.json", cleanup)
        require(cleanup["complete"], "local capture cleanup incomplete")
        violations = audit_request(provider.requests[0], inventory, denied_product_state(folder))
        violations += audit_tools(provider.requests[0], spec, relay, inventory)
        private_cleanup = claude_client.cleanup_private(folder, cwd, env)
        write_json(folder / "private-cleanup.json", private_cleanup)
        require(private_cleanup["complete"], "local capture private HOME cleanup incomplete")
        session = audit_session(folder, inventory, "claude_code")
        violations += session["violations"]
        surfaces = {"paths": [state["source"], str(cwd), str(root / "tmp"), str(root / "home")],
                    "rejection_messages": pi_audit.model_error_messages()}
        violations += pi_audit.audit_text(surfaces)
        result = {"passed": not violations, "violations": violations, "static_surfaces": surfaces,
                  "inventory": state["native_inventory"], "inventory_sha256": state["native_inventory_sha256"],
                  "replayed_initialize_sha256": digest(inventory.get("initialize")), "replayed_tools_sha256": digest(selected),
                  "request": str(folder / "request.json"), "request_sha256": file_digest(folder / "request.json"),
                  "command": str(folder / "command.json"), "command_sha256": file_digest(folder / "command.json"),
                  "session_audit": session, "system_skills": skill_context(provider.requests[0])[0],
                  "declared_tools": sorted(declared_tools(provider.requests[0])), "nested_tools": [], "hosted_model_requests": 0}
        write_json(folder / "audit.json", result)
        return result
    finally:
        if replay_server is not None:
            replay_server.close()
        provider.close()
        if process is not None and not (folder / "capture-cleanup.json").exists():
            from .runner import cleanup_solver
            cleanup = cleanup_solver(process, lambda: None)
            if monitor:
                native_cleanup = monitor.close(lambda: None)
                cleanup["native_shell_groups"] = native_cleanup
                cleanup["complete"] = cleanup["complete"] and native_cleanup["complete"]
            write_json(folder / "capture-cleanup.json", cleanup)
            require(cleanup["complete"], "local capture cleanup incomplete")
        elif monitor is not None and not (folder / "native-shell-cleanup.json").exists():
            monitor.close(lambda: None)
        if cwd is not None and home is not None and not (folder / "private-cleanup.json").exists():
            write_json(folder / "private-cleanup.json", claude_client.cleanup_private(folder, cwd, env))


def prepare_audit(states: dict, specs: dict, root: Path, *, port=0) -> dict:
    results, violations = {}, []
    for arm, state in states.items():
        prompts = {qid: routes.solver_prompt(qid, Path(state["source"]), arm) for qid in routes.QUESTION_IDS}
        for qid, prompt in prompts.items():
            violations += [{"question_id": qid, "arm": arm, **v} for v in pi_audit.audit_text(prompt)]
        key = next(key for key in specs if key.startswith(arm + "/"))
        results[key] = capture(root / arm / specs[key]["measurement_mode"], state, specs[key], next(iter(prompts.values())), port=port)
        violations += [{"condition": key, **v} for v in results[key]["violations"]]
    result = {"passed": not violations, "conditions": results, "violations": violations, "hosted_model_requests": 0}
    write_json(root / "audit.json", result)
    require(result["passed"], f"model-context audit failed; evidence: {root / 'audit.json'}")
    return {"path": str(root / "audit.json"), "sha256": file_digest(root / "audit.json")}
