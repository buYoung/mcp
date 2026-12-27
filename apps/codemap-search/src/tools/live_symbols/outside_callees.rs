//! Downstream callee trailer for `read view=source`: source-resolved definitions called by
//! functions in the window that live outside the window (preferring cross-file jump targets).
//! Source rows above the trailer stay byte-for-byte unchanged.

use std::collections::HashSet;
use std::time::{Duration, Instant};

use super::structure::callable;
use super::LiveOutput;
use crate::index::EngineSupervisor;
use crate::parser::ExtractedSymbol;

/// Functions overlapping one window whose outgoing calls are resolved.
const FUNCTION_LOOKUP_LIMIT: usize = 12;
/// Outgoing definitions listed per function before the rest are counted.
const CALLEES_PER_FUNCTION: usize = 4;
/// Bytes for the whole callee trailer, including its header.
const TRAILER_BYTE_CAP: usize = 1024;
/// Time cap so callee resolution stays imperceptible even on large files.
const TRAILER_TIME_BUDGET: Duration = Duration::from_millis(150);
/// Cross-file callees whose effective workspace fan-in meets both this file floor and this
/// percentage of same-language indexed files are ubiquitous infrastructure primitives (runtime /
/// UI / framework helpers). Suppressing them keeps `CALLEES_PER_FUNCTION` focused on domain edges.
const UBIQUITOUS_CALLEE_MIN_FILES: usize = 40;
const UBIQUITOUS_CALLEE_PCT: usize = 3;
pub(crate) const HEADER: &str = "[Outside callees]";
const PARTIAL_LINE: &str = "\n- callee lookup stopped at the time limit; narrow the read range if needed";

fn is_ubiquitous_cross_file_callee(effective_fan_in: usize, lang_files: usize) -> bool {
    let threshold = (lang_files * UBIQUITOUS_CALLEE_PCT / 100).max(UBIQUITOUS_CALLEE_MIN_FILES);
    effective_fan_in >= threshold
}

/// Compact 1-line-per-function trailer listing source-confirmed definitions called inside
/// `(path, start..=end)` whose definitions live outside `(path, start..=end)`, reusing a warm
/// shared `SourceResolver` when supplied and supporting zero-I/O fair-share budget shrinking.
pub(super) fn compute_with_resolver(
    engine: &EngineSupervisor,
    output: &LiveOutput,
    byte_cap: usize,
    shared: Option<&super::SharedTrailerContext<'_, '_>>,
    prechecked: Option<&super::diagnostics::PrecheckedFile>,
) -> Option<super::ComputedTrailer> {
    let byte_cap = byte_cap.min(TRAILER_BYTE_CAP);
    if !output.should_list_outside_callers || byte_cap < HEADER.len() + 64 {
        return None;
    }
    let [anchor] = output.anchors.as_slice() else {
        return None;
    };
    let (start, end) = anchor.start_line.zip(anchor.end_line)?;
    if !engine.is_active()
        || engine.is_warming()
        || engine.is_dead()
        || engine.last_error().is_some()
    {
        return None;
    }
    let path = anchor.file_path.as_str();
    if let Some(ctx) = shared {
        return trailer_in_context(
            path,
            (start, end),
            byte_cap,
            ctx.root,
            ctx.filter,
            ctx.snapshot,
            ctx.files,
            ctx.resolver,
            prechecked,
        );
    }
    let root = crate::workspace::root_dir().ok()?;
    let filter = crate::callers::test_code::TestCodeFilter::from_config(&root);
    let snapshot = engine.published_snapshot();
    let source_files = snapshot.codemap();
    let resolver = crate::callers::resolution::SourceResolver::with_lookup(
        &source_files,
        &root,
        snapshot.call_lookup(),
    )
    .with_implementations(snapshot.implementations());
    trailer_in_context(
        path,
        (start, end),
        byte_cap,
        &root,
        &filter,
        &snapshot,
        &source_files,
        &resolver,
        prechecked,
    )
}

