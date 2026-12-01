//! Self-contained `read` / `find` / `grep` primitives backed by ripgrep's library
//! crates (`grep`, `ignore`, `globset`) — no external `rg` binary, no system `rg`.
//!
//! Shared filesystem-walk infrastructure (the ignore-aware walker, junk-dir excludes,
//! source-extension set, path canonicalization/containment, and index path keys) now
//! lives in [`crate::workspace`]. This module keeps only the tool-local glob matching
//! and MCP argument-coercion helpers.

pub(crate) mod analyze;
pub mod find;
pub mod grep;
pub(crate) mod live_options;
pub(crate) mod live_symbols;
pub(crate) mod path_suggestions;
pub mod read;
pub(crate) mod root_inventory;
pub mod search;
pub(crate) mod synonyms;
pub mod task;

use crate::index::EngineSupervisor;
use serde_json::Value;
use std::path::Path;

/// Borrowed request context for the snapshot-backed `search` tool. The MCP
/// dispatch arm runs the `EngineSupervisor` lifecycle (`ensure_alive`/`trigger_refresh`)
/// itself, then hands the tool body an immutable engine borrow plus the parsed arguments;
/// the tool reads the committed snapshot through `engine` and never needs `&mut`. The
/// live-filesystem tools (`read`/`find`/`grep`) keep their plain `fn(&Value)` shape.
pub struct ToolContext<'a> {
    pub engine: &'a EngineSupervisor,
    pub arguments: &'a Value,
}

// --- Shared gitignore-style glob matching (find + grep) --------------------------------

/// Strip a leading `./` (repeated) from a glob so `./src/*.rs` behaves as `src/*.rs`.
/// A leading `!` (gitignore negation) is preserved and the `./` after it is stripped too,
/// so `!./src/*.rs` normalizes to `!src/*.rs` (without this the negation would silently
/// fail to anchor and disable itself). ripgrep does not normalize `./`; codemap does as an
/// intentional ergonomic improvement.
pub(crate) fn normalize_glob_prefix(pattern: &str) -> String {
    let (bang, rest) = match pattern.strip_prefix('!') {
        Some(rest) => ("!", rest),
        None => ("", pattern),
    };
    let replaced = rest.replace('\\', "/");
    let mut body = replaced.as_str();
    while let Some(stripped) = body.strip_prefix("./") {
        body = stripped;
    }
    format!("{bang}{body}")
}

/// Split a Grep-style `glob` argument into individual gitignore patterns: whitespace
/// first, then split each brace-free whitespace token on commas (so `*.ts,*.tsx` →
/// two globs). Mirrors Claude Code Grep's `--glob` expansion. A token containing `{` is
/// kept intact so brace alternations survive. `find` does NOT use this — it passes its
/// single pattern verbatim, matching Claude Code Glob.
pub(crate) fn split_grep_globs(glob: &str) -> Vec<String> {
    let mut out = Vec::new();
    for whitespace_token in glob.split_whitespace() {
        // Keep a token intact only when it carries a complete brace alternation `{…}`
        // (Claude Code requires both `{` and `}`); otherwise comma-split it.
        if whitespace_token.contains('{') && whitespace_token.contains('}') {
            out.push(whitespace_token.to_string());
        } else {
            for comma_token in whitespace_token.split(',') {
                if !comma_token.is_empty() {
                    out.push(comma_token.to_string());
                }
            }
        }
    }
    out
}

/// A compiled gitignore-style glob matcher equivalent to `rg --glob <pattern>`: a
/// slash-less pattern matches the basename at **any depth**, `**` crosses directories,
/// `*`/`?` do not cross `/` within a segment, `{a,b}` brace-expands, and a leading `!`
/// negates (gitignore semantics, via `ignore::overrides`). When every supplied glob is a
/// negation, unmatched files are *included* (ripgrep treats `--glob '!x'` as "all but x");
/// when any positive glob exists, only matches pass. Shared by `find` and `grep` so both
/// observe identical semantics instead of re-deriving them.
pub struct GlobMatcher {
    overrides: ignore::overrides::Override,
    explicit_negations: Option<ignore::overrides::Override>,
    has_whitelist: bool,
}

impl GlobMatcher {
    /// Whether `rel_path` (relative to the matcher's base directory) matches the glob set.
    pub fn is_match(&self, rel_path: &Path) -> bool {
        self.is_match_entry(rel_path, false)
    }

