//! Connection-local source delivery history, independent of relevance selection.
use regex::Regex;
use serde_json::Value;
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::LazyLock;

const MAX_SOURCE_LINES: usize = 100_000;
const MAX_SOURCE_FILES: usize = 1_024;
const MAX_TRAILER_ENTRIES: usize = 50_000;
const MAX_REVISION_BYTES: u64 = 8 * 1024 * 1024;
const REMOVED_DUPLICATE_NOTE: &str = "<--removed duplicated-->";

const TRAILER_HEADERS: [&str; 5] = [
    crate::tools::live_symbols::OUTSIDE_CALLERS_HEADER,
    crate::tools::live_symbols::OUTSIDE_CALLEES_HEADER,
    crate::tools::live_symbols::IMPLEMENTATIONS_HEADER,
    crate::tools::live_symbols::SHARED_KEYS_HEADER,
    crate::tools::live_symbols::IMPORTERS_HEADER,
];

fn is_trailer_header(line: &str) -> bool {
    TRAILER_HEADERS.contains(&line)
}

fn is_trailer_footer_row(line: &str) -> bool {
    line.starts_with("- ")
        && (line.contains(" more function(s) ")
            || line.contains(" more declaration(s) ")
            || line.contains(" more key(s) ")
            || line.contains(" more shared key(s) ")
            || line.contains(" more symbol(s) ")
            || line.contains(" more implementation(s) ")
            || line.contains(" in window not checked")
            || line.starts_with("- caller lookup stopped")
            || line.starts_with("- callee lookup stopped")
            || line.starts_with("- import lookup stopped"))
}
static HEADING: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^## [0-9]+\. (.+)$").unwrap());
static GROUP_ROW: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^([0-9]+)([:-])(.*)$").unwrap());
static GREP_ROW: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(.+?)([:-])([0-9]+)([:-])(.*)$").unwrap());
type LineKey = (usize, blake3::Hash);
#[derive(Clone)]
struct SourceFile {
    revision: blake3::Hash,
    /// Lines delivered by any source-bearing tool (`search`, `read`, `grep`).
    lines: HashSet<LineKey>,
    /// Lines delivered as part of a contiguous `read` window.
    read_lines: HashSet<LineKey>,
}
#[derive(Default)]
pub(super) struct SourceHistory {
    files: HashMap<PathBuf, SourceFile>,
    pending: HashMap<PathBuf, SourceFile>,
    line_count: usize,
    /// Read caller trailers already delivered, keyed by file and trailer text.
    trailers: HashSet<blake3::Hash>,
    pending_trailers: Vec<blake3::Hash>,
}
/// A range that does not fit must not become evidence delivered to the client.
pub(super) struct PendingCheckpoint {
    files: HashMap<PathBuf, SourceFile>,
    trailers: Vec<blake3::Hash>,
}
#[derive(Default)]
pub(super) struct FoldedSource {
    pub spans: usize,
    pub lines: usize,
    pub saved_bytes: usize,
    /// Rendered source removed per file, excluding the replacement notice.
    pub removed_source_bytes: HashMap<String, usize>,
}
struct Row {
    path: String,
    key: LineKey,
    start: usize,
    end: usize,
}
fn display_path(path: &str) -> String {
    let p = std::path::Path::new(path);
    if let Ok(root) = std::env::current_dir() {
        if let Ok(relative) = p.strip_prefix(root) {
            return relative.to_string_lossy().into_owned();
        }
    }
    path.strip_prefix("./").unwrap_or(path).to_owned()
}
fn read_path(arguments: &Value) -> Option<String> {
    ["file_path", "path", "file", "query"]
        .iter()
        .find_map(|key| crate::tools::get_arg(arguments, key).and_then(Value::as_str))
        .map(display_path)
}
fn source_row(line: &str) -> Option<LineKey> {
    let (number, body) = line
        .split_once('|')
        .filter(|(n, _)| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
        .or_else(|| line.trim_start().split_once('→'))?;
    let number = number.parse::<usize>().ok().filter(|n| *n > 0)?;
    Some((number, blake3::hash(body.as_bytes())))
}
fn rows(tool: &str, arguments: &Value, text: &str) -> Vec<Row> {
    let view = crate::tools::get_arg(arguments, "view")
        .and_then(Value::as_str)
        .unwrap_or("full");
    if !matches!(view, "full" | "source" | "source_grouped")
        || (tool == "grep"
            && (crate::tools::get_arg(arguments, "-n").and_then(Value::as_bool) == Some(false)
                || crate::tools::get_arg(arguments, "output_mode")
                    .and_then(Value::as_str)
                    .is_some_and(|mode| mode != "content")))
        || (tool == "search" && crate::tools::get_arg(arguments, "event_key").is_some())
    {
        return Vec::new();
    }
    let mut path = if tool == "read" {
        read_path(arguments)
    } else {
        None
    };
    let mut result = Vec::new();
    let mut start = 0;
    for raw in text.split_inclusive('\n') {
        let line = raw.strip_suffix('\n').unwrap_or(raw);
        if let Some(heading) = HEADING.captures(line).filter(|_| tool != "read") {
            path = Some(display_path(heading.get(1).unwrap().as_str()));
        } else {
            let row = if tool == "grep" && view == "source" {
                GREP_ROW.captures(line).and_then(|m| {
                    Some((
                        display_path(&m[1]),
                        (m[3].parse().ok()?, blake3::hash(m[5].as_bytes())),
                    ))
                })
            } else if let Some(path) = &path {
                if let Some(key) = source_row(line) {
                    Some((path.clone(), key))
                } else if tool == "grep" && matches!(view, "full" | "source_grouped") {
                    GROUP_ROW.captures(line).and_then(|m| {
                        Some((
                            path.clone(),
                            (m[1].parse().ok()?, blake3::hash(m[3].as_bytes())),
                        ))
                    })
                } else {
                    None
                }
            } else {
                None
            };
            if let Some((path, key)) = row {
                if key.0 > 0 {
                    result.push(Row {
                        path,
                        key,
                        start,
                        end: start + raw.len(),
                    });
                }
            }
        }
        start += raw.len();
    }
    result
}
fn file_revision(path: &str) -> Option<(PathBuf, blake3::Hash)> {
    // Files outside the start folder, such as another root's, count when the session may read
    // them.
    let path = crate::workspace::resolve_within_cwd(path)
        .or_else(|_| {
            crate::workspace::resolve_for_filesystem_tool(
                path,
                crate::workspace::FilesystemTool::Read,
            )
        })
        .ok()?;
    let metadata = std::fs::metadata(&path).ok()?;
    if !metadata.is_file() || metadata.len() > MAX_REVISION_BYTES {
        return None;
    }
    Some((path.clone(), blake3::hash(&std::fs::read(path).ok()?)))
}
impl SourceHistory {
    /// Delivery options must not affect retrieval or enter a Jev request body.
    pub fn tool_arguments<'a>(tool: &str, arguments: &'a Value) -> Cow<'a, Value> {
        if !matches!(tool, "search" | "read" | "grep")
            || crate::tools::get_arg(arguments, "include_seen").is_none()
        {
            return Cow::Borrowed(arguments);
        }
        let mut request = arguments.clone();
        if let Some(request) = request.as_object_mut() {
            request.retain(|key, _| {
                key.chars()
                    .filter(|c| *c != '_' && *c != '-')
                    .flat_map(char::to_lowercase)
                    .collect::<String>()
                    != "includeseen"
            });
        }
        Cow::Owned(request)
    }

    pub fn validate_arguments(tool: &str, arguments: &Value) -> Result<(), (i64, String)> {
        if matches!(tool, "search" | "read" | "grep")
            && crate::tools::get_arg(arguments, "include_seen")
                .is_some_and(|value| !value.is_boolean())
        {
            return Err((-32602, "Parameter 'include_seen' must be a boolean".into()));
        }
        Ok(())
    }

    pub fn clear(&mut self) {
        self.files.clear();
        self.pending.clear();
        self.line_count = 0;
        self.trailers.clear();
        self.pending_trailers.clear();
    }
    pub fn begin_request(&mut self) {
        self.discard_pending();
    }
    pub fn pending_checkpoint(&self) -> PendingCheckpoint {
        PendingCheckpoint {
            files: self.pending.clone(),
            trailers: self.pending_trailers.clone(),
        }
    }
    pub fn restore_pending(&mut self, checkpoint: PendingCheckpoint) {
        self.pending = checkpoint.files;
        self.pending_trailers = checkpoint.trailers;
    }
    pub fn discard_pending(&mut self) {
        self.pending.clear();
        self.pending_trailers.clear();
    }
    /// Successful write/flush is not acknowledgement of client context retention.
    pub fn commit_written(&mut self) {
        if self
            .trailers
            .len()
            .saturating_add(self.pending_trailers.len())
            > MAX_TRAILER_ENTRIES
        {
            self.trailers.clear();
        }
        self.trailers
            .extend(std::mem::take(&mut self.pending_trailers));
        for (path, source) in std::mem::take(&mut self.pending) {
            if self.line_count.saturating_add(source.lines.len()) > MAX_SOURCE_LINES
                || self.files.len() >= MAX_SOURCE_FILES
            {
                self.clear();
                return;
            }
            let entry = self.files.entry(path).or_insert_with(|| SourceFile {
                revision: source.revision,
                lines: HashSet::new(),
                read_lines: HashSet::new(),
            });
            if entry.revision != source.revision {
                self.line_count -= entry.lines.len();
                entry.lines.clear();
                entry.read_lines.clear();
                entry.revision = source.revision;
            }
            let previous = entry.lines.len();
            entry.lines.extend(source.lines);
            entry.read_lines.extend(source.read_lines);
            self.line_count += entry.lines.len() - previous;
        }
    }
    pub fn prepare(&mut self, tool: &str, arguments: &Value, response: &mut Value) -> FoldedSource {
        let mut folded = FoldedSource::default();
        if !matches!(tool, "search" | "read" | "grep")
            || response.get("isError").and_then(Value::as_bool) == Some(true)
        {
            return folded;
        }
        let Some(content) = response.get_mut("content").and_then(Value::as_array_mut) else {
            return folded;
        };
        if content.len() != 1 || content[0].get("type").and_then(Value::as_str) != Some("text") {
            return folded;
        }
        let Some(text) = content[0].get("text").and_then(Value::as_str) else {
            return folded;
        };
        let rows = rows(tool, arguments, text);
        let is_read = tool == "read";
        let mut revisions = HashMap::new();
        let mut repeated = Vec::with_capacity(rows.len());
        for row in &rows {
            let revision = revisions
                .entry(row.path.clone())
                .or_insert_with(|| file_revision(&row.path));
            let was_written = revision.as_ref().is_some_and(|(path, revision)| {
                self.files.get(path).is_some_and(|source| {
                    source.revision == *revision
                        && if is_read {
                            source.read_lines.contains(&row.key)
                        } else {
                            source.lines.contains(&row.key)
                        }
                })
            });
            let is_repeated_in_response = if let Some((path, revision)) = revision {
                let pending = self
                    .pending
                    .entry(path.clone())
                    .or_insert_with(|| SourceFile {
                        revision: *revision,
                        lines: HashSet::new(),
                        read_lines: HashSet::new(),
                    });
                if pending.revision != *revision {
                    pending.revision = *revision;
                    pending.lines.clear();
                    pending.read_lines.clear();
                }
                let is_new_line = pending.lines.insert(row.key);
                if is_read {
                    !pending.read_lines.insert(row.key)
                } else {
                    !is_new_line
                }
            } else {
                false
            };
            repeated.push(was_written || is_repeated_in_response);
        }
        let should_fold =
            crate::tools::get_arg(arguments, "include_seen").and_then(Value::as_bool) != Some(true);
        // A read's trailers follow its source rows; deduplicate per section/row so overlapping
        // windows across a multi-range read (even with `include_seen=true`) or consecutive session
        // reads (when `should_fold`) drop repeated rows while preserving every new row.
        let mut trailer_replacement: Option<(std::ops::Range<usize>, String, bool)> = None;
        let trailer_start = (tool == "read")
            .then(|| {
                TRAILER_HEADERS
                    .iter()
                    .filter_map(|header| text.find(&format!("\n{header}")))
                    .min()
            })
            .flatten()
            .map(|newline| newline + 1);
        if let (Some(start), Some(path)) = (trailer_start, read_path(arguments)) {
            let trailer_text = &text[start..];
            let mut kept_sections: Vec<String> = Vec::new();
            let mut current_header: Option<&str> = None;
            let mut current_items: Vec<&str> = Vec::new();
            let mut current_footers: Vec<&str> = Vec::new();
            let mut dropped_rows = 0usize;

            let flush_section = |header: &mut Option<&str>,
                                 items: &mut Vec<&str>,
                                 footers: &mut Vec<&str>,
                                 out: &mut Vec<String>| {
                if let Some(heading) = header.take() {
                    if !items.is_empty() {
                        let mut section = String::from(heading);
                        for line in items.iter().chain(footers.iter()) {
                            section.push('\n');
                            section.push_str(line);
                        }
                        out.push(section);
                    }
                    items.clear();
                    footers.clear();
                }
            };

            for line in trailer_text.lines() {
                if is_trailer_header(line) {
                    flush_section(
                        &mut current_header,
                        &mut current_items,
                        &mut current_footers,
                        &mut kept_sections,
                    );
                    current_header = Some(line);
                } else if let Some(header) = current_header {
                    if is_trailer_footer_row(line) {
                        current_footers.push(line);
                    } else if line.starts_with("- ") {
                        let key = blake3::hash(format!("{path}\0{header}\0{line}").as_bytes());
                        let is_dup = (should_fold && self.trailers.contains(&key))
                            || self.pending_trailers.contains(&key);
                        if is_dup {
                            dropped_rows += 1;
                        } else {
                            self.pending_trailers.push(key);
                            current_items.push(line);
                        }
                    } else {
                        flush_section(
                            &mut current_header,
                            &mut current_items,
                            &mut current_footers,
                            &mut kept_sections,
                        );
                        let key = blake3::hash(format!("{path}\0{line}").as_bytes());
                        let is_dup = (should_fold && self.trailers.contains(&key))
                            || self.pending_trailers.contains(&key);
                        if is_dup {
                            dropped_rows += 1;
                        } else {
                            self.pending_trailers.push(key);
                            kept_sections.push(line.to_string());
                        }
                    }
                } else {
                    let key = blake3::hash(format!("{path}\0{line}").as_bytes());
                    let is_dup = (should_fold && self.trailers.contains(&key))
                        || self.pending_trailers.contains(&key);
                    if is_dup {
                        dropped_rows += 1;
                    } else {
                        self.pending_trailers.push(key);
                        kept_sections.push(line.to_string());
                    }
                }
            }
            flush_section(
                &mut current_header,
                &mut current_items,
                &mut current_footers,
                &mut kept_sections,
            );

            if dropped_rows > 0 {
                let replacement = kept_sections.join("\n");
                let whole_trailer_folded = replacement.is_empty();
                let edit_start = if whole_trailer_folded && !should_fold && start > 0 {
                    start - 1
                } else {
                    start
                };
                trailer_replacement =
                    Some((edit_start..text.len(), replacement, whole_trailer_folded));
            }
        }
        let mut edits: Vec<(std::ops::Range<usize>, String)> = Vec::new();
        let mut folded_source_spans = 0usize;
        if should_fold {
            // Fold only complete contiguous source blocks whose every line was already delivered.
            // Never excise scattered interior lines or slice off partial-overlap headers.
            let mut block_start = 0;
            while block_start < rows.len() {
                let mut block_end = block_start + 1;
                while block_end < rows.len()
                    && rows[block_end].path == rows[block_end - 1].path
                    && rows[block_end].start == rows[block_end - 1].end
                    && rows[block_end - 1].key.0.checked_add(1) == Some(rows[block_end].key.0)
                {
                    block_end += 1;
                }
                if repeated[block_start..block_end]
                    .iter()
                    .all(|&is_repeated| is_repeated)
                {
                    let first = &rows[block_start];
                    let last = &rows[block_end - 1];
                    folded.spans += 1;
                    folded_source_spans += 1;
                    folded.lines += block_end - block_start;
                    *folded
                        .removed_source_bytes
                        .entry(first.path.clone())
                        .or_default() += last.end - first.start;
                    edits.push((first.start..last.end, String::new()));
                }
                block_start = block_end;
            }
        }
        let mut should_append_note = folded_source_spans > 0;
        if let Some((range, replacement, whole_trailer_folded)) = trailer_replacement {
            folded.spans += 1;
            if whole_trailer_folded && should_fold {
                should_append_note = true;
            }
            edits.push((range, replacement));
        }
        if !edits.is_empty() {
            let mut output = String::with_capacity(text.len());
            let mut cursor = 0;
            for (range, replacement) in edits {
                if range.start < cursor {
                    continue;
                }
                output.push_str(&text[cursor..range.start]);
                output.push_str(&replacement);
                cursor = range.end;
            }
            output.push_str(&text[cursor..]);
            if should_append_note {
                if !output.is_empty() && !output.ends_with('\n') {
                    output.push('\n');
                }
                output.push_str(REMOVED_DUPLICATE_NOTE);
            }
            folded.saved_bytes = text.len().saturating_sub(output.len());
            content[0]["text"] = Value::String(output);
        }
        folded
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn numbered_lines(lines: &[&str], start_line: usize) -> String {
        lines
            .iter()
            .enumerate()
            .map(|(i, line)| format!("{}|{line}", start_line + i))
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn search_numbered_lines(lines: &[&str], start_line: usize) -> String {
        lines
            .iter()
            .enumerate()
            .map(|(i, line)| format!("{:>6}\u{2192}{line}", start_line + i))
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn text_response(text: String) -> Value {
        json!({ "content": [{ "type": "text", "text": text }] })
    }

    fn response_str(response: &Value) -> &str {
        response["content"][0]["text"].as_str().unwrap()
    }

    #[test]
    fn read_keeps_contiguous_source_after_grep_search_and_partial_overlap_while_folding_full_repeats(
    ) {
        let _pin = crate::config::pin_test_config(crate::config::ResolvedConfig::default());
        let temp = tempfile::tempdir().unwrap();

        let connection_lines = [
            "pub fn plan_route(host: &str, port: u16, allowlist: &Allowlist) -> Route {",
            "    // Resolve once to avoid DNS rebinding.",
            "    match PinnedHost::resolve_for_allowlist(host, port, allowlist) {",
            "        Ok(pinned) => Route::Direct(pinned),",
            "        Err(PinnedHostError::AllAddressesForbidden) => Route::Denied,",
            "        Err(err) => Route::Failed(err),",
            "    }",
            "}",
        ];
        let connection_path = temp.path().join("connection.rs");
        std::fs::write(
            &connection_path,
            format!("{}\n", connection_lines.join("\n")),
        )
        .unwrap();
        let conn = connection_path.to_string_lossy().into_owned();

        let mut history = SourceHistory::default();

        // 1. Scattered `grep` hits inside `fn plan_route`.
        history.begin_request();
        let mut grep_resp = text_response(format!(
            "## 1. {conn}\n3:{}\n5:{}\n",
            connection_lines[2], connection_lines[4]
        ));
        history.prepare(
            "grep",
            &json!({ "pattern": "PinnedHost", "view": "source_grouped" }),
            &mut grep_resp,
        );
        history.commit_written();

        // 2. Partial `search` snippet covering the header of `fn plan_route`.
        history.begin_request();
        let mut search_resp = text_response(format!(
            "## 1. {conn}\n{}\n",
            search_numbered_lines(&connection_lines[0..3], 1)
        ));
        history.prepare(
            "search",
            &json!({ "query": "plan_route" }),
            &mut search_resp,
        );
        history.commit_written();

        // 3. Subsequent `read` must deliver the entire contiguous function with zero excised lines.
        let full_read_text = format!(
            "{}\n{}\n- plan_route L1: dispatch (router.rs:10)",
            numbered_lines(&connection_lines, 1),
            crate::tools::live_symbols::OUTSIDE_CALLERS_HEADER,
        );
        history.begin_request();
        let mut read_resp = text_response(full_read_text.clone());
        let read_args = json!({ "file_path": conn, "offset": 1, "limit": 8, "view": "source" });
        let folded = history.prepare("read", &read_args, &mut read_resp);
        history.commit_written();
        assert_eq!(folded.lines, 0);
        assert_eq!(response_str(&read_resp), full_read_text);

        // 4. Exact repeat `read` and fully-contained sub-range `read` still fold cleanly.
        history.begin_request();
        let mut repeat_resp = text_response(full_read_text.clone());
        let folded_repeat = history.prepare("read", &read_args, &mut repeat_resp);
        history.commit_written();
        assert_eq!(folded_repeat.lines, connection_lines.len());
        assert_eq!(response_str(&repeat_resp), REMOVED_DUPLICATE_NOTE);

        history.begin_request();
        let mut sub_resp = text_response(numbered_lines(&connection_lines[2..6], 3));
        let folded_sub = history.prepare(
            "read",
            &json!({ "file_path": conn, "offset": 3, "limit": 4, "view": "source" }),
            &mut sub_resp,
        );
        history.commit_written();
        assert_eq!(folded_sub.lines, 4);
        assert_eq!(response_str(&sub_resp), REMOVED_DUPLICATE_NOTE);

        // `include_seen: true` restores verbatim.
        history.begin_request();
        let mut restored_resp = text_response(full_read_text.clone());
        let mut include_seen_args = read_args.clone();
        include_seen_args["include_seen"] = Value::Bool(true);
        let folded_restored = history.prepare("read", &include_seen_args, &mut restored_resp);
        history.commit_written();
        assert_eq!(folded_restored.lines, 0);
        assert_eq!(response_str(&restored_resp), full_read_text);

        // 5. Partial-overlap and interior-overlap `read` calls keep contiguous source intact,
        // while Path A's per-row trailer dedup still removes duplicate trailer rows.
        let partial_lines = [
            "fn a() { step1(); }",
            "fn b() {",
            "    step2();",
            "    step3();",
            "}",
            "fn c() {",
            "    step4();",
            "}",
        ];
        let partial_path = temp.path().join("partial.rs");
        std::fs::write(&partial_path, format!("{}\n", partial_lines.join("\n"))).unwrap();
        let partial = partial_path.to_string_lossy().into_owned();

        // First read covers interior lines 3..=5.
        history.begin_request();
        let mut interior_first = text_response(format!(
            "{}\n{}\n- b L2: main (main.rs:5)",
            numbered_lines(&partial_lines[2..5], 3),
            crate::tools::live_symbols::OUTSIDE_CALLERS_HEADER,
        ));
        history.prepare(
            "read",
            &json!({ "file_path": partial, "offset": 3, "limit": 3, "view": "source" }),
            &mut interior_first,
        );
        history.commit_written();

        // Enclosing read 1..=8 must NOT punch an interior hole at 3..=5, while deduplicating
        // the already-seen trailer row for `b L2` and keeping the new row for `c L6`.
        let enclosing_source = numbered_lines(&partial_lines, 1);
        history.begin_request();
        let mut enclosing_resp = text_response(format!(
            "{enclosing_source}\n{}\n- b L2: main (main.rs:5)\n- c L6: run (main.rs:9)",
            crate::tools::live_symbols::OUTSIDE_CALLERS_HEADER,
        ));
        let folded_enclosing = history.prepare(
            "read",
            &json!({ "file_path": partial, "offset": 1, "limit": 8, "view": "source" }),
            &mut enclosing_resp,
        );
        history.commit_written();
        assert_eq!(folded_enclosing.lines, 0);
        let enclosing_out = response_str(&enclosing_resp);
        assert!(
            enclosing_out.starts_with(&enclosing_source),
            "{enclosing_out}"
        );
        assert!(!enclosing_out.contains("- b L2:"), "{enclosing_out}");
        assert!(
            enclosing_out.contains("- c L6: run (main.rs:9)"),
            "{enclosing_out}"
        );
        assert!(
            !enclosing_out.contains(REMOVED_DUPLICATE_NOTE),
            "{enclosing_out}"
        );
    }

    #[test]
    fn compact_read_prefix_and_concise_headers_deduplicate_cleanly() {
        let _pin = crate::config::pin_test_config(crate::config::ResolvedConfig::default());
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("sample.rs");
        std::fs::write(&path, "pub fn a() {\n    let x = 1 | 2;\n}\n").unwrap();
        let path_str = path.to_string_lossy().into_owned();

        // Compact `read` output uses unpadded `N|` prefixes and preserves `|` inside code.
        let rendered = crate::tools::read::read_file(&json!({
            "file_path": path_str,
            "offset": 1,
            "limit": 3,
            "view": "source",
        }))
        .unwrap();
        assert_eq!(rendered, "1|pub fn a() {\n2|    let x = 1 | 2;\n3|}");

        // Compact `range_heading` formats path + inclusive line bounds cleanly and escapes newlines.
        assert_eq!(
            crate::tools::read::range_heading(
                1,
                &json!({ "file_path": "src/a.rs", "offset": 40, "limit": 120 })
            ),
            "## 1. src/a.rs:40-159\n"
        );
        assert_eq!(
            crate::tools::read::range_heading(2, &json!({ "file_path": "src/b.rs" })),
            "## 2. src/b.rs\n"
        );
        assert_eq!(
            crate::tools::read::range_heading(3, &json!({ "file_path": "src/c.rs", "offset": 20 })),
            "## 3. src/c.rs:20-EOF\n"
        );
        assert_eq!(
            crate::tools::read::range_heading(
                4,
                &json!({ "file_path": "a\nb.rs", "offset": 1, "limit": 2 })
            ),
            "## 4. \"a\\nb.rs\":1-2\n"
        );

        // All 5 concise trailer headers deduplicate cleanly per section/row with `1|` rows.
        assert_eq!(
            TRAILER_HEADERS,
            [
                "[Outside callers]",
                "[Outside callees]",
                "[Implementations]",
                "[Shared keys]",
                "[Importers]",
            ]
        );
        let with_trailers = format!(
            "{rendered}\n[Outside callers]\n- a L1: main (main.rs:2)\n[Outside callees]\n- a L1: helper (util.rs:5)\n[Implementations]\n- T.a L1: Impl.a (impl.rs:3)\n[Shared keys]\n- \"k\" L2: other.rs: f L4\n[Importers]\n- a L1: user.rs: run L9"
        );
        let mut history = SourceHistory::default();
        let args = json!({ "file_path": path_str, "offset": 1, "limit": 3, "view": "source" });

        history.begin_request();
        let mut first = text_response(with_trailers.clone());
        let f1 = history.prepare("read", &args, &mut first);
        history.commit_written();
        assert_eq!(f1.lines, 0);
        assert_eq!(response_str(&first), with_trailers);

        // Exact repeat folds both compact `1|` source rows and all 5 concise trailer sections.
        history.begin_request();
        let mut repeat = text_response(with_trailers);
        let f2 = history.prepare("read", &args, &mut repeat);
        history.commit_written();
        assert_eq!(f2.lines, 3);
        assert_eq!(response_str(&repeat), REMOVED_DUPLICATE_NOTE);
    }
}
