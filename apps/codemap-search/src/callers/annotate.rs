//! Render / protocol stage: turns the scan + snapshot into the markdown annotation block,
//! enforces the two-counter byte budget, and exposes the render→emit→commit dedup contract
//! the server-side renderer (`mcp.rs`) drives. This is the top of the pipeline — it consumes
//! [`super::scan::ScanResult`] and the symbol index; nothing in `callers/` depends back on it.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::time::Instant;

use crate::parser::{CallSite, ExtractedFile, ExtractedSymbol, ImportKind};

use super::callees::{discover_callees, discover_callees_with_navigation, DiscoveredCallee};
use super::resolution::CallerMatch;
use super::scan::{scan_workspace, IndexedFiles, ScanOptions, ScanResult};
use super::source::SourceSyntax;
use super::symbols::{
    build_navigation_index, build_symbol_index, definition_is_compatible, enclosing_fn,
    is_within_same_named_fn, lookup_compatible_candidates, lookup_source_hint_candidates,
    NavigationIndex, SourceHintResolution, SymbolIndex,
};
use super::{
    decorator_lines_above, extension_of, is_import_line, qualified_name, AnnotationRuntimeState,
    CallerConfig,
};

/// One-line stand-in emitted when a symbol's full annotation would overflow the remaining
/// byte budget, so an omission is visible instead of silent. Also used by `mcp.rs` at the
/// note-attach point when snippets have since consumed the overall-cap headroom.
pub const ANNOTATION_OMITTED_MARKER: &str =
    "  - _call-context annotation omitted (byte budget exhausted)_\n";

/// The observation-scope caveat appended whenever a `fn` shows no discoverable callers —
/// so a zero is never read as "dead code".
const OBSERVATION_SCOPE_CAVEAT: &str =
    "_(no direct caller observed — scope: indexed source eligible for caller lookup, \
direct `name(` calls; callbacks, higher-order/method-reference passing, macro-wrapped, and \
event/dispatch calls are not counted; approximate)_";

/// Most unconfirmed call sites listed for a name with one indexed definition. More sites
/// usually mean a library method shares the spelling (`emit` on an event emitter), so they
/// are only counted and grep lists them.
const UNRESOLVED_CALLER_LIST_CAP: usize = 5;

#[derive(Debug, Default)]
struct NavigationMetrics {
    navigation_precise_count: usize,
    navigation_fallback_count: usize,
    navigation_fallback_reason: HashMap<&'static str, usize>,
    navigation_callsite_count: usize,
    navigation_snapshot_bytes: usize,
    navigation_snapshot_load_ms: u128,
    navigation_annotation_ms: u128,
    navigation_receiver_hint_precise_count: usize,
    navigation_receiver_hint_fallback_count: usize,
}

impl NavigationMetrics {
    fn record_fallback(&mut self, reason: &'static str, count: usize) {
        if count == 0 {
            return;
        }
        self.navigation_fallback_count += count;
        *self.navigation_fallback_reason.entry(reason).or_insert(0) += count;
    }

    fn trace(&self) {
        tracing::debug!(
            navigation_precise_count = self.navigation_precise_count,
            navigation_fallback_count = self.navigation_fallback_count,
            navigation_fallback_reason = ?self.navigation_fallback_reason,
            navigation_callsite_count = self.navigation_callsite_count,
            navigation_snapshot_bytes = self.navigation_snapshot_bytes,
            navigation_snapshot_load_ms = self.navigation_snapshot_load_ms,
            navigation_annotation_ms = self.navigation_annotation_ms,
            navigation_receiver_hint_precise_count = self.navigation_receiver_hint_precise_count,
            navigation_receiver_hint_fallback_count = self.navigation_receiver_hint_fallback_count,
            "navigation attribution metrics"
        );
    }
}

fn navigation_snapshot_bytes(snapshot: &[std::sync::Arc<ExtractedFile>]) -> usize {
    snapshot
        .iter()
        .filter_map(|file| file.navigation.as_ref())
        .filter_map(|navigation| serde_json::to_vec(navigation).ok())
        .map(|bytes| bytes.len())
        .sum()
}

fn navigation_callsite_count(snapshot: &[std::sync::Arc<ExtractedFile>]) -> usize {
    snapshot
        .iter()
        .filter_map(|file| file.navigation.as_ref())
        .map(|navigation| navigation.calls.len())
        .sum()
}

fn navigation_receiver_callsite_count(snapshot: &[std::sync::Arc<ExtractedFile>]) -> usize {
    snapshot
        .iter()
        .filter_map(|file| file.navigation.as_ref())
        .map(|navigation| {
            navigation
                .calls
                .iter()
                .filter(|call| call.receiver.is_some())
                .count()
        })
        .sum()
}

fn symbol_identity_matches(
    candidate_file: &ExtractedFile,
    candidate: &ExtractedSymbol,
    target_file_path: &str,
    target: &ExtractedSymbol,
) -> bool {
    candidate_file.file_path == target_file_path
        && candidate.name == target.name
        && candidate.range.start_line == target.range.start_line
        && candidate.range.end_line == target.range.end_line
}

fn import_hint_for_call(call: &CallSite, call_file: &ExtractedFile) -> Option<(String, String)> {
    let navigation = call_file.navigation.as_ref()?;
    for import in &navigation.imports {
        match import.kind {
            ImportKind::Namespace => {
                if call.receiver.as_deref() == Some(import.local_name.as_str()) {
                    if let Some(source) = &import.source {
                        return Some((call.name.clone(), source.clone()));
                    }
                }
            }
            ImportKind::Named | ImportKind::Default => {
                if call.receiver.is_none() && import.local_name == call.name {
                    if let Some(source) = &import.source {
                        let lookup_name = import
                            .imported_name
                            .clone()
                            .unwrap_or_else(|| call.name.clone());
                        return Some((lookup_name, source.clone()));
                    }
                }
            }
            ImportKind::Glob => {}
        }
    }
    None
}

fn has_non_function_local_shadow(
    call: &CallSite,
    call_file: &ExtractedFile,
    index: &SymbolIndex<'_>,
) -> bool {
    let Some(navigation) = &call_file.navigation else {
        return false;
    };
    let is_nix = Path::new(&call_file.file_path)
        .extension()
        .and_then(|extension| extension.to_str())
        == Some("nix");
    let has_known_function = index.function_definition_count(&call.name) > 0;
    navigation.local_bindings.iter().any(|binding| {
        if binding.name != call.name || (has_known_function && !is_nix) {
            return false;
        }
        match (binding.scope_id, call.scope_id) {
            (Some(binding_scope), Some(call_scope)) => binding_scope == call_scope,
            _ => binding.range.start_line <= call.range.start_line,
        }
    })
}

fn resolve_navigation_call<'a>(
    call: &CallSite,
    call_file: &'a ExtractedFile,
    snapshot: &'a [std::sync::Arc<ExtractedFile>],
    index: &'a SymbolIndex<'a>,
    navigation_index: &NavigationIndex<'_>,
    is_member: bool,
) -> Option<(&'a ExtractedFile, &'a ExtractedSymbol)> {
    if has_non_function_local_shadow(call, call_file, index) {
        return None;
    }

    if let Some((lookup_name, source)) = import_hint_for_call(call, call_file) {
        match lookup_source_hint_candidates(
            &lookup_name,
            &call_file.file_path,
            &source,
            snapshot,
            navigation_index,
        ) {
            Ok(candidates) if candidates.len() == 1 => {
                let (file, symbol) = candidates[0];
                return definition_is_compatible(
                    &call_file.file_path,
                    is_member,
                    &file.file_path,
                    symbol,
                )
                .then_some((file, symbol));
            }
            Ok(_) | Err(SourceHintResolution::SourceUnresolved) => return None,
            Err(SourceHintResolution::UnsupportedSourceForm) => {
                // Non-relative imports cannot be resolved to a workspace source path. Keep the
                // same-file/global exact-one fallback available rather than dropping the call.
            }
        }
    }

    let global = lookup_compatible_candidates(&call.name, &call_file.file_path, is_member, index);
    let same_file: Vec<_> = global
        .iter()
        .copied()
        .filter(|(file, _)| file.file_path == call_file.file_path)
        .collect();
    if same_file.len() == 1 {
        return Some(same_file[0]);
    }
    if same_file.len() > 1 {
        return None;
    }
    if global.len() == 1 {
        Some(global[0])
    } else {
        None
    }
}

/// One attributed call site. Detail views render [`Self::entry`]; compact views keep the
/// location to drop sites already visible in the returned source.
#[derive(Debug, Clone)]
pub(crate) struct CallerSite {
    /// Qualified enclosing caller, or `None` for top-level/unindexed code.
    pub caller: Option<String>,
    pub path: String,
    pub line: usize,
}

impl CallerSite {
    fn entry(&self) -> String {
        match &self.caller {
            Some(caller) => format!("{} ({}:{})", caller, self.path, self.line),
            None => format!("{}:{} (top-level/unindexed)", self.path, self.line),
        }
    }
}

struct ConfirmedCallers {
    entries: Vec<CallerSite>,
    is_partial: bool,
}

/// The calls in `navigation` to one of `relevant_names` or to a local name the file imports
/// `target_name` under, in source order.
fn relevant_calls<'f>(
    navigation: &'f crate::parser::NavigationFile,
    target_name: &str,
    relevant_names: &HashSet<&str>,
) -> Vec<&'f CallSite> {
    // Local names this file imports the target under, found once per file.
    let imported_as: Vec<&str> = navigation
        .imports
        .iter()
        .filter(|import| import.imported_name.as_deref() == Some(target_name))
        .map(|import| import.local_name.as_str())
        .collect();
    navigation
        .calls
        .iter()
        .filter(|call| {
            relevant_names.contains(call.name.as_str()) || imported_as.contains(&call.name.as_str())
        })
        .collect()
}