    pub fn is_match_entry(&self, rel_path: &Path, is_directory: bool) -> bool {
        match self.overrides.matched(rel_path, is_directory) {
            ignore::Match::Ignore(_) => false,
            ignore::Match::Whitelist(_) => true,
            // No glob touched this path: included only when there is no positive glob to
            // satisfy (negation-only sets are "everything except"), excluded otherwise.
            ignore::Match::None => !self.has_whitelist,
        }
    }

    /// True when `rel_path` was rejected only because it did not match any positive glob
    /// (and was not explicitly excluded by a `!` negation pattern).
    pub fn is_unmatched_by_whitelist(&self, rel_path: &Path) -> bool {
        self.has_whitelist
            && !self.is_match(rel_path)
            && !self.explicit_negations.as_ref().is_some_and(|neg| {
                matches!(neg.matched(rel_path, false), ignore::Match::Whitelist(_))
            })
    }
}

/// Build a [`GlobMatcher`] from one or more patterns rooted at `base`. `./` prefixes are
/// normalized away first. `find` passes its single pattern; `grep` passes the
/// whitespace/comma-split set from [`split_grep_globs`]. Errors map to JSON-RPC -32602.
pub fn build_glob_matcher(base: &Path, patterns: &[String]) -> Result<GlobMatcher, (i64, String)> {
    let mut builder = ignore::overrides::OverrideBuilder::new(base);
    let mut negation_builder = ignore::overrides::OverrideBuilder::new(base);
    let mut has_negation = false;
    for pattern in patterns {
        let normalized = normalize_glob_prefix(pattern);
        if normalized.is_empty() || normalized == "!" {
            continue;
        }
        builder
            .add(&normalized)
            .map_err(|e| (-32602, format!("Invalid glob pattern '{pattern}': {e}")))?;
        if let Some(negated) = normalized.strip_prefix('!') {
            let negated = normalize_glob_prefix(negated);
            if !negated.is_empty() {
                negation_builder
                    .add(&negated)
                    .map_err(|e| (-32602, format!("Invalid glob pattern '{pattern}': {e}")))?;
                has_negation = true;
            }
        }
    }
    let overrides = builder
        .build()
        .map_err(|e| (-32602, format!("Invalid glob pattern set: {e}")))?;
    let explicit_negations = if has_negation {
        Some(
            negation_builder
                .build()
                .map_err(|e| (-32602, format!("Invalid glob pattern set: {e}")))?,
        )
    } else {
        None
    };
    let has_whitelist = overrides.num_whitelists() > 0;
    Ok(GlobMatcher {
        overrides,
        explicit_negations,
        has_whitelist,
    })
}

/// Normalize an argument key for tolerant alias matching: lowercase, then drop every `_`
/// and `-`. So `startLine`, `StartLine`, `start-line`, and `start_line` all collapse to
/// `startline`, and `filePath`/`file_path` to `filepath`. This is the comparison form used
/// by [`get_arg`] when an exact key spelling is absent — it lets a camel/kebab/Pascal variant
/// resolve to its canonical snake_case parameter instead of being silently dropped (the live
/// benchmark defect where a camel `startLine` was ignored and the whole file rendered).
fn normalize_arg_key(key: &str) -> String {
    key.chars()
        .filter(|c| *c != '_' && *c != '-')
        .flat_map(|c| c.to_lowercase())
        .collect()
}

/// Look up an argument by `key`, tolerating case/`_`/`-` spelling variants. **An exact key
/// match always wins** (the canonical-name rule): only when no key equals `key` verbatim does
/// it fall back to the first arg whose [`normalize_arg_key`] form matches `key`'s. So when both
/// `start_line` (canonical) and a normalized-equal variant are present, the canonical wins; an
/// unambiguous lone variant (`startLine`) still resolves. Among multiple normalized matches the
/// object's first key wins — deterministic, though such a collision is not expected in practice.
pub(crate) fn get_arg<'a>(args: &'a serde_json::Value, key: &str) -> Option<&'a serde_json::Value> {
    if let Some(value) = args.get(key) {
        return Some(value);
    }
    let table = args.as_object()?;
    let target = normalize_arg_key(key);
    table
        .iter()
        .find(|(k, _)| normalize_arg_key(k) == target)
        .map(|(_, v)| v)
}

/// Read a boolean argument with a default, tolerating alias spellings via [`get_arg`].
pub(crate) fn arg_bool(args: &serde_json::Value, key: &str, default: bool) -> bool {
    get_arg(args, key)
        .and_then(|v| v.as_bool())
        .unwrap_or(default)
}