#[allow(clippy::too_many_arguments)]
fn trailer_in_context<'a>(
    path: &str,
    (start, end): (usize, usize),
    byte_cap: usize,
    root: &std::path::Path,
    filter: &crate::callers::test_code::TestCodeFilter,
    snapshot: &crate::index::PublishedIndexSnapshot,
    source_files: &'a [std::sync::Arc<crate::parser::ExtractedFile>],
    resolver: &crate::callers::resolution::SourceResolver<'a>,
    prechecked: Option<&super::diagnostics::PrecheckedFile>,
) -> Option<super::ComputedTrailer> {
    let source_path = root.join(path);
    if !crate::callers::resolution::supports(path)
        || crate::lang::spec_for_path(&source_path).is_none()
        || !crate::workspace::walk_root_is_visible(&source_path, true)
    {
        return None;
    }
    if filter.is_file_excluded(path)
        || crate::workspace::source_encoding_exclusion(&source_path).is_some()
    {
        return None;
    }
    let call_lookup = snapshot.call_lookup();
    let file = call_lookup
        .file_index(path)
        .and_then(|pos| source_files.get(pos))
        .or_else(|| source_files.iter().find(|file| file.file_path == path))
        .map(|file| &**file)?;
    let is_unavailable = match prechecked {
        Some(checked) => checked.reason.is_some(),
        None => super::diagnostics::unavailable_reason(
            Some(file),
            &source_path,
            snapshot.flows().digest(path),
        )
        .is_some(),
    };
    if is_unavailable {
        return None;
    }
    let navigation = file.navigation.as_ref()?;
    if navigation.calls.is_empty() {
        return None;
    }
    let matching_functions: Vec<&ExtractedSymbol> = file
        .symbols
        .iter()
        .filter(|symbol| {
            callable(symbol)
                && symbol.range.start_line <= end
                && start <= symbol.range.end_line_inclusive()
                && !filter.is_excluded(path, &symbol.range)
        })
        .collect();
    let skipped_functions = matching_functions.len().saturating_sub(FUNCTION_LOOKUP_LIMIT);
    let functions: Vec<&ExtractedSymbol> = matching_functions
        .into_iter()
        .take(FUNCTION_LOOKUP_LIMIT)
        .collect();
    if functions.is_empty() {
        return None;
    }
    let deadline = Instant::now() + TRAILER_TIME_BUDGET;
    let fan_in = call_lookup.callee_fan_in(source_files);

    let mut rows: Vec<String> = Vec::new();
    let mut is_partial = false;
    for function in functions {
        if Instant::now() >= deadline {
            is_partial = true;
            break;
        }
        let mut seen_targets: HashSet<(&str, usize)> = HashSet::new();
        let mut targets: Vec<(bool, usize, String, usize, String)> = Vec::new();
        for call in &navigation.calls {
            if call.range.start_line < start || call.range.start_line > end {
                continue;
            }
            if (call.range.start_line, call.range.start_col)
                < (function.range.start_line, function.range.start_col)
                || (call.range.end_line, call.range.end_col)
                    > (function.range.end_line, function.range.end_col)
            {
                continue;
            }
            if call.name == function.name {
                continue;
            }
            if Instant::now() >= deadline {
                is_partial = true;
                break;
            }
            let Some(target) = resolver
                .resolve_call(file, call)
                .filter(|target| target.is_precise)
            else {
                continue;
            };
            let target_path = target.file.file_path.as_str();
            let target_line = target.symbol.range.start_line;
            if filter.is_excluded(target_path, &target.symbol.range) {
                continue;
            }
            let is_inside_window =
                target_path == path && target_line >= start && target_line <= end;
            if is_inside_window {
                continue;
            }
            if !seen_targets.insert((target_path, target_line)) {
                continue;
            }
            let is_same_file = target_path == path;
            let effective_fan_in = fan_in.effective_fan_in(target_path, target.symbol);
            let lang_files = fan_in.language_file_count(target_path);
            if !is_same_file && is_ubiquitous_cross_file_callee(effective_fan_in, lang_files) {
                continue;
            }
            let label = format_target(target.symbol, target_path, path);
            targets.push((
                is_same_file,
                effective_fan_in,
                target_path.to_string(),
                target_line,
                label,
            ));
        }
        if targets.is_empty() {
            continue;
        }
        // Cross-file jumps first, ranked by specificity (lowest workspace fan-in first), then
        // deterministic path/line order so rare domain callees beat generic helpers.
        targets.sort_by(|a, b| (a.0, a.1, &a.2, a.3).cmp(&(b.0, b.1, &b.2, b.3)));
        let total = targets.len();
        let shown: Vec<&str> = targets
            .iter()
            .take(CALLEES_PER_FUNCTION)
            .map(|(_, _, _, _, label)| label.as_str())
            .collect();
        let fn_name = function
            .name
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        let mut line = format!(
            "\n- {fn_name} L{}: {}",
            function.range.start_line,
            shown.join(", ")
        );
        if total > CALLEES_PER_FUNCTION {
            line.push_str(&format!(", +{} more", total - CALLEES_PER_FUNCTION));
        }
        rows.push(line);
    }
    if rows.is_empty() && !is_partial {
        return None;
    }
    let text = render_rows(&rows, is_partial, skipped_functions, byte_cap)?;
    Some(super::ComputedTrailer::resizable(text, move |cap| {
        render_rows(&rows, is_partial, skipped_functions, cap)
    }))
}

