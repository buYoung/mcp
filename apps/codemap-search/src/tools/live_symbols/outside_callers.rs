//! Caller trailer for `read view=source`: who calls the functions in the window from outside
//! it. Source rows above the trailer stay byte-for-byte unchanged.

use std::path::Path;
use std::time::{Duration, Instant};

use super::structure::callable;
use super::LiveOutput;
use crate::callers::{AnnotationRequest, CallerSite, DetailAnnotations, LiveCallerLimits};
use crate::index::EngineSupervisor;
use crate::parser::{ExtractedFile, ExtractedSymbol};

/// Functions overlapping one window whose callers are looked up.
const FUNCTION_LOOKUP_LIMIT: usize = 16;
/// Callers listed per function before the rest are counted.
const CALLERS_PER_FUNCTION: usize = 3;
/// Bytes for the whole trailer, including its header.
const TRAILER_BYTE_CAP: usize = 1536;
/// Time for looking up one window's callers. Callers found by then are listed with a note
/// that the lookup stopped, so a slow lookup cannot make the read itself slow.
const TRAILER_TIME_BUDGET: Duration = Duration::from_millis(500);
const PARTIAL_LINE: &str =
    "\n- caller lookup stopped at its time limit; more outside callers may exist (view=relations)";
const TIME_LIMIT_REASON: &str =
    "the lookup reached its time limit before finding any; more may exist (view=relations)";
pub(crate) const HEADER: &str = "[Outside callers]";

/// The trailer for a read window, within `byte_cap` bytes and never above [`TRAILER_BYTE_CAP`],
/// reusing a shared warm `SourceResolver`, snapshot, Cargo crate graph, and test filter across
/// trailers and multi-range reads when supplied. Returns a [`super::ComputedTrailer`] so
/// fair-share budget shrinking only re-formats the already-computed rows without repeating the
/// caller lookup.
pub(super) fn compute_with_resolver(
    engine: &EngineSupervisor,
    output: &LiveOutput,
    byte_cap: usize,
    shared: Option<&super::SharedTrailerContext<'_, '_>>,
    prechecked: Option<&super::diagnostics::PrecheckedFile>,
) -> Option<super::ComputedTrailer> {
    let byte_cap = byte_cap.min(TRAILER_BYTE_CAP);
    // Room for the closing omission line is kept whenever a function line is added.
    let reserve = omission_line(FUNCTION_LOOKUP_LIMIT).len();
    if !output.should_list_outside_callers || byte_cap < HEADER.len() + reserve + 64 {
        return None;
    }
    let [anchor] = output.anchors.as_slice() else {
        return None;
    };
    let (start, end) = anchor.start_line.zip(anchor.end_line)?;
    let path = anchor.file_path.as_str();
    if let Some(ctx) = shared {
        return trailer_in_context(
            engine,
            path,
            (start, end),
            byte_cap,
            ctx.root,
            ctx.filter,
            ctx.snapshot,
            ctx.files,
            ctx.resolver,
            Some(ctx.rust_crates),
            prechecked,
        );
    }
    let root = crate::workspace::root_dir().ok()?;
    let source_path = root.join(path);
    // Files the index never parses for declarations have no callers to report.
    if crate::lang::spec_for_path(&source_path).is_none()
        || !crate::workspace::walk_root_is_visible(&source_path, true)
    {
        return None;
    }
    if let Some(reason) = index_state_reason(engine) {
        return Some(super::ComputedTrailer::fixed(unavailable_line(reason)));
    }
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
        engine,
        path,
        (start, end),
        byte_cap,
        &root,
        &filter,
        &snapshot,
        &source_files,
        &resolver,
        None,
        prechecked,
    )
}