/// Coerce a JSON value to `usize`, accepting both a real `Value::Number` (`as_u64`) and a
/// string-typed numeric like `"228"` (trim, then `parse::<u64>()`). Agents routinely send
/// numerics as JSON strings — observed live in benchmark transcripts, where a string-typed
/// `start_line`/`offset` was silently dropped and the whole file rendered. Anything that is
/// neither a number nor a parseable numeric string yields `None`.
pub(crate) fn lenient_usize(value: &serde_json::Value) -> Option<usize> {
    if let Some(n) = value.as_u64() {
        return Some(n as usize);
    }
    value
        .as_str()
        .and_then(|s| s.trim().parse::<u64>().ok())
        .map(|n| n as usize)
}

/// Read an unsigned-integer argument with a default. Uses [`get_arg`] (alias-tolerant) and
/// [`lenient_usize`] so a string-typed numeric (e.g. grep's `head_limit: "10"`) or a camel/
/// kebab alias coerces instead of falling back to the default.
pub(crate) fn arg_usize(args: &serde_json::Value, key: &str, default: usize) -> usize {
    get_arg(args, key)
        .and_then(lenient_usize)
        .unwrap_or(default)
}

/// Read a required string argument, erroring with -32602 when absent/non-string. Alias-tolerant
/// via [`get_arg`] so a camel/kebab spelling resolves to its canonical parameter.
pub(crate) fn arg_required_str<'a>(
    args: &'a serde_json::Value,
    key: &str,
) -> Result<&'a str, (i64, String)> {
    get_arg(args, key)
        .and_then(|v| v.as_str())
        .ok_or_else(|| (-32602, format!("Missing required '{key}' parameter")))
}

/// Shared connection-level bootstrap, embedded in the self-contained binary. `server.md` is
/// the format string, so literal braces in it must be written as `{{` and `}}`.
pub fn server_instructions() -> String {
    let mut text = format!(
        include_str!("instructions/server.md"),
        shell_commands = shell_command_replacements()
    )
    .trim_end()
    .to_string();
    if crate::config::get().related_terms.enabled {
        // Codex repeats server instructions in every tool description it lists, so the
        // selection rules live in `initial_instructions` and the synonyms description.
        text.push_str("\n\nFor behavior/flow discovery, read the full synonyms description, then call it once with `terms` before the first search/grep.");
    }
    text
}

/// A tool's Jev paragraph, present only while that tool's Jev stage is enabled.
fn jev_guidance(is_enabled: bool, text: &str) -> String {
    if is_enabled {
        format!("\n\n{}", text.trim_end())
    } else {
        String::new()
    }
}

/// Enabled Jev filters require the user's task before their first call.
fn with_jev_guidance(mut text: String) -> String {
    let jev = &crate::config::get().jev;
    let tools: Vec<_> = ["grep", "read", "search"]
        .into_iter()
        .filter(|tool| jev.is_enabled_for(tool))
        .collect();
    if !tools.is_empty() {
        text.push_str(&format!(
            "\n\nJev filtering is enabled for {}. Pass the user's complete request as task to initial_instructions before the first of these calls, and again when the request changes.",
            tools.join(", ")
        ));
    }
    text
}

fn with_related_terms_guidance(mut text: String) -> String {
    if crate::config::get().related_terms.enabled {
        text.push_str("\n\nFor behavior/flow discovery, first read synonyms' full description and schema, not a clipped tool preview. Select inputs BEFORE calling: use only the argument key `terms` (not `query`), with an array of lowercase targets. Split identifiers into selected words; keep a technical term that names one concept as one spaced item (`abort signal`); never send a whole identifier or an invented alternative. Keep inflections and useful base words (find AND find_by). Then call once before search/grep, even for known names, and verify relevant returned alternatives alongside the originals. Do not force unrelated alternatives.");
    }
    text
}

/// Client-specific guidance, appended only after Codex identifies itself at initialize.
pub(crate) fn codex_exec_instructions() -> String {
    // The exec budget covers the whole printed batch, independently of the per-tool
    // limit exported by codex-config. Resolved limits include the built-in client default.
    let codex_output_tokens = crate::config::get()
        .client_output
        .codex_output_token_limit
        .unwrap_or(10_000);
    format!(
        include_str!("instructions/server.codex.md"),
        codex_output_tokens = codex_output_tokens
    )
    .trim_end()
    .to_string()
}

