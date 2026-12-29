//! `read` — file windows with `cat -n` style line numbers, mirroring Claude
//! Code's Read tool so an agent can swap its built-in without surprises. Direct
//! filesystem I/O, no index/engine dependency.

use super::live_symbols::{LiveAnchor, LiveOutput};
use super::{get_arg, lenient_usize};
use crate::workspace::{current_dir, resolve_for_filesystem_tool, FilesystemTool};
use serde_json::Value;

/// When `limit` is omitted, refuse to read files larger than this so a single call
/// can't dump an unbounded blob (matches Claude Code's 256 KiB read cap).
const READ_FILE_BYTE_CAP: u64 = 262_144;

pub(crate) const MAX_READ_RANGES: usize = 20;

pub(crate) fn has_ranges(args: &Value) -> bool {
    get_arg(args, "ranges").is_some_and(|value| !value.is_null())
}

/// Batch validation is separate from item validation so one bad file does not discard
/// successful windows. Top-level path aliases are just as ambiguous as `file_path`.
pub(crate) fn ranges(args: &Value) -> Result<Option<&[Value]>, (i64, String)> {
    if !has_ranges(args) {
        return Ok(None);
    }
    let value = get_arg(args, "ranges").expect("has_ranges requires a non-null argument");
    if ["file_path", "path", "file", "query"]
        .iter()
        .any(|key| get_arg(args, key).is_some_and(|value| !value.is_null()))
    {
        return Err((-32602, "Use either 'ranges' or top-level 'file_path' (including path/file/query aliases), not both.".into()));
    }
    let ranges = value.as_array().ok_or_else(|| {
        (
            -32602,
            "Parameter 'ranges' must be an array of file windows.".into(),
        )
    })?;
    if ranges.is_empty() || ranges.len() > MAX_READ_RANGES {
        return Err((
            -32602,
            format!("Parameter 'ranges' must contain 1 to {MAX_READ_RANGES} items."),
        ));
    }
    Ok(Some(ranges))
}

/// Reuse the single-read coercion rules; presentation and delivery options belong to
/// the batch, never to an individual window. Top-level offset/limit are not inherited.
pub(crate) fn range_arguments(common: &Value, range: &Value) -> Result<Value, (i64, String)> {
    if !range.is_object() {
        return Err((-32602, "Each 'ranges' item must be an object.".into()));
    }
    let mut args = serde_json::json!({ "file_path": resolve_file_path_arg(range)? });
    let (offset, limit) = resolve_window_args(range);
    if let Some(offset) = offset {
        args["offset"] = offset.into();
    }
    if let Some(limit) = limit {
        args["limit"] = limit.into();
    }
    for key in [
        "view",
        "expand",
        "unresolved",
        "include_events",
        "include_seen",
    ] {
        if let Some(value) = get_arg(common, key) {
            args[key] = value.clone();
        }
    }
    Ok(args)
}

pub(crate) fn range_heading(index: usize, range: &Value) -> String {
    let path = resolve_file_path_arg(range).unwrap_or("<missing file_path>");
    let (offset, limit) = resolve_window_args(range);
    let start = offset.unwrap_or(1).max(1);
    // JSON quoting keeps paths containing newlines from forging another section.
    let safe_path = if path.contains(['\n', '\r']) {
        serde_json::json!(path).to_string()
    } else {
        path.to_string()
    };
    match limit {
        Some(n) => format!(
            "## {index}. {safe_path}:{start}-{}\n",
            start.saturating_add(n.saturating_sub(1))
        ),
        None if start > 1 => format!("## {index}. {safe_path}:{start}-EOF\n"),
        None => format!("## {index}. {safe_path}\n"),
    }
}

pub(crate) fn range_brief_spec(range: &Value) -> String {
    let path = resolve_file_path_arg(range).unwrap_or("<missing>");
    let (offset, limit) = resolve_window_args(range);
    let start = offset.unwrap_or(1).max(1);
    match limit {
        Some(n) => format!(
            "{path}:{start}-{}",
            start.saturating_add(n.saturating_sub(1))
        ),
        None if offset.is_some() => format!("{path}:{start}-EOF"),
        None => path.to_string(),
    }
}