#[allow(clippy::too_many_arguments)]
fn precise_navigation_callers(
    target: &ExtractedSymbol,
    target_file_path: &str,
    snapshot: &[std::sync::Arc<ExtractedFile>],
    index: &SymbolIndex<'_>,
    navigation_index: &NavigationIndex<'_>,
    call_lookup: Option<&super::CallLookup>,
    cfg: &CallerConfig,
    runtime_state: AnnotationRuntimeState,
    root: &Path,
    resolver: &super::resolution::SourceResolver<'_>,
    rust_crates: Option<&super::RustCrateGraph>,
    deadline: Option<Instant>,
    is_cut_short: &mut bool,
) -> Option<ConfirmedCallers> {
    if runtime_state.suppresses_navigation() {
        return None;
    }
    if !navigation_index.has_calls && !super::resolution::supports(target_file_path) {
        return Some(ConfirmedCallers {
            entries: Vec::new(),
            is_partial: false,
        });
    }
    let is_rust_target = target_file_path.ends_with(".rs");
    let is_script_target = crate::lang::spec_for_path(Path::new(target_file_path)).is_some_and(
        |spec| {
            matches!(
                spec.language_name(),
                "typescript" | "javascript" | "vue" | "astro" | "svelte"
            )
        },
    );
    let rust_crate_local = is_rust_target
        && rust_crates.is_some()
        && resolver.is_rust_crate_local_symbol(target_file_path, target);
    let can_reach_target = |candidate_path: &str| -> bool {
        if !is_rust_target {
            return true;
        }
        let Some(crates) = rust_crates else {
            return true;
        };
        if !candidate_path.ends_with(".rs") {
            return false;
        }
        if rust_crate_local {
            crates.same_crate(candidate_path, target_file_path)
        } else {
            crates.can_file_reach(candidate_path, target_file_path)
        }
    };
    let mut inspected = 0usize;
    let mut caller_entries = Vec::new();
    let mut seen = HashSet::new();
    // Aliases are only candidate spellings. Every site still has to resolve to
    // this exact source definition, including through conditional reexports.
    let mut relevant_names = HashSet::from([target.name.as_str()]);
    let mut is_alias_limited = false;
    if is_rust_target || is_script_target {
        let mut checked_names: HashSet<&str> = HashSet::new();
        let target_stem = Path::new(target_file_path)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("");
        for round in 0..16 {
            let before = relevant_names.len();
            let new_names: Vec<&str> = relevant_names
                .iter()
                .copied()
                .filter(|name| checked_names.insert(*name))
                .collect();
            if new_names.is_empty() {
                break;
            }
            let import_files: Box<dyn Iterator<Item = &ExtractedFile>> = match call_lookup {
                Some(lookup) => Box::new(
                    lookup
                        .files([], new_names.iter().copied(), false)
                        .into_iter()
                        .map(|position| &*snapshot[position]),
                ),
                None => Box::new(snapshot.iter().map(|file| &**file)),
            };
            for import in import_files
                .filter(|file| {
                    if is_rust_target {
                        file.file_path.ends_with(".rs") && can_reach_target(&file.file_path)
                    } else {
                        crate::lang::spec_for_path(Path::new(&file.file_path)).is_some_and(|spec| {
                            matches!(
                                spec.language_name(),
                                "typescript" | "javascript" | "vue" | "astro" | "svelte"
                            )
                        })
                    }
                })
                .filter_map(|file| file.navigation.as_ref())
                .flat_map(|navigation| &navigation.imports)
            {
                if import
                    .imported_name
                    .as_deref()
                    .is_some_and(|name| relevant_names.contains(name))
                {
                    if !relevant_names.contains(import.local_name.as_str())
                        && relevant_names.len() >= 256
                    {
                        is_alias_limited = true;
                        break;
                    }
                    relevant_names.insert(import.local_name.as_str());
                }
            }
            // Round 0 for scripts: also collect default-import aliases referencing this module.
            if round == 0 && is_script_target && !target_stem.is_empty() {
                for file in snapshot.iter().filter(|file| {
                    file.navigation.is_some()
                        && crate::lang::spec_for_path(Path::new(&file.file_path)).is_some_and(
                            |spec| {
                                matches!(
                                    spec.language_name(),
                                    "typescript" | "javascript" | "vue" | "astro" | "svelte"
                                )
                            },
                        )
                }) {
                    for import in &file.navigation.as_ref().unwrap().imports {
                        if import.kind == crate::parser::ImportKind::Default
                            && import
                                .source
                                .as_deref()
                                .is_some_and(|src| src.contains(target_stem))
                        {
                            if !relevant_names.contains(import.local_name.as_str())
                                && relevant_names.len() >= 256
                            {
                                is_alias_limited = true;
                                break;
                            }
                            relevant_names.insert(import.local_name.as_str());
                        }
                    }
                    if is_alias_limited {
                        break;
                    }
                }
            }
            if relevant_names.len() == before || is_alias_limited {
                break;
            }
            if round == 15 {
                is_alias_limited = true;
            }
        }
    }
    // The lookup narrows the walk to files calling a relevant name or importing the target; the
    // per-file check below still decides, so both walks find the same callers in the same order.
    let candidates: Box<dyn Iterator<Item = &ExtractedFile>> = match call_lookup {
        Some(lookup) => Box::new(
            lookup
                .files(
                    relevant_names.iter().copied(),
                    [target.name.as_str()],
                    false,
                )
                .into_iter()
                .map(|position| &*snapshot[position]),
        ),
        None => Box::new(snapshot.iter().map(|file| &**file)),
    };
    let candidates: Vec<&ExtractedFile> = candidates
        .filter(|file| file.navigation.is_some() && can_reach_target(&file.file_path))
        .collect();
    // Preload candidate sources across all cores before resolution; under a deadline cap the
    // preload batch and stop between small chunks so parallel parsing never stalls past the limit.
    const DEADLINE_PRELOAD_FILE_CAP: usize = 32;
    if deadline.is_none_or(|d| Instant::now() < d) {
        let mut remaining = cfg.navigation_callsite_budget;
        let file_cap = if deadline.is_some() {
            DEADLINE_PRELOAD_FILE_CAP
        } else {
            usize::MAX
        };
        let mut files = Vec::new();
        'files: for call_file in &candidates {
            let navigation = call_file.navigation.as_ref().unwrap();
            for call in relevant_calls(navigation, &target.name, &relevant_names) {
                if !index.includes(&call_file.file_path, &call.range) {
                    continue;
                }
                if remaining == 0 {
                    break 'files;
                }
                remaining -= 1;
                if super::resolution::supports(&call_file.file_path)
                    && files.last() != Some(&call_file.file_path.as_str())
                {
                    if files.len() >= file_cap {
                        break 'files;
                    }
                    files.push(call_file.file_path.as_str());
                }
            }
        }
        resolver.preload_sources_until(&files, deadline);
    }
    for call_file in candidates {
        let navigation = call_file.navigation.as_ref().unwrap();
        let calls = relevant_calls(navigation, &target.name, &relevant_names);
        if calls.is_empty() {
            continue;
        }
        let has_source_resolution = super::resolution::supports(&call_file.file_path);
        let syntax = if has_source_resolution {
            None
        } else {
            super::read_workspace_file(&call_file.file_path, root)
                .and_then(|source| SourceSyntax::parse(&call_file.file_path, source.as_bytes()))
        };
        for call in calls {
            if !index.includes(&call_file.file_path, &call.range) {
                continue;
            }
            // Callers proven before the deadline are kept; the caller learns the list stopped.
            if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
                *is_cut_short = true;
                return Some(ConfirmedCallers {
                    entries: caller_entries,
                    is_partial: false,
                });
            }
            inspected += 1;
            if inspected > cfg.navigation_callsite_budget {
                return Some(ConfirmedCallers {
                    entries: caller_entries,
                    is_partial: true,
                });
            }
            let resolved = if has_source_resolution {
                resolver
                    .resolve_call(call_file, call)
                    .filter(|target| target.is_precise)
                    .map(|target| (target.file, target.symbol))
            } else {
                resolve_navigation_call(
                    call,
                    call_file,
                    snapshot,
                    index,
                    navigation_index,
                    syntax
                        .as_ref()
                        .and_then(|syntax| syntax.is_member_call(call))
                        .unwrap_or(call.receiver.is_some()),
                )
            };
            let Some((candidate_file, candidate)) = resolved else {
                continue;
            };
            if !symbol_identity_matches(candidate_file, candidate, target_file_path, target) {
                continue;
            }
            let caller_name = if has_source_resolution {
                resolver.caller_name(call_file, call.range.start_line)
            } else {
                enclosing_fn(call_file, call.range.start_line)
                    .map(|enclosing| qualified_name(enclosing, &call_file.file_path))
            };
            let site = CallerSite {
                caller: caller_name,
                path: call_file.file_path.clone(),
                line: call.range.start_line,
            };
            if seen.insert(site.entry()) {
                caller_entries.push(site);
            }
        }
    }
    Some(ConfirmedCallers {
        entries: caller_entries,
        is_partial: is_alias_limited,
    })
}

/// One matched `fn` symbol's annotation, kept in THREE separable parts so the P2 caller-block
/// dedup can be applied at the actual emission point in render order (not here, in scan order).
///
/// Rendering layout is always `prefix` + (caller block) + `suffix`. The caller block is held
/// apart from the fixed parts because only it is deduped: a later same-named symbol whose
/// `caller_block` is byte-identical to one ALREADY EMITTED collapses to a "same as `name`
/// above" back-reference. `prefix` (decorator/entry-point label) and `suffix` (callees) are
/// never deduped. Holding the parts separate is what guarantees a "same as above" line is
/// only ever emitted AFTER its referenced original block was actually printed — the original
/// is chosen in render order at emission time, so a scan-order original that the renderer
/// later drops (summary container, symbol cap, byte budget) can no longer leave a dangling
/// back-reference (the live A/B "dangling `same as __iter__ above`" defect).
#[derive(Debug, Clone)]
struct SymbolAnnotation {
    /// The matched symbol's name (dedup key for the caller block, per file).
    name: String,
    /// Decorator/entry-point label rendered before the caller block (may be empty).
    prefix: String,
    /// The caller list / omission note / observation caveat block. The only deduped part.
    caller_block: String,
    /// Scope-verified non-call function references rendered in `read`/`grep` live relations.
    live_non_call_block: String,
    /// The depth-1 callee block rendered after the caller block (may be empty).
    suffix: String,
    /// Attributed callers behind the caller block (proven first, then name-matched), uncapped.
    callers: Vec<CallerSite>,
    /// Single-definition matches whose receiver did not resolve, as listed in the block.
    unconfirmed_callers: Vec<CallerSite>,
    /// Scope-verified non-call references (callbacks / handlers / bindings / system registrations).
    non_call_references: Vec<CallerSite>,
}

impl SymbolAnnotation {
    /// Total rendered length (the three parts emitted back-to-back). Used for the byte-budget
    /// accounting in `annotate_results`, which reserves against the FULL (un-deduped) length —
    /// the render-order dedup only ever emits this or LESS, so the reserved cap never overflows.
    fn full_len(&self) -> usize {
        self.prefix.len() + self.caller_block.len() + self.suffix.len()
    }

    /// Render in render order, deduping the caller block against `seen_caller_blocks` (a
    /// view-wide `name → already-emitted caller block` map owned by the renderer, shared across
    /// files). When this symbol's caller block byte-matches one already emitted for the same name,
    /// the caller block collapses to a one-line back-reference; otherwise it renders in full. The
    /// fixed `prefix` / `suffix` always render verbatim.
    ///
    /// The map is NOT mutated here: a full caller block is recorded as the back-reference
    /// target only once the renderer confirms it actually emitted the text (the renderer may
    /// still drop it for byte budget). The second tuple element is that record intent — the
    /// `(name, caller block)` to insert on successful emission, or `None` when this render is
    /// already a back-reference / has no caller block to record.
    fn render(
        &self,
        seen_caller_blocks: &HashMap<String, String>,
    ) -> (String, Option<(String, String)>) {
        let mut out = String::with_capacity(self.full_len());
        out.push_str(&self.prefix);
        let record = match seen_caller_blocks.get(&self.name) {
            Some(prev) if *prev == self.caller_block && !self.caller_block.is_empty() => {
                out.push_str(&format!("  - _callers: same as `{}` above_\n", self.name));
                None
            }
            _ => {
                out.push_str(&self.caller_block);
                if self.caller_block.is_empty() {
                    None
                } else {
                    Some((self.name.clone(), self.caller_block.clone()))
                }
            }
        };
        out.push_str(&self.suffix);
        (out, record)
    }
}