/// Shell commands of the host OS mapped to the tool to use instead. A stdio server runs on
/// the same host as the agent's shell; other Unix-like targets share the Linux commands.
fn shell_command_replacements() -> &'static str {
    if cfg!(target_os = "windows") {
        include_str!("instructions/server.windows.md")
    } else if cfg!(target_os = "macos") {
        include_str!("instructions/server.macos.md")
    } else {
        include_str!("instructions/server.linux.md")
    }
    .trim_end()
}

/// The `initial_instructions` tool result: shared navigation and output rules, with only
/// scope-specific guidance added for monorepos. The tool description lives separately in
/// `initial_instructions.md`.
pub fn instructions() -> String {
    let common = include_str!("instructions/tools/initial_instructions.result.md").trim_end();
    let text = if crate::codemap::looks_like_monorepo_workspace() {
        format!(
            "{common}\n\n{}",
            include_str!("instructions/tools/initial_instructions.result.monorepo.md").trim_end()
        )
    } else {
        common.to_string()
    };
    with_jev_guidance(with_related_terms_guidance(text))
}

/// `initial_instructions` takes the user's task only while a Jev filter is enabled. A client
/// that cached the list before a configuration reload enabled Jev must reconnect to see it;
/// a task argument stays accepted either way.
fn initial_instructions_schema(is_jev_enabled: bool) -> Value {
    if is_jev_enabled {
        serde_json::json!({ "type": "object", "properties": { "task": task::schema_property() }, "required": ["task"], "additionalProperties": false })
    } else {
        serde_json::json!({ "type": "object", "properties": {}, "required": [], "additionalProperties": false })
    }
}

/// Removed body-filter arguments must not silently select, bypass or replace task context.
pub(crate) fn reject_body_task_query(arguments: &Value) -> Result<(), (i64, String)> {
    if get_arg(arguments, "task_query").is_some() {
        return Err((-32602, "task_query is not a per-tool option. Pass the full task once as initial_instructions' task; enabled search/read/grep filters run automatically.".into()));
    }
    Ok(())
}

/// Compose the monorepo bootstrap response from the existing navigation guidance and the root
/// scope inventory rendered from the current index snapshot. The caller owns lifecycle handling
/// and invokes this only for monorepos, preserving the non-monorepo response unchanged.
pub fn instructions_with_root_inventory(root_inventory: &str) -> String {
    format!("{}\n\n{}", instructions(), root_inventory)
}

pub(super) fn grep_regex_guidance() -> &'static str {
    include_str!("instructions/grep-regex.md").trim_end()
}

fn filesystem_tool_description(
    base_description: &str,
    policy: crate::config::FilesystemPermissionPolicy,
    allowed_roots: &[std::path::PathBuf],
) -> String {
    let mut description = format!(
        "{base_description}\n\nCurrent permission: {}.",
        policy.as_str()
    );
    if matches!(
        policy,
        crate::config::FilesystemPermissionPolicy::AllowedRoots
    ) && !allowed_roots.is_empty()
    {
        let allowed_roots_list = allowed_roots
            .iter()
            .map(|root| root.display().to_string())
            .collect::<Vec<_>>()
            .join(", ");
        description.push_str(" Allowed roots: ");
        description.push_str(&allowed_roots_list);
        description.push('.');
    }
    description
}