#[allow(clippy::too_many_arguments)]
fn trailer_in_context<'a>(
    engine: &EngineSupervisor,
    path: &str,
    (start, end): (usize, usize),
    byte_cap: usize,
    root: &Path,
    filter: &crate::callers::test_code::TestCodeFilter,
    snapshot: &crate::index::PublishedIndexSnapshot,
    source_files: &'a [std::sync::Arc<ExtractedFile>],
    resolver: &crate::callers::resolution::SourceResolver<'a>,
    shared_crates: Option<&std::cell::OnceCell<crate::callers::RustCrateGraph>>,
    prechecked: Option<&super::diagnostics::PrecheckedFile>,
) -> Option<super::ComputedTrailer> {
    let source_path = root.join(path);
    // Files the index never parses for declarations have no callers to report.
    if crate::lang::spec_for_path(&source_path).is_none()
        || !crate::workspace::walk_root_is_visible(&source_path, true)
    {
        return None;
    }
    if let Some(reason) = index_state_reason(engine) {
        return Some(super::ComputedTrailer::fixed(unavailable_line(reason)));
    }
    if filter.is_file_excluded(path)
        || crate::workspace::source_encoding_exclusion(&source_path).is_some()
    {
        return None;
    }
    let call_lookup = snapshot.call_lookup();
    let indexed = call_lookup
        .file_index(path)
        .and_then(|pos| source_files.get(pos))
        .or_else(|| source_files.iter().find(|file| file.file_path == path))
        .map(|file| &**file);
    // Stale or unindexed files would attribute callers to the wrong lines.
    let unavailable = match prechecked {
        Some(checked) => checked.reason.clone(),
        None => super::diagnostics::unavailable_reason(
            indexed,
            &source_path,
            snapshot.flows().digest(path),
        ),
    };
    if let Some(reason) = unavailable {
        return Some(super::ComputedTrailer::fixed(unavailable_line(&reason)));
    }
    let file = indexed?;
    let is_python = path.ends_with(".py");
    let matching_functions: Vec<_> = file
        .symbols
        .iter()
        .filter(|symbol| {
            (callable(symbol) || (is_python && symbol.kind == "class"))
                && symbol.range.start_line <= end
                && start <= symbol.range.end_line_inclusive()
                && !filter.is_excluded(path, &symbol.range)
        })
        .collect();
    let skipped_functions = matching_functions.len().saturating_sub(FUNCTION_LOOKUP_LIMIT);
    let functions: Vec<_> = matching_functions
        .into_iter()
        .take(FUNCTION_LOOKUP_LIMIT)
        .collect();
    if functions.is_empty() {
        return None;
    }
    let owned_crates;
    let rust_crates = if path.ends_with(".rs") {
        match shared_crates {
            Some(cell) => {
                Some(cell.get_or_init(|| crate::callers::RustCrateGraph::build(root, source_files)))
            }
            None => {
                owned_crates = crate::callers::RustCrateGraph::build(root, source_files);
                Some(&owned_crates)
            }
        }
    } else {
        None
    };
    let started = Instant::now();
    // Calls reach a C/C++ prototype's definition, so its callers are those of the definition.
    let targets: Vec<Target<'_>> = functions
        .iter()
        .map(|symbol| {
            let (target_path, target) = resolver
                .prototype_definition(path, symbol)
                .map_or((path, *symbol), |(file, definition)| {
                    (file.file_path.as_str(), definition)
                });
            Target {
                symbol,
                path: target_path,
                target,
            }
        })
        .collect();
    let requests: Vec<_> = targets
        .iter()
        .map(|target| AnnotationRequest {
            file_path: target.path,
            symbols: std::slice::from_ref(target.target),
            is_fallback: false,
        })
        .collect();
    let indexed_mtime = |path: &str| snapshot.source_mtime(path);
    let annotations = lookup_callers(
        &requests,
        source_files,
        root,
        resolver,
        &indexed_mtime,
        engine.keeps_index_current(),
        snapshot.call_lookup(),
        rust_crates,
        started,
    )?;
    let rows = format_target_rows(path, (start, end), &targets, &annotations);
    let is_partial = annotations.is_partial();
    let text = render_rows(&rows, is_partial, skipped_functions, byte_cap)?;
    Some(super::ComputedTrailer::resizable(text, move |cap| {
        render_rows(&rows, is_partial, skipped_functions, cap)
    }))
}

/// A function in the window and the symbol whose callers are listed for it: itself, or the
/// definition of a prototype.
struct Target<'a> {
    symbol: &'a ExtractedSymbol,
    path: &'a str,
    target: &'a ExtractedSymbol,
}