/// Build the full annotation block for ONE matched `fn` symbol. Returns `None` to omit the
/// annotation entirely (e.g. byte budget already exhausted) — never an error.
///
/// `byte_budget` is the bytes still available for THIS symbol's annotation: the lesser of
/// the remaining `annotation_sub_budget` and the remaining `search_detail_byte_cap` space,
/// computed by the caller (the two-counter). The full rendered length never exceeds it.
///
/// The caller block is returned UN-deduped (separated from the fixed prefix/suffix). The P2
/// "same as above" collapse is deferred to [`SymbolAnnotation::render`] so it runs in the
/// renderer's emission order over only the symbols actually emitted — see the type doc.
#[allow(clippy::too_many_arguments)]
fn render_symbol_annotation(
    sym: &ExtractedSymbol,
    file_path: &str,
    scan: &ScanResult,
    snapshot: &[std::sync::Arc<ExtractedFile>],
    index: &SymbolIndex<'_>,
    navigation_index: &NavigationIndex<'_>,
    call_lookup: Option<&super::CallLookup>,
    cfg: &CallerConfig,
    byte_budget: usize,
    root: &Path,
    runtime_state: AnnotationRuntimeState,
    resolver: &super::resolution::SourceResolver<'_>,
    rust_crates: Option<&super::RustCrateGraph>,
    should_list_unresolved: bool,
    should_discover_callees: bool,
    should_read_decorators: bool,
    deadline: Option<Instant>,
    is_cut_short: &mut bool,
) -> Option<SymbolAnnotation> {
    if byte_budget == 0 {
        return None;
    }
    let mut prefix = String::new();
    if file_path.ends_with(".rs") {
        if let Some(target_os) = crate::config::get().analysis_target_os.as_deref() {
            prefix.push_str(&format!("  - _Rust analysis target_os={target_os}; static source conditions, not a runtime execution guarantee._\n"));
        }
    }

    // --- Decorator / attribute entry-point label (on-demand source re-read). ---
    if should_read_decorators {
        let decorators = decorator_lines_above(file_path, sym.range.start_line, root);
        if !decorators.is_empty() {
            prefix.push_str(&format!(
                "  - _framework entry-point candidate (verbatim, approximate):_ `{}`\n",
                decorators.join(" ")
            ));
        }
    }

    // --- Callers (built into its own block so identical repeats can be deduped per file). ---
    let own_def_count = lookup_compatible_candidates(&sym.name, file_path, false, index).len();
    if file_path.ends_with(".py") && sym.kind == "class" {
        let mut class_calls: Vec<CallerSite> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        let test_filter = super::test_code::TestCodeFilter::from_config(root);
        'files: for candidate in snapshot {
            if !candidate.file_path.ends_with(".py") {
                continue;
            }
            let Some(nav) = candidate.navigation.as_ref() else {
                continue;
            };
            for call in &nav.calls {
                if call.name != sym.name {
                    continue;
                }
                if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
                    *is_cut_short = true;
                    break 'files;
                }
                if test_filter.is_excluded(&candidate.file_path, &call.range) {
                    continue;
                }
                if candidate.file_path == file_path
                    && call.range.start_line >= sym.range.start_line
                    && call.range.start_line <= sym.range.end_line_inclusive()
                {
                    continue;
                }
                if !resolver.is_python_class_call_compatible(
                    &candidate.file_path,
                    call.range.start_line,
                    &sym.name,
                    file_path,
                    own_def_count,
                ) {
                    continue;
                }
                let caller_name = resolver
                    .caller_name(candidate, call.range.start_line)
                    .or_else(|| {
                        enclosing_fn(candidate, call.range.start_line)
                            .map(|enclosing| qualified_name(enclosing, &candidate.file_path))
                    });
                let site = CallerSite {
                    caller: caller_name,
                    path: candidate.file_path.clone(),
                    line: call.range.start_line,
                };
                if seen.insert(site.entry()) {
                    class_calls.push(site);
                }
            }
        }
        if class_calls.is_empty() {
            return None;
        }
        let mut block = String::from(
            "  - _class name called at (instantiation / __new__ / __init__ entry; static analysis):_\n",
        );
        for entry in class_calls.iter().take(cfg.caller_list_cap) {
            block.push_str(&format!("    - {}\n", entry.entry()));
        }
        if class_calls.len() > cfg.caller_list_cap {
            block.push_str(&format!(
                "    - _… {} more not shown._\n",
                class_calls.len() - cfg.caller_list_cap
            ));
        }
        let annotation = SymbolAnnotation {
            name: sym.name.clone(),
            prefix,
            caller_block: block,
            live_non_call_block: String::new(),
            suffix: String::new(),
            callers: class_calls,
            unconfirmed_callers: Vec::new(),
            non_call_references: Vec::new(),
        };
        if annotation.full_len() > byte_budget {
            return None;
        }
        return Some(annotation);
    }
    let mut caller_block = String::new();
    let mut live_non_call_block = String::new();
    let mut callers: Vec<CallerSite> = Vec::new();
    let mut unconfirmed_callers: Vec<CallerSite> = Vec::new();
    let mut non_call_references: Vec<CallerSite> = Vec::new();
    let mut used_precise_callers = false;
    let mut precise_caller_entries: HashSet<String> = HashSet::new();
    if let Some(confirmed) = precise_navigation_callers(
        sym,
        file_path,
        snapshot,
        index,
        navigation_index,
        call_lookup,
        cfg,
        runtime_state,
        root,
        resolver,
        rust_crates,
        deadline,
        is_cut_short,
    ) {
        let caller_entries = confirmed.entries;
        if confirmed.is_partial {
            caller_block.push_str("  - _Caller resolution hit its callsite or alias budget; proven entries below are retained and additional sites may be unresolved._\n");
        }
        if !caller_entries.is_empty() {
            caller_block.push_str(if cfg.navigation_context_default {
                "  - _callers (tree-sitter precise; import/source resolution confirmed):_\n"
            } else {
                "  - _callers (source/import resolution checked; approximate):_\n"
            });
            for entry in &caller_entries {
                precise_caller_entries.insert(entry.entry());
            }
            for entry in caller_entries.iter().take(cfg.caller_list_cap) {
                caller_block.push_str(&format!("    - {}\n", entry.entry()));
            }
            if caller_entries.len() > cfg.caller_list_cap {
                caller_block.push_str(&format!(
                    "    - _… {} more not shown._\n",
                    caller_entries.len() - cfg.caller_list_cap
                ));
            }
            used_precise_callers = true;
        }
        callers = caller_entries;
    }

    // Source-confirmed identities survive high spelling counts. Only the
    // uncertain name-match fallback is governed by the omission threshold.
    if own_def_count >= cfg.caller_omit_def_threshold {
        if used_precise_callers {
            caller_block.push_str(&format!("  - _Additional name-matching callers omitted: `{}` has {} definitions; proven callers above are retained. Use grep to enumerate remaining sites._\n", sym.name, own_def_count));
        } else {
            caller_block.push_str(&format!(
                "  - _callers omitted: `{}` has {} definitions — attribution ambiguous; use grep \"{}(\" to enumerate call sites_\n",
                sym.name, own_def_count, sym.name
            ));
        }
    } else {
        let is_common = own_def_count >= cfg.common_name_threshold;
        let rust_crate_local = rust_crates.is_some()
            && file_path.ends_with(".rs")
            && resolver.is_rust_crate_local_symbol(file_path, sym);
        // Map this name's call-site hits to their enclosing fn.
        let mut caller_entries: Vec<CallerSite> = Vec::new();
        let mut seen_callers: HashSet<String> = HashSet::new();
        let mut unattributed_hits = 0usize;
        let mut unresolved_entries: Vec<CallerSite> = Vec::new();
        let mut seen_unresolved: HashSet<String> = HashSet::new();
        for hit in scan.hits.iter().filter(|h| h.name == sym.name && h.is_call) {
            if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
                *is_cut_short = true;
                break;
            }
            if rust_crate_local
                && rust_crates.is_some_and(|graph| !graph.same_crate(&hit.file_path, file_path))
            {
                continue;
            }
            if !definition_is_compatible(&hit.file_path, hit.is_member_access, file_path, sym) {
                continue;
            }
            // Exclude hits inside ANY same-named `fn` definition's range: a definition header
            // (`fn name(`) classifies as a call, and a call within a same-named body is
            // (self-)recursion — neither is a caller. Covers the symbol's own range and, for
            // common names, every sibling definition.
            if is_within_same_named_fn(hit, &sym.name, index) {
                continue;
            }
            let file = call_lookup
                .and_then(|lookup| lookup.file_index(&hit.file_path))
                .and_then(|pos| snapshot.get(pos))
                .or_else(|| snapshot.iter().find(|f| f.file_path == hit.file_path));
            let is_unresolved = if super::resolution::supports(&hit.file_path) {
                match file.map(|file| {
                    resolver.caller_match(file, &hit.name, hit.line_number, file_path, sym)
                }) {
                    Some(CallerMatch::Target) => false,
                    // With no other indexed definition, an unresolved receiver (an injected
                    // field, a parameter) is shown as unconfirmed instead of only counted.
                    Some(CallerMatch::Unresolved) if own_def_count == 1 => true,
                    _ => {
                        unattributed_hits += 1;
                        continue;
                    }
                }
            } else {
                false
            };
            let caller_name = file.and_then(|file| {
                if super::resolution::supports(&file.file_path) {
                    resolver.caller_name(file, hit.line_number)
                } else {
                    enclosing_fn(file, hit.line_number)
                        .map(|enclosing| qualified_name(enclosing, &file.file_path))
                }
            });
            // File absent from snapshot, or line in no symbol range → never drop.
            let site = CallerSite {
                caller: caller_name,
                path: hit.file_path.clone(),
                line: hit.line_number,
            };
            let entry = site.entry();
            if precise_caller_entries.contains(&entry) {
                continue;
            }
            if is_unresolved {
                if seen_unresolved.insert(entry) {
                    unresolved_entries.push(site);
                }
            } else if seen_callers.insert(entry) {
                caller_entries.push(site);
            }
        }
        if unresolved_entries.len() > UNRESOLVED_CALLER_LIST_CAP {
            unattributed_hits += unresolved_entries.len();
            unresolved_entries.clear();
        }
        if unattributed_hits > 0 {
            caller_block.push_str(&format!("  - _`{}` has {own_def_count} definitions; {unattributed_hits} name-matching call site(s) not attributed to this declaration; grep \"{}\\(\" lists them._\n", sym.name, regex::escape(&sym.name)));
        }
        if !unresolved_entries.is_empty() {
            caller_block.push_str(&format!("  - _unconfirmed callers (receiver unresolved; only indexed `{}` definition, not source-confirmed):_\n", sym.name));
            for entry in &unresolved_entries {
                caller_block.push_str(&format!("    - {}\n", entry.entry()));
            }
        }
        let scan_truncated = scan.truncated_names.contains(&sym.name);
        if caller_entries.is_empty() {
            if !used_precise_callers {
                // No direct callers: surface non-call references (the dead-code antidote), then
                // always the observation-scope caveat — never a bare "0 callers".
                let mut refs: Vec<String> = Vec::new();
                let mut verified_refs: Vec<String> = Vec::new();
                let mut seen_refs: HashSet<String> = HashSet::new();
                for hit in scan
                    .hits
                    .iter()
                    .filter(|h| h.name == sym.name && !h.is_call)
                {
                    if rust_crate_local
                        && rust_crates
                            .is_some_and(|graph| !graph.same_crate(&hit.file_path, file_path))
                    {
                        continue;
                    }
                    // Exclude references inside same-named definition ranges and import/use lines.
                    if !definition_is_compatible(
                        &hit.file_path,
                        hit.is_member_access,
                        file_path,
                        sym,
                    ) {
                        continue;
                    }
                    if is_within_same_named_fn(hit, &sym.name, index) {
                        continue;
                    }
                    let hit_ext = extension_of(&hit.file_path);
                    if is_import_line(&hit.line_text, hit_ext) {
                        continue;
                    }
                    let entry = format!(
                        "{}:{}: `{}`",
                        hit.file_path,
                        hit.line_number,
                        hit.line_text.trim()
                    );
                    if seen_refs.insert(entry.clone()) {
                        if super::resolution::supports(&hit.file_path)
                            && resolver.is_verified_non_call_reference(
                                &hit.file_path,
                                hit.line_number,
                                &sym.name,
                                file_path,
                                own_def_count,
                            )
                        {
                            verified_refs.push(entry.clone());
                        }
                        refs.push(entry);
                    }
                    if refs.len() >= cfg.caller_list_cap {
                        break;
                    }
                }
                if !verified_refs.is_empty() {
                    live_non_call_block.push_str(
                        "  - _function value referenced at (non-call position; callback / handler reference):_\n",
                    );
                    for r in verified_refs {
                        live_non_call_block.push_str(&format!("    - {r}\n"));
                    }
                }
                // Observed but unattributed calls are already reported above, so they never
                // read as "no direct caller".
                if refs.is_empty() && unattributed_hits == 0 && unresolved_entries.is_empty() {
                    caller_block.push_str(&format!("  - {OBSERVATION_SCOPE_CAVEAT}\n"));
                } else if !refs.is_empty() {
                    caller_block.push_str(
                "  - _referenced in a non-call position (possible callback / handler registration, approximate):_\n",
            );
                    for r in refs {
                        caller_block.push_str(&format!("    - {r}\n"));
                    }
                }
                // A truncated scan must never read as a confident zero.
                if scan_truncated {
                    caller_block.push_str(
                    "    - _(caller scan hit its per-name hit cap — sites may have been missed)_\n",
                );
                }
            } else if scan_truncated {
                caller_block.push_str(
                    "    - _(caller scan hit its per-name hit cap — additional sites may have been missed)_\n",
                );
            }
        } else {
            let shown = caller_entries.len().min(cfg.caller_list_cap);
            if used_precise_callers {
                caller_block.push_str(
                    "  - _additional callers (fallback name-match; precise resolution did not cover these sites):_\n",
                );
            } else if is_common {
                // Common matched name: a name-match scan cannot tell which definition each
                // site targets — render the list anyway, labeled, instead of suppressing it.
                caller_block.push_str(&format!(
                    "  - _callers (file:line positions exact; name-match attribution approximate — `{}` has {} definitions, call sites may target any of them):_\n",
                    sym.name, own_def_count
                ));
            } else {
                caller_block.push_str(
                    "  - _callers (file:line positions exact; name-match attribution approximate):_\n",
                );
            }
            for entry in caller_entries.iter().take(shown) {
                caller_block.push_str(&format!("    - {}\n", entry.entry()));
            }
            if caller_entries.len() > shown {
                caller_block.push_str(&format!(
                    "    - _… {} more not shown._\n",
                    caller_entries.len() - shown
                ));
            }
            if scan_truncated {
                caller_block.push_str(
                    "    - _(caller scan hit its per-name hit cap — list may be incomplete)_\n",
                );
            }
        }
        callers.extend(caller_entries);
        unconfirmed_callers = unresolved_entries;

        // Collect scope-verified non-call references (callbacks, system registrations, method
        // bindings, handler tables) even when direct callers also exist, so `read view=source`
        // trailers can surface registration/binding sites alongside direct callers.
        let mut seen_non_call: HashSet<(String, usize)> = HashSet::new();
        for hit in scan
            .hits
            .iter()
            .filter(|h| h.name == sym.name && !h.is_call)
        {
            if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
                *is_cut_short = true;
                break;
            }
            if rust_crate_local
                && rust_crates.is_some_and(|graph| !graph.same_crate(&hit.file_path, file_path))
            {
                continue;
            }
            if !definition_is_compatible(&hit.file_path, hit.is_member_access, file_path, sym) {
                continue;
            }
            if is_within_same_named_fn(hit, &sym.name, index) {
                continue;
            }
            let hit_ext = extension_of(&hit.file_path);
            if is_import_line(&hit.line_text, hit_ext) {
                continue;
            }
            if !super::resolution::supports(&hit.file_path) {
                continue;
            }
            let key = (hit.file_path.clone(), hit.line_number);
            if seen_non_call.contains(&key) {
                continue;
            }
            if !resolver.is_verified_non_call_reference(
                &hit.file_path,
                hit.line_number,
                &sym.name,
                file_path,
                own_def_count,
            ) {
                continue;
            }
            seen_non_call.insert(key);
            let file = call_lookup
                .and_then(|lookup| lookup.file_index(&hit.file_path))
                .and_then(|pos| snapshot.get(pos))
                .map(|file| &**file)
                .or_else(|| {
                    snapshot
                        .iter()
                        .find(|f| f.file_path == hit.file_path)
                        .map(|file| &**file)
                });
            let caller_name = file.and_then(|file| {
                resolver.caller_name(file, hit.line_number).or_else(|| {
                    enclosing_fn(file, hit.line_number)
                        .map(|enclosing| qualified_name(enclosing, &file.file_path))
                })
            });
            non_call_references.push(CallerSite {
                caller: caller_name,
                path: hit.file_path.clone(),
                line: hit.line_number,
            });
            if non_call_references.len() >= cfg.caller_list_cap {
                break;
            }
        }
    } // end caller-list branch (skipped when callers are omitted for too-many-defs)

    // --- Callees: depth-1, name-match only. Held in the fixed `suffix` part — never deduped,
    // always rendered after the (possibly back-referenced) caller block.
    //
    // Target-ambiguous callees (a name with ≥ `common_name_threshold` definitions) carry near-zero
    // navigational signal — the agent can't act on "context (8 defs, target ambiguous)". They are
    // SUPPRESSED from the per-name list and collapsed into a single trailing count, so the block
    // shows only disambiguated, actionable callees plus a visible "(+N ambiguous suppressed)" note
    // instead of a wall of unactionable lines. ---
    let mut suffix = String::new();
    let current_file = call_lookup
        .and_then(|lookup| lookup.file_index(file_path))
        .and_then(|pos| snapshot.get(pos))
        .or_else(|| snapshot.iter().find(|file| file.file_path == file_path));
    let callees: Vec<DiscoveredCallee> = if !should_discover_callees {
        Vec::new()
    } else {
        current_file
            .map(|file| {
                discover_callees_with_navigation(
                    sym,
                    file,
                    index,
                    runtime_state,
                    cfg.navigation_context_default,
                    root,
                    resolver,
                )
            })
            .unwrap_or_else(|| discover_callees(sym, file_path, index, root))
    };
    if !callees.is_empty() {
        let resolved: Vec<_> = callees
            .iter()
            .filter(|callee| !callee.is_unresolved)
            .collect();
        let shown = resolved.len().min(cfg.callee_list_cap);
        let mut rendered_lines = String::new();
        let mut ambiguous_suppressed = 0usize;
        let mut has_precise = false;
        for callee in resolved.iter().take(shown) {
            let def_count = index.function_definition_count(&callee.name);
            if !callee.is_precise
                && callee.display == callee.name
                && def_count >= cfg.common_name_threshold
            {
                ambiguous_suppressed += 1;
            } else {
                has_precise |= callee.is_precise;
                if callee.is_precise {
                    rendered_lines.push_str(&format!("    - {} (precise)\n", callee.display));
                } else {
                    rendered_lines.push_str(&format!("    - {}\n", callee.display));
                }
            }
        }
        // Emit resolved workspace callees BEFORE unresolved external/stdlib calls so
        // downstream truncation (`bounded_detail` / annotation byte budgets) never evicts
        // resolved workspace edges in favor of unresolved noise.
        if !rendered_lines.is_empty() || ambiguous_suppressed > 0 || resolved.len() > shown {
            if has_precise {
                suffix.push_str("  - _calls (depth 1, tree-sitter precise where marked; fallback approximate):_\n");
            } else if super::resolution::supports(file_path) {
                suffix.push_str("  - _calls (depth 1, source/import resolution checked):_\n");
            } else {
                suffix.push_str("  - _calls (depth 1, approximate, name-match only):_\n");
            }
            suffix.push_str(&rendered_lines);
            if ambiguous_suppressed > 0 {
                suffix.push_str(&format!(
                    "    - _… {ambiguous_suppressed} ambiguous callee(s) suppressed (multiple defs — use grep to enumerate)._\n"
                ));
            }
            if resolved.len() > shown {
                suffix.push_str(&format!(
                    "    - _… {} more not shown._\n",
                    resolved.len() - shown
                ));
            }
        }
        let unresolved = callees.iter().filter(|callee| callee.is_unresolved).count();
        if unresolved > 0 {
            const UNRESOLVED_LIST_MAX: usize = 12;
            let unresolved_cap = cfg.callee_list_cap.min(UNRESOLVED_LIST_MAX);
            suffix.push_str(&format!("  - _{unresolved} callee(s) unresolved in indexed source; no definition attributed._\n"));
            if should_list_unresolved {
                for callee in callees
                    .iter()
                    .filter(|callee| callee.is_unresolved)
                    .take(unresolved_cap)
                {
                    suffix.push_str(&format!("    - {} (unresolved)\n", callee.name));
                }
                if unresolved > unresolved_cap {
                    suffix.push_str(&format!(
                        "    - _… {} more unresolved calls not shown._\n",
                        unresolved - unresolved_cap
                    ));
                }
            }
        }
    }

    let annotation = SymbolAnnotation {
        name: sym.name.clone(),
        prefix,
        caller_block,
        live_non_call_block,
        suffix,
        callers,
        unconfirmed_callers,
        non_call_references,
    };
    // Budget check against the FULL (un-deduped) length: the render-order dedup only ever
    // emits this length or LESS, so reserving the full length keeps the cap safe. Over budget
    // → degrade to the one-line marker when even that fits (a visible omission, never silent),
    // else drop entirely. Snippets keep priority; never a partial line. The marker is carried
    // as a self-contained `prefix` (no caller block, so it is never deduped or back-referenced).
    if annotation.full_len() > byte_budget {
        if ANNOTATION_OMITTED_MARKER.len() <= byte_budget {
            return Some(SymbolAnnotation {
                name: sym.name.clone(),
                prefix: ANNOTATION_OMITTED_MARKER.to_string(),
                caller_block: String::new(),
                live_non_call_block: String::new(),
                suffix: String::new(),
                callers: Vec::new(),
                unconfirmed_callers: Vec::new(),
                non_call_references: Vec::new(),
            });
        }
        return None;
    }
    Some(annotation)
}