fn render_rows(
    rows: &[String],
    is_partial: bool,
    skipped_functions: usize,
    byte_cap: usize,
) -> Option<String> {
    let partial_reserve = if is_partial { PARTIAL_LINE.len() } else { 0 };
    let unchecked_note = (skipped_functions > 0).then(|| {
        format!("\n- {skipped_functions} more function(s) in window not checked (narrow read range)")
    });
    let unchecked_reserve = unchecked_note.as_ref().map_or(0, String::len);
    let mut text = String::from(HEADER);
    let mut emitted = 0usize;
    let total_rows = rows.len();
    for (idx, row) in rows.iter().enumerate() {
        let remaining = total_rows - idx;
        let more_note = format!("\n- +{remaining} more function(s) with outside calls");
        let reserve = partial_reserve
            + unchecked_reserve
            + if idx + 1 < total_rows {
                more_note.len()
            } else {
                0
            };
        if text.len() + row.len() + reserve > byte_cap {
            if emitted == 0 {
                if is_partial && text.len() + PARTIAL_LINE.len() <= byte_cap {
                    text.push_str(PARTIAL_LINE);
                    return Some(text);
                }
                return None;
            }
            if text.len() + more_note.len() + partial_reserve <= byte_cap {
                text.push_str(&more_note);
            }
            break;
        }
        text.push_str(row);
        emitted += 1;
    }
    if emitted == 0 {
        if is_partial && text.len() + PARTIAL_LINE.len() <= byte_cap {
            text.push_str(PARTIAL_LINE);
            return Some(text);
        }
        return None;
    }
    if let Some(note) = unchecked_note {
        if text.len() + note.len() + partial_reserve <= byte_cap {
            text.push_str(&note);
        }
    }
    if is_partial && text.len() + PARTIAL_LINE.len() <= byte_cap {
        text.push_str(PARTIAL_LINE);
    }
    Some(text)
}