/// Said in place of a trailer when callers cannot be looked up, so a missing trailer is never
/// taken to mean that no outside caller exists. Its prefix differs from [`HEADER`], which only
/// starts an actual caller list.
fn unavailable_line(reason: &str) -> String {
    format!("[Outside callers unavailable: {reason}.]")
}

fn index_state_reason(engine: &EngineSupervisor) -> Option<&'static str> {
    if !engine.is_active() {
        Some("this workspace is not indexed ([index] mode)")
    } else if engine.is_warming() {
        Some("the index is warming up; retry shortly")
    } else if engine.is_dead() {
        Some("the indexer is not running")
    } else if engine.last_error().is_some() {
        Some("the last background index refresh failed; retry after it succeeds")
    } else {
        None
    }
}

/// Callers of the requested functions, looked up until [`TRAILER_TIME_BUDGET`] after `started`;
/// `is_index_current` reads the indexed files instead of walking the workspace.
#[allow(clippy::too_many_arguments)]
fn lookup_callers(
    requests: &[AnnotationRequest<'_>],
    files: &[std::sync::Arc<ExtractedFile>],
    root: &Path,
    resolver: &crate::callers::resolution::SourceResolver<'_>,
    indexed_mtime: &dyn Fn(&str) -> Option<u64>,
    is_index_current: bool,
    call_lookup: &crate::callers::CallLookup,
    rust_crates: Option<&crate::callers::RustCrateGraph>,
    started: Instant,
) -> Option<DetailAnnotations> {
    crate::callers::annotate_live_callers(
        requests,
        files,
        &super::render::caller_config(),
        root,
        resolver,
        LiveCallerLimits {
            indexed_mtime,
            is_index_current,
            call_lookup,
            rust_crates,
            deadline: started + TRAILER_TIME_BUDGET,
        },
    )
}

#[cfg(test)]
fn trailer_text(
    path: &str,
    window: (usize, usize),
    functions: &[Target<'_>],
    annotations: &DetailAnnotations,
    byte_cap: usize,
) -> Option<String> {
    let rows = format_target_rows(path, window, functions, annotations);
    render_rows(&rows, annotations.is_partial(), 0, byte_cap)
}

/// Per-function formatted caller lines for `functions` overlapping `(start, end)`.
fn format_target_rows(
    path: &str,
    (start, end): (usize, usize),
    functions: &[Target<'_>],
    annotations: &DetailAnnotations,
) -> Vec<String> {
    let is_outside = |site: &&CallerSite| site.path != path || site.line < start || end < site.line;
    let mut rows = Vec::new();
    for function in functions {
        let symbol = function.symbol;
        let Some((callers, unconfirmed)) = annotations.caller_sites(
            function.path,
            function.target.range.start_line,
            function.target.range.start_col,
        ) else {
            continue;
        };
        let non_call_refs = annotations
            .non_call_references(
                function.path,
                function.target.range.start_line,
                function.target.range.start_col,
            )
            .unwrap_or(&[]);
        let seen_direct_pos: std::collections::HashSet<(&str, usize)> = callers
            .iter()
            .chain(unconfirmed.iter())
            .filter(is_outside)
            .map(|site| (site.path.as_str(), site.line))
            .collect();
        let mut sites: Vec<_> = callers
            .iter()
            .filter(is_outside)
            .map(|site| (site, SiteKind::Direct))
            .chain(
                unconfirmed
                    .iter()
                    .filter(is_outside)
                    .map(|site| (site, SiteKind::Unconfirmed)),
            )
            .chain(
                non_call_refs
                    .iter()
                    .filter(is_outside)
                    .filter(|site| !seen_direct_pos.contains(&(site.path.as_str(), site.line)))
                    .map(|site| (site, SiteKind::NonCallRef)),
            )
            .collect();
        if sites.is_empty() {
            continue;
        }
        // Other files first, then direct callers before unconfirmed/non-call refs, then path/line.
        sites.sort_by(|(left, left_kind), (right, right_kind)| {
            (left.path == path, *left_kind, &left.path, left.line).cmp(&(
                right.path == path,
                *right_kind,
                &right.path,
                right.line,
            ))
        });
        let groups = group_by_caller(&sites);
        // Reserve at least one slot for a verified non-call reference (callback / handler /
        // binding registration) when present so direct calls never crowd out registration sites.
        let mut selected: Vec<&CallerGroup<'_>> =
            groups.iter().take(CALLERS_PER_FUNCTION).collect();
        if groups.len() > CALLERS_PER_FUNCTION
            && !selected
                .iter()
                .any(|group| group.kind == SiteKind::NonCallRef)
        {
            if let Some(ref_group) = groups
                .iter()
                .skip(CALLERS_PER_FUNCTION)
                .find(|group| group.kind == SiteKind::NonCallRef)
            {
                if let Some(last) = selected.last_mut() {
                    *last = ref_group;
                }
            }
        }
        let shown: Vec<_> = selected.iter().map(|group| label(group, path)).collect();
        let name = symbol.name.split_whitespace().collect::<Vec<_>>().join(" ");
        let definition = if std::ptr::eq(function.target, symbol) {
            String::new()
        } else if function.path == path {
            format!(", defined at L{}", function.target.range.start_line)
        } else {
            format!(
                ", defined at {}:{}",
                function.path, function.target.range.start_line
            )
        };
        let mut line = format!(
            "\n- {name} L{}{definition}: {}",
            symbol.range.start_line,
            shown.join(", ")
        );
        if groups.len() > CALLERS_PER_FUNCTION {
            line.push_str(&format!(
                ", +{} more (view=relations)",
                groups.len() - CALLERS_PER_FUNCTION
            ));
        }
        rows.push(line);
    }
    rows
}

fn unchecked_functions_line(count: usize) -> String {
    format!("\n- {count} more function(s) in window not checked (narrow read range)")
}

fn render_rows(
    rows: &[String],
    is_partial: bool,
    skipped_functions: usize,
    byte_cap: usize,
) -> Option<String> {
    let unchecked_note = (skipped_functions > 0).then(|| unchecked_functions_line(skipped_functions));
    let reserve = omission_line(FUNCTION_LOOKUP_LIMIT).len()
        + if is_partial { PARTIAL_LINE.len() } else { 0 }
        + unchecked_note.as_ref().map_or(0, String::len);
    let mut text = String::from(HEADER);
    let mut omitted_functions = 0;
    for line in rows {
        if omitted_functions > 0 || text.len() + line.len() + reserve > byte_cap {
            omitted_functions += 1;
            continue;
        }
        text.push_str(line);
    }
    if text.len() == HEADER.len() {
        // A lookup cut short before it found anyone must not read as "no outside callers".
        return (is_partial && omitted_functions == 0).then(|| unavailable_line(TIME_LIMIT_REASON));
    }
    if omitted_functions > 0 {
        text.push_str(&omission_line(omitted_functions));
    }
    if let Some(note) = unchecked_note {
        if text.len() + note.len() <= byte_cap {
            text.push_str(&note);
        }
    }
    if is_partial {
        text.push_str(PARTIAL_LINE);
    }
    Some(text)
}

fn omission_line(count: usize) -> String {
    format!("\n- {count} more function(s) with outside callers (view=relations)")
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum SiteKind {
    Direct,
    Unconfirmed,
    NonCallRef,
}

/// Call sites of one caller in one file, in discovery order.
struct CallerGroup<'a> {
    site: &'a CallerSite,
    kind: SiteKind,
    lines: Vec<usize>,
}

fn group_by_caller<'a>(sites: &[(&'a CallerSite, SiteKind)]) -> Vec<CallerGroup<'a>> {
    let mut groups: Vec<CallerGroup<'a>> = Vec::new();
    for &(site, kind) in sites {
        match groups.iter_mut().find(|group| {
            group.kind == kind && group.site.caller == site.caller && group.site.path == site.path
        }) {
            Some(group) => group.lines.push(site.line),
            None => groups.push(CallerGroup {
                site,
                kind,
                lines: vec![site.line],
            }),
        }
    }
    groups
}