/// One matched-file's identity for annotation lookup: its workspace-relative path plus the
/// list of its non-fallback matched `fn` symbols.
pub struct AnnotationRequest<'a> {
    pub file_path: &'a str,
    pub symbols: &'a [ExtractedSymbol],
    /// `symbol_fallback` results are not annotated (ranked in via path/docstring).
    pub is_fallback: bool,
}

/// The opt-in scan/annotation result for a whole detail view. `annotations` maps
/// `(file_path, symbol_start_line)` to its (un-deduped) [`SymbolAnnotation`]. Performs EXACTLY
/// ONE workspace walk across all matched `fn` names of all detail files. Returns `None` on any
/// failure (the caller then renders the un-annotated detail view).
///
/// The P2 caller-block dedup is NOT applied here — it is applied by [`Self::render`] at the
/// renderer's emission point, in render order, over only the symbols actually emitted (the
/// renderer skips summary containers / cap overflow). This is what prevents a "same as `name`
/// above" back-reference whose original block was never emitted (the live A/B dangling defect).
pub struct DetailAnnotations {
    annotations: HashMap<(String, usize), SymbolAnnotation>,
    exact_annotations: HashMap<(String, usize, usize), SymbolAnnotation>,
    /// Work stopped at the caller's deadline, so caller lists may be incomplete.
    is_partial: bool,
}

/// Caller-block dedup state owned by the renderer across emitted symbols: `name → already-emitted
/// caller block`. Construct ONE for the whole detail view (shared across files) and thread it
/// through every [`DetailAnnotations::render`] / [`PreparedAnnotation::commit`] call in emission
/// order, so a caller block that repeats across file boundaries collapses to a "same as `name`
/// above" back-reference instead of re-printing (cross-file dedup). The back-reference target is
/// recorded only on actual emission, so it always points at a block already printed earlier in the
/// view regardless of which file printed it.
pub type CallerBlockDedup = HashMap<String, String>;

/// A rendered-but-not-yet-committed annotation: the text to emit plus the dedup record intent.
/// The renderer emits [`Self::text`] only if it fits the byte cap, then calls [`Self::commit`]
/// to record the back-reference target — so a full caller block becomes a back-reference target
/// for later same-named symbols ONLY when it was actually emitted (never when the renderer drops
/// it for budget). This is what keeps every "same as `name` above" pointing at a printed block.
pub struct PreparedAnnotation {
    text: String,
    record: Option<(String, String)>,
}

impl PreparedAnnotation {
    /// The rendered annotation text (full caller block, or a back-reference, plus prefix/suffix).
    pub fn text(&self) -> &str {
        &self.text
    }

    /// Commit this annotation's caller block as the back-reference target for later same-named
    /// symbols across the whole detail view. Call ONLY after the text was actually emitted. A no-op
    /// when the render was itself a back-reference or carried no caller block.
    pub fn commit(self, seen: &mut CallerBlockDedup) {
        if let Some((name, block)) = self.record {
            seen.insert(name, block);
        }
    }
}

impl DetailAnnotations {
    pub(crate) fn render_for_symbol(
        &self,
        file_path: &str,
        symbol: &ExtractedSymbol,
        seen: &CallerBlockDedup,
    ) -> Option<PreparedAnnotation> {
        self.exact_annotations
            .get(&(
                file_path.to_string(),
                symbol.range.start_line,
                symbol.range.start_col,
            ))
            .map(|annotation| {
                let (text, record) = annotation.render(seen);
                PreparedAnnotation { text, record }
            })
    }

    /// Live member context: retain depth-one call relations, excluding decorator and
    /// non-call reference payloads. Native search continues to use `render` unchanged.
    pub(crate) fn render_live_relations(
        &self,
        file_path: &str,
        start_line: usize,
        start_col: Option<usize>,
    ) -> Option<String> {
        let annotation = match start_col {
            Some(column) => {
                self.exact_annotations
                    .get(&(file_path.to_string(), start_line, column))
            }
            None => self.annotations.get(&(file_path.to_string(), start_line)),
        };
        annotation.map(|ann| {
            if ann.caller_block.is_empty()
                && ann.live_non_call_block.is_empty()
                && ann.suffix.is_empty()
            {
                return ANNOTATION_OMITTED_MARKER.to_string();
            }
            let callers = if !ann.live_non_call_block.is_empty() {
                ann.live_non_call_block.clone()
            } else if ann.caller_block.contains("referenced in a non-call position") {
                format!("  - {OBSERVATION_SCOPE_CAVEAT} (non-call references excluded; scan may be capped)\n")
            } else {
                ann.caller_block.clone()
            };
            format!("{callers}{}", ann.suffix)
        })
    }

    /// Whether the work stopped at the caller's deadline.
    pub(crate) fn is_partial(&self) -> bool {
        self.is_partial
    }

    /// These results as if the work had stopped at its deadline right after finding them.
    #[cfg(test)]
    pub(crate) fn stopped_at_deadline(self) -> Self {
        Self {
            is_partial: true,
            ..self
        }
    }

    /// Unrendered caller sites of one annotated symbol: attributed callers, then unconfirmed
    /// single-definition matches. `None` when the symbol was not annotated.
    pub(crate) fn caller_sites(
        &self,
        file_path: &str,
        start_line: usize,
        start_col: usize,
    ) -> Option<(&[CallerSite], &[CallerSite])> {
        self.exact_annotations
            .get(&(file_path.to_string(), start_line, start_col))
            .map(|annotation| {
                (
                    annotation.callers.as_slice(),
                    annotation.unconfirmed_callers.as_slice(),
                )
            })
    }

    /// Scope-verified non-call references (callbacks, handler/system registrations, bindings)
    /// of one annotated symbol. `None` when the symbol was not annotated.
    pub(crate) fn non_call_references(
        &self,
        file_path: &str,
        start_line: usize,
        start_col: usize,
    ) -> Option<&[CallerSite]> {
        self.exact_annotations
            .get(&(file_path.to_string(), start_line, start_col))
            .map(|annotation| annotation.non_call_references.as_slice())
    }

