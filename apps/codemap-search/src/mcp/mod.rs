//! The MCP JSON-RPC contract: the stdio run loop, request dispatch, and `ToolContext`
//! construction. Tool business logic lives under [`crate::tools`]; this module only speaks
//! protocol — it parses frames, routes `tools/call` to the right tool, runs the engine
//! lifecycle (`ensure_alive`/`trigger_refresh`) on the snapshot-backed tools, and wraps tool
//! output and tool failures in the JSON-RPC `result` envelope; protocol failures use `error`.

mod global_instructions;
mod jev;
pub mod protocol;
mod read_ranges;
mod source_history;

use crate::index::EngineSupervisor;
use crate::tools::ToolContext;
use protocol::{JsonRpcRequest, JsonRpcResponse, LimitedLineReader};
use serde_json::Value;
use std::path::Path;
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt};

/// JSON-RPC code for an unknown tool name, the only protocol error raised after tool dispatch.
const TOOL_NOT_FOUND_CODE: i64 = -32601;

/// Client identifier reported by Antigravity (`agy`) during MCP `initialize`.
const ANTIGRAVITY_CLIENT_NAME: &str = "antigravity-client";
/// Antigravity hard-truncates single tool outputs at 10 KiB (10,240 bytes including its
/// ~78 B timestamp header). Bound every delivered text response cleanly to 9,900 bytes.
const ANTIGRAVITY_DELIVERY_BYTE_CAP: usize = 9_900;
const ANTIGRAVITY_INSTRUCTIONS: &str = "\
## Client output budget (10 KiB)
This client clips outputs above 10 KiB, so codemap-search fits each response cleanly inside ~9.9 KiB.
If a response notes clipped lines (`offset=N`), deferred ranges, or a `grep` `next_offset`, continue with only the remaining range or offset needed to verify every hop and citation.";

/// A tool result whose only content is `text`.
fn text_content(text: &str) -> serde_json::Value {
    serde_json::json!({"content": [{"type": "text", "text": text}]})
}

/// A failed tool call as a result the model can read and correct. Clients such as Codex do
/// not forward `isError`, so the text itself states the failure.
fn tool_error_result(message: &str) -> Value {
    serde_json::json!({
        "content": [{ "type": "text", "text": format!("Error: {message}") }],
        "isError": true
    })
}

fn response_texts(response: &Value) -> impl Iterator<Item = &str> {
    response
        .get("content")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|item| item.get("text").and_then(Value::as_str))
}

fn response_text_bytes(response: &Value) -> usize {
    response_texts(response).fold(0usize, |total, text| total.saturating_add(text.len()))
}

/// Search/read already construct bounded output. Other tools reject an oversized
/// response only when a new common or per-tool response budget was explicitly set.
fn enforce_response_cap(name: &str, response: &Value) -> Result<(), (i64, String)> {
    let config = crate::config::get();
    let cap = match name {
        "grep" => config.grep_response_byte_cap,
        "find" | "initial_instructions" | "analyze" => config.output_byte_cap,
        _ => None,
    };
    let Some(cap) = cap else { return Ok(()) };
    let bytes = response_text_bytes(response);
    if bytes > cap {
        return Err((-32602, format!("{name} output ({bytes} bytes) exceeds the configured maximum of {cap} bytes. Narrow the path/query or adjust output.max_bytes or the tool's output section.")));
    }
    Ok(())
}

/// `output.client` bounds the final text after Jev, masking and duplicate folding, however
/// large the earlier `max_bytes` budgets are. Search defers bodies to fit before this check;
/// every other tool returns a narrowing error rather than a result the client would clip.
fn enforce_client_delivery_cap(
    name: &str,
    arguments: Option<&Value>,
    response: &Value,
) -> Result<(), (i64, String)> {
    let Some(cap) = crate::config::effective_client_delivery_byte_cap() else {
        return Ok(());
    };
    let bytes = response_text_bytes(response);
    if bytes <= cap {
        return Ok(());
    }
    let narrowing = match name {
        "read" => read_narrowing(arguments, response, bytes, cap),
        "grep" => "Retry with a smaller head_limit and continue later pages with offset, or narrow the path/glob/pattern.".into(),
        "search" => "Narrow the query.".into(),
        _ => "Narrow the path/query.".into(),
    };
    Err((-32602, format!("{name} output ({bytes} bytes) exceeds the output.client delivery limit of {cap} bytes. {narrowing}")))
}