/// The MCP `tools/list` result: tool schemas (name, description, read-only
/// annotations, and input schema), including `initial_instructions`. Base tool
/// `description` prose is embedded from `instructions/tools/<name>.md` via `include_str!`.
/// Read/grep use `<name>.jev.md` when their Jev stage is enabled. Task registration
/// has its own tool; `initial_instructions` has no arguments.
/// Live filesystem tools append their currently configured permission policy. Tool descriptions
/// own selection and tool-specific output details; property descriptions own argument contracts.
/// Shared option descriptions have one source here but remain on each independent tool schema.
/// Cross-tool workflow and output interpretation live in [`instructions`].
pub fn list_tools() -> Value {
    let config = crate::config::get();
    let permissions = &config.filesystem_permissions;
    let is_monorepo = crate::codemap::looks_like_monorepo_workspace();
    let live_view_description = "full (default) returns source with declarations and relationships; source returns only live source without context work; definitions returns declarations only; relations returns identities and supported relationships without source.";
    let read_view_description = "full (default) returns source with declarations and relationships; source returns live source, possibly followed by callers from outside the window; definitions returns declarations only; relations returns identities and supported relationships without source.";
    let unresolved_description = "Unresolved call targets in full/relations: list (default) gives bounded names plus a count; count hides the names.";
    let live_events_description = "Add related static event maps and Source routes in full/relations, based on returned lines and supporting definitions. False suppresses both; event_navigation.is_enabled=false disables these analyses.";
    let include_seen_schema = serde_json::json!({
        "type": "boolean", "default": false,
        "description": "False (default) omits repeated content; true restores it. Other filters and limits still apply."
    });
    let search_path_description =
        "Search path (default '.'); absolute paths follow the stated filesystem permission.";
    let include_ignored_description = "Bypass .gitignore and .codemapignore (default false).";
    let glob_syntax = "ripgrep-style glob: slash-less patterns match basenames at any depth; '**' crosses directories, '*'/'?' do not; '{a,b}' expands and '!' negates.";
    let jev = &config.jev;
    // An enabled Jev stage appends its `<name>.jev.md` to the tool's ordinary prose, so both
    // configurations keep the same navigation guidance.
    let read_description = format!(
        "{}\n\n{}{}",
        filesystem_tool_description(
            include_str!("instructions/tools/read.md").trim_end(),
            permissions.read,
            &permissions.allowed_roots,
        ),
        include_str!("instructions/tools/read.evidence.md").trim_end(),
        jev_guidance(
            jev.is_enabled_for("read"),
            include_str!("instructions/tools/read.jev.md")
        ),
    );
    let find_description = filesystem_tool_description(
        include_str!("instructions/tools/find.md").trim_end(),
        permissions.find,
        &permissions.allowed_roots,
    );
    let grep_description = format!(
        "{}\n\n{}{}",
        filesystem_tool_description(
            include_str!("instructions/tools/grep.md").trim_end(),
            permissions.grep,
            &permissions.allowed_roots,
        ),
        include_str!("instructions/tools/grep.evidence.md").trim_end(),
        jev_guidance(
            jev.is_enabled_for("grep"),
            include_str!("instructions/tools/grep.jev.md")
        ),
    );
    let search_description = format!(
        "{}{}",
        include_str!("instructions/tools/search.md").trim_end(),
        jev_guidance(
            jev.is_enabled_for("search"),
            include_str!("instructions/tools/search.jev.md")
        ),
    );
    // Read-only stays true: neither stage writes anywhere. The open-world hint follows the
    // effective enable flag of this request, because an enabled stage may contact the
    // external provider even when no key is present at this moment.
    let search_annotations =
        serde_json::json!({ "readOnlyHint": true, "openWorldHint": jev.is_enabled_for("search") });
    let mut search_properties = serde_json::json!({
        "query": { "type": "string" },
        "include_seen": include_seen_schema.clone(),
        "include_events": { "type": "boolean", "default": true, "description": "Add related static event maps and Source routes independently of caller_context. False suppresses both; event_navigation.is_enabled=false disables these analyses." },
        "event_key": { "type": "string", "description": "Exact configured event key (1-256 bytes), not ranked search; query is required. Zero endpoints does not prove no route. Bus identity and qualifiers remain separate." },
        "caller_context": { "type": "boolean", "description": "Depth-one callers/callees for detail snippets; defaults to caller_context_default. False also skips callsite implementation lookup, but retains declaration/implementation and static collection links." },
        "language_hint": { "type": "string", "description": "Query language for cross-language ranking, e.g. 'typescript' or 'rust'; omitted means language-agnostic." },
        "extension_hint": { "type": "string", "description": "Query extension for same-extension ranking, e.g. 'ts' or '.rs'; omitted leaves ranking unchanged." }
    });
    if is_monorepo {
        if let Some(properties) = search_properties.as_object_mut() {
            properties.insert(
                "workspace_scope".to_string(),
                serde_json::json!({
                    "type": "string",
                    "description": "Limit the search to a scope listed by initial_instructions, by path or unique basename; subdirectories stay narrow and files select their parent. A folder outside the start folder or in a linked worktree searches its own repository's index, created on first use. Omit or use 'all'/'전체' for repo-wide search. Never widens automatically. Alias: scope."
                }),
            );
        }
    }
    let mut result = serde_json::json!({
                "tools": [
                    {
                        "name": "initial_instructions",
                        "description": include_str!("instructions/tools/initial_instructions.md").trim_end(),
                        // Navigation tools are read-only over the local workspace. Declaring it
                        // matters: clients gate approval on these hints (Codex auto-cancels
                        // un-annotated tools in non-interactive runs, and prompts per call in
                        // interactive ones).
                        "annotations": { "readOnlyHint": true, "openWorldHint": false },
                        "inputSchema": initial_instructions_schema(jev.is_any_enabled())
                    },
                    {
                        "name": "search",
                        "description": search_description,
                        "annotations": search_annotations,
                        "inputSchema": {
                            "type": "object",
                            "properties": search_properties,
                            "required": ["query"]
                        }
                    },
                    {
                        "name": "read",
                        "description": read_description,
                        "annotations": { "readOnlyHint": true, "openWorldHint": jev.is_enabled_for("read") },
                        "inputSchema": {
                            "type": "object",
                            "properties": {
                                "include_seen": include_seen_schema.clone(),
                                "view": { "type": "string", "enum": ["full", "source", "definitions", "relations"], "default": "full", "description": read_view_description },
                                "unresolved": { "type": "string", "enum": ["list", "count"], "default": "list", "description": unresolved_description },
                                "include_events": { "type": "boolean", "default": true, "description": live_events_description },
                                "expand": { "type": "string", "enum": ["none", "callable"], "default": "none", "description": "callable reads the smallest supported named callable at offset/start, including attached attributes, and overrides limit/end; none (default) reads a line window." },
                                "file_path": { "type": "string", "description": "File to read, workspace-relative or absolute within the stated permission. Aliases: path/file/query. Either file_path or ranges is required; using both is an error." },
                                "offset": { "type": "integer", "description": "1-indexed start line (default 1). Aliases: 'start_line'/'start'." },
                                "limit": { "type": "integer", "description": "Max lines to read from offset. The 1-based inclusive 'end_line'/'end' aliases derive limit relative to the effective offset. String-typed numerics (e.g. \"228\") are accepted." },
                                "ranges": {
                                    "type": "array", "minItems": 1, "maxItems": read::MAX_READ_RANGES,
                                    "description": "Read several files or targeted windows in one call, in order; set offset/limit on large files to stay within the batch budget. Either file_path or ranges is required; using both is an error. Shared view/expand/include_seen and other presentation options apply to every item. Top-level offset/limit are not inherited. Item errors remain inline; the total byte budget may defer whole items with a continuation notice.",
                                    "items": {
                                        "type": "object",
                                        "properties": {
                                            "file_path": { "type": "string", "description": "File to read with the same permissions as a single read. Aliases: path/file/query; camel/kebab variants are accepted." },
                                            "offset": { "type": "integer", "description": "1-indexed start (default 1). Aliases: start_line/start, including camel/kebab variants. String numerics accepted." },
                                            "limit": { "type": "integer", "description": "Max lines. Inclusive end_line/end aliases derive limit from the effective offset; explicit offset/limit win. Camel/kebab variants and string numerics accepted." }
                                        },
                                        "required": ["file_path"]
                                    }
                                }
                            }
                        }
                    },
                    {
                        "name": "find",
                        "description": find_description,
                        "annotations": { "readOnlyHint": true, "openWorldHint": false },
                        "inputSchema": {
                            "type": "object",
                            "properties": {
                                "pattern": { "type": "string", "description": format!("Glob or regex selected by pattern_type. In glob mode, use {glob_syntax}") },
                                "path": { "type": "string", "description": search_path_description },
                                "include_ignored": { "type": "boolean", "description": include_ignored_description },
                                "entry_type": { "type": "string", "enum": ["file", "directory", "all"], "default": "file", "description": "Regular files, directories, or both; all does not follow symlinks." },
                                "max_depth": { "type": "integer", "minimum": 0, "description": "Base is depth zero and never returned; zero yields no results, omitted means unlimited depth." },
                                "pattern_type": { "type": "string", "enum": ["glob", "regex"], "default": "glob", "description": "Select glob or case-sensitive basename regex. Regex preserves escapes and uses path as its root without splitting absolute prefixes." }
                            },
                            "required": ["pattern"]
                        }
                    },
                    {
                        "name": "grep",
                        "description": grep_description,
                        "annotations": { "readOnlyHint": true, "openWorldHint": jev.is_enabled_for("grep") },
                        "inputSchema": {
                            "type": "object",
                            "properties": {
                                "include_seen": include_seen_schema.clone(),
                                "view": { "type": "string", "enum": ["full", "source", "source_grouped", "definitions", "relations"], "default": "full", "description": format!("{live_view_description} source_grouped keeps all source rows under file headings without declaration/relationship work; prefer it for source inspection.") },
                                "unresolved": { "type": "string", "enum": ["list", "count"], "default": "list", "description": unresolved_description },
                                "include_events": { "type": "boolean", "default": true, "description": live_events_description },
                                "expand": { "type": "string", "enum": ["none", "callable"], "default": "callable", "description": "Content mode defaults to the smallest named callable per match, deduplicated per body, ignoring -A/-B/-C. none returns matching rows with line context. Omitted in file/count modes means no expansion." },
                                "pattern": { "type": "string", "description": "Regular expression, not fixed text; escape regex metacharacters when matching code literally." },
                                "path": { "type": "string", "description": search_path_description },
                                "glob": { "type": "string", "description": format!("File filter using {glob_syntax} Slashed patterns are relative to path. Separate patterns with whitespace/commas outside braces. Aliases: include/file_pattern.") },
                                "type": { "type": "string", "description": "Filter by ripgrep file type (e.g. 'rust', 'py', 'ts')." },
                                "output_mode": { "type": "string", "enum": ["content", "files_with_matches", "count"], "description": "content (default): 42:match/43-context rows; view=source adds paths. files_with_matches: paths; count: per-file counts. File/count modes ignore full/source/source_grouped view; other views, unresolved=count, expand=callable or include_events=true are errors." },
                                "-i": { "type": "boolean", "description": "Case-insensitive (default false)." },
                                "-n": { "type": "boolean", "description": "Show line numbers in content mode (default true)." },
                                "-A": { "type": "integer", "description": "Context lines after each match." },
                                "-B": { "type": "integer", "description": "Context lines before each match." },
                                "-C": { "type": "integer", "description": "Context lines on both sides; overrides -A/-B." },
                                "multiline": { "type": "boolean", "description": "Allow matches to span lines (default false)." },
                                "head_limit": { "type": "integer", "description": "Page size: callable/fallback groups when expanded, returned rows otherwise. Default 250; 0 removes the count limit but keeps byte caps." },
                                "offset": { "type": "integer", "description": "Zero-based page offset in the same units as head_limit; default 0. Continue with the returned next_offset when present." },
                                "include_ignored": { "type": "boolean", "description": include_ignored_description }
                            },
                            "required": ["pattern"]
                        }
                    }
                ]
    });
    result["tools"]
        .as_array_mut()
        .unwrap()
        .push(analyze::definition());
    if config.related_terms.enabled {
        result["tools"]
            .as_array_mut()
            .unwrap()
            .push(synonyms::definition());
    }
    let mut meta = serde_json::Map::new();
    if let Some(limit) = config.client_output.claude_max_result_chars {
        meta.insert("anthropic/maxResultSizeChars".into(), limit.into());
    }
    // Read by @buyong/pi-mcp-adapter; pi's built-in MCP drops tool `_meta`.
    if let Some(limit) = config.client_output.pi_max_bytes {
        meta.insert("pi/maxOutputBytes".into(), limit.into());
    }
    if !meta.is_empty() {
        for tool in result["tools"].as_array_mut().into_iter().flatten() {
            tool["_meta"] = Value::Object(meta.clone());
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::normalize_glob_prefix;

    #[test]
    fn test_normalize_glob_prefix_accepts_windows_separators() {
        assert_eq!(normalize_glob_prefix(".\\src\\*.rs"), "src/*.rs");
        assert_eq!(normalize_glob_prefix("!.\\src\\*.rs"), "!src/*.rs");
    }

    #[test]
    fn test_initial_guidance_distinguishes_locations_from_cross_file_evidence() {
        let old_sentence = "Stop when the requested facts are established.";
        let new_sentence = "For unscoped discovery, search/grep requested concepts repo-wide, then narrow. Verify requested links' ends, transfer/registration and conditions in source. Follow missing links before stopping, or state the blocker and gap.";
        // The overview tool is removed, so the sentence pointing away from it goes too.
        let overview_sentence = " A known file or line needs no intermediate overview.";
        // Read trailers now find callers and importers, so following them depends on the question.
        let old_trailer_sentence = "A read view=source may end with callers from outside the window for the functions it shows; follow them to find what reaches a function (entry points).";
        let new_trailer_sentence = "A read view=source may end with callers from outside the window for the functions it shows and with other files importing its declarations; these are static uses, so follow the ones the question needs to find what reaches or uses that code.";
        // Conceptual/cross-subsystem discovery starts with search; compact/medium files can be
        // read whole while large files use offset/limit windows.
        let old_discovery_sentence = "For source-only text discovery, prefer grep view=source_grouped with expand=none; read view=source for missing ranges.";
        let new_discovery_sentence = "For conceptual or cross-subsystem discovery, start with search; for exact-text scans, prefer grep view=source_grouped with expand=none; use read view=source for compact/medium target files or offset/limit windows on large files.";
        let original_common = r#"Use returned source evidence directly; read only missing ranges. A known file or line needs no intermediate overview. Stop when the requested facts are established. Partial, ambiguous or list-only results are incomplete evidence, and missing indexed declarations do not prove absent source. Analysis notices do not require rereading visible code. Follow explicit truncation or recovery notices; oversized bodies need smaller read windows.

Within an MCP connection, search/read/grep omit unchanged source already delivered or repeated in the same response. Find returns its complete current result on every call. New source stays. One <--removed duplicated--> marker replaces repeats. Set include_seen=true to restore the current result, including after context loss. This rule is independent of Jev.

Full output groups declarations and their relationships under numbered file headings, followed by one results section per file. Methods stay under their owner. Pathless L42 refers to the current file heading; foreign locations keep paths.

For source-only text discovery, prefer grep view=source_grouped with expand=none; read view=source for missing ranges. A read view=source may end with callers from outside the window for the functions it shows; follow them to find what reaches a function (entry points). Search may group non-call reference locations and reuse labeled analysis notes. A body deferred by the delivery budget is unshown evidence, not an unrelatedness judgment; its read range restores it.

Relationships obey scope, exclusions, freshness and shared output budgets. Source/model/candidate and precise/unresolved labels distinguish evidence; static calls, callback passing and event registration do not prove runtime execution or delivery order. Source routes distinguish callback candidates, argument transfer and data consumers without classifying events.

read/find/grep state their current filesystem permission: workspace confines paths to this workspace; allowed_roots also permits the listed external roots; anywhere permits any reachable path. [REDACTED] or asterisks represent hidden values, not source or replacement code. Matching uses original data; masking cannot detect every secret format."#;
        let expected_monorepo = "The scope inventory below lists selectable scopes; call initial_instructions again only if it reports a warming indexer. Scopes include both conventional workspaces and top-level source roots. Check language counts rather than inferring ownership from names. Confirm scope before broad changes; an explicit whole-repository request already supplies that choice.";
        let common = include_str!("instructions/tools/initial_instructions.result.md").trim_end();
        let monorepo =
            include_str!("instructions/tools/initial_instructions.result.monorepo.md").trim_end();

        assert_eq!(old_sentence.chars().count(), 46);
        assert_eq!(new_sentence.chars().count(), 224);
        assert_eq!(original_common.chars().count(), 2_225);
        assert_eq!(overview_sentence.chars().count(), 53);
        assert_eq!(old_trailer_sentence.chars().count(), 151);
        assert_eq!(new_trailer_sentence.chars().count(), 240);
        assert_eq!(old_discovery_sentence.chars().count(), 118);
        assert_eq!(new_discovery_sentence.chars().count(), 228);
        assert_eq!(
            common
                .replace(new_sentence, old_sentence)
                .replace(new_trailer_sentence, old_trailer_sentence)
                .replace(new_discovery_sentence, old_discovery_sentence),
            original_common.replace(overview_sentence, ""),
            "all guidance outside the stop, overview, discovery and read trailer sentences must remain unchanged"
        );
        assert_eq!(common.matches(new_trailer_sentence).count(), 1);
        assert_eq!(common.matches(new_discovery_sentence).count(), 1);
        assert_eq!(monorepo, expected_monorepo);
        assert_eq!(monorepo.chars().count(), 361);
        assert!(
            common.contains(new_sentence),
            "missing cross-file stop rule"
        );
        assert_eq!(common.matches(new_sentence).count(), 1);
        assert!(!common.contains(old_sentence));
        assert_eq!(
            common.chars().count(),
            original_common.chars().count() + 178 - 53 + 89 + 110
        );
        assert_eq!(common.chars().count(), 2_549);

        let expected = if crate::codemap::looks_like_monorepo_workspace() {
            format!("{common}\n\n{expected_monorepo}")
        } else {
            common.to_string()
        };
        // Repo-wide discovery is stated once, in the common guidance, for every workspace.
        assert_eq!(expected.matches("repo-wide").count(), 1);
        assert_eq!(
            super::instructions(),
            super::with_related_terms_guidance(expected)
        );
    }
}