    /// Attributed and unconfirmed caller sites of the symbol starting at `start_line`, as
    /// [`Self::render`] would list them. `None` when that symbol was not annotated.
    pub(crate) fn callers_at(
        &self,
        file_path: &str,
        start_line: usize,
    ) -> Option<(&[CallerSite], &[CallerSite])> {
        self.annotations
            .get(&(file_path.to_string(), start_line))
            .map(|annotation| {
                (
                    annotation.callers.as_slice(),
                    annotation.unconfirmed_callers.as_slice(),
                )
            })
    }

    /// Prepare the annotation for a specific symbol AT ITS EMISSION POINT, deduping its caller
    /// block against the symbols already emitted for this file (`seen`). Returns the prepared
    /// text + record intent, or `None` when the symbol has no annotation. Callers MUST invoke
    /// this exactly once per emitted symbol, in emission order, threading the SAME per-file
    /// `seen` map and calling [`PreparedAnnotation::commit`] after emitting — so the first
    /// EMITTED symbol of a name prints the full caller block and later same-named ones collapse
    /// to a back-reference that always has a real original above it.
    pub fn render(
        &self,
        file_path: &str,
        start_line: usize,
        seen: &CallerBlockDedup,
    ) -> Option<PreparedAnnotation> {
        self.annotations
            .get(&(file_path.to_string(), start_line))
            .map(|ann| {
                let (text, record) = ann.render(seen);
                PreparedAnnotation { text, record }
            })
    }
}