fn format_target(symbol: &ExtractedSymbol, target_path: &str, current_path: &str) -> String {
    let name = symbol.name.split_whitespace().collect::<Vec<_>>().join(" ");
    let qualified = match &symbol.owner {
        Some(owner) => {
            let sep = crate::lang::spec_for_path(std::path::Path::new(target_path))
                .map(|spec| spec.qualified_name_separator())
                .unwrap_or(".");
            format!("{owner}{sep}{name}")
        }
        None => name,
    };
    let loc = crate::locations::display(target_path, symbol.range.start_line, Some(current_path));
    format!("{qualified} ({loc})")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::TreeSitterExtractor;

    #[test]
    fn outside_callees_filters_ubiquitous_primitives_and_ranks_specific_domain_callees_first() {
        let temp = tempfile::tempdir().unwrap();
        let root_dir = temp.path().canonicalize().unwrap();
        let _pin = crate::config::pin_test_config(crate::config::ResolvedConfig::default());

        let mut workspace: Vec<(String, String)> = vec![
            (
                "Cargo.toml".into(),
                "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n".into(),
            ),
            (
                "src/a_framework.rs".into(),
                concat!(
                    "pub struct Framework;\n",
                    "impl Framework {\n",
                    "    pub fn read(&self) {}\n",
                    "    pub fn update(&self) {}\n",
                    "}\n",
                    "pub fn ui_div() {}\n",
                )
                .into(),
            ),
            (
                "src/a_helper.rs".into(),
                "pub struct Workspace;\nimpl Workspace {\n    pub fn refresh(&self) {}\n}\n".into(),
            ),
            (
                "src/z_diff_stat.rs".into(),
                "pub struct DiffStat;\nimpl DiffStat {\n    pub fn new() -> Self { Self }\n}\n"
                    .into(),
            ),
            (
                "src/z_git_store.rs".into(),
                concat!(
                    "pub struct GitStore;\n",
                    "impl GitStore {\n",
                    "    pub fn open_diff_since(&self) {}\n",
                    "    pub fn stage_patch(&self) {}\n",
                    "    pub fn compute_base(&self) {}\n",
                    "}\n",
                )
                .into(),
            ),
            (
                "src/caller.rs".into(),
                concat!(
                    "use crate::a_framework::{Framework, ui_div};\n",
                    "use crate::a_helper::Workspace;\n",
                    "use crate::z_diff_stat::DiffStat;\n",
                    "use crate::z_git_store::GitStore;\n",
                    "\n",
                    "pub fn domain_flow(fw: &Framework, ws: &Workspace, store: &GitStore) {\n",
                    "    fw.read();\n",
                    "    fw.update();\n",
                    "    ui_div();\n",
                    "    ws.refresh();\n",
                    "    let _ = DiffStat::new();\n",
                    "    store.open_diff_since();\n",
                    "    store.stage_patch();\n",
                    "    store.compute_base();\n",
                    "}\n",
                    "\n",
                    "pub fn framework_only(fw: &Framework) {\n",
                    "    fw.read();\n",
                    "    fw.update();\n",
                    "    ui_div();\n",
                    "}\n",
                )
                .into(),
            ),
        ];
        let mut lib_mods = String::from(
            "pub mod a_framework;\npub mod a_helper;\npub mod caller;\npub mod z_diff_stat;\npub mod z_git_store;\n",
        );
        for idx in 0..55 {
            let mod_name = format!("consumer_{idx:02}");
            lib_mods.push_str(&format!("pub mod {mod_name};\n"));
            let extra = if idx < 15 {
                "use crate::a_helper::Workspace;\npub fn sync(ws: &Workspace) { ws.refresh(); }\n"
            } else {
                ""
            };
            workspace.push((
                format!("src/{mod_name}.rs"),
                format!(
                    concat!(
                        "use crate::a_framework::{{Framework, ui_div}};\n",
                        "{extra}",
                        "struct LocalBox;\n",
                        "impl LocalBox {{ fn new() -> Self {{ Self }} }}\n",
                        "pub fn run(fw: &Framework) {{\n",
                        "    fw.read();\n",
                        "    fw.update();\n",
                        "    ui_div();\n",
                        "    let _ = LocalBox::new();\n",
                        "}}\n",
                    ),
                    extra = extra
                ),
            ));
        }
        workspace.push(("src/lib.rs".into(), lib_mods));

        let extractor = TreeSitterExtractor::new();
        let mut files_and_edges = Vec::new();
        for (rel, content) in &workspace {
            let full = root_dir.join(rel);
            std::fs::create_dir_all(full.parent().unwrap()).unwrap();
            std::fs::write(&full, content).unwrap();
            if rel.ends_with(".rs") {
                files_and_edges.push((
                    extractor.extract_for_index(content, rel).unwrap().0,
                    Vec::new(),
                ));
            }
        }
        let snapshot = crate::index::PublishedIndexSnapshot::from_files_and_edges(files_and_edges);
        let source_files = snapshot.codemap();
        let filter = crate::callers::test_code::TestCodeFilter::from_config(&root_dir);
        let resolver = crate::callers::resolution::SourceResolver::with_lookup(
            &source_files,
            &root_dir,
            snapshot.call_lookup(),
        )
        .with_implementations(snapshot.implementations());

        let computed = trailer_in_context(
            "src/caller.rs",
            (1, 23),
            TRAILER_BYTE_CAP,
            &root_dir,
            &filter,
            &snapshot,
            &source_files,
            &resolver,
            None,
        )
        .expect("domain_flow should produce an outside_callees trailer");
        let text = computed.text;

        // Ubiquitous framework primitives (>=40 files and >=3% of Rust files) are suppressed,
        // and a function calling only ubiquitous primitives emits no row at all.
        assert!(!text.contains("Framework::read"), "{text}");
        assert!(!text.contains("Framework::update"), "{text}");
        assert!(!text.contains("ui_div"), "{text}");
        assert!(!text.contains("framework_only"), "{text}");

        // Generic method name (`new`) on a rare owner (`DiffStat`) survives and rare domain
        // callees in `z_*` outrank higher-fan-in `a_helper::Workspace::refresh`.
        assert!(text.contains("domain_flow L6:"), "{text}");
        assert!(text.contains("DiffStat::new"), "{text}");
        assert!(text.contains("GitStore::open_diff_since"), "{text}");
        assert!(text.contains("GitStore::stage_patch"), "{text}");
        assert!(text.contains("GitStore::compute_base"), "{text}");
        assert!(text.contains("+1 more"), "{text}");
        assert!(!text.contains("Workspace::refresh"), "{text}");
    }
}