/// Extensions read refuses in v1 (binary / image / document / notebook). Searching
/// these is out of scope; the agent gets an explicit unsupported error.
const UNSUPPORTED_EXTENSIONS: &[&str] = &[
    // images
    "png", "jpg", "jpeg", "gif", "webp", "bmp", "ico", "tiff", "heic", // documents / notebooks
    "pdf", "ipynb", // archives / binaries
    "exe", "dll", "so", "dylib", "bin", "class", "o", "a", "obj", "wasm", "zip", "gz", "tar",
    "tgz", "bz2", "xz", "7z", "rar", "jar", "war", // media
    "mp3", "mp4", "mov", "avi", "mkv", "wav", "flac", "ogg",
    "webm", // office / design / fonts
    "doc", "docx", "xls", "xlsx", "ppt", "pptx", "woff", "woff2", "ttf", "otf", "eot", "psd",
    "sketch",
];

/// Whether `read` refuses this path by extension (see [`UNSUPPORTED_EXTENSIONS`]).
fn is_unsupported_extension(path: &std::path::Path) -> bool {
    path.extension()
        .and_then(|s| s.to_str())
        .is_some_and(|ext| UNSUPPORTED_EXTENSIONS.contains(&ext.to_ascii_lowercase().as_str()))
}

/// Format file content with compact unpadded ASCII line numbers (`1|content`) so every line
/// keeps its exact 1-based line number and original indentation without padding or UTF-8 overhead.
fn add_line_numbers(lines: &[&str], start_line: usize) -> String {
    lines
        .iter()
        .enumerate()
        .map(|(i, line)| format!("{}|{}", i + start_line, line))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Read the file path, accepting the idiomatic aliases `path`, `file`, and `query` when the
/// canonical `file_path` is absent. Canonical wins when both are present; earlier aliases win
/// over later ones. Each lookup is alias-tolerant ([`get_arg`]) so a camel/kebab/Pascal variant
/// (`filePath`, `file-path`) resolves to its canonical parameter instead of being dropped — an
/// exact spelling still wins over a normalized variant. The error message names every accepted
/// spelling so a wrong-param call self-corrects.
pub(crate) fn resolve_file_path_arg(args: &Value) -> Result<&str, (i64, String)> {
    for key in ["file_path", "path", "file", "query"] {
        if let Some(value) = get_arg(args, key).and_then(|v| v.as_str()) {
            return Ok(value);
        }
    }
    Err((
        -32602,
        "Missing required 'file_path' parameter (aliases: 'path', 'file', 'query').".to_string(),
    ))
}

/// Resolve the read window from `offset`/`limit`, falling back to the 1-based inclusive
/// `start_line`/`end_line` (then `start`/`end`) aliases that Claude-family agents idiomatically
/// use. Priority: explicit `offset`/`limit` > `start_line`/`end_line` > `start`/`end`.
///
/// Mapping: the effective start drives offset (offset, else start_line/start, else — when only
/// an end is given — 1); limit is derived from `end - effective_start + 1` so a mixed window
/// like `{offset: 100, end_line: 120}` reads 100..=120, not 100..219 (the prior code derived
/// limit from the default start_line = 1 and over-read). An end alone implies start = 1; a start
/// alone sets offset only (no limit). A nonsensical `end < start` is clamped to a single line
/// (`limit = 1`) rather than dropped, so the agent gets exactly the line it anchored on instead
/// of an unbounded read. All values are coerced via [`lenient_usize`] so string-typed numerics
/// (e.g. `"2"`) are honored rather than silently dropped, and each key is resolved through
/// [`get_arg`] so camel/kebab/Pascal spellings (`startLine`, `end-line`) map to their canonical
/// snake_case window parameter rather than being silently ignored (observed live in benchmark
/// transcripts, where a camel `startLine` fell through and the whole file rendered).
fn resolve_window_args(args: &Value) -> (Option<usize>, Option<usize>) {
    let as_usize = |key: &str| get_arg(args, key).and_then(lenient_usize);

    let explicit_offset = as_usize("offset");
    let explicit_limit = as_usize("limit");

    // start/end aliases, in descending priority: start_line/end_line beat start/end.
    let start_alias = as_usize("start_line").or_else(|| as_usize("start"));
    let end_alias = as_usize("end_line").or_else(|| as_usize("end"));

    // offset: explicit wins; else start alias; else (end alias present) 1.
    let offset = explicit_offset
        .or(start_alias)
        .or_else(|| end_alias.map(|_| 1));

    // limit: explicit wins; else derive the span relative to the EFFECTIVE start (offset wins
    // over the start alias) so a mixed offset+end window reads the intended range.
    let limit = explicit_limit.or_else(|| {
        end_alias.map(|end| {
            let effective_start = explicit_offset.or(start_alias).unwrap_or(1);
            end.saturating_sub(effective_start).saturating_add(1).max(1)
        })
    });

    (offset, limit)
}

/// The read names its own line windows: an offset or line alias for the file or for every
/// `ranges` item, or callable expansion.
pub(crate) fn names_window(args: &Value) -> bool {
    let has_offsets = match ranges(args) {
        Ok(Some(ranges)) => ranges
            .iter()
            .all(|range| resolve_window_args(range).0.is_some()),
        _ => resolve_window_args(args).0.is_some(),
    };
    has_offsets
        || super::live_options::LiveOptions::parse(args)
            .is_ok_and(|options| options.should_expand_callable)
}

pub fn read_file(args: &Value) -> Result<String, (i64, String)> {
    read_file_with_metadata(args).map(|output| output.text)
}

pub(crate) fn read_file_with_metadata(args: &Value) -> Result<LiveOutput, (i64, String)> {
    read_file_impl(args, false)
}

pub(crate) fn read_file_for_filter(args: &Value) -> Result<LiveOutput, (i64, String)> {
    read_file_impl(args, true)
}

fn read_file_impl(args: &Value, should_capture_bodies: bool) -> Result<LiveOutput, (i64, String)> {
    let options = super::live_options::LiveOptions::parse(args)?;
    let file_path = resolve_file_path_arg(args)?;
    let (offset, limit) = resolve_window_args(args);

    let resolved = resolve_for_filesystem_tool(file_path, FilesystemTool::Read)?;

    let metadata = std::fs::metadata(&resolved).map_err(|e| {
        let suggestions = if e.kind() == std::io::ErrorKind::NotFound {
            super::path_suggestions::note(&resolved)
        } else {
            String::new()
        };
        (
            -32602,
            format!("Cannot read '{file_path}': {e}{suggestions}"),
        )
    })?;

    if metadata.is_dir() {
        return Err((
            -32602,
            format!("'{file_path}' is a directory, not a file. Use 'find' to list its contents."),
        ));
    }

    if is_unsupported_extension(&resolved) {
        let ext = resolved.extension().and_then(|s| s.to_str()).unwrap_or("");
        return Err((
            -32602,
            format!("Reading '.{ext}' files is not supported (binary/image/document)."),
        ));
    }

    // Without an explicit window, cap the read so we never emit an unbounded blob.
    if !options.should_expand_callable && limit.is_none() && metadata.len() > READ_FILE_BYTE_CAP {
        return Err((
            -32602,
            format!(
                "File content ({} bytes) exceeds the maximum read size of {READ_FILE_BYTE_CAP} bytes. Continue with a narrower window such as offset=1, limit=200, then advance offset by the number of lines read.",
                metadata.len()
            ),
        ));
    }

    if options.should_expand_callable
        && metadata.len() > super::live_symbols::callable::input_byte_cap() as u64
    {
        return Err((-32602, "Callable expansion unavailable: file exceeds the live parsing input cap. Use expand=none with offset/limit windows.".into()));
    }
    let bytes = std::fs::read(&resolved)
        .map_err(|e| (-32603, format!("Failed to read '{file_path}': {e}")))?;

    // Decode lossily (invalid bytes → U+FFFD), matching Claude Code's Node `utf8` decode.
    // Binary files are gated by extension above, not by a NUL/UTF-8 hard reject — so a
    // file with stray non-UTF-8 bytes still reads with replacement characters.
    let decoded = String::from_utf8_lossy(&bytes);
    // Strip a leading UTF-8 BOM so it never appears inside line 1.
    let content = decoded.strip_prefix('\u{feff}').unwrap_or(decoded.as_ref());

    if content.is_empty() {
        return Ok(LiveOutput {
            text: "<system-reminder>Warning: the file exists but the contents are empty.</system-reminder>"
                .to_string(),
            anchors: Vec::new(),
            notices: Vec::new(),
            ..LiveOutput::default()
        });
    }

    // Split on '\n' (stripping a trailing '\r' per line for CRLF) and KEEP the trailing
    // empty segment, so a newline-terminated file counts its final empty line like Claude
    // Code ("a\nb\n" → 3 lines). `str::lines()` drops that segment and is off-by-one here.
    let all_lines: Vec<&str> = content
        .split('\n')
        .map(|line| line.strip_suffix('\r').unwrap_or(line))
        .collect();
    let total = all_lines.len();
    // offset is 1-indexed; 0 is treated as 1.
    let mut start_line = offset.unwrap_or(1).max(1);

    if start_line > total {
        return Ok(LiveOutput {
            text: format!(
                "<system-reminder>Warning: the file exists but is shorter than the provided offset ({start_line}). The file has {total} lines.</system-reminder>"
            ),
            anchors: Vec::new(),
            notices: Vec::new(),
            ..LiveOutput::default()
        });
    }

    let mut notices = Vec::new();
    let mut limit = limit;
    if options.should_expand_callable {
        let bounds = if std::str::from_utf8(&bytes).is_err() {
            Err("invalid UTF-8 source cannot provide trustworthy callable bounds".to_string())
        } else {
            super::live_symbols::callable::bounds(&resolved, content)
        };
        match bounds.and_then(|ranges| {
            super::live_symbols::callable::containing(&ranges, start_line).cloned()
        }) {
            Ok(range) => {
                start_line = range.start;
                limit = Some(range.end - range.start + 1);
            }
            Err(reason) => notices.push(format!(
                "[Callable expansion unavailable: {reason}. Showing the requested source window.]"
            )),
        }
    }
    // Detect against the complete source before selecting a possibly interior secret line.
    // Callable parsing above continues to use the original buffer.
    let masked = crate::redact::in_file(&resolved, content);
    let displayed_lines: Vec<&str> = masked
        .split('\n')
        .map(|line| line.strip_suffix('\r').unwrap_or(line))
        .collect();
    let mut window: Vec<&str> = match limit {
        Some(n) => displayed_lines[start_line - 1..]
            .iter()
            .take(n)
            .copied()
            .collect(),
        None => displayed_lines[start_line - 1..].to_vec(),
    };

    let mut rendered = add_line_numbers(&window, start_line);
    // Always-applied output ceiling: even with `offset`/`limit` set, never emit an
    // unbounded blob (e.g. a multi-MB single line read with `limit: 1`). Throws rather than
    // truncating, matching Claude Code's token-cap behavior.
    // For connection-capped clients (e.g. `antigravity-client` at 10 KiB), auto-clip the
    // line window before recording anchors/history so trailers attach to the delivered range
    // and follow-up reads are never falsely duplicate-folded.
    let output_cap = crate::config::get().read_output_byte_cap;
    let renders_source = matches!(
        options.view,
        super::live_options::LiveView::Source
            | super::live_options::LiveView::Full
            | super::live_options::LiveView::SourceGrouped
    );
    let mut requested_end_line = None;
    if renders_source {
        let session_cap = crate::config::session_delivery_byte_cap();
        if let Some(client_cap) = crate::config::effective_client_delivery_byte_cap() {
            // Auto-clip when a client delivery limit is the active ceiling; preserve the
            // explicit `-32602` error contract when a lower `read_output_byte_cap` is set.
            if session_cap.is_some() || output_cap >= client_cap {
                let effective_cap = output_cap.min(client_cap);
                let post_render_reserve = 128usize;
                // Under a tight session cap, `LiveView::Source` clips dynamically in
                // `live_symbols::render` using the actual measured trailer size. Under a
                // larger client cap, reserve the standard trailer ceiling up front.
                let trailer_reserve = match options.view {
                    super::live_options::LiveView::Full => {
                        if session_cap.is_some() {
                            1_800
                        } else {
                            8_192
                        }
                    }
                    super::live_options::LiveView::Source => {
                        if session_cap.is_some() {
                            0
                        } else {
                            4_800
                        }
                    }
                    super::live_options::LiveView::SourceGrouped => 200,
                    _ => 0,
                };
                let existing_notices_bytes: usize = notices.iter().map(|n| n.len() + 1).sum();
                let max_source_bytes = effective_cap
                    .saturating_sub(post_render_reserve + trailer_reserve + existing_notices_bytes);
                if rendered.len() > max_source_bytes && window.len() > 1 {
                    let clip_notice_reserve = 140usize;
                    let clip_target = max_source_bytes.saturating_sub(clip_notice_reserve);
                    let first_line_max = effective_cap.saturating_sub(
                        post_render_reserve + existing_notices_bytes + clip_notice_reserve,
                    );
                    let mut kept = 0usize;
                    let mut used = 0usize;
                    for (i, line) in window.iter().enumerate() {
                        let line_no = start_line + i;
                        let digits = line_no.checked_ilog10().map_or(1, |d| d as usize + 1);
                        let row_len = digits + 1 + line.len() + usize::from(i > 0);
                        let limit_bytes = if kept == 0 {
                            first_line_max
                        } else {
                            clip_target
                        };
                        if used.saturating_add(row_len) > limit_bytes {
                            break;
                        }
                        used = used.saturating_add(row_len);
                        kept += 1;
                    }
                    if kept > 0 && kept < window.len() {
                        let requested_end = start_line.saturating_add(window.len() - 1);
                        requested_end_line = Some(requested_end);
                        window.truncate(kept);
                        let delivered_end = start_line.saturating_add(window.len() - 1);
                        rendered = add_line_numbers(&window, start_line);
                        let expand_hint = if options.should_expand_callable {
                            "expand=none, "
                        } else {
                            ""
                        };
                        let limit_label = if session_cap.is_some() {
                            "10 KiB client limit"
                        } else {
                            "client delivery limit"
                        };
                        notices.push(format!(
                            "[Clipped at L{delivered_end} of requested L{start_line}-L{requested_end} ({limit_label}); call read with {expand_hint}offset={} if needed.]",
                            delivered_end + 1
                        ));
                    }
                }
            }
        }
    }
    let hard_cap = if renders_source {
        crate::config::session_delivery_byte_cap().map_or(output_cap, |s| output_cap.min(s))
    } else {
        output_cap
    };
    if rendered.len() + notices.iter().map(String::len).sum::<usize>() > hard_cap {
        let requested_line_count = window.len().max(1);
        let suggested_limit = requested_line_count
            .saturating_mul(hard_cap)
            .checked_div(rendered.len())
            .unwrap_or(1)
            .saturating_sub(1)
            .max(1);
        let expansion_hint = if options.should_expand_callable {
            "expand=none and "
        } else {
            ""
        };
        return Err((
            -32602,
            format!(
                "Read output ({} bytes) exceeds the maximum of {hard_cap} bytes. Continue with {expansion_hint}a narrower window such as offset={start_line}, limit={suggested_limit}. If limit=1 still exceeds the cap, use grep to locate narrower text first.",
                rendered.len(),
            ),
        ));
    }
    let anchors = if window.is_empty() {
        Vec::new()
    } else {
        let cwd = current_dir()?;
        // Paths in another root's index show absolute.
        let display_base = crate::config::get()
            .workspace_root
            .is_none()
            .then(|| cwd.canonicalize().unwrap_or(cwd));
        let display_path = display_base
            .as_ref()
            .and_then(|base| resolved.strip_prefix(base).ok())
            .unwrap_or(&resolved)
            .to_string_lossy()
            .replace('\\', "/");
        vec![LiveAnchor {
            file_path: display_path,
            start_line: Some(start_line),
            end_line: Some(start_line.saturating_add(window.len().saturating_sub(1))),
        }]
    };
    let mut output = LiveOutput {
        text: rendered,
        anchors,
        notices,
        should_list_outside_callers: crate::config::get().is_read_outside_callers_enabled,
        requested_end: requested_end_line,
        clipped_expand_callable: options.should_expand_callable,
        ..LiveOutput::default()
    };
    if let Some(anchor) = output.anchors.first() {
        let path = anchor.file_path.clone();
        let start = anchor.start_line.unwrap_or(1);
        let end = anchor.end_line.unwrap_or(start);
        output.record_source(&path, start, end);
        output.record_file(&path, 0, output.text.len());
        if should_capture_bodies {
            if std::str::from_utf8(&bytes).is_ok() {
                output.jev.add_source(&path, content);
            }
            let mut offset_bytes = 0;
            for (i, row) in output.text.split_inclusive('\n').enumerate() {
                let end_bytes = offset_bytes + row.len();
                output.jev.rows.push(super::live_symbols::jev::SourceRow {
                    path: path.clone(),
                    line: start + i,
                    range: offset_bytes..end_bytes,
                    is_complete: true,
                    content: window[i].into(),
                });
                offset_bytes = end_bytes;
            }
        }
    }
    Ok(output)
}