/// Build annotations for every matched `fn` symbol across ALL detail-view result files in a
/// single workspace scan. `available_bytes` is the bytes still free under
/// `search_detail_byte_cap` when annotation begins; this enforces both that overall cap AND
/// the `annotation_sub_budget` (the two-counter, whichever binds first). Snippets keep
/// priority — an annotation that would overflow is dropped, never truncated mid-line.
///
/// Returns `None` on any setup/scan failure so the caller degrades to the un-annotated view.
pub fn annotate_results(
    requests: &[AnnotationRequest<'_>],
    snapshot: &[std::sync::Arc<ExtractedFile>],
    cfg: &CallerConfig,
    available_bytes: usize,
    root: &Path,
) -> Option<DetailAnnotations> {
    annotate_results_with_state(
        requests,
        snapshot,
        cfg,
        available_bytes,
        root,
        AnnotationRuntimeState::default(),
        None,
        None,
    )
}

/// `implementations` and `call_lookup` must be built from `snapshot`; the first proves typed
/// member calls and the second narrows caller resolution to files that can hold a caller.
#[allow(clippy::too_many_arguments)]
pub(crate) fn annotate_results_with_state(
    requests: &[AnnotationRequest<'_>],
    snapshot: &[std::sync::Arc<ExtractedFile>],
    cfg: &CallerConfig,
    available_bytes: usize,
    root: &Path,
    runtime_state: AnnotationRuntimeState,
    implementations: Option<&crate::implementations::ImplementationIndex>,
    call_lookup: Option<&super::CallLookup>,
) -> Option<DetailAnnotations> {
    let resolver = match call_lookup {
        Some(lookup) => super::resolution::SourceResolver::with_lookup(snapshot, root, lookup),
        None => super::resolution::SourceResolver::new(snapshot, root),
    };
    let resolver = match implementations {
        Some(index) => resolver.with_implementations(index),
        None => resolver,
    };
    let rust_crates = requests
        .iter()
        .any(|req| !req.is_fallback && req.file_path.ends_with(".rs"))
        .then(|| super::RustCrateGraph::build(root, snapshot));
    annotate_with_presentation(
        requests,
        snapshot,
        cfg,
        available_bytes,
        root,
        AnnotationPresentation {
            runtime_state,
            should_list_unresolved: true,
            should_discover_callees: true,
            should_skip_ambiguous_names: false,
            resolver: &resolver,
            call_lookup,
            rust_crates: rust_crates.as_ref(),
            limits: None,
        },
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn annotate_live_results(
    requests: &[AnnotationRequest<'_>],
    snapshot: &[std::sync::Arc<ExtractedFile>],
    cfg: &CallerConfig,
    available_bytes: usize,
    root: &Path,
    should_list_unresolved: bool,
    resolver: &super::resolution::SourceResolver<'_>,
    call_lookup: Option<&super::CallLookup>,
    rust_crates: Option<&super::RustCrateGraph>,
) -> Option<DetailAnnotations> {
    annotate_with_presentation(
        requests,
        snapshot,
        cfg,
        available_bytes,
        root,
        AnnotationPresentation {
            runtime_state: AnnotationRuntimeState::default(),
            should_list_unresolved,
            should_discover_callees: true,
            should_skip_ambiguous_names: false,
            resolver,
            call_lookup,
            rust_crates,
            limits: None,
        },
    )
}

/// What a caller-only annotation may rely on: the snapshot's modification stamps, which tell
/// unchanged indexed files whose recorded calls the scan can trust, whether the watcher keeps
/// the whole snapshot current, and a deadline after which it stops and reports partial results.
pub(crate) struct LiveCallerLimits<'a> {
    /// The nanosecond modification stamp of each indexed file at extraction.
    pub(crate) indexed_mtime: &'a dyn Fn(&str) -> Option<u64>,
    /// The scan reads the indexed files instead of walking the workspace.
    pub(crate) is_index_current: bool,
    /// The snapshot's files by recorded call and import names.
    pub(crate) call_lookup: &'a super::CallLookup,
    /// Optional workspace Cargo crate dependency graph for pruning impossible cross-crate Rust
    /// caller lookups before touching disk or invoking tree-sitter.
    pub(crate) rust_crates: Option<&'a super::RustCrateGraph>,
    pub(crate) deadline: Instant,
}

/// Callers only, for compact source-view trailers: callees are not discovered, names at the
/// definition-count omission threshold are skipped, and the sub-budget alone bounds the
/// unrendered annotations so every requested caller list is kept.
pub(crate) fn annotate_live_callers(
    requests: &[AnnotationRequest<'_>],
    snapshot: &[std::sync::Arc<ExtractedFile>],
    cfg: &CallerConfig,
    root: &Path,
    resolver: &super::resolution::SourceResolver<'_>,
    limits: LiveCallerLimits<'_>,
) -> Option<DetailAnnotations> {
    annotate_with_presentation(
        requests,
        snapshot,
        cfg,
        cfg.annotation_sub_budget,
        root,
        AnnotationPresentation {
            runtime_state: AnnotationRuntimeState::default(),
            should_list_unresolved: false,
            should_discover_callees: false,
            should_skip_ambiguous_names: true,
            resolver,
            call_lookup: None,
            rust_crates: None,
            limits: Some(limits),
        },
    )
}

struct AnnotationPresentation<'a, 'source> {
    runtime_state: AnnotationRuntimeState,
    should_list_unresolved: bool,
    should_discover_callees: bool,
    /// Skip names with at least `caller_omit_def_threshold` definitions: their name-matching
    /// callers are omitted anyway, and resolving their many call sites dominates the cost.
    should_skip_ambiguous_names: bool,
    resolver: &'a super::resolution::SourceResolver<'source>,
    /// The snapshot's files by recorded call and import names, which narrow the files whose
    /// recorded calls are resolved to the ones that can hold a caller. `limits` brings its own.
    call_lookup: Option<&'a super::CallLookup>,
    /// Optional workspace Cargo crate graph when `limits` is absent.
    rust_crates: Option<&'a super::RustCrateGraph>,
    /// Caller-only shortcuts and deadline; search annotations take none.
    limits: Option<LiveCallerLimits<'a>>,
}

fn annotate_with_presentation(
    requests: &[AnnotationRequest<'_>],
    snapshot: &[std::sync::Arc<ExtractedFile>],
    cfg: &CallerConfig,
    available_bytes: usize,
    root: &Path,
    presentation: AnnotationPresentation<'_, '_>,
) -> Option<DetailAnnotations> {
    let AnnotationPresentation {
        runtime_state,
        should_list_unresolved,
        should_discover_callees,
        should_skip_ambiguous_names,
        resolver,
        call_lookup,
        rust_crates: presentation_rust_crates,
        limits,
    } = presentation;
    let should_trace_navigation_metrics = tracing::enabled!(tracing::Level::DEBUG);
    let annotation_started = should_trace_navigation_metrics.then(Instant::now);
    let test_filter = super::test_code::TestCodeFilter::from_config(root);
    test_filter.retain_snapshot_cache(snapshot);
    let call_lookup = limits
        .as_ref()
        .map(|limits| limits.call_lookup)
        .or(call_lookup);
    let index = match call_lookup {
        Some(lookup) => SymbolIndex::from_lookup(snapshot, lookup, Some(&test_filter)),
        None => build_symbol_index(snapshot, Some(&test_filter)),
    };
    let has_non_source_resolver_target = requests
        .iter()
        .any(|req| !req.is_fallback && !super::resolution::supports(req.file_path));
    let should_build_navigation_index = (cfg.navigation_context_default
        || has_non_source_resolver_target)
        && !runtime_state.suppresses_navigation();
    let navigation_index_started =
        (should_trace_navigation_metrics && should_build_navigation_index).then(Instant::now);
    let navigation_index = if should_build_navigation_index {
        build_navigation_index(snapshot, call_lookup)
    } else {
        NavigationIndex::default()
    };
    let mut navigation_metrics = should_trace_navigation_metrics.then(|| {
        let mut metrics = NavigationMetrics {
            navigation_callsite_count: navigation_callsite_count(snapshot),
            navigation_snapshot_bytes: navigation_snapshot_bytes(snapshot),
            navigation_snapshot_load_ms: navigation_index_started
                .map(|started| started.elapsed().as_millis())
                .unwrap_or_default(),
            ..NavigationMetrics::default()
        };
        let receiver_callsite_count = navigation_receiver_callsite_count(snapshot);
        if !cfg.navigation_context_default {
            metrics.record_fallback("feature_disabled", metrics.navigation_callsite_count);
            metrics.navigation_receiver_hint_fallback_count = receiver_callsite_count;
        } else if runtime_state.suppresses_navigation() {
            metrics.record_fallback("runtime_suppressed", metrics.navigation_callsite_count);
            metrics.navigation_receiver_hint_fallback_count = receiver_callsite_count;
        }
        metrics
    });

    let is_annotated = |file_path: &str, sym: &ExtractedSymbol| {
        (sym.kind == "fn" || (file_path.ends_with(".py") && sym.kind == "class"))
            && !test_filter.is_excluded(file_path, &sym.range)
            && (!should_skip_ambiguous_names
                || lookup_compatible_candidates(&sym.name, file_path, false, &index).len()
                    < cfg.caller_omit_def_threshold)
    };
    let rust_crates = limits
        .as_ref()
        .and_then(|limits| limits.rust_crates)
        .or(presentation_rust_crates);
    let should_read_decorators = limits.is_none();
    let work_items: Vec<(&str, &ExtractedSymbol)> = requests
        .iter()
        .filter(|req| !req.is_fallback)
        .flat_map(|req| {
            req.symbols
                .iter()
                .filter(|s| is_annotated(req.file_path, s))
                .map(|s| (req.file_path, s))
        })
        .collect();
    // Union of every non-fallback matched `fn` name across all detail files → one scan.
    let mut names: Vec<String> = Vec::new();
    let mut extra_files: HashSet<String> = HashSet::new();
    for &(req_file_path, sym) in &work_items {
        if sym.kind == "fn" {
            names.push(sym.name.clone());
            extra_files.insert(req_file_path.to_string());
        }
    }
    names.sort();
    names.dedup();
    // When every target is a Rust file and a Cargo crate graph is available, skip files in
    // unreachable crates before opening them on disk.
    let rust_scan_targets: Option<Vec<(&str, bool)>> = rust_crates.and_then(|_| {
        if work_items.is_empty() || !work_items.iter().all(|(p, _)| p.ends_with(".rs")) {
            return None;
        }
        let mut by_file: HashMap<&str, bool> = HashMap::new();
        for &(path, sym) in &work_items {
            let crate_local = resolver.is_rust_crate_local_symbol(path, sym);
            by_file
                .entry(path)
                .and_modify(|all_local| *all_local &= crate_local)
                .or_insert(crate_local);
        }
        Some(by_file.into_iter().collect())
    });
    let rust_file_filter = |candidate: &str| -> bool {
        let Some(crates) = rust_crates else {
            return true;
        };
        let Some(targets) = rust_scan_targets.as_ref() else {
            return true;
        };
        if !candidate.ends_with(".rs") {
            return false;
        }
        targets.iter().any(|&(target_path, all_local)| {
            if all_local {
                crates.same_crate(candidate, target_path)
            } else {
                crates.can_file_reach(candidate, target_path)
            }
        })
    };
    let total_deadline = limits.as_ref().map(|limits| limits.deadline);
    // Reserve at least 60% of the deadline for precise navigation resolution so the name-match
    // fallback scan can never starve source-proven caller resolution.
    let scan_deadline = total_deadline.map(|total| {
        let now = Instant::now();
        let remaining = total.saturating_duration_since(now);
        now + (remaining * 2 / 5)
    });
    let scan_options = ScanOptions {
        unchanged_calls: limits.as_ref().map(|limits| IndexedFiles {
            snapshot,
            call_lookup: limits.call_lookup,
            mtime: limits.indexed_mtime,
            extra_files: &extra_files,
        }),
        deadline: scan_deadline,
        indexed_walk: limits
            .as_ref()
            .filter(|limits| limits.is_index_current)
            .map(|limits| (snapshot, limits.call_lookup)),
        file_filter: rust_scan_targets
            .as_ref()
            .map(|_| &rust_file_filter as &(dyn Fn(&str) -> bool + Sync)),
    };
    let scan = scan_workspace(&names, cfg, root, &index, &scan_options)?;
    let deadline = total_deadline;
    let mut is_partial = scan.is_past_deadline;

    let mut annotations: HashMap<(String, usize), SymbolAnnotation> = HashMap::new();
    let mut exact_annotations = HashMap::new();
    // Two-counter: the annotation budget is the smaller of the sub-budget and the
    // remaining overall-cap space; both deplete as annotations are reserved. Reservation is
    // against the FULL (un-deduped) length — the render-order dedup only ever emits that or
    // less, so the reserved cap is never exceeded at emission time.
    let mut sub_remaining = cfg.annotation_sub_budget;
    let mut overall_remaining = available_bytes;
    let total_items = work_items.len();
    for (idx, (req_file_path, sym)) in work_items.into_iter().enumerate() {
        let budget = sub_remaining.min(overall_remaining);
        if budget == 0 {
            break;
        }
        let now = Instant::now();
        if deadline.is_some_and(|total| now >= total) {
            is_partial = true;
            break;
        }
        // Fair per-function time slice when multiple functions share a deadline so one
        // high-fan-in function cannot starve every remaining function in the read window.
        let sym_deadline = deadline.map(|total| {
            let remaining = total.saturating_duration_since(now);
            let remaining_fns = (total_items - idx) as u32;
            if remaining_fns <= 1 {
                total
            } else {
                let slice = (remaining / remaining_fns)
                    .max(std::time::Duration::from_millis(80))
                    .min(remaining);
                now + slice
            }
        });
        let mut sym_partial = false;
        if let Some(annotation) = render_symbol_annotation(
            sym,
            req_file_path,
            &scan,
            snapshot,
            &index,
            &navigation_index,
            call_lookup,
            cfg,
            budget,
            root,
            runtime_state,
            resolver,
            rust_crates,
            should_list_unresolved,
            should_discover_callees,
            should_read_decorators,
            sym_deadline,
            &mut sym_partial,
        ) {
            let reserved = annotation.full_len();
            sub_remaining = sub_remaining.saturating_sub(reserved);
            overall_remaining = overall_remaining.saturating_sub(reserved);
            exact_annotations.insert(
                (
                    req_file_path.to_string(),
                    sym.range.start_line,
                    sym.range.start_col,
                ),
                annotation.clone(),
            );
            annotations.insert(
                (req_file_path.to_string(), sym.range.start_line),
                annotation,
            );
        }
        if sym_partial {
            is_partial = true;
        }
    }
    if let Some(metrics) = &mut navigation_metrics {
        let receiver_callsite_count = navigation_receiver_callsite_count(snapshot);
        metrics.navigation_precise_count = annotations
            .values()
            .map(|annotation| {
                annotation.prefix.matches("(precise)").count()
                    + annotation.caller_block.matches("(precise)").count()
                    + annotation
                        .caller_block
                        .matches("tree-sitter precise")
                        .count()
                    + annotation.suffix.matches("(precise)").count()
            })
            .sum();
        if cfg.navigation_context_default && !runtime_state.suppresses_navigation() {
            let fallback_count = metrics
                .navigation_callsite_count
                .saturating_sub(metrics.navigation_precise_count);
            metrics.record_fallback("not_precise", fallback_count);
            metrics.navigation_receiver_hint_precise_count = annotations
                .values()
                .map(|annotation| annotation.suffix.matches("(precise)").count())
                .sum();
            metrics.navigation_receiver_hint_fallback_count = receiver_callsite_count
                .saturating_sub(metrics.navigation_receiver_hint_precise_count);
        }
        metrics.navigation_annotation_ms = annotation_started
            .map(|started| started.elapsed().as_millis())
            .unwrap_or_default();
        metrics.trace();
    }
    Some(DetailAnnotations {
        annotations,
        exact_annotations,
        is_partial,
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn source_proven_callers_survive_name_threshold_and_partial_budget() {
        use crate::parser::{CodeExtractor, TreeSitterExtractor};
        let inputs=[
            ("src/lib.rs","mod a; mod b; mod c; mod d; mod e;\nuse crate::a::work;\npub fn first() { work(); }\npub fn second() { work(); }\npub fn foreign() { crate::b::work(); }\n"),
            ("src/a.rs","pub fn work() {}\n"),("src/b.rs","pub fn work() {}\n"),
            ("src/c.rs","pub fn work() {}\n"),("src/d.rs","pub fn work() {}\n"),
            ("src/e.rs","pub fn work() {}\n"),
        ];
        let (_temp, root) = crate::callers::fixtures::write_repo(&inputs);
        let files: Vec<_> = inputs
            .iter()
            .map(|(path, source)| TreeSitterExtractor::new().extract(source, path).unwrap())
            .map(std::sync::Arc::new)
            .collect();
        assert_eq!(
            files
                .iter()
                .flat_map(|f| &f.symbols)
                .filter(|s| s.name == "work")
                .count(),
            5
        );
        let target = &files[1];
        let request = [AnnotationRequest {
            file_path: &target.file_path,
            symbols: &target.symbols,
            is_fallback: false,
        }];
        for (budget, partial) in [(1000, false), (1, true)] {
            let cfg = CallerConfig {
                navigation_callsite_budget: budget,
                ..crate::callers::fixtures::cfg()
            };
            let annotations = annotate_results(&request, &files, &cfg, 8192, &root).unwrap();
            let out = annotations
                .render_live_relations(&target.file_path, 1, None)
                .unwrap();
            assert!(out.contains("first (src/lib.rs:3)"), "{out}");
            assert!(!out.contains("foreign ("), "{out}");
            assert!(out.contains("proven callers above are retained"), "{out}");
            if partial {
                assert!(out.contains("hit its callsite or alias budget"), "{out}");
            } else {
                assert!(out.contains("second (src/lib.rs:4)"), "{out}");
            }
        }
    }

    use super::*;
    use crate::callers::fixtures::{cfg, file, has_note, note, render_in_order, sym};
    use std::path::PathBuf;

    fn parsed_file(root: &Path, path: &str) -> std::sync::Arc<ExtractedFile> {
        use crate::parser::CodeExtractor;
        let source = std::fs::read_to_string(root.join(path)).unwrap();
        let mut file = crate::parser::TreeSitterExtractor::new()
            .extract(&source, path)
            .unwrap();
        file.symbols.retain(|symbol| symbol.kind == "fn");
        std::sync::Arc::new(file)
    }

    fn repeated_caller_annotations() -> DetailAnnotations {
        let annotations = (1..=3).map(|line| (("t.rs".to_string(), line), SymbolAnnotation {
            name: "tick".to_string(), prefix: String::new(), suffix: String::new(),
            caller_block: "  - _callers (approximate; `tick` has 3 definitions):_\n    - driver (t.rs:5)\n".to_string(),
            live_non_call_block: String::new(),
            callers: Vec::new(), unconfirmed_callers: Vec::new(), non_call_references: Vec::new(),
        })).collect();
        DetailAnnotations {
            annotations,
            exact_annotations: HashMap::new(),
            is_partial: false,
        }
    }

    #[test]
    fn test_caller_line_shows_enclosing_symbol_and_file_line() {
        // `target_fn` is defined in def.rs and called from inside `caller_fn` in use.rs.
        let (_dir, root) = crate::callers::fixtures::write_repo(&[
            ("def.rs", "pub fn target_fn() {\n    let x = 1;\n}\n"),
            ("use.rs", "mod def; use def::target_fn; pub fn caller_fn() {\n    target_fn();\n}\n"),
            (
                "noise.rs",
                "fn noise() {\n    let text = \"한국어 target_fn(\";\n    let raw = r#\"target_fn(\"#;\n    // target_fn();\n    /* target_fn(); */\n    object./* member */target_fn();\n}\n",
            ),
            ("foreign.py", "def unrelated():\n    target_fn()\n"),
        ]);
        let snapshot = vec![parsed_file(&root, "def.rs"), parsed_file(&root, "use.rs")];
        let requests = vec![AnnotationRequest {
            file_path: "def.rs",
            symbols: &snapshot[0].symbols,
            is_fallback: false,
        }];
        let ann = annotate_results(&requests, &snapshot, &cfg(), 100_000, &root).unwrap();
        let text = note(&ann, "def.rs", 1);
        assert!(
            text.contains("callers"),
            "should have a callers section: {text}"
        );
        assert!(text.contains("caller_fn"), "enclosing symbol name: {text}");
        assert!(
            text.contains("use.rs:2"),
            "file:line of the call site: {text}"
        );
        assert!(text.contains("approximate"), "approximate label: {text}");
        assert!(
            !text.contains("noise.rs"),
            "non-code/member false caller: {text}"
        );
        assert!(
            !text.contains("foreign.py"),
            "cross-language false caller: {text}"
        );
    }

    #[test]
    fn test_callee_depth_one_d_calls_c() {
        // The requester's example: `d` calls `c`. Annotating `d` must list `c` at depth 1.
        let (_dir, root) = crate::callers::fixtures::write_repo(&[(
            "chain.rs",
            "pub fn c() {}\npub fn d() {\n    c();\n    let text = \"ghost(\";\n    let raw = r#\"ghost(\"#;\n    // ghost();\n    /* ghost(); */\n    object.ghost();\n}\nfn ghost() {}\n",
        )]);
        let snapshot = vec![parsed_file(&root, "chain.rs")];
        let requests = vec![AnnotationRequest {
            file_path: "chain.rs",
            symbols: &snapshot[0].symbols,
            is_fallback: false,
        }];
        let ann = annotate_results(&requests, &snapshot, &cfg(), 100_000, &root).unwrap();
        let text = note(&ann, "chain.rs", 2);
        assert!(text.contains("calls (depth 1"), "callee section: {text}");
        assert!(
            text.contains("- c — chain.rs:1"),
            "callee definition listed: {text}"
        );
        assert!(text.contains("approximate"), "approximate label: {text}");
        assert!(
            !text.contains("ghost —"),
            "unknown member must not link to the same-named function: {text}"
        );
        assert_eq!(
            text.matches("ghost (unresolved)").count(),
            1,
            "only the executable member call is retained: {text}"
        );
        // Literal text is excluded, but interpolation expressions are executable.
        // Exercise both caller and fallback callee consumers with LF and CRLF.
        for (path, source, first_definition) in [
            ("case.tsx", "function target() {}\nfunction ghost() {}\nfunction runner() {\n  return <div>ghost( {target()}</div>;\n}\n", 1),
            ("case.ts", "function target() {}\nfunction ghost() {}\nfunction runner() {\n  const text = `ghost( ${target()}`;\n  const pattern = /ghost()/;\n  /* ghost();\n     ghost(); */\n}\n", 1),
            ("case.py", "def target(): pass\ndef ghost(): pass\ndef runner():\n    text = \"\"\"ghost(\n    ghost(\"\"\"\n    result = f\"ghost( {target()}\"\n    # ghost()\n", 1),
            ("case.rb", "def target; end\ndef ghost; end\ndef runner\n  text = \"ghost( #{target()}\"\n  pattern = /ghost()/\n  # ghost()\nend\n", 1),
            ("case.go", "package example\nfunc target() {}\nfunc ghost() {}\nfunc runner() {\n  text := `ghost(\n  ghost(`\n  _ = text\n  /* ghost(); */\n  target()\n}\n", 2),
        ] {
            for line_ending in ["\n", "\r\n"] {
                let source = source.replace('\n', line_ending);
                let (_dir, root) = crate::callers::fixtures::write_repo(&[(path, &source)]);
                let snapshot = vec![parsed_file(&root, path)];
                let index = build_symbol_index(&snapshot, None);
                let callees = discover_callees(&snapshot[0].symbols[2], path, &index, &root);
                assert_eq!(callees.iter().map(|callee| callee.name.as_str()).collect::<Vec<_>>(), vec!["target"], "{path}: {callees:?}");
                let requests = [AnnotationRequest { file_path: path, symbols: &snapshot[0].symbols, is_fallback: false }];
                let annotations = annotate_results(&requests, &snapshot, &cfg(), 100_000, &root).unwrap();
                let target = note(&annotations, path, first_definition);
                assert!(target.contains("runner ("), "actual/interpolated call missing in {path}: {target}");
                let ghost = note(&annotations, path, first_definition + 1);
                assert!(ghost.contains("no direct caller observed"), "literal/comment reference in {path}: {ghost}");
            }
        }
    }

    #[test]
    fn test_receiver_hint_is_unresolved_without_confirmed_type_resolution() {
        let (_dir, root) = crate::callers::fixtures::write_repo(&[("nav.ts",
            "class User { save() {} }\nclass File { save() {} }\nfunction run(user: User) { user.save(); }\n")]);
        let snapshot = vec![parsed_file(&root, "nav.ts")];
        let requests = [AnnotationRequest {
            file_path: "nav.ts",
            symbols: &snapshot[0].symbols,
            is_fallback: false,
        }];
        let mut config = cfg();
        config.navigation_context_default = true;
        let ann = annotate_results(&requests, &snapshot, &config, 100_000, &root).unwrap();
        let text = note(&ann, "nav.ts", 3);
        assert!(text.contains("save (unresolved)"), "{text}");
        assert!(
            !text.contains("save —"),
            "unconfirmed receiver has a definition link: {text}"
        );
        assert!(
            !text.contains("(precise)"),
            "unconfirmed receiver marked precise: {text}"
        );
    }

    #[test]
    fn test_navigation_precise_callee_disabled_by_default() {
        let (_dir, root) = crate::callers::fixtures::write_repo(&[(
            "nav.ts",
            "function save() {}\nfunction run() { save(); console.consoleLog(); }\n",
        )]);
        let snapshot = vec![parsed_file(&root, "nav.ts")];
        let requests = [AnnotationRequest {
            file_path: "nav.ts",
            symbols: &snapshot[0].symbols,
            is_fallback: false,
        }];
        let ann = annotate_results(&requests, &snapshot, &cfg(), 100_000, &root).unwrap();
        let text = note(&ann, "nav.ts", 2);
        assert!(
            text.contains("save — nav.ts:1"),
            "confirmed local definition: {text}"
        );
        assert!(
            !text.contains("(precise)"),
            "default-off navigation marked precise: {text}"
        );
        assert!(
            text.contains("consoleLog (unresolved)"),
            "unindexed executable call missing: {text}"
        );
    }

    #[test]
    fn test_precise_callers_do_not_include_unresolved_name_matches() {
        let (_dir, root) = crate::callers::fixtures::write_repo(&[
            ("user.ts", "export function save() {}\n"),
            ("file.ts", "export function save() {}\n"),
            (
                "caller.ts",
                "import { save } from \"./user\";\nexport function run() {\n  save();\n}\n",
            ),
            ("other.ts", "export function run2() {\n  save();\n}\n"),
        ]);
        let snapshot: Vec<_> = ["user.ts", "file.ts", "caller.ts", "other.ts"]
            .iter()
            .map(|path| parsed_file(&root, path))
            .collect();
        let requests = [AnnotationRequest {
            file_path: "user.ts",
            symbols: &snapshot[0].symbols,
            is_fallback: false,
        }];
        let mut config = cfg();
        config.navigation_context_default = true;
        let ann = annotate_results(&requests, &snapshot, &config, 100_000, &root).unwrap();
        let text = note(&ann, "user.ts", 1);
        assert!(
            text.contains("tree-sitter precise"),
            "confirmed import missing: {text}"
        );
        assert!(
            text.contains("run (caller.ts:3)"),
            "confirmed caller missing: {text}"
        );
        assert!(
            !text.contains("run2 (other.ts:2)"),
            "unresolved name attributed to a definition: {text}"
        );
        assert!(
            text.contains("not attributed"),
            "unresolved observations should remain visible: {text}"
        );
    }

    #[test]
    fn test_qualified_caller_method_from_owner() {
        // The caller is a Rust method `Engine::run` calling free `helper`. The owner field
        // (Phase A) must render the caller as `Engine::run`, exercising the owner path.
        let (_dir, root) = crate::callers::fixtures::write_repo(&[(
            "engine.rs",
            "pub fn helper() {}\nimpl Engine {\n    pub fn run(&self) {\n        helper();\n    }\n}\n",
        )]);
        let snapshot = vec![parsed_file(&root, "engine.rs")];
        let requests = vec![AnnotationRequest {
            file_path: "engine.rs",
            symbols: &snapshot[0].symbols,
            is_fallback: false,
        }];
        let ann = annotate_results(&requests, &snapshot, &cfg(), 100_000, &root).unwrap();
        let text = note(&ann, "engine.rs", 1); // helper's annotation lists its callers.
        assert!(
            text.contains("Engine::run"),
            "caller rendered with owner-qualified name: {text}"
        );
    }

    #[test]
    fn test_callee_and_caller_ambiguity_labels_for_common_name() {
        // `make` has two fn defs → as a callee it is target-ambiguous, so it is SUPPRESSED from
        // the callee list and collapsed into a "(N ambiguous callee(s) suppressed)" note (the
        // ambiguous callee line carries no actionable target). As a MATCHED name, its callers are
        // still rendered with an attribution-ambiguity label — never suppressed. The sibling
        // definition's own header line must not appear as a caller (it classifies as `make(` but
        // sits inside a same-named def range).
        let (_dir, root) = crate::callers::fixtures::write_repo(&[(
            "amb.rs",
            "pub fn make() {}\npub fn make() {}\npub fn user() {\n    make();\n}\n",
        )]);
        let snapshot = vec![parsed_file(&root, "amb.rs")];
        // Callee side: annotate `user`, which calls `make` (2 defs).
        let req_user = vec![AnnotationRequest {
            file_path: "amb.rs",
            symbols: &snapshot[0].symbols,
            is_fallback: false,
        }];
        let ann = annotate_results(&req_user, &snapshot, &cfg(), 100_000, &root).unwrap();
        let user_text = note(&ann, "amb.rs", 3);
        assert!(
            !user_text.contains("make (2 defs, target ambiguous)"),
            "ambiguous callee line is suppressed, not rendered: {user_text}"
        );
        assert!(
            user_text.contains("callee(s) unresolved"),
            "suppressed ambiguous callees collapse into a visible count note: {user_text}"
        );
        assert!(
            user_text.contains("make (unresolved)"),
            "unresolved call names remain visible: {user_text}"
        );
        assert!(
            !user_text.contains("make —"),
            "unresolved calls have no definition link: {user_text}"
        );
        // Caller side: annotating `make` itself → callers listed with an ambiguity label.
        let make_text = note(&ann, "amb.rs", 1);
        assert!(
            make_text.contains("has 2 definitions"),
            "common matched name → attribution-ambiguity label: {make_text}"
        );
        assert!(
            !make_text.contains("user (amb.rs:4)"),
            "an ambiguous call must not be attributed to either definition: {make_text}"
        );
        assert!(
            !make_text.contains("amb.rs:2"),
            "sibling definition header must not be listed as a caller: {make_text}"
        );
    }

    #[test]
    fn test_non_call_reference_label_for_zero_caller_fn() {
        // `handler` is never called as `handler(`, only registered via a callback pass.
        let (_dir, root) = crate::callers::fixtures::write_repo(&[
            ("h.rs", "pub fn handler() {}\n"),
            (
                "reg.rs",
                "pub fn setup() {\n    register(\"x\", handler);\n}\n",
            ),
        ]);
        let snapshot = vec![
            file("h.rs", vec![sym("handler", "fn", 1, 1, None)]),
            file("reg.rs", vec![sym("setup", "fn", 1, 3, None)]),
        ];
        let requests = vec![AnnotationRequest {
            file_path: "h.rs",
            symbols: &snapshot[0].symbols,
            is_fallback: false,
        }];
        let ann = annotate_results(&requests, &snapshot, &cfg(), 100_000, &root).unwrap();
        let text = note(&ann, "h.rs", 1);
        assert!(
            text.contains("non-call position"),
            "non-call reference label instead of bare 0 callers: {text}"
        );
        assert!(
            text.contains("reg.rs:2"),
            "the raw reference line:line: {text}"
        );
        assert!(
            !text.contains("0 callers"),
            "never a bare 0 callers: {text}"
        );
    }

    #[test]
    fn test_decorator_entry_point_label() {
        // A Python `@app.route(...)` decorator directly above the matched fn is surfaced
        // verbatim as a framework entry-point candidate.
        let (_dir, root) = crate::callers::fixtures::write_repo(&[(
            "app.py",
            "@app.route(\"/health\")\ndef health():\n    return ok\n",
        )]);
        let snapshot = vec![file("app.py", vec![sym("health", "fn", 2, 3, None)])];
        let requests = vec![AnnotationRequest {
            file_path: "app.py",
            symbols: &snapshot[0].symbols,
            is_fallback: false,
        }];
        let ann = annotate_results(&requests, &snapshot, &cfg(), 100_000, &root).unwrap();
        let text = note(&ann, "app.py", 2);
        assert!(
            text.contains("framework entry-point candidate"),
            "entry-point label: {text}"
        );
        assert!(
            text.contains("@app.route(\"/health\")"),
            "verbatim decorator text: {text}"
        );
    }

    #[test]
    fn test_zero_caller_shows_observation_scope_caveat_never_bare_zero() {
        // `lonely` has no callers and no references anywhere → observation-scope caveat.
        let (_dir, root) =
            crate::callers::fixtures::write_repo(&[("lone.rs", "pub fn lonely() {}\n")]);
        let snapshot = vec![file("lone.rs", vec![sym("lonely", "fn", 1, 1, None)])];
        let requests = vec![AnnotationRequest {
            file_path: "lone.rs",
            symbols: &snapshot[0].symbols,
            is_fallback: false,
        }];
        let ann = annotate_results(&requests, &snapshot, &cfg(), 100_000, &root).unwrap();
        let text = note(&ann, "lone.rs", 1);
        assert!(
            text.contains("no direct caller observed"),
            "observation-scope caveat: {text}"
        );
        assert!(
            text.contains("scope: indexed source eligible for caller lookup"),
            "observation scope identifies the eligible indexed source: {text}"
        );
        assert!(
            !text.contains("0 callers"),
            "never a bare 0 callers: {text}"
        );
    }

    #[test]
    fn test_annotation_respects_byte_budget() {
        // With a tiny available budget, no annotation should be emitted (snippets keep
        // priority; an over-budget annotation is dropped, not truncated mid-line).
        let (_dir, root) = crate::callers::fixtures::write_repo(&[
            ("def.rs", "pub fn target_fn() {}\n"),
            ("use.rs", "pub fn caller_fn() {\n    target_fn();\n}\n"),
        ]);
        let snapshot = vec![
            file("def.rs", vec![sym("target_fn", "fn", 1, 1, None)]),
            file("use.rs", vec![sym("caller_fn", "fn", 1, 3, None)]),
        ];
        let requests = vec![AnnotationRequest {
            file_path: "def.rs",
            symbols: &snapshot[0].symbols,
            is_fallback: false,
        }];
        // available_bytes = 10 → far below any annotation length → dropped entirely.
        let ann = annotate_results(&requests, &snapshot, &cfg(), 10, &root).unwrap();
        assert!(
            !has_note(&ann, "def.rs", 1),
            "annotation dropped when over budget"
        );
    }

    #[test]
    fn test_scan_failure_isolation_returns_none() {
        // A non-existent root makes the walk yield nothing; the scan itself still succeeds
        // (degrades to empty), so annotation is produced from snapshot-only data with the
        // observation-scope caveat — never a panic, never an error. This proves the
        // never-exit contract: the pipeline degrades rather than failing the response.
        let bogus = PathBuf::from("/nonexistent/path/for/codemap/test");
        let snapshot = vec![file("x.rs", vec![sym("foo", "fn", 1, 1, None)])];
        let requests = vec![AnnotationRequest {
            file_path: "x.rs",
            symbols: &snapshot[0].symbols,
            is_fallback: false,
        }];
        let ann = annotate_results(&requests, &snapshot, &cfg(), 100_000, &bogus);
        // Did not panic / error out; produced a degraded annotation.
        let ann = ann.unwrap();
        let text = note(&ann, "x.rs", 1);
        assert!(
            text.contains("no direct caller observed"),
            "degraded to observation-scope caveat: {text}"
        );
    }

    #[test]
    fn test_fallback_results_not_annotated() {
        // A `symbol_fallback` result (ranked via path/docstring) is never annotated.
        let (_dir, root) =
            crate::callers::fixtures::write_repo(&[("def.rs", "pub fn target_fn() {}\n")]);
        let snapshot = vec![file("def.rs", vec![sym("target_fn", "fn", 1, 1, None)])];
        let requests = vec![AnnotationRequest {
            file_path: "def.rs",
            symbols: &snapshot[0].symbols,
            is_fallback: true, // fallback → skip
        }];
        let ann = annotate_results(&requests, &snapshot, &cfg(), 100_000, &root).unwrap();
        assert!(!has_note(&ann, "def.rs", 1), "fallback not annotated");
    }

    #[test]
    fn test_self_recursion_not_counted_as_caller() {
        // A fn calling itself: the call inside its own body must not be reported as a caller.
        let (_dir, root) = crate::callers::fixtures::write_repo(&[(
            "rec.rs",
            "pub fn recurse(n: u32) {\n    if n > 0 { recurse(n - 1); }\n}\n",
        )]);
        let snapshot = vec![file("rec.rs", vec![sym("recurse", "fn", 1, 3, None)])];
        let requests = vec![AnnotationRequest {
            file_path: "rec.rs",
            symbols: &snapshot[0].symbols,
            is_fallback: false,
        }];
        let ann = annotate_results(&requests, &snapshot, &cfg(), 100_000, &root).unwrap();
        let text = note(&ann, "rec.rs", 1);
        // The only `recurse(` call is on its own definition line range → excluded → caveat.
        assert!(
            text.contains("no direct caller observed"),
            "self-recursion excluded from callers: {text}"
        );
    }

    #[test]
    fn test_p2_dedup_full_block_before_back_reference_in_render_order() {
        // Three same-named (< omit-threshold, so the list renders) `tick` fns sharing one caller
        // `driver`. The FIRST emitted in render order must carry the full caller block; the next
        // two collapse to "same as `tick` above". A back-reference must never appear before its
        // original — the live A/B dangling defect.
        let ann = repeated_caller_annotations();
        // Emit in line order 1,2,3 (the renderer's outermost-first order).
        let rendered = render_in_order(&ann, "t.rs", &[1, 2, 3]);
        assert!(
            rendered[0].contains("driver (t.rs:5)") && !rendered[0].contains("same as"),
            "first emitted carries the full caller block: {:?}",
            rendered[0]
        );
        assert!(
            rendered[1].contains("same as `tick` above")
                && rendered[2].contains("same as `tick` above"),
            "later same-named symbols collapse to a back-reference: {rendered:?}"
        );
        // Integrity: no "same as above" is emitted before the full block (defect 1).
        let first_back_ref = rendered.iter().position(|t| t.contains("same as"));
        let first_full = rendered
            .iter()
            .position(|t| t.contains("driver (t.rs:5)") && !t.contains("same as"));
        assert!(
            first_full.is_some() && first_full < first_back_ref,
            "the original full block precedes every back-reference: {rendered:?}"
        );
    }

    #[test]
    fn test_p2_dedup_promotes_full_block_when_first_symbol_is_skipped() {
        // The renderer suppresses some symbols (summary containers, cap overflow). When the
        // FIRST same-named symbol in line order is skipped, the next EMITTED one must render the
        // full block — never a dangling back-reference (defects 1 & 3). Emulated by simply not
        // emitting the L1 symbol: render only L2 then L3.
        let ann = repeated_caller_annotations();
        // L1 is "skipped" by the renderer (e.g. a summary container) → emit only L2, L3.
        let rendered = render_in_order(&ann, "t.rs", &[2, 3]);
        assert!(
            rendered[0].contains("driver (t.rs:5)") && !rendered[0].contains("same as"),
            "first EMITTED symbol (L2) carries the full block, not a dangling back-ref: {:?}",
            rendered[0]
        );
        // And the common-name label is restored on that promoted full block (defect 3): with 3
        // defs (≥ common_name_threshold 2) the label must carry the def count.
        assert!(
            rendered[0].contains("has 3 definitions"),
            "common-name label present on the promoted full block: {:?}",
            rendered[0]
        );
        assert!(
            rendered[1].contains("same as `tick` above"),
            "the later one back-references the now-emitted original: {rendered:?}"
        );
    }

    #[test]
    fn test_p3_omit_line_renders_in_render_order() {
        // A name with ≥ caller_omit_def_threshold (5) defs: every symbol's caller block is the
        // omission note. The FIRST emitted must show the full omit line (defect 2); the rest
        // back-reference it (they are byte-identical). Even if the renderer skips the first
        // line-order symbol, the omit line must still appear on the first EMITTED one.
        let body = (0..6).map(|_| "pub fn poll() {}\n").collect::<String>();
        let (_dir, root) = crate::callers::fixtures::write_repo(&[("p.rs", &body)]);
        let symbols: Vec<_> = (0..6)
            .map(|i| sym("poll", "fn", i + 1, i + 1, None))
            .collect();
        let snapshot = vec![file("p.rs", symbols)];
        let requests = vec![AnnotationRequest {
            file_path: "p.rs",
            symbols: &snapshot[0].symbols,
            is_fallback: false,
        }];
        let ann = annotate_results(&requests, &snapshot, &cfg(), 100_000, &root).unwrap();
        // Skip the L1 symbol (renderer suppressed it); first emitted is L2.
        let rendered = render_in_order(&ann, "p.rs", &[2, 3, 4]);
        assert!(
            rendered[0].contains("callers omitted: `poll` has 6 definitions"),
            "P3 omit line on the first emitted symbol even when L1 is skipped: {:?}",
            rendered[0]
        );
        assert!(
            rendered[0].contains("use grep \"poll(\""),
            "omit line keeps the grep pointer form: {:?}",
            rendered[0]
        );
        assert!(
            rendered[1].contains("same as `poll` above"),
            "subsequent omit blocks (byte-identical) collapse to a back-reference: {rendered:?}"
        );
    }

    #[test]
    fn unconfirmed_callers_are_listed_up_to_the_cap_then_counted_with_an_escaped_grep() {
        // One indexed `$emit`; calls on untyped parameters leave the receiver unresolved.
        for count in [UNRESOLVED_CALLER_LIST_CAP, UNRESOLVED_CALLER_LIST_CAP + 1] {
            let mut source = String::from("class Bus {\n  $emit(name: string) {}\n}\n");
            for i in 0..count {
                source.push_str(&format!(
                    "function send{i}(bus: any) {{ bus.$emit('x'); }}\n"
                ));
            }
            let (_dir, root) = crate::callers::fixtures::write_repo(&[("bus.ts", &source)]);
            let snapshot = vec![parsed_file(&root, "bus.ts")];
            let requests = [AnnotationRequest {
                file_path: "bus.ts",
                symbols: &snapshot[0].symbols,
                is_fallback: false,
            }];
            let ann = annotate_results(&requests, &snapshot, &cfg(), 100_000, &root).unwrap();
            let text = note(&ann, "bus.ts", 2);
            let listed = (0..count)
                .filter(|i| text.contains(&format!("send{i} (bus.ts:")))
                .count();
            if count <= UNRESOLVED_CALLER_LIST_CAP {
                assert!(text.contains("unconfirmed callers"), "{text}");
                assert_eq!(listed, count, "{text}");
            } else {
                assert!(!text.contains("unconfirmed callers"), "{text}");
                assert_eq!(listed, 0, "{text}");
                assert!(
                    text.contains(&format!(
                        "{count} name-matching call site(s) not attributed to this declaration; grep \"\\$emit\\(\" lists them"
                    )),
                    "{text}"
                );
            }
        }
    }

    #[test]
    fn wave1_to_3_c2_proof_tier_and_p1_python_callbacks_and_class_calls() {
        // C2: external-import initializer (`from flask import Flask; app = Flask(__name__)`)
        // rules out `@app.route("/health")` against `Router.route`; fixed arity rules out
        // `config.get("port", 8080)` against `Cache.get(self, key)`, while `cache.get("k")`
        // stays in `unconfirmed callers`.
        let (_dir, root) = crate::callers::fixtures::write_repo(&[
            (
                "router.py",
                "class Router:\n    def route(self, path):\n        pass\nclass Cache:\n    def get(self, key):\n        return key\n",
            ),
            (
                "app.py",
                concat!(
                    "from flask import Flask\n",
                    "app = Flask(__name__)\n",
                    "@app.route(\"/health\")\n",
                    "def health():\n",
                    "    pass\n",
                    "def read_cfg(config, cache):\n",
                    "    a = config.get(\"port\", 8080)\n",
                    "    b = cache.get(\"k\")\n",
                    "    return a, b\n",
                ),
            ),
            (
                "callbacks.py",
                concat!(
                    "def handle_req():\n",
                    "    return 1\n",
                    "class Service:\n",
                    "    def __new__(cls, x):\n",
                    "        return super().__new__(cls)\n",
                    "    def __init__(self, x):\n",
                    "        self.x = x\n",
                ),
            ),
            (
                "wire.py",
                concat!(
                    "from callbacks import handle_req, Service\n",
                    "hooks = {}\n",
                    "def register():\n",
                    "    hooks[\"on_req\"] = handle_req\n",
                    "    return Service(42)\n",
                ),
            ),
        ]);
        let parse_all = |path: &str| {
            use crate::parser::CodeExtractor;
            let src = std::fs::read_to_string(root.join(path)).unwrap();
            std::sync::Arc::new(
                crate::parser::TreeSitterExtractor::new()
                    .extract(&src, path)
                    .unwrap(),
            )
        };
        let snapshot = vec![
            parse_all("router.py"),
            parse_all("app.py"),
            parse_all("callbacks.py"),
            parse_all("wire.py"),
        ];
        let requests = [
            AnnotationRequest {
                file_path: "router.py",
                symbols: &snapshot[0].symbols,
                is_fallback: false,
            },
            AnnotationRequest {
                file_path: "callbacks.py",
                symbols: &snapshot[2].symbols,
                is_fallback: false,
            },
        ];
        let ann = annotate_results(&requests, &snapshot, &cfg(), 100_000, &root).unwrap();

        // C2 check 1: Router.route must NOT list app.py:3 in unconfirmed callers.
        let route_text = note(&ann, "router.py", 2);
        assert!(
            !route_text.contains("unconfirmed callers") && !route_text.contains("app.py:3"),
            "C2 external Flask initializer must rule out @app.route: {route_text}"
        );
        // C2 check 2: Cache.get(self, key) must rule out 2-arg `config.get("port", 8080)` (line 7)
        // while keeping 1-arg `cache.get("k")` (line 8) in unconfirmed callers.
        let get_text = note(&ann, "router.py", 5);
        assert!(
            get_text.contains("unconfirmed callers")
                && get_text.contains("app.py:8")
                && !get_text.contains("app.py:7"),
            "C2 arity must rule out 2-arg config.get while keeping 1-arg cache.get: {get_text}"
        );

        // P1 check 1: callback `handle_req` surfaces in `render_live_relations` (`read`).
        let cb_live = ann
            .render_live_relations("callbacks.py", 1, None)
            .expect("P1 callback should have live relations");
        assert!(
            cb_live.contains("function value referenced at") && cb_live.contains("wire.py:4"),
            "P1 callback non-call ref should surface in read: {cb_live}"
        );
        // P1 check 2: `Service(42)` surfaces as `class name called at` on `class Service` (line 3)
        // and NEVER as a caller of `__init__` (line 6).
        let cls_live = ann
            .render_live_relations("callbacks.py", 3, None)
            .unwrap_or_else(|| {
                panic!(
                    "P1 Python class should have class-call relations; syms={:#?}; wire_imports={:#?}; ann_keys={:#?}",
                    snapshot[2].symbols,
                    snapshot[3].navigation.as_ref().map(|n| &n.imports),
                    ann.annotations.keys().collect::<Vec<_>>()
                )
            });
        assert!(
            cls_live.contains("class name called at") && cls_live.contains("wire.py:5"),
            "P1 class instantiation label expected: {cls_live}"
        );
        let init_live = ann
            .render_live_relations("callbacks.py", 6, None)
            .unwrap_or_default();
        assert!(
            !init_live.contains("wire.py:5"),
            "P1 negative: Service(42) must never be attributed to __init__: {init_live}"
        );
    }
}