/// Last-resort line-boundary trim for connection-capped clients (e.g. `antigravity-client`)
/// if an unbudgeted tool (such as `overview` or `initial_instructions`) or post-render
/// expansion still exceeds `cap`. Returns `true` when trimming was applied.
fn trim_to_session_cap(name: &str, response: &mut Value, cap: usize) -> bool {
    let total_bytes = response_text_bytes(response);
    if total_bytes <= cap {
        return false;
    }
    let Some(text_value) = response
        .get("content")
        .and_then(Value::as_array)
        .and_then(|items| items.first())
        .and_then(|item| item.get("text"))
        .and_then(Value::as_str)
        .map(str::to_owned)
    else {
        return false;
    };
    let other_bytes = total_bytes.saturating_sub(text_value.len());
    let target = cap.saturating_sub(other_bytes);
    let footer = format!(
        "\n[Output trimmed to {cap} bytes for 10 KiB client limit; narrow path/query or request a smaller range.]"
    );
    if target <= footer.len() {
        return false;
    }
    let mut fence_close = "";
    let mut cut;
    loop {
        let allowed = target.saturating_sub(footer.len() + fence_close.len());
        let mut end = allowed.min(text_value.len());
        while end > 0 && !text_value.is_char_boundary(end) {
            end -= 1;
        }
        let snapped = text_value[..end].rfind('\n').unwrap_or(end);
        let prefix = &text_value[..snapped];
        let is_open_fence = prefix
            .lines()
            .filter(|line| line.trim_start().starts_with("```"))
            .count()
            % 2
            == 1;
        let next_fence = if is_open_fence { "\n```" } else { "" };
        cut = snapped;
        if next_fence == fence_close {
            break;
        }
        fence_close = next_fence;
    }
    let mut trimmed = String::with_capacity(cut + fence_close.len() + footer.len());
    trimmed.push_str(&text_value[..cut]);
    trimmed.push_str(fence_close);
    trimmed.push_str(&footer);
    tracing::warn!(
        tool = name,
        original_bytes = total_bytes,
        trimmed_bytes = trimmed.len(),
        cap,
        "session delivery cap safety-net trim applied"
    );
    if let Some(slot) = response
        .get_mut("content")
        .and_then(Value::as_array_mut)
        .and_then(|items| items.first_mut())
        .and_then(|item| item.get_mut("text"))
    {
        *slot = Value::String(trimmed);
    }
    true
}