fn label(group: &CallerGroup<'_>, path: &str) -> String {
    let lines = group
        .lines
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>();
    let location = if group.site.path == path {
        format!("L{}", lines.join(", L"))
    } else {
        format!("{}:{}", group.site.path, lines.join(", "))
    };
    let caller = group.site.caller.as_deref().unwrap_or("top-level");
    match group.kind {
        SiteKind::Direct => format!("{caller} ({location})"),
        SiteKind::Unconfirmed => format!("unconfirmed {caller} ({location})"),
        SiteKind::NonCallRef => format!("ref in {caller} ({location})"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::{CodeExtractor, TreeSitterExtractor};

    #[test]
    fn caller_lookup_stops_at_its_time_limit_and_says_so() {
        assert_eq!(TRAILER_TIME_BUDGET, Duration::from_millis(500));
        let path = "src/lib.rs";
        let source = "fn target() {}\nfn caller() {\n    target();\n}\n";
        let temp = tempfile::tempdir().unwrap();
        std::fs::create_dir(temp.path().join("src")).unwrap();
        std::fs::write(temp.path().join(path), source).unwrap();
        let files = [std::sync::Arc::new(
            TreeSitterExtractor::new().extract(source, path).unwrap(),
        )];
        let functions: Vec<_> = files[0]
            .symbols
            .iter()
            .filter(|symbol| symbol.name == "target")
            .collect();
        let requests = [AnnotationRequest {
            file_path: path,
            symbols: std::slice::from_ref(functions[0]),
            is_fallback: false,
        }];
        let resolver = crate::callers::resolution::SourceResolver::new(&files, temp.path());
        let no_stamp = |_: &str| -> Option<u64> { None };
        let call_lookup = crate::callers::CallLookup::build(&files);
        let lookup = |started| {
            lookup_callers(
                &requests,
                &files,
                temp.path(),
                &resolver,
                &no_stamp,
                false,
                &call_lookup,
                None,
                started,
            )
            .unwrap()
        };
        let targets: Vec<_> = functions
            .iter()
            .map(|symbol| Target {
                symbol,
                path,
                target: symbol,
            })
            .collect();
        let text_for = |annotations: &DetailAnnotations| {
            trailer_text(path, (1, 1), &targets, annotations, TRAILER_BYTE_CAP)
        };
        let listed = format!("{HEADER}\n- target L1: caller (L3)");

        // A deadline far ahead stays out of reach even on a loaded test machine.
        let complete = lookup(Instant::now() + Duration::from_secs(3600));
        assert!(!complete.is_partial());
        assert_eq!(text_for(&complete), Some(listed.clone()));

        // A lookup that started a whole budget ago stops at once and says so, instead of
        // looking like a window without outside callers.
        let stopped = lookup(Instant::now() - TRAILER_TIME_BUDGET);
        assert!(stopped.is_partial());
        assert_eq!(
            text_for(&stopped),
            Some(unavailable_line(TIME_LIMIT_REASON))
        );

        // Callers found before the limit stay listed, followed by the notice.
        let cut_short = lookup(Instant::now() + Duration::from_secs(3600)).stopped_at_deadline();
        assert_eq!(
            text_for(&cut_short),
            Some(format!("{listed}{PARTIAL_LINE}"))
        );
        // The notice never pushes a trailer past its byte cap: without room for it, the function
        // line gives way.
        let cap = listed.len() + omission_line(FUNCTION_LOOKUP_LIMIT).len();
        let capped = |annotations| trailer_text(path, (1, 1), &targets, annotations, cap);
        assert_eq!(capped(&complete), Some(listed));
        assert_eq!(capped(&cut_short), None);
    }

    #[test]
    fn rust_crate_pruning_and_masked_extraction_reuse_keep_live_callers_fast_and_accurate() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let write = |rel: &str, body: &str| {
            let full = root.join(rel);
            std::fs::create_dir_all(full.parent().unwrap()).unwrap();
            std::fs::write(full, body).unwrap();
        };
        write(
            "Cargo.toml",
            "[workspace]\nmembers = [\"crates/core\", \"crates/consumer\", \"crates/unrelated\"]\n[workspace.dependencies]\ncore_pkg = { path = \"crates/core\" }\n",
        );
        write(
            "crates/core/Cargo.toml",
            "[package]\nname = \"core_pkg\"\nversion = \"0.1.0\"\n",
        );
        write(
            "crates/consumer/Cargo.toml",
            "[package]\nname = \"consumer\"\nversion = \"0.1.0\"\n[dependencies]\ncore_pkg = { workspace = true }\n",
        );
        write(
            "crates/unrelated/Cargo.toml",
            "[package]\nname = \"unrelated\"\nversion = \"0.1.0\"\n",
        );
        let core_src = concat!(
            "pub fn pub_entry() { internal_helper(); }\n",
            "pub(crate) fn internal_helper() {}\n",
            "#[cfg(test)]\nmod tests {\n    use super::*;\n    #[test]\n    fn t() { pub_entry(); internal_helper(); }\n}\n",
        );
        let consumer_src = "pub fn use_core() { core_pkg::pub_entry(); }\n";
        let unrelated_src = "fn pub_entry() {}\nfn internal_helper() {}\npub fn decoy() { pub_entry(); internal_helper(); }\n";
        write("crates/core/src/lib.rs", core_src);
        write("crates/consumer/src/lib.rs", consumer_src);
        write("crates/unrelated/src/lib.rs", unrelated_src);

        let extractor = TreeSitterExtractor::new();
        let files = [
            std::sync::Arc::new(
                extractor
                    .extract_for_index(core_src, "crates/core/src/lib.rs")
                    .unwrap()
                    .0,
            ),
            std::sync::Arc::new(
                extractor
                    .extract_for_index(consumer_src, "crates/consumer/src/lib.rs")
                    .unwrap()
                    .0,
            ),
            std::sync::Arc::new(
                extractor
                    .extract_for_index(unrelated_src, "crates/unrelated/src/lib.rs")
                    .unwrap()
                    .0,
            ),
        ];
        let call_lookup = crate::callers::CallLookup::build(&files);
        let rust_crates = crate::callers::RustCrateGraph::build(root, &files);
        assert!(rust_crates.can_file_reach("crates/consumer/src/lib.rs", "crates/core/src/lib.rs"));
        assert!(
            !rust_crates.can_file_reach("crates/unrelated/src/lib.rs", "crates/core/src/lib.rs")
        );
        assert!(!rust_crates.same_crate("crates/consumer/src/lib.rs", "crates/core/src/lib.rs"));

        let resolver =
            crate::callers::resolution::SourceResolver::with_lookup(&files, root, &call_lookup);
        let pub_sym = files[0]
            .symbols
            .iter()
            .find(|s| s.name == "pub_entry")
            .unwrap();
        let crate_sym = files[0]
            .symbols
            .iter()
            .find(|s| s.name == "internal_helper")
            .unwrap();
        assert!(!resolver.is_rust_crate_local_symbol("crates/core/src/lib.rs", pub_sym));
        assert!(resolver.is_rust_crate_local_symbol("crates/core/src/lib.rs", crate_sym));

        let requests = [
            AnnotationRequest {
                file_path: "crates/core/src/lib.rs",
                symbols: std::slice::from_ref(pub_sym),
                is_fallback: false,
            },
            AnnotationRequest {
                file_path: "crates/core/src/lib.rs",
                symbols: std::slice::from_ref(crate_sym),
                is_fallback: false,
            },
        ];
        let no_stamp = |_: &str| -> Option<u64> { None };
        let annotations = lookup_callers(
            &requests,
            &files,
            root,
            &resolver,
            &no_stamp,
            true,
            &call_lookup,
            Some(&rust_crates),
            Instant::now(),
        )
        .unwrap();
        assert!(!annotations.is_partial());
        let (pub_callers, _) = annotations
            .caller_sites(
                "crates/core/src/lib.rs",
                pub_sym.range.start_line,
                pub_sym.range.start_col,
            )
            .unwrap();
        assert!(pub_callers
            .iter()
            .any(|s| s.path == "crates/consumer/src/lib.rs"));
        assert!(!pub_callers
            .iter()
            .any(|s| s.path == "crates/unrelated/src/lib.rs"));
        let (crate_callers, _) = annotations
            .caller_sites(
                "crates/core/src/lib.rs",
                crate_sym.range.start_line,
                crate_sym.range.start_col,
            )
            .unwrap();
        assert!(crate_callers
            .iter()
            .any(|s| s.path == "crates/core/src/lib.rs" && s.line == 1));
        assert!(!crate_callers
            .iter()
            .any(|s| s.path == "crates/unrelated/src/lib.rs"));
    }
}