/// Scale the returned numbered source rows to a window that fits the delivery limit.
fn read_narrowing(arguments: Option<&Value>, response: &Value, bytes: usize, cap: usize) -> String {
    let expansion_hint = if arguments
        .and_then(|arguments| arguments.get("expand"))
        .and_then(Value::as_str)
        == Some("callable")
    {
        "expand=none and "
    } else {
        ""
    };
    let mut line_numbers = response_texts(response)
        .flat_map(str::lines)
        .filter_map(|line| {
            line.split_once('|')
                .filter(|(n, _)| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
                .or_else(|| line.trim_start().split_once('→'))?
                .0
                .parse::<usize>()
                .ok()
        });
    let Some(first_line) = line_numbers.next() else {
        return format!("Continue with {expansion_hint}a narrower window.");
    };
    let last_line = line_numbers.last().unwrap_or(first_line).max(first_line);
    let suggested_limit = (last_line - first_line + 1)
        .saturating_mul(cap)
        .checked_div(bytes)
        .unwrap_or(1)
        .saturating_sub(1)
        .max(1);
    format!("Continue with {expansion_hint}a narrower window such as offset={first_line}, limit={suggested_limit}.")
}
/// The root other than the start folder whose index serves this `search` scope or this `read` or
/// `grep` path, when the session's read policy allows that whole root.
fn requested_other_root(name: &str, arguments: &Value) -> Option<std::path::PathBuf> {
    let requested = match name {
        "search" => crate::tools::get_arg(arguments, "workspace_scope")
            .or_else(|| crate::tools::get_arg(arguments, "scope"))
            .and_then(Value::as_str)
            .filter(|scope| !crate::codemap::is_all_workspace_scope_input(scope))?,
        "read" => crate::tools::read::resolve_file_path_arg(arguments).ok()?,
        "grep" => arguments.get("path").and_then(Value::as_str).unwrap_or("."),
        _ => return None,
    };
    let start = std::env::current_dir().ok()?;
    let path = crate::workspace::resolve_path_lenient_from_cwd(&start, requested);
    if name == "search" && !path.exists() {
        return None;
    }
    let root = crate::index::roots::owning_root(&path, &start.canonicalize().ok()?)?;
    crate::workspace::resolve_for_filesystem_tool(
        &root.to_string_lossy(),
        crate::workspace::FilesystemTool::Read,
    )
    .ok()?;
    Some(root)
}

pub struct McpServer {
    // The live index subsystem: read-only searcher handle, background indexer, optional
    // filesystem watcher, and the supervision state (auto-restart + refresh fallback). The
    // server calls `ensure_alive()`/`trigger_refresh()` on it at the search and monorepo
    // initial_instructions dispatch sites and reads the committed snapshot through its accessors.
    engine: EngineSupervisor,
    // The index of the one other root that requests named a path in, closed when unused.
    other_roots: crate::index::roots::OtherRoots,
    call_recorder: crate::analyze::CallRecorder,
    pending_source_files: Vec<crate::analyze::FileObservation>,
    source_history: source_history::SourceHistory,
    source_history_config: Option<std::sync::Arc<crate::config::ResolvedConfig>>,
    // Task context is connection-local, passed as initial_instructions' task argument.
    // Credentials/evaluator remain separate and are resolved only for enabled stages.
    registered_task: Option<crate::tools::task::RegisteredTask>,
    global_instructions: global_instructions::GlobalInstructions,
    jev: jev::JevHost,
    related_terms: Option<crate::related_terms::runtime::RelatedTermsRuntime>,
    client_name: Option<String>,
}

impl McpServer {
    pub fn new(engine: EngineSupervisor) -> Self {
        let settings = crate::config::get().related_terms.clone();
        let related_terms = settings.enabled.then(|| {
            crate::related_terms::runtime::RelatedTermsRuntime::start(
                settings,
                engine.snapshot_source(),
            )
        });
        Self {
            engine,
            other_roots: crate::index::roots::OtherRoots::default(),
            call_recorder: crate::analyze::CallRecorder::new(),
            pending_source_files: Vec::new(),
            source_history: source_history::SourceHistory::default(),
            source_history_config: None,
            registered_task: None,
            global_instructions: global_instructions::GlobalInstructions::default(),
            jev: jev::JevHost::default(),
            related_terms,
            client_name: None,
        }
    }

    fn synchronize_related_terms(&mut self, settings: &crate::config::RelatedTermsConfig) {
        if !settings.enabled {
            self.related_terms = None;
        } else if self
            .related_terms
            .as_ref()
            .is_none_or(|runtime| !runtime.matches(settings))
        {
            self.related_terms = Some(crate::related_terms::runtime::RelatedTermsRuntime::start(
                settings.clone(),
                self.engine.snapshot_source(),
            ));
        }
    }

    /// Build the index subsystem for `cwd` (searcher, background indexer, config and
    /// filesystem watchers) from the current in-memory config and wrap it in a server. The
    /// `mcp` command and in-process tests share this; call `config::reload(cwd)` first.
    pub fn bootstrap(cwd: &Path) -> Result<Self, String> {
        Self::bootstrap_with(cwd, crate::index::admission::decide(cwd))
    }

    /// [`Self::bootstrap`] for an already decided `[index].mode` admission.
    pub fn bootstrap_with(
        cwd: &Path,
        admission: crate::index::admission::Admission,
    ) -> Result<Self, String> {
        use crate::index;
        use crate::index::admission::Admission;
        match admission {
            Admission::Eager => {}
            Admission::Deferred => {
                let engine = index::TantivySearchEngine::new(&crate::config::get().index_path)?;
                return Ok(Self::new(index::EngineSupervisor::deferred(engine)));
            }
            Admission::Unavailable(message) => {
                return Ok(Self::new(index::EngineSupervisor::unavailable(message)?));
            }
        }
        let engine = index::TantivySearchEngine::new(&crate::config::get().index_path)?;
        // Read-only search handle for the request loop; the engine (the single tantivy
        // writer) moves into the background indexer, which starts the initial index pass
        // immediately so the first request need not block on it.
        let searcher = engine.searcher_handle();
        let indexer = index::spawn_indexer(engine);
        let config_watcher = crate::config::spawn_config_watcher(cwd, indexer.command_sender());
        // Health gate shared with the server: stays unhealthy when `watch = false` or the
        // watch fails to start, which keeps the request-triggered fallback active.
        let watcher_status = std::sync::Arc::new(index::WatcherStatus::default());
        let watcher = crate::config::get().watch.then(|| {
            index::spawn_watcher(
                cwd,
                indexer.command_sender(),
                std::sync::Arc::clone(&watcher_status),
            )
        });
        // The supervisor owns all the handles so it can rebuild them when the indexer dies
        // (`indexer_auto_restart`); its field order guarantees the shutdown sequence —
        // config/filesystem watchers drop first (threads joined, their command-sender clones
        // released) before IndexerHandle::drop closes the channel and joins the indexer,
        // whose recv loop ends only when ALL senders are gone.
        let supervisor = index::EngineSupervisor::new(
            searcher,
            config_watcher,
            watcher.flatten(),
            indexer,
            watcher_status,
        );
        Ok(Self::new(supervisor))
    }

    /// Use `evaluator` for every Jev stage instead of building the HTTPS evaluator from the
    /// configured credentials. Regression suites inject `jev::mock::MockEvaluator` here so
    /// the whole MCP path runs offline; production never calls this.
    pub fn with_evaluator(mut self, evaluator: std::sync::Arc<dyn crate::jev::Evaluator>) -> Self {
        self.jev = jev::JevHost::injected(evaluator);
        self
    }

    pub fn set_call_logging_enabled(&mut self, is_enabled: bool) {
        self.call_recorder.set_enabled(is_enabled);
    }

    pub async fn run(&mut self) -> Result<(), String> {
        self.run_with_io(tokio::io::stdin(), tokio::io::stdout())
            .await
    }

    /// The stdio loop over arbitrary line-framed streams (stdin/stdout in production,
    /// in-memory pipes in tests). Requests are handled one at a time; a Jev stage awaits
    /// inside the request, so the loop stays sequential.
    pub async fn run_with_io<R, W>(&mut self, reader: R, mut stdout: W) -> Result<(), String>
    where
        R: AsyncRead + Unpin,
        W: AsyncWrite + Unpin,
    {
        let mut reader = LimitedLineReader::new(reader, 10 * 1024 * 1024 + 100 * 1024);
        self.call_recorder.maintain();
        let period = std::time::Duration::from_secs(60);
        let mut retention = tokio::time::interval_at(tokio::time::Instant::now() + period, period);
        retention.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

        loop {
            let next = {
                // Preserve a partially read frame while the idle retention timer runs.
                let next_line = reader.next_line();
                tokio::pin!(next_line);
                loop {
                    tokio::select! {
                        result = &mut next_line => break result,
                        _ = retention.tick() => self.call_recorder.maintain(),
                    }
                }
            };
            match next {
                Ok(Some(line)) => {
                    let req: JsonRpcRequest = match serde_json::from_str(&line) {
                        Ok(r) => r,
                        Err(e) => {
                            let _redact_scope = crate::redact::begin_request();
                            let err_resp = JsonRpcResponse {
                                jsonrpc: "2.0".to_string(),
                                result: None,
                                error: Some(serde_json::json!({
                                    "code": -32700,
                                    "message": crate::redact::source(&format!("Parse error: {}", e))
                                })),
                                id: None,
                            };
                            if let Ok(resp_str) = serde_json::to_string(&err_resp) {
                                let _ =
                                    stdout.write_all(format!("{}\n", resp_str).as_bytes()).await;
                                let _ = stdout.flush().await;
                            }
                            continue;
                        }
                    };

                    // JSON-RPC notifications carry no `id` and MUST receive no response.
                    if req.id.is_none() {
                        continue;
                    }

                    let response_result =
                        self.handle_request(&req.method, req.params.as_ref()).await;

                    let resp = match response_result {
                        Ok(res_val) => JsonRpcResponse {
                            jsonrpc: "2.0".to_string(),
                            result: Some(res_val),
                            error: None,
                            id: req.id,
                        },
                        Err((code, msg)) => JsonRpcResponse {
                            jsonrpc: "2.0".to_string(),
                            result: None,
                            error: Some(serde_json::json!({
                                "code": code,
                                "message": msg
                            })),
                            id: req.id,
                        },
                    };

                    if let Ok(resp_str) = serde_json::to_string(&resp) {
                        if stdout
                            .write_all(format!("{}\n", resp_str).as_bytes())
                            .await
                            .is_ok()
                            && stdout.flush().await.is_ok()
                        {
                            self.source_history.commit_written();
                        } else {
                            self.source_history.discard_pending();
                        }
                    }
                }
                Ok(None) => break,
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }

    async fn handle_request(
        &mut self,
        method: &str,
        params: Option<&Value>,
    ) -> Result<Value, (i64, String)> {
        // Both scopes are thread-local and stay pinned across the awaits inside one request:
        // the loop is sequential and the runtime is single-threaded, so no other request can
        // observe or replace them while a Jev stage is in flight.
        let _config_scope = crate::config::pin_request();
        let session_cap = (self.client_name.as_deref() == Some(ANTIGRAVITY_CLIENT_NAME))
            .then_some(ANTIGRAVITY_DELIVERY_BYTE_CAP);
        let _session_cap_scope = crate::config::pin_session_delivery_cap(session_cap);
        let _redact_scope = crate::redact::begin_request();
        let started = std::time::Instant::now();
        self.pending_source_files.clear();
        let config = crate::config::get();
        self.synchronize_related_terms(&config.related_terms);
        if method != "initialize" {
            self.global_instructions
                .synchronize(config.is_global_instructions_enabled);
        }
        // A new output/permission/masking configuration starts a fresh delivery
        // history. Compare the pinned snapshot, including across in-flight reloads.
        if self
            .source_history_config
            .as_ref()
            .is_none_or(|previous| !std::sync::Arc::ptr_eq(previous, &config))
        {
            self.source_history.clear();
            self.source_history_config = Some(config);
        }
        self.source_history.begin_request();
        let tool_name = (method == "tools/call")
            .then(|| {
                params
                    .and_then(|params| params.get("name"))
                    .and_then(Value::as_str)
            })
            .flatten();
        let is_read_ranges = tool_name == Some("read")
            && params
                .and_then(|params| params.get("arguments"))
                .is_some_and(crate::tools::read::has_ranges);
        let result = match self.handle_request_inner(method, params).await {
            // Negotiation and tool definitions are control metadata. PII rules must
            // not rewrite protocol versions, tool names or schema/enum values.
            // Ranges already mask/fold/budget each item with its own file identity.
            Ok(value) if matches!(method, "initialize" | "tools/list") || is_read_ranges => {
                Ok(value)
            }
            Ok(mut value) => {
                // analyze masks its structured values before serializing compact JSON.
                if tool_name != Some("analyze") {
                    crate::redact::response(&mut value);
                }
                tool_name
                    .map_or(Ok(()), |name| enforce_response_cap(name, &value))
                    .map(|()| {
                        if let Some(name) = tool_name {
                            let empty = serde_json::json!({});
                            let arguments =
                                params.and_then(|p| p.get("arguments")).unwrap_or(&empty);
                            let folded = self.source_history.prepare(name, arguments, &mut value);
                            for file in &mut self.pending_source_files {
                                if let Some(bytes) = folded.removed_source_bytes.get(&file.path) {
                                    file.result_bytes =
                                        file.result_bytes.saturating_sub(*bytes as u64);
                                }
                            }
                            self.pending_source_files
                                .retain(|file| file.result_bytes > 0);
                            if matches!(name, "search" | "read" | "grep") {
                                tracing::info!(
                                    tool = name,
                                    folded_spans = folded.spans,
                                    folded_lines = folded.lines,
                                    saved_bytes = folded.saved_bytes,
                                    "source delivery history"
                                );
                            }
                        }
                        value
                    })
            }
            Err((code, message)) => Err((code, crate::redact::source(&message).into_owned())),
        };
        // Removing a very short repeat may add a slightly longer marker. Check
        // the final response too, and never commit evidence from a rejected one.
        let mut trimmed_by_session_cap = false;
        let result = result.and_then(|mut value| {
            if let Some(name) = tool_name {
                enforce_response_cap(name, &value)?;
                if let Some(effective_cap) = crate::config::session_delivery_byte_cap()
                    .and_then(|_| crate::config::effective_client_delivery_byte_cap())
                {
                    trimmed_by_session_cap = trim_to_session_cap(name, &mut value, effective_cap);
                }
                let arguments = params.and_then(|params| params.get("arguments"));
                enforce_client_delivery_cap(name, arguments, &value)?;
            }
            Ok(value)
        });
        if result.is_err() || trimmed_by_session_cap {
            self.source_history.discard_pending();
        }
        if let Some(name) = tool_name {
            let response_bytes = match &result {
                Ok(value) => value
                    .get("content")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(|item| item.get("text").and_then(Value::as_str))
                    .map(str::len)
                    .sum(),
                Err((_, message)) => message.len(),
            };
            tracing::info!(
                tool = name,
                has_meta_call_id = params.and_then(|p| p.pointer("/_meta/callId")).is_some(),
                exec_call_id = protocol::exec_call_id(params),
                response_bytes,
                codex_output_token_limit =
                    crate::config::get().client_output.codex_output_token_limit,
                "MCP client delivery context"
            );
            self.call_recorder.record(
                name,
                &self.pending_source_files,
                result.is_err(),
                response_bytes,
                started.elapsed().as_secs_f64() * 1000.0,
            );
        }
        // Tool execution failures, argument validation included, become tool results after
        // recording. Malformed calls without a tool name and unknown tools stay protocol errors.
        match result {
            Err((code, message)) if tool_name.is_some() && code != TOOL_NOT_FOUND_CODE => {
                Ok(tool_error_result(&message))
            }
            result => result,
        }
    }

    async fn handle_request_inner(
        &mut self,
        method: &str,
        params: Option<&Value>,
    ) -> Result<Value, (i64, String)> {
        match method {
            "initialize" => {
                self.registered_task = None;
                self.source_history.clear();
                self.global_instructions
                    .initialize(params, crate::config::get().is_global_instructions_enabled);
                // Echo the client's requested protocolVersion when we support it,
                // otherwise fall back to our newest supported version (MCP negotiation).
                const SUPPORTED_PROTOCOL_VERSIONS: &[&str] =
                    &["2025-06-18", "2025-03-26", "2024-11-05"];
                let protocol_version = params
                    .and_then(|p| p.get("protocolVersion"))
                    .and_then(|v| v.as_str())
                    .filter(|v| SUPPORTED_PROTOCOL_VERSIONS.contains(v))
                    .unwrap_or(SUPPORTED_PROTOCOL_VERSIONS[0]);
                let mut instructions = crate::tools::server_instructions();
                // Codex sends this clientInfo.name. An output setting or an arbitrary
                // client name containing "codex" does not identify a Codex connection.
                let client_name = params
                    .and_then(|p| p.pointer("/clientInfo/name"))
                    .and_then(Value::as_str);
                self.client_name = client_name.map(str::to_owned);
                if client_name == Some("codex-mcp-client") {
                    instructions.push_str("\n\n");
                    instructions.push_str(&crate::tools::codex_exec_instructions());
                } else if client_name == Some(ANTIGRAVITY_CLIENT_NAME) {
                    instructions.push_str("\n\n");
                    instructions.push_str(ANTIGRAVITY_INSTRUCTIONS);
                }
                Ok(serde_json::json!({
                    "protocolVersion": protocol_version,
                    "capabilities": {
                        "tools": {}
                    },
                    "serverInfo": {
                        "name": "codemap-search-server",
                        "version": env!("CARGO_PKG_VERSION")
                    },
                    "instructions": instructions
                }))
            }
            "ping" => Ok(serde_json::json!({})),
            #[cfg(feature = "related-terms-eval")]
            "related_terms/evaluate" => {
                let params = params
                    .and_then(Value::as_object)
                    .ok_or_else(|| (-32602, "evaluation requires scope and mode".to_string()))?;
                if params.keys().any(|key| key != "scope" && key != "mode") {
                    return Err((-32602, "evaluation accepts only scope and mode".into()));
                }
                let scope = params.get("scope").and_then(Value::as_str).unwrap_or("");
                let mode = params.get("mode").and_then(Value::as_str).unwrap_or("");
                let runtime = self.related_terms.as_mut().ok_or_else(|| {
                    (
                        -32602,
                        "related terms must be enabled for evaluation".to_string(),
                    )
                })?;
                runtime
                    .configure_evaluation(scope, mode)
                    .map_err(|reason| (-32602, reason))?;
                Ok(serde_json::json!({"scope":scope,"mode":mode}))
            }
            #[cfg(feature = "related-terms-eval")]
            "related_terms/documented_symbols" => {
                let runtime = self.related_terms.as_ref().ok_or_else(|| {
                    (
                        -32602,
                        "related terms must be enabled for evaluation".to_string(),
                    )
                })?;
                Ok(runtime.documented_symbols())
            }
            "tools/list" => Ok(crate::tools::list_tools()),
            "tools/call" => {
                let params = params.ok_or_else(|| (-32602, "Missing params".to_string()))?;
                let name = params
                    .get("name")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| (-32602, "Missing tool name".to_string()))?;
                let default_args = serde_json::Value::Object(serde_json::Map::new());
                let arguments = params.get("arguments").unwrap_or(&default_args);
                source_history::SourceHistory::validate_arguments(name, arguments)?;
                if name == "read" && crate::tools::read::has_ranges(arguments) {
                    return self.read_ranges(arguments).await;
                }
                let tool_arguments = source_history::SourceHistory::tool_arguments(name, arguments);
                let arguments = tool_arguments.as_ref();
                // A path in another root is served by that root's index under its settings.
                self.other_roots.close_unused();
                let mut unavailable_engine = None;
                let mut _root_scopes = None;
                let engine: &mut EngineSupervisor = match requested_other_root(name, arguments)
                    .map(|root| self.other_roots.open(&root, name == "search"))
                {
                    Some(Ok(Some(open))) => {
                        _root_scopes = Some((
                            open.config.bind(),
                            crate::config::pin(open.config.current()),
                        ));
                        &mut open.engine
                    }
                    Some(Err(unavailable)) => {
                        _root_scopes = Some((
                            unavailable.config.bind(),
                            crate::config::pin(unavailable.config.current()),
                        ));
                        unavailable_engine.insert(
                            EngineSupervisor::unavailable(unavailable.message)
                                .map_err(|error| (-32603, error))?,
                        )
                    }
                    Some(Ok(None)) | None => &mut self.engine,
                };

                match name {
                    "analyze" => {
                        let text = crate::tools::analyze::run(arguments, &self.engine)?;
                        Ok(serde_json::json!({"content": [{"type": "text", "text": text}]}))
                    }
                    "synonyms" if crate::config::get().related_terms.enabled => {
                        // Without an index the terms still come from the dataset.
                        let _ = self.engine.activate();
                        self.engine.ensure_alive();
                        self.engine.trigger_refresh();
                        let source = self.engine.snapshot_source();
                        let runtime = self.related_terms.as_mut().ok_or_else(|| {
                            (-32603, "Related terms runtime unavailable".to_string())
                        })?;
                        runtime.set_index_source(source);
                        let output = crate::tools::synonyms::run(arguments, runtime)?;
                        let response =
                            serde_json::json!({"content": [{"type": "text", "text": output.text}]});
                        #[cfg(feature = "related-terms-eval")]
                        let response = {
                            let mut response = response;
                            response["_meta"] =
                                serde_json::json!({"related_terms_eval": output.evaluation});
                            response
                        };
                        Ok(response)
                    }
                    "search" => {
                        crate::tools::search::validate_arguments(arguments)?;
                        if let Err(message) = engine.activate() {
                            return Ok(text_content(&message));
                        }
                        // Recover a dead indexer first (auto-restart, config-gated), then
                        // trigger a background refresh (debounced by the staleness
                        // window), then search the current committed snapshot immediately
                        // — the response never blocks on indexing. A queued trigger
                        // coalesces bursts; the indexer's mtime diff keeps each pass
                        // incremental. Lifecycle fires only here and on monorepo
                        // `initial_instructions`, never on the live-filesystem tools
                        // (read/find/grep).
                        engine.ensure_alive();
                        engine.trigger_refresh();
                        let config = crate::config::get();
                        let ctx = ToolContext {
                            engine: &*engine,
                            arguments,
                        };
                        let output = if config.jev.is_enabled_for("search") {
                            jev::search(&mut self.jev, &ctx, self.registered_task.as_ref(), &config)
                                .await?
                        } else {
                            crate::tools::search::run_with_metadata(&ctx)?
                        };
                        self.pending_source_files = output.source_files;
                        Ok(serde_json::json!({
                            "content": [
                                {
                                    "type": "text",
                                    "text": output.text
                                }
                            ]
                        }))
                    }
                    "read" | "grep" => {
                        // Their declarations and callers come from the index, so the first
                        // read or grep also starts a deferred workspace's indexing.
                        let _ = engine.activate();
                        let output = jev::live(
                            &mut self.jev,
                            &*engine,
                            if name == "read" { "read" } else { "grep" },
                            arguments,
                            self.registered_task.as_ref(),
                            &crate::config::get(),
                            None,
                        )
                        .await?;
                        self.pending_source_files = output.source_files;
                        Ok(serde_json::json!({"content": [{"type": "text", "text": output.text}]}))
                    }
                    "find" => {
                        let text = crate::tools::find::find_files(arguments)?;
                        Ok(serde_json::json!({
                            "content": [{ "type": "text", "text": text }]
                        }))
                    }
                    "initial_instructions" => {
                        // A changed task replaces the old one and starts a fresh delivery
                        // history; an invalid task must not leave a previous task active for
                        // subsequent filtering. A call without `task` keeps the current task,
                        // and the guidance never depends on other arguments.
                        match crate::tools::task::parse(arguments) {
                            Ok(Some(task)) => {
                                if self.registered_task.as_ref() != Some(&task) {
                                    self.source_history.clear();
                                    self.registered_task = Some(task);
                                }
                            }
                            Ok(None) => {}
                            Err(error) => {
                                self.registered_task = None;
                                self.source_history.clear();
                                return Err(error);
                            }
                        }
                        let text = if crate::codemap::looks_like_monorepo_workspace()
                            && self.engine.activate().is_ok()
                        {
                            // Match `search` lifecycle behavior so the scope inventory reads a
                            // current snapshot.
                            self.engine.ensure_alive();
                            self.engine.trigger_refresh();
                            let root_inventory = crate::tools::root_inventory::render(&self.engine);
                            crate::tools::instructions_with_root_inventory(&root_inventory)
                        } else {
                            crate::tools::instructions()
                        };
                        Ok(serde_json::json!({
                            "content": [{ "type": "text", "text": text }]
                        }))
                    }
                    _ => Err((TOOL_NOT_FOUND_CODE, "Tool not found".to_string())),
                }
            }
            _ => Err((-32601, "Method not found".to_string())),
        }
    }
}
