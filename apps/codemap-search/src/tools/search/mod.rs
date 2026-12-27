//! The `search` tool body: BM25 lookup over the committed index snapshot, hybrid
//! detail/tail rendering, and depth-1 caller/callee annotation. Orchestration only — the
//! snippet/tier/anchoring helpers live in [`render`].
//!
//! The dispatch arm (`crate::mcp`) calls `EngineSupervisor::ensure_alive`/`trigger_refresh`
//! before delegating here; this body only reads the committed snapshot through `ctx.engine`,
//! so it never needs `&mut` access to the engine.

mod arguments;
mod compact;
mod display;
mod grouped;
pub mod jev;
mod monorepo;
pub mod render;

pub(crate) use arguments::validate as validate_arguments;

use crate::tools::ToolContext;
use std::collections::BTreeSet;

const SEARCH_CAP_FOOTER: &str = "\n_Partial search output: reached the configured output byte limit. Continue by narrowing the query or reading the listed file ranges with `read`._\n";
// Small overall budgets retain their existing behavior. Larger multi-file searches
// share detail space so a single long source line cannot consume all later results.
const MIN_FILE_OUTPUT_BUDGET_BYTES: usize = 32 * 1024;
/// Under a client delivery limit, search bodies keep to this fraction of one call's budget.
const SEARCH_PAGE_BODY_SHARE: usize = 3;
/// A ranked page longer than this is resent with every later request of the agent, so it is
/// delivered as one compact entry per listed file instead. Smaller pages, such as a precise
/// query with a few files, keep their bodies and stay byte-identical.
const COMPACT_OUTPUT_THRESHOLD_BYTES: usize = 32 * 1024;

fn search_cap_footer(byte_cap: usize) -> &'static str {
    if byte_cap < 512 {
        "\n[Partial search output: byte cap; narrow query/read.]\n"
    } else {
        SEARCH_CAP_FOOTER
    }
}

pub(crate) const DEFAULT_SEARCH_LIMIT: usize = 100;

fn truncate_to_char_boundary(text: &mut String, max_len: usize) {
    if text.len() <= max_len {
        return;
    }
    let mut end = max_len;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    text.truncate(end);
}

fn has_open_markdown_fence(text: &str) -> bool {
    text.lines().filter(|line| line.trim() == "```").count() % 2 == 1
}

fn finish_search_output(mut text: String, byte_cap: usize, is_partial: bool) -> (String, usize) {
    if !is_partial && text.len() <= byte_cap {
        let retained_bytes = text.len();
        return (text, retained_bytes);
    }
    if byte_cap == 0 {
        return (String::new(), 0);
    }
    if search_cap_footer(byte_cap).len() >= byte_cap {
        let mut footer = search_cap_footer(byte_cap).to_string();
        truncate_to_char_boundary(&mut footer, byte_cap);
        return (footer, 0);
    }

    let mut fence_close = "";
    loop {
        let reserve = search_cap_footer(byte_cap).len() + fence_close.len();
        let allowed = byte_cap.saturating_sub(reserve);
        truncate_to_char_boundary(&mut text, allowed);
        let next_fence_close = if has_open_markdown_fence(&text) {
            "\n```\n"
        } else {
            ""
        };
        if next_fence_close == fence_close {
            break;
        }
        fence_close = next_fence_close;
    }

    let retained_bytes = text.len();
    (
        format!("{text}{fence_close}{}", search_cap_footer(byte_cap)),
        retained_bytes,
    )
}

fn append_preserved_partial_note(text: &mut String, byte_cap: usize, note: &str) -> usize {
    if byte_cap <= search_cap_footer(byte_cap).len() {
        return text.len();
    }

    let mut note = note.to_string();
    let note_room = byte_cap - search_cap_footer(byte_cap).len();
    if note.len() >= note_room {
        text.clear();
        truncate_to_char_boundary(&mut note, note_room);
        text.push_str(&note);
        return 0;
    }

    let mut fence_close = "";
    loop {
        let reserve = search_cap_footer(byte_cap).len() + fence_close.len() + note.len();
        let allowed = byte_cap.saturating_sub(reserve);
        truncate_to_char_boundary(text, allowed);
        let next_fence_close = if has_open_markdown_fence(text) {
            "\n```\n"
        } else {
            ""
        };
        if next_fence_close == fence_close {
            break;
        }
        fence_close = next_fence_close;
    }

    let retained_bytes = text.len();
    text.push_str(fence_close);
    text.push_str(&note);
    retained_bytes
}

fn tail_omission_note(omitted_count: usize) -> String {
    format!("{omitted_count} files omitted; narrow the query.\n")
}

/// True when the query explicitly asks for tests, specs, or benchmarks.
fn query_requests_tests(query: &crate::parser::QueryTokens) -> bool {
    let is_test_term = |term: &str| {
        matches!(
            term,
            "test"
                | "tests"
                | "testing"
                | "spec"
                | "specs"
                | "bench"
                | "benches"
                | "benchmark"
                | "benchmarks"
                | "pytest"
                | "unittest"
        )
    };
    query.tokens().iter().any(|token| is_test_term(token))
        || query.raw_words().iter().any(|word| is_test_term(word))
}

fn is_phrase_match_in_excluded_test(
    phrase_match: &crate::index::PhraseMatch,
    filter: &crate::callers::test_code::TestCodeFilter,
    root: &std::path::Path,
    snapshot_files: &[std::sync::Arc<crate::parser::ExtractedFile>],
) -> bool {
    let rel_path = std::path::Path::new(&phrase_match.file_path)
        .strip_prefix(root)
        .ok()
        .and_then(std::path::Path::to_str)
        .unwrap_or(phrase_match.file_path.as_str());
    let filter_path = if std::path::Path::new(&phrase_match.file_path).is_absolute() {
        phrase_match.file_path.as_str()
    } else {
        rel_path
    };
    if filter.is_file_excluded(rel_path) {
        return true;
    }
    let (start_line, end_line) = match &phrase_match.anchor {
        crate::index::PhraseAnchor::Docstring {
            start_line,
            end_line,
            ..
        } => (*start_line, *end_line),
        crate::index::PhraseAnchor::Literal { line } => (*line, *line),
    };
    let probe = crate::parser::CodeRange {
        start_line,
        start_col: 1,
        end_line,
        end_col: 1,
    };
    if filter.is_excluded(filter_path, &probe) {
        return true;
    }
    snapshot_files
        .iter()
        .find(|file| file.file_path == phrase_match.file_path || file.file_path == rel_path)
        .is_some_and(|file| {
            file.symbols.iter().any(|symbol| {
                symbol.range.start_line <= start_line
                    && end_line <= symbol.range.end_line_inclusive()
                    && filter.is_excluded(filter_path, &symbol.range)
            })
        })
}

/// Files outside the ranked results that state a query phrase in one docstring or literal.
/// Rows use only tail rows and bytes the finished output left unused, so ranked evidence,
/// relations and source spans stay exactly as planned.
fn append_phrase_matches(
    text: &mut String,
    matches: &[crate::index::PhraseMatch],
    free_rows: usize,
    byte_cap: usize,
) {
    const HEADING: &str = "\n## Exact phrase matches outside the ranking\n";
    let mut rows = String::new();
    for phrase_match in matches.iter().take(free_rows) {
        let anchor = match &phrase_match.anchor {
            crate::index::PhraseAnchor::Docstring {
                symbol,
                start_line,
                end_line,
            } => format!("docstring of {symbol} [L{start_line}-{end_line}]"),
            crate::index::PhraseAnchor::Literal { line } => format!("string literal [L{line}]"),
        };
        let row = format!(
            "- {} ({} lines) — {anchor}\n",
            phrase_match.file_path, phrase_match.total_lines
        );
        if text.len() + HEADING.len() + rows.len() + row.len() > byte_cap {
            break;
        }
        rows.push_str(&row);
    }
    if !rows.is_empty() {
        text.push_str(HEADING);
        text.push_str(&rows);
    }
}

fn compact_symbol_names(symbols: &[crate::parser::ExtractedSymbol], limit: usize) -> String {
    let mut names: Vec<&str> = symbols.iter().map(|symbol| symbol.name.as_str()).collect();
    names.sort_unstable();
    names.dedup();
    let shown: Vec<&str> = names.iter().take(limit).copied().collect();
    let mut text = shown.join(", ");
    if names.len() > shown.len() {
        text.push_str(&format!(", +{} more", names.len() - shown.len()));
    }
    text
}

fn signal_symbol_label(signal: &crate::index::SearchRankingSignal) -> String {
    signal
        .symbol_owner
        .as_deref()
        .filter(|owner| !owner.is_empty())
        .map(|owner| format!("{owner}.{}", signal.symbol_name))
        .unwrap_or_else(|| signal.symbol_name.clone())
}

/// Compact `match_reason` label (Child 05 byte-flatten): a short enum-style phrase, not a verbose
/// sentence. When the file ranked in on a qualified-name string literal (`encoding::base64::decode`),
/// that literal is named verbatim — it is the discriminative reason this file matched, and surfacing
/// it stops a legacy dispatch table from being mislabeled by a weak module symbol.
fn match_reason(res: &crate::index::SearchResult, source: &render::RenderSource<'_>) -> String {
    if let Some(literal) = &res.qualified_literal_hit {
        let literal = source.matched_literal_value(literal, &res.matched_literals);
        return format!("matched literal: `{literal}`");
    }
    if let Some(signal) = &res.ranking_signal {
        let symbol_label = signal_symbol_label(signal);
        if signal.exact_boost_applied {
            if signal.owner_match_count > 0 {
                return format!("owner-exact `{symbol_label}`");
            }
            if signal.path_match_count > 0 {
                return format!("path-exact `{symbol_label}`");
            }
            return format!("exact `{symbol_label}`");
        }
        if signal.exact_name_hit {
            return format!("exact(unboosted) `{symbol_label}`");
        }
        if signal.owner_match_count > 0 {
            return format!(
                "owner `{symbol_label}` ({}/{})",
                signal.matched_token_count, signal.query_token_count
            );
        }
        return format!(
            "token {}/{} `{symbol_label}`",
            signal.matched_token_count, signal.query_token_count
        );
    }
    if !res.symbol_fallback {
        return format!("symbol: {}", compact_symbol_names(&res.matched_symbols, 3));
    }
    if !res.matched_literals.is_empty() {
        return format!("literal/path/docstring ({})", res.matched_literals.len());
    }
    "path/docstring".to_string()
}

/// The last `::`/`.`-separated segment of a qualified name (`encoding::base64::decode` → `decode`),
/// lowercased. The segment a dispatch/lookup literal shares with the symbol that implements it, so
/// the cross-path scan can match the legacy literal to its exec definition site.
fn qualified_name_leaf(qualified: &str) -> String {
    qualified
        .rsplit([':', '.'])
        .find(|seg| !seg.is_empty())
        .unwrap_or(qualified)
        .to_lowercase()
}

/// Cross-path presence of qualified names across the whole result set (Child 05 repair): for each
/// qualified literal that ranked in, how many distinct files reference it as a string literal
/// (legacy dispatch/lookup) vs define its leaf as a symbol (exec implementation). When both sides
/// are non-empty, the same qualified name is handled in more than one place — the path-aware signal
/// that replaces the old same-name-symbol-count noise, telling a weak model to check both routes.
struct CrossPathPresence {
    /// qualified literal → (count of files matching it as a literal, count defining its leaf as a symbol).
    counts: std::collections::HashMap<String, (usize, usize)>,
}

impl CrossPathPresence {
    fn build(results: &[crate::index::SearchResult]) -> Self {
        // Distinct qualified literals that ranked in anywhere.
        let qualified_literals: std::collections::HashSet<String> = results
            .iter()
            .filter_map(|res| res.qualified_literal_hit.clone())
            .collect();
        let mut counts = std::collections::HashMap::new();
        for literal in qualified_literals {
            let leaf = qualified_name_leaf(&literal);
            let mut literal_paths = std::collections::HashSet::new();
            let mut symbol_paths = std::collections::HashSet::new();
            for res in results {
                if res.qualified_literal_hit.as_deref() == Some(literal.as_str()) {
                    literal_paths.insert(res.file_path.as_str());
                }
                let defines_leaf = res.matched_symbols.iter().any(|sym| {
                    sym.name.to_lowercase() == leaf
                        || crate::parser::split_identifier(&sym.name)
                            .last()
                            .is_some_and(|seg| *seg == leaf)
                });
                if defines_leaf {
                    symbol_paths.insert(res.file_path.as_str());
                }
            }
            counts.insert(literal, (literal_paths.len(), symbol_paths.len()));
        }
        Self { counts }
    }

    /// The cross-path note for one result, if its qualified literal is handled in both a literal
    /// (dispatch) site and a symbol (implementation) site.
    fn note_for(
        &self,
        res: &crate::index::SearchResult,
        source: &render::RenderSource<'_>,
    ) -> Option<String> {
        let literal = res.qualified_literal_hit.as_ref()?;
        let (literal_count, symbol_count) = self.counts.get(literal).copied()?;
        if literal_count > 0 && symbol_count > 0 {
            let paths = literal_count + symbol_count;
            let literal = source.matched_literal_value(literal, &res.matched_literals);
            return Some(format!(
                "`{literal}` appears in {paths} paths ({symbol_count} implementation symbol(s) + {literal_count} dispatch literal(s)) — check both",
            ));
        }
        None
    }
}

fn ambiguity_note(
    res: &crate::index::SearchResult,
    cross_path: &CrossPathPresence,
    source: &render::RenderSource<'_>,
) -> Option<String> {
    // Path-aware cross-path signal first: when this file's qualified literal is also implemented
    // as a symbol elsewhere in the results, that multi-route fact beats the same-name count.
    if let Some(note) = cross_path.note_for(res, source) {
        return Some(note);
    }
    if let Some(signal) = &res.ranking_signal {
        if signal.same_name_candidate_count > 1 {
            return Some(format!(
                "{} same-name `{}` symbols in ranked candidates",
                signal.same_name_candidate_count, signal.symbol_name
            ));
        }
    }
    let mut counts = std::collections::BTreeMap::<&str, usize>::new();
    for symbol in &res.matched_symbols {
        *counts.entry(symbol.name.as_str()).or_default() += 1;
    }
    let ambiguous: Vec<String> = counts
        .into_iter()
        .filter(|(_, count)| *count > 1)
        .take(3)
        .map(|(name, count)| format!("{count} `{name}` symbols"))
        .collect();
    (!ambiguous.is_empty()).then(|| ambiguous.join(", "))
}

/// Compact read-suggestion (Child 05 byte-flatten): a short `read <path>:<offset> (<limit> lines)`
/// form instead of the full JSON argument object. Shortened, not removed — codex may still parse
/// the path:line hint to drive a targeted `read` (offset/limit are recoverable from the form).
fn format_read_suggestion(file_path: &str, offset: usize, limit: usize) -> String {
    format!("read {file_path}:{offset} ({limit} lines)")
}

/// The suggested read window as (offset, limit).
fn read_window(res: &crate::index::SearchResult) -> Option<(usize, usize)> {
    if !res.symbol_fallback {
        return res.matched_symbols.first().map(|symbol| {
            let limit = symbol
                .range
                .end_line
                .saturating_sub(symbol.range.start_line)
                .saturating_add(1);
            (symbol.range.start_line, limit.min(40))
        });
    }
    res.matched_literals
        .first()
        .map(|literal| (literal.line, 1))
}

fn read_suggestion(res: &crate::index::SearchResult) -> Option<String> {
    read_window(res).map(|(offset, limit)| format_read_suggestion(&res.file_path, offset, limit))
}

#[derive(Debug)]
struct AnchorMapEntry<'a> {
    label: String,
    line: usize,
    covered_tokens: BTreeSet<String>,
    literal: Option<&'a crate::parser::ExtractedLiteral>,
}

fn covered_query_tokens(text: &str, query: &crate::parser::QueryTokens) -> BTreeSet<String> {
    let evidence = crate::parser::QueryTokens::parse(text);
    query
        .tokens()
        .iter()
        .filter(|token| evidence.contains_token(token))
        .cloned()
        .collect()
}

/// Add a compact map when different parts of a query are supported by evidence more than
/// twenty lines apart in one file. This does not change ranking or the primary read range.
fn anchor_map(
    result: &crate::index::SearchResult,
    query: &crate::parser::QueryTokens,
    source: &render::RenderSource<'_>,
) -> Option<String> {
    if query.is_empty() {
        return None;
    }

    let mut anchors = Vec::new();
    for symbol in &result.matched_symbols {
        let mut evidence = symbol.name.clone();
        if let Some(owner) = &symbol.owner {
            evidence.push(' ');
            evidence.push_str(owner);
        }
        if let Some(docstring) = &symbol.docstring {
            evidence.push(' ');
            evidence.push_str(docstring);
        }
        let covered_tokens = covered_query_tokens(&evidence, query);
        if !covered_tokens.is_empty() {
            let label = symbol
                .owner
                .as_deref()
                .filter(|owner| !owner.is_empty())
                .map(|owner| format!("{owner}.{}", symbol.name))
                .unwrap_or_else(|| symbol.name.clone());
            anchors.push(AnchorMapEntry {
                label: format!("symbol `{label}`"),
                line: symbol.range.start_line,
                covered_tokens,
                literal: None,
            });
        }
    }
    for literal in &result.matched_literals {
        let covered_tokens = covered_query_tokens(&literal.text, query);
        if !covered_tokens.is_empty() {
            let escaped: String = literal.text.escape_debug().collect();
            let label = render::truncate_literal(&escaped, 48);
            anchors.push(AnchorMapEntry {
                label: format!("literal `{label}`"),
                line: literal.line,
                covered_tokens,
                literal: Some(literal),
            });
        }
    }

    anchors.sort_by(|left, right| {
        left.line
            .cmp(&right.line)
            .then(left.label.cmp(&right.label))
    });
    anchors.dedup_by(|left, right| left.line == right.line && left.label == right.label);
    if anchors.len() < 2 {
        return None;
    }

    let mut selected_indices = None;
    'pair: for left in 0..anchors.len() {
        for right in (left + 1)..anchors.len() {
            if anchors[right].line.saturating_sub(anchors[left].line) > 20
                && anchors[left].covered_tokens != anchors[right].covered_tokens
            {
                selected_indices = Some(vec![left, right]);
                break 'pair;
            }
        }
    }
    let mut selected_indices = selected_indices?;
    let mut selected_tokens = anchors[selected_indices[0]].covered_tokens.clone();
    selected_tokens.extend(anchors[selected_indices[1]].covered_tokens.iter().cloned());
    if let Some(third) = (0..anchors.len()).find(|index| {
        !selected_indices.contains(index)
            && anchors[*index]
                .covered_tokens
                .iter()
                .any(|token| !selected_tokens.contains(token))
    }) {
        selected_indices.push(third);
        selected_indices.sort_unstable_by_key(|index| anchors[*index].line);
    }
    let total_token_count = query.tokens().len();
    let entries = selected_indices
        .into_iter()
        .map(|index| {
            let anchor = &anchors[index];
            // Selection, ordering and coverage use original evidence; only the
            // displayed label is masked, before escaping and truncation.
            let label = anchor.literal.map_or_else(
                || anchor.label.clone(),
                |literal| {
                    let escaped: String = source.literal(literal).escape_debug().collect();
                    format!("literal `{}`", render::truncate_literal(&escaped, 48))
                },
            );
            format!(
                "{} @ L{} coverage {}/{}",
                label,
                anchor.line,
                anchor.covered_tokens.len(),
                total_token_count
            )
        })
        .collect::<Vec<_>>()
        .join("; ");
    Some(format!("- anchor map: {entries}\n"))
}

#[derive(Default)]
pub struct SearchOutput {
    pub text: String,
    /// Files with returned source/literal excerpts, excluding the ranked path-only tail.
    /// This metadata is not added to the MCP response envelope.
    pub source_files: Vec<crate::analyze::FileObservation>,
}

/// All budget decisions are complete before construction. Serialization must not refill
/// tail, candidate or relation space. File metadata retains annotation and deferred-read locations.
struct SelectedSearchOutput {
    primary: String,
    note_definition_offset: usize,
    files: Vec<grouped::FileOutput>,
    retained_primary_bytes: usize,
    relation_insertions: Vec<(usize, String)>,
    call_candidate_text: String,
}

impl SelectedSearchOutput {
    fn serialize(&self, fold_notes: bool) -> SearchOutput {
        let (text, source_ranges) = self.write_selected(fold_notes);
        let source_files = self
            .files
            .iter()
            .zip(source_ranges)
            .filter_map(|(file, ranges)| {
                let result_bytes: usize = ranges.iter().map(|range| range.len()).sum();
                (result_bytes > 0).then(|| crate::analyze::FileObservation {
                    path: file.path.clone(),
                    result_bytes: result_bytes as u64,
                })
            })
            .collect();
        SearchOutput { text, source_files }
    }

    /// Rebase selected source pieces with the writer's UTF-8 byte cursor, never by applying
    /// the old cutoff to the shorter output. Only complete, structured notes may be edited.
    fn write_selected(&self, fold_notes: bool) -> (String, Vec<Vec<std::ops::Range<usize>>>) {
        let rebase = |range: std::ops::Range<usize>| {
            let before_start: usize = self
                .relation_insertions
                .iter()
                .filter(|(offset, _)| *offset <= range.start)
                .map(|(_, text)| text.len())
                .sum();
            let before_end: usize = self
                .relation_insertions
                .iter()
                .filter(|(offset, _)| *offset < range.end)
                .map(|(_, text)| text.len())
                .sum();
            range.start + before_start..range.end + before_end
        };
        let limit = self.retained_primary_bytes.min(self.primary.len());
        let sources = self
            .files
            .iter()
            .map(|file| {
                file.selected_source_ranges(limit)
                    .into_iter()
                    .map(&rebase)
                    .collect::<Vec<_>>()
            })
            .collect::<Vec<_>>();
        let mut deferred = Vec::new();
        let mut headers = Vec::new();
        for (index, file) in self.files.iter().enumerate() {
            for mut note in file.selected_deferred_notes(limit, index) {
                note.range = rebase(note.range);
                deferred.push(note);
            }
            for mut header in file.selected_callee_headers(limit, index) {
                header.range = rebase(header.range);
                headers.push(header);
            }
        }
        let mut baseline = self.primary.clone();
        for (offset, relations) in &self.relation_insertions {
            baseline.insert_str(*offset, relations);
        }
        baseline.push_str(&self.call_candidate_text);
        let edits = if fold_notes {
            let allowances = self
                .files
                .iter()
                .map(|file| file.remaining_bytes())
                .collect::<Vec<_>>();
            display::plan_note_folding(
                &baseline,
                &deferred,
                &headers,
                &allowances,
                (self.note_definition_offset <= limit).then_some(self.note_definition_offset),
            )
        } else {
            Vec::new()
        };
        let mut text = String::with_capacity(baseline.len());
        let mut final_ranges = vec![Vec::new(); self.files.len()];
        let mut copy = |range: std::ops::Range<usize>, text: &mut String| {
            let cursor = text.len();
            for (file, ranges) in sources.iter().enumerate() {
                for source in ranges {
                    let start = source.start.max(range.start);
                    let end = source.end.min(range.end);
                    if start < end {
                        final_ranges[file]
                            .push(cursor + start - range.start..cursor + end - range.start);
                    }
                }
            }
            text.push_str(&baseline[range]);
        };
        let mut previous_end = 0;
        for edit in edits {
            copy(previous_end..edit.range.start, &mut text);
            text.push_str(&edit.text);
            previous_end = edit.range.end;
        }
        copy(previous_end..baseline.len(), &mut text);
        debug_assert!(text.len() <= baseline.len());
        (text, final_ranges)
    }
}

/// The parent directory of a workspace-relative path (`a/b/c.rs` → `a/b`), or `""` for a
/// top-level file. The diversity unit for the detail-head reorder.
fn parent_dir(file_path: &str) -> &str {
    file_path.rsplit_once('/').map_or("", |(dir, _)| dir)
}

/// Minimum score ratio (displacing candidate ÷ same-dir candidate) for the diversity reorder to
/// defer a same-dir candidate in favor of a different-dir one. Below this gap the same-dir file is
/// clearly stronger and keeps its slot, so a much weaker different-dir file never displaces a
/// genuinely top match (the plan's "yield only when the score gap is small" guard).
const DIVERSITY_MIN_SCORE_RATIO: f32 = 0.6;

/// Soft directory diversity for the detail head: stop one directory from monopolizing the top
/// `head_len` detail slots. Walks results in score order and greedily fills the head, but defers a
/// candidate once its parent directory already holds `per_dir_cap` head slots — pulling the next
/// different-directory candidate forward — UNLESS no diverse candidate remains OR the best
/// remaining diverse candidate is much weaker (its score is below `DIVERSITY_MIN_SCORE_RATIO`× this
/// candidate's score), in which case the stronger same-dir file keeps its slot. Deferred same-dir
/// candidates keep their relative order and are appended right after, so nothing is dropped and the
/// tail still sees them ranked. Score order is otherwise preserved; this only reorders, never
/// re-scores (Lever B path-diversity aid; conservative so a genuinely single-directory answer is
/// barely perturbed). Returns indices into `results` in the new order.
fn diversified_order(
    results: &[crate::index::SearchResult],
    head_len: usize,
    per_dir_cap: usize,
) -> Vec<usize> {
    if results.len() <= 1 || head_len == 0 {
        return (0..results.len()).collect();
    }
    let mut head: Vec<usize> = Vec::with_capacity(head_len);
    let mut deferred: Vec<usize> = Vec::new();
    let mut dir_counts: std::collections::HashMap<&str, usize> = std::collections::HashMap::new();
    for (index, res) in results.iter().enumerate() {
        if head.len() >= head_len {
            // Head is full; everything else keeps score order in the tail.
            deferred.push(index);
            continue;
        }
        let dir = parent_dir(&res.file_path);
        let dir_count = dir_counts.get(dir).copied().unwrap_or(0);
        // Remaining head capacity after this candidate would be placed.
        let head_room_left = head_len - head.len();
        // The strongest different-dir candidate still ahead (results are score-sorted, so the first
        // such one is the strongest). Defer only when it both exists in enough number to fill the
        // remaining room AND is not much weaker than this candidate — otherwise displacing the
        // stronger same-dir file would trade a real top match for a noticeably weaker one.
        let diverse_ahead: Vec<&crate::index::SearchResult> = results[index + 1..]
            .iter()
            .filter(|other| parent_dir(&other.file_path) != dir)
            .collect();
        let strongest_diverse_score = diverse_ahead.first().map(|other| other.score);
        let score_gap_small = match strongest_diverse_score {
            Some(diverse_score) if res.score > 0.0 => {
                diverse_score >= res.score * DIVERSITY_MIN_SCORE_RATIO
            }
            // A non-positive base score can't anchor a ratio; treat any diverse candidate as close.
            Some(_) => true,
            None => false,
        };
        if dir_count >= per_dir_cap && diverse_ahead.len() >= head_room_left && score_gap_small {
            deferred.push(index);
            continue;
        }
        head.push(index);
        *dir_counts.entry(dir).or_insert(0) += 1;
    }
    head.extend(deferred);
    head
}

/// Run the `search` tool and return the rendered detail/tail text. The MCP dispatch arm wraps
/// the returned string in the JSON-RPC `content` envelope.
pub fn run(ctx: &ToolContext) -> Result<String, (i64, String)> {
    run_with_metadata(ctx).map(|output| output.text)
}

pub fn run_with_metadata(ctx: &ToolContext) -> Result<SearchOutput, (i64, String)> {
    validate_arguments(ctx.arguments)?;
    if monorepo::should_use(ctx) {
        return monorepo::run_with_metadata(ctx);
    }
    run_inner_with_metadata(ctx, None, DEFAULT_SEARCH_LIMIT)
}

/// Jev mode #2 entry with the same argument validation and workspace-scope routing as
/// [`run_with_metadata`]. The filter result is `None` when an event-only or unclassified
/// branch produced the output, which bypasses Jev unchanged. Hosts that decide not to
/// evaluate (blank intent, missing credentials) call [`run_with_metadata`] instead: the
/// base output is byte-identical and nothing is reserved or appended for the filter.
pub(crate) async fn run_with_filter(
    ctx: &ToolContext<'_>,
    task: &crate::tools::task::RegisteredTask,
    evaluator: &dyn crate::jev::Evaluator,
    policy: &jev::FilterPolicy,
) -> Result<(SearchOutput, Option<jev::FilterResult>), (i64, String)> {
    validate_arguments(ctx.arguments)?;
    let workspace_scope = if monorepo::should_use(ctx) {
        monorepo::requested_workspace_scope(ctx)?
    } else {
        None
    };
    run_inner_with_filter(
        ctx,
        workspace_scope.as_deref(),
        DEFAULT_SEARCH_LIMIT,
        task,
        evaluator,
        policy,
    )
    .await
}

/// The bounded detail plan after retrieval: source blocks, identities and metadata,
/// with source output assembly deferred until after selection. The structured body filter (Jev mode #2)
/// runs between [`prepare_detail`] and [`finish_detail`]; with no filter the two halves
/// reproduce the previous single-pass output byte for byte.
pub(crate) struct DetailState {
    text: String,
    /// Rendered files with their per-file partial flag, in output order, not yet written.
    files: Vec<(grouped::FileOutput, bool)>,
    /// Caller sites already computed for the detail files; the compact layout lists them.
    caller_annotations: Option<crate::callers::DetailAnnotations>,
    query_tokens: crate::parser::QueryTokens,
    results: Vec<crate::index::SearchResult>,
    detail_indices: Vec<usize>,
    remaining_indices: Vec<usize>,
    output_was_capped: bool,
    detail_result_count: usize,
    rendered_detail_count: usize,
    byte_cap: usize,
    published_snapshot: std::sync::Arc<crate::index::PublishedIndexSnapshot>,
    workspace_scope: Option<String>,
    caller_context_enabled: bool,
    should_include_events: bool,
    should_filter_test_code: bool,
    is_warming: bool,
    is_dead: bool,
    has_refresh_error: bool,
    search_started: std::time::Instant,
    candidates_elapsed: std::time::Duration,
    phrase_matches: Vec<crate::index::PhraseMatch>,
}

pub(crate) enum Prepared {
    Done(SearchOutput),
    Detail(Box<DetailState>),
}

pub(crate) fn run_inner_with_metadata(
    ctx: &ToolContext,
    workspace_scope: Option<&str>,
    search_limit: usize,
) -> Result<SearchOutput, (i64, String)> {
    match prepare_detail(ctx, workspace_scope, search_limit, true)? {
        Prepared::Done(output) => Ok(output),
        Prepared::Detail(state) => Ok(finish_detail(*state, None, None).0),
    }
}

/// Jev mode #2: the same preparation with the same budget as the plain search, then
/// structured body filtering over the selected evidence, then the same finish (tail, caps,
/// source observations, relations) over the retained bodies. Nothing is reserved for the
/// filter's own text; a status line is written inline only in the room the omissions
/// freed. Any whole-call evaluation failure keeps the complete base output.
pub(crate) async fn run_inner_with_filter(
    ctx: &ToolContext<'_>,
    workspace_scope: Option<&str>,
    search_limit: usize,
    task: &crate::tools::task::RegisteredTask,
    evaluator: &dyn crate::jev::Evaluator,
    policy: &jev::FilterPolicy,
) -> Result<(SearchOutput, Option<jev::FilterResult>), (i64, String)> {
    let selection_started = tokio::time::Instant::now();
    let state = match prepare_detail(ctx, workspace_scope, search_limit, false)? {
        Prepared::Done(output) => return Ok((output, None)),
        Prepared::Detail(state) => state,
    };
    let files: Vec<&grouped::FileOutput> = state.files.iter().map(|(file, _)| file).collect();
    let mut input = jev::FilterInput::capture(task, &files);
    // Follow-up caller candidates come from the index and need a fresh snapshot.
    input.is_snapshot_fresh = !state.is_warming && !state.is_dead && !state.has_refresh_error;
    let planned_primary_bytes = state
        .files
        .last()
        .map_or(state.text.len(), |(file, is_partial)| {
            file.written_len(*is_partial)
        });
    tracing::info!(
        candidate_count = input.entities.len(),
        complete_bodies = input.evidence_summary().complete,
        eligible_bodies = input.judgeable().len(),
        "jev selection plan"
    );
    let mut result = jev::evaluate(&input, evaluator, policy).await;
    let outcome = jev::FilterOutcome::from_result(&input, &result);
    result.is_note_inline = outcome.inline_note.is_some();
    let should_add_candidates = result.status.is_applied()
        && state.caller_context_enabled
        && input.is_snapshot_fresh
        && !state.output_was_capped;
    let snapshot = std::sync::Arc::clone(&state.published_snapshot);
    let mut candidates = should_add_candidates
        .then(|| jev::call_candidates(&input, &result, &snapshot, workspace_scope))
        .flatten();
    if let Some(candidates) = &mut candidates {
        candidates
            .judge(&input, &mut result, &snapshot, evaluator, policy)
            .await;
    }
    let (output, rendered_omissions) = finish_detail(*state, Some(outcome), candidates.as_ref());
    result.rendered_omissions = rendered_omissions;
    result.timing.elapsed = selection_started.elapsed();
    tracing::info!(
        planned_primary_bytes,
        returned_text_bytes = output.text.len(),
        returned_source_bytes = output
            .source_files
            .iter()
            .map(|file| file.result_bytes)
            .sum::<u64>(),
        rendered_omissions,
        "jev selection output"
    );
    Ok((output, Some(result)))
}

/// Plan ranking, readiness notices, source blocks and metadata under the configured budget.
/// Large result bodies are assembled once, after any Jev selection. The budget is the
/// same whether or not a filter follows. `should_recall_phrases` also reads unranked phrase
/// matches for the tail rows the ranked results leave unused.
pub(crate) fn prepare_detail(
    ctx: &ToolContext,
    workspace_scope: Option<&str>,
    search_limit: usize,
    should_recall_phrases: bool,
) -> Result<Prepared, (i64, String)> {
    let search_started = std::time::Instant::now();
    let query = ctx
        .arguments
        .get("query")
        .and_then(|v| v.as_str())
        .ok_or_else(|| (-32602, "Missing query parameter".to_string()))?;

    let should_include_events = match super::get_arg(ctx.arguments, "include_events") {
        None => true,
        Some(serde_json::Value::Bool(value)) => *value,
        _ => {
            return Err((
                -32602,
                "Invalid 'include_events': expected a boolean.".into(),
            ))
        }
    };
    if let Some(value) = super::get_arg(ctx.arguments, "event_key") {
        let key = value
            .as_str()
            .filter(|key| !key.is_empty() && key.len() <= 256 && !key.contains(['\n', '\r', '\0']))
            .ok_or_else(|| {
                (
                    -32602,
                    "Invalid 'event_key': expected a non-empty exact string of at most 256 bytes."
                        .into(),
                )
            })?;
        if ctx.engine.is_warming() || ctx.engine.is_dead() || ctx.engine.last_error().is_some() {
            return Ok(Prepared::Done(SearchOutput {text:"[Event index unavailable or stale; retry after indexing, or use read/grep for live source.]".into(), ..SearchOutput::default()}));
        }
        let root = crate::workspace::root_dir().unwrap_or_default();
        let snapshot = ctx.engine.published_snapshot();
        let cap = crate::config::get().search_detail_byte_cap;
        return Ok(Prepared::Done(SearchOutput {
            text: snapshot.events().for_key(key, workspace_scope, cap, &root),
            ..SearchOutput::default()
        }));
    }

    // Caller/callee context (default on). Precedence: the per-call
    // parameter, when present, always wins (an explicit `false`
    // overrides the default); the repo-level config key only decides
    // the default when the parameter is omitted.
    let caller_context_enabled = ctx
        .arguments
        .get("caller_context")
        .and_then(|v| v.as_bool())
        .unwrap_or_else(|| crate::config::get().caller_context_default);
    let search_context = crate::index::SearchQueryContext {
        language_hint: ctx
            .arguments
            .get("language_hint")
            .and_then(|value| value.as_str())
            .map(ToString::to_string),
        extension_hint: ctx
            .arguments
            .get("extension_hint")
            .and_then(|value| value.as_str())
            .map(ToString::to_string),
    };

    // Capture readiness before reading the index and keep it for this response. If the
    // initial pass finishes after we read an empty snapshot, checking again while
    // rendering would lose the warm-up notice and incorrectly report a ready no-match.
    let is_warming = ctx.engine.is_warming();
    // Result-branch threshold: at or below it, return file details;
    // above it, return a codemap overview. Config-driven (Child 05),
    // default 5.
    let result_branch_threshold = crate::config::DEFAULT_RESULT_THRESHOLD;
    let tail_file_limit = crate::config::DEFAULT_SEARCH_OVERVIEW_FILE_LIMIT;
    let (mut results, mut phrase_matches, published_snapshot) = ctx
        .engine
        .search_with_phrase_recall_in_scope(
            query,
            search_limit,
            &search_context,
            workspace_scope,
            |results| {
                if should_recall_phrases {
                    tail_file_limit
                        .saturating_sub(results.len().saturating_sub(result_branch_threshold))
                } else {
                    0
                }
            },
        )
        .map_err(|e| (-32603, format!("Search error: {}", e)))?;
    let candidates_elapsed = search_started.elapsed();
    let query_tokens = crate::parser::QueryTokens::parse(query);
    let should_filter_test_code =
        !crate::config::get().should_include_test_code && !query_requests_tests(&query_tokens);
    if let Some(scope) = workspace_scope {
        results.retain(|result| monorepo::result_is_under_scope(result, scope));
        results.truncate(DEFAULT_SEARCH_LIMIT);
        phrase_matches
            .retain(|phrase_match| monorepo::path_is_under_scope(&phrase_match.file_path, scope));
    }
    if should_filter_test_code && !phrase_matches.is_empty() {
        let root = crate::workspace::root_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));
        let filter = crate::callers::test_code::TestCodeFilter::from_config(&root);
        let snapshot_files = published_snapshot.codemap();
        phrase_matches.retain(|phrase_match| {
            !is_phrase_match_in_excluded_test(phrase_match, &filter, &root, &snapshot_files)
        });
    }

    let mut text = String::new();
    // While the initial background index builds, results can be empty or
    // partial — say so, and point at the always-live tools meanwhile.
    if ctx.engine.is_dead() {
        text.push_str(
            "_Background indexer stopped — search results are frozen at the last index and may be stale; restart the server to recover. read/find/grep stay live._\n\n",
        );
    } else if is_warming {
        text.push_str(
            "_Index is warming up (initial background indexing) — results may be empty or partial; retry shortly, or use grep/find for live results._\n\n",
        );
    } else if let Some(err) = ctx.engine.last_error() {
        let err = crate::redact::source(&err);
        text.push_str(&format!(
            "_Last background index refresh failed: {err} — results may be stale._\n\n"
        ));
    }
    if let Some(scope) = workspace_scope {
        text.push_str(&format!(
            "_Workspace scope: `{scope}`. Pass `workspace_scope: \"all\"` for repo-wide search._\n\n"
        ));
    }
    if results.is_empty() {
        // A query can be an interior secret fragment with no independently
        // detectable prefix. Without source evidence, do not echo it into MCP output.
        let query_label = if crate::redact::is_enabled() {
            String::new()
        } else {
            format!(" for `{query}`")
        };
        if let Some(scope) = workspace_scope {
            text.push_str(&format!(
                "No indexed matches{query_label} inside workspace scope `{scope}`."
            ));
        } else {
            text.push_str(&format!("No indexed matches{query_label}."));
        }
        // Only when the index is ready: a warming/dead index already carries its own
        // retry guidance above, and an empty result there says nothing about the code.
        // The `workspace_scope: "all"` widening hint is already emitted above for
        // scoped searches, so don't repeat it here.
        if !ctx.engine.is_dead() && !is_warming {
            text.push_str(
                " Next: confirm with a scoped `grep` for the exact text (only supported source files are indexed, so unindexed files never appear here), or reword the query with different terms.",
            );
        }
        return Ok(Prepared::Done(SearchOutput {
            text,
            ..SearchOutput::default()
        }));
    }
    // Cross-path presence over the FULL result set (Child 05 repair, computed once): which
    // qualified names appear both as a dispatch/lookup literal and as an implementing symbol, so
    // the per-file ambiguity note can flag multi-route names path-aware.
    let cross_path = CrossPathPresence::build(&results);

    // Hybrid rendering: the top-ranked files (BM25 order) always get the
    // full detail view — snippets plus call context — and every match
    // beyond the threshold is appended as a compact, ranked one-line
    // list. A broad multi-word query thus still answers with usable
    // detail for its strongest hits instead of a wall of file headers
    // that forces a follow-up grep (the dominant agent-observed failure
    // mode of the old overview-only branch).
    //
    // Soft directory diversity: reorder so a single directory cluster can't monopolize the detail
    // head (Lever B). Conservative — score order is otherwise preserved and deferred same-dir files
    // fall straight into the tail, so nothing is dropped.
    const DETAIL_DIR_CAP: usize = 3;
    let order = diversified_order(&results, result_branch_threshold, DETAIL_DIR_CAP);
    let detail_len = order.len().min(result_branch_threshold);
    let detail_indices: Vec<usize> = order[..detail_len].to_vec();
    let detail_results: Vec<&crate::index::SearchResult> = detail_indices
        .iter()
        .map(|index| &results[*index])
        .collect();
    let remaining_indices: Vec<usize> = order[detail_len..].to_vec();
    let mut output_was_capped = false;
    let mut grouped_files: Vec<(grouped::FileOutput, bool)> = Vec::new();
    text.push_str("# codemap-search\n");
    // Files are planned now and assembled in `finish_detail`; this mirrors what `text.len()`
    // would be after each write so budgets are identical to the former single pass.
    let mut projected_len = text.len();
    let detail_result_count;
    let rendered_detail_count;
    let detail_caller_annotations;
    {
        // Detail view: enclosing code scopes for the pinpointed files,
        // bounded by config caps so a few large or fallback-matched files
        // can't dump the whole tree into the agent's context.
        let cfg = crate::config::get();
        let snippet_max_lines = crate::config::DEFAULT_SEARCH_DETAIL_SNIPPET_MAX_LINES;
        let symbol_limit = crate::config::DEFAULT_SEARCH_DETAIL_SYMBOL_LIMIT;
        let byte_cap = cfg.search_detail_byte_cap;
        let literal_max_len = crate::config::DEFAULT_SEARCH_LITERAL_MAX_LEN;
        let literal_limit = crate::config::DEFAULT_SEARCH_LITERAL_LIMIT;

        // Caller/callee context (default on): one workspace scan across
        // every matched `fn` in the detail view, attributed off the codemap
        // snapshot + the Phase-A owner field. Any failure → `None` → the
        // detail view renders exactly as today (failure isolation). The
        // annotation byte budget is what is still free under `byte_cap`
        // at this point (snippets keep priority, two-counter inside).
        let callers_started = std::time::Instant::now();
        let caller_annotations = if caller_context_enabled {
            let snapshot = published_snapshot.codemap();
            let requests: Vec<crate::callers::AnnotationRequest<'_>> = detail_results
                .iter()
                .map(|res| crate::callers::AnnotationRequest {
                    file_path: &res.file_path,
                    symbols: &res.matched_symbols,
                    is_fallback: res.symbol_fallback,
                })
                .collect();
            let caller_cfg = crate::callers::CallerConfig::runtime(cfg.max_file_size);
            let runtime_state = crate::callers::AnnotationRuntimeState {
                is_warming,
                has_refresh_error: ctx.engine.last_error().is_some(),
                is_dead_or_stale: ctx.engine.is_dead() || ctx.engine.last_error().is_some(),
            };
            let available = byte_cap.saturating_sub(text.len());
            let root =
                crate::workspace::root_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));
            crate::callers::annotate_results_with_state(
                &requests,
                &snapshot,
                &caller_cfg,
                available,
                &root,
                runtime_state,
                Some(published_snapshot.implementations()),
                Some(published_snapshot.call_lookup()),
            )
        } else {
            None
        };
        tracing::debug!(
            elapsed_ms = callers_started.elapsed().as_secs_f64() * 1000.0,
            enabled = caller_context_enabled,
            "search caller annotation timing"
        );

        // Shared query model (P1, 2-tier anchoring). Tier-1 uses whole query
        // words for exact NAME equality; Tier-2 uses the same sub-token set
        // ranking consumes, so rendering and ranking interpret punctuation
        // and identifier boundaries identically.
        let anchor_maps_enabled = !(query.split_whitespace().count() == 1
            && results.iter().any(|result| {
                result
                    .ranking_signal
                    .as_ref()
                    .is_some_and(|signal| signal.exact_name_hit)
            }));

        detail_result_count = detail_results.len();
        let file_output_budget_bytes = byte_cap
            .div_ceil(detail_result_count.max(1))
            .max(MIN_FILE_OUTPUT_BUDGET_BYTES)
            .min(byte_cap);
        let mut detail_files_rendered = 0usize;
        let mut budget_hit = false;
        // Cross-file caller-block dedup (Child 05 / over-match repair): owned ACROSS the whole
        // detail loop, not per file, so a repeated caller list spanning file boundaries collapses
        // to a "same as `name` above" back-reference instead of re-printing. Threaded into every
        // file's `plan_anchored_symbols` call.
        let mut caller_block_dedup = crate::callers::CallerBlockDedup::new();
        for &res in &detail_results {
            let source = render::RenderSource::new(&res.file_path);
            if projected_len >= byte_cap {
                budget_hit = true;
                break;
            }
            detail_files_rendered += 1;
            let file_byte_cap = projected_len
                .saturating_add(file_output_budget_bytes)
                .min(byte_cap);
            let is_file_budget_limited = file_byte_cap < byte_cap;
            let mut has_hit_file_budget = false;
            let snapshot_files = published_snapshot.codemap();
            let mut file_output = grouped::FileOutput::new(
                &res.file_path,
                detail_files_rendered,
                snapshot_files
                    .iter()
                    .find(|file| file.file_path == res.file_path)
                    .map(|file| &**file),
                projected_len,
                file_byte_cap,
            );
            if !file_output.can_fit(0) {
                budget_hit = true;
                break;
            }
            {
                let text = &mut file_output;
                // Hints, compressed (Child 05 byte-flatten): match_reason and the cross-path/ambiguity
                // note share one line; the read suggestion is its own short line.
                let mut hint_line = format!("- match: {}", match_reason(res, &source));
                if let Some(ambiguity) = ambiguity_note(res, &cross_path, &source) {
                    hint_line.push_str(&format!("; {ambiguity}"));
                }
                let mut hints = format!("{hint_line}\n");
                // The compact entry keeps the same hint with a pathless read range; the
                // file heading already names the path.
                let mut compact_hint = hint_line.clone();
                let compact_window =
                    read_window(res).map(|(offset, limit)| (offset, offset + limit - 1));
                if let Some((start, end)) = compact_window {
                    compact_hint.push_str(&format!("; read L{start}-{end}"));
                }
                compact_hint.push('\n');
                if let Some(info) = published_snapshot
                    .codemap()
                    .iter()
                    .find(|file| file.file_path == res.file_path)
                    .and_then(|file| file.navigation.as_ref()?.macro_expansion.as_ref())
                {
                    hints.push_str(&format!("- {}\n", info.notice));
                    compact_hint.push_str(&format!("- {}\n", info.notice));
                }
                text.set_compact_hint(compact_hint, compact_window);
                if let Some(suggestion) = read_suggestion(res) {
                    hints.push_str(&format!("- {suggestion}\n"));
                }
                if text.can_fit(hints.len() + 128) {
                    text.push_str(&hints);
                }
                if anchor_maps_enabled {
                    if let Some(anchor_map) = anchor_map(res, &query_tokens, &source) {
                        if text.can_fit(anchor_map.len() + 128) {
                            text.push_str(&anchor_map);
                        }
                    }
                }

                if res.symbol_fallback {
                    // Matched via docstring/path, not a symbol name — render
                    // symbol names + ranges ONLY (no snippets) for the bulk so
                    // we never `cat` the file. Still count-capped.
                    //
                    // P1 §6 exception: even in this list-only fallback, if some
                    // of the file's symbols DO match the query, render the
                    // matching ones in detail first — the agent ranked this file
                    // in and a matching symbol here is the likely target — then
                    // the count-capped name list for the rest. P1 §4 priority:
                    // Tier-1 (exact-name) symbols are taken FIRST, then Tier-2
                    // (sub-token/owner) symbols fill the remaining slots, so an
                    // exactly-named symbol is never crowded out of the cap by a
                    // loose token match — Tier-1 → Tier-2 only, never a
                    // non-matching filler.
                    //
                    // P2-loop-2 C1/C3 unification: the selected matching symbols
                    // go through the SAME shared anchoring/render path as the
                    // name-matched branch — full snippets only for promoted
                    // anchors (`search_anchor_snippet_limit`, Tier-1 first), a
                    // 2-line summary for a container enclosing an anchor member
                    // (e.g. `Signal` around its `send`), and a ≤3-line signature
                    // for over-cap / Tier-2 demotions — instead of the prior
                    // loop-1 "5 full snippets, no caps" rule that flooded a large
                    // fallback file. With zero matching symbols the render set is
                    // empty and the behavior is unchanged (P1 §5): pure
                    // path/docstring/literal hits do not regress.
                    const FALLBACK_SNIPPET_CAP: usize = 5;
                    let mut matched_in_fallback: Vec<&crate::parser::ExtractedSymbol> = res
                        .matched_symbols
                        .iter()
                        .filter(|s| render::symbol_is_tier1(s, &query_tokens))
                        .collect();
                    if matched_in_fallback.len() < FALLBACK_SNIPPET_CAP {
                        for sym in res.matched_symbols.iter().filter(|s| {
                            !render::symbol_is_tier1(s, &query_tokens)
                                && render::symbol_matches_query(s, &query_tokens)
                        }) {
                            if matched_in_fallback.len() >= FALLBACK_SNIPPET_CAP {
                                break;
                            }
                            matched_in_fallback.push(sym);
                        }
                    }
                    matched_in_fallback.truncate(FALLBACK_SNIPPET_CAP);
                    // Every symbol handed to the render path is "shown in detail"
                    // and must be excluded from the residual name list — even one
                    // the path deduped (a member fully inside an already-shown
                    // range) or dropped at the byte cap — so a matching symbol is
                    // never both rendered AND re-listed below.
                    let mut snippet_starts: std::collections::HashSet<usize> = matched_in_fallback
                        .iter()
                        .map(|s| s.range.start_line)
                        .collect();
                    let render_caps = render::AnchoredRenderCaps {
                        snippet_max_lines,
                        anchor_snippet_limit: crate::config::DEFAULT_SEARCH_ANCHOR_SNIPPET_LIMIT,
                        byte_cap: file_byte_cap,
                    };
                    let outcome = render::plan_anchored_symbols(
                        text,
                        &source,
                        matched_in_fallback,
                        &query_tokens,
                        &render_caps,
                        caller_annotations.as_ref(),
                        &mut caller_block_dedup,
                    );
                    snippet_starts.extend(outcome.emitted_starts);

                    if outcome.budget_hit {
                        has_hit_file_budget = true;
                    }
                    // Name list for the remaining symbols (those not already
                    // shown in detail), count-capped as before. Data keys are
                    // content, not declarations: listing every key of a JSON/YAML/TOML
                    // file repeats the file, so unmatched keys are only counted.
                    let mut listed = 0usize;
                    let mut unlisted_keys = 0usize;
                    for sym in res.matched_symbols.iter() {
                        if snippet_starts.contains(&sym.range.start_line) {
                            continue;
                        }
                        if sym.kind == "key" && !render::symbol_matches_query(sym, &query_tokens) {
                            unlisted_keys += 1;
                            continue;
                        }
                        if listed >= symbol_limit {
                            break;
                        }
                        if !text.start_symbol(sym, None) {
                            has_hit_file_budget = true;
                            break;
                        }
                        listed += 1;
                    }
                    if unlisted_keys > 0 {
                        text.push_str(&format!(
                            "- _{unlisted_keys} unmatched keys not listed; read the file for its content._\n"
                        ));
                    }
                    let remaining = res
                        .matched_symbols
                        .len()
                        .saturating_sub(snippet_starts.len() + listed + unlisted_keys);
                    if remaining > 0 {
                        text.push_str(&format!(
                            "- _… {remaining} more symbols not shown; use read to inspect._\n"
                        ));
                    }
                } else {
                    // Name-matched file: emit capped snippets via the shared
                    // anchoring/render path (P1 2-tier + P2-loop-2 C1/C3). The
                    // symbol cap is applied on the SELECTION order (strongest
                    // matches first — exact-name hits lead) BEFORE the function's
                    // internal range sort, so a promoted symbol deep in a large
                    // file is never cut in favor of earlier-but-weaker matches,
                    // and the function's promoted-anchor pick stays rank-ordered.
                    let skipped_for_cap = res.matched_symbols.len().saturating_sub(symbol_limit);
                    let symbols: Vec<&crate::parser::ExtractedSymbol> =
                        res.matched_symbols.iter().take(symbol_limit).collect();
                    let render_caps = render::AnchoredRenderCaps {
                        snippet_max_lines,
                        anchor_snippet_limit: crate::config::DEFAULT_SEARCH_ANCHOR_SNIPPET_LIMIT,
                        byte_cap: file_byte_cap,
                    };
                    let outcome = render::plan_anchored_symbols(
                        text,
                        &source,
                        symbols,
                        &query_tokens,
                        &render_caps,
                        caller_annotations.as_ref(),
                        &mut caller_block_dedup,
                    );

                    if outcome.budget_hit {
                        has_hit_file_budget = true;
                    }
                    if skipped_for_cap > 0 {
                        text.push_str(&format!(
                        "- _… {skipped_for_cap} more symbols not shown; use read to inspect._\n"
                    ));
                    }
                }

                // Literals: length-truncated and count-capped.
                for lit in res.matched_literals.iter().take(literal_limit) {
                    if !text.push_source(
                        &format!(
                            "- Literal: {:?} [L{}]\n",
                            render::truncate_literal(&source.literal(lit), literal_max_len),
                            lit.line
                        ),
                        Some("- Literal: ".len()),
                    ) {
                        has_hit_file_budget = true;
                        break;
                    }
                    text.literal_anchor(lit.line);
                }
                if res.matched_literals.len() > literal_limit {
                    text.push_source(
                        &format!(
                            "- _… {} more literals not shown._\n",
                            res.matched_literals.len() - literal_limit
                        ),
                        None,
                    );
                }
            }
            has_hit_file_budget |= file_output.budget_hit;
            let is_partial_file = has_hit_file_budget && is_file_budget_limited;
            projected_len = file_output.written_len(is_partial_file);
            grouped_files.push((file_output, is_partial_file));
            budget_hit = has_hit_file_budget && !is_file_budget_limited;
            if budget_hit {
                break;
            }
        }
        if budget_hit {
            output_was_capped = true;
        }
        rendered_detail_count = detail_files_rendered;
        detail_caller_annotations = caller_annotations;
    }
    Ok(Prepared::Detail(Box::new(DetailState {
        text,
        files: grouped_files,
        caller_annotations: detail_caller_annotations,
        query_tokens,
        results,
        detail_indices,
        remaining_indices,
        output_was_capped,
        detail_result_count,
        rendered_detail_count,
        byte_cap: crate::config::get().search_detail_byte_cap,
        published_snapshot,
        workspace_scope: workspace_scope.map(ToString::to_string),
        caller_context_enabled,
        should_include_events,
        should_filter_test_code,
        is_warming,
        is_dead: ctx.engine.is_dead(),
        has_refresh_error: ctx.engine.last_error().is_some(),
        search_started,
        candidates_elapsed,
        phrase_matches,
    })))
}

fn ranked_tail_row(res: &crate::index::SearchResult) -> String {
    // The matched qualified literal leads the tail note (#2): it is the discriminative
    // reason a legacy dispatch/lookup file ranked in, and surfacing it in BOTH the
    // non-fallback (symbol-notes) and the bare-path (fallback) sub-branches fixes the
    // `encoding [L20]` mislabel — the file reads as its dispatch table, not as a plain mod.
    let mut notes: Vec<String> = Vec::new();
    if let Some(literal) = &res.qualified_literal_hit {
        let source = render::RenderSource::new(&res.file_path);
        let literal = source.matched_literal_value(literal, &res.matched_literals);
        notes.push(format!("matched literal: `{literal}`"));
    }
    if !res.symbol_fallback {
        notes.extend(res.matched_symbols.iter().take(3).map(|sym| {
            format!(
                "{} [L{}-{}]",
                sym.name,
                sym.range.start_line,
                sym.range.end_line_inclusive()
            )
        }));
    }
    if notes.is_empty() {
        format!("- {} ({} lines)\n", res.file_path, res.total_lines)
    } else {
        format!(
            "- {} ({} lines) — {}\n",
            res.file_path,
            res.total_lines,
            notes.join(", ")
        )
    }
}

/// Ranked tail: one line per remaining match, strongest first, with up to 3 matched
/// symbols inline. The index's matched-symbol selection (exact-name/partial promotions
/// included, strongest first) is reused as-is; a fallback entry (path/docstring-only match)
/// shows a bare header instead of leaking unrelated symbols. Count-capped by
/// `search_overview_file_limit`; the caller applies the byte cap.
fn ranked_tail(remaining_results: &[&crate::index::SearchResult]) -> String {
    let tail_file_limit = crate::config::DEFAULT_SEARCH_OVERVIEW_FILE_LIMIT;
    let mut tail = format!(
        "\n## Other matches — {} more files, ranked by relevance\n",
        remaining_results.len()
    );
    let mut shown_tail = 0usize;
    for res in remaining_results.iter().take(tail_file_limit) {
        tail.push_str(&ranked_tail_row(res));
        shown_tail += 1;
    }
    if remaining_results.len() > shown_tail {
        if shown_tail == 0 {
            tail.push_str(&format!(
                "- _Showing tail files 0 of {}; {} files not shown. Continue by narrowing the query._\n",
                remaining_results.len(),
                remaining_results.len()
            ));
        } else {
            tail.push_str(&format!(
                "- _Showing tail files 1-{shown_tail} of {}; {} more files not shown. Continue by narrowing the query._\n",
                remaining_results.len(),
                remaining_results.len() - shown_tail
            ));
        }
    }
    tail
}

/// Row-by-row byte-bounded ranked tail for connection-capped clients (e.g. `antigravity-client`),
/// keeping as many top-ranked tail files as fit inside `byte_budget`. Returns `(text, is_complete)`.
fn ranked_tail_bounded(
    remaining_results: &[&crate::index::SearchResult],
    byte_budget: usize,
) -> (String, bool) {
    if remaining_results.is_empty() {
        return (String::new(), true);
    }
    let tail_file_limit = crate::config::DEFAULT_SEARCH_OVERVIEW_FILE_LIMIT;
    let total = remaining_results.len();
    let mut tail = format!("\n## Other matches — {total} more files, ranked by relevance\n");
    let footer_reserve = format!(
        "- _Showing tail files 1-{total} of {total}; {total} more files not shown. Continue by narrowing the query._\n"
    )
    .len();
    if tail.len() + footer_reserve > byte_budget {
        return (String::new(), false);
    }
    let mut shown_tail = 0usize;
    for res in remaining_results.iter().take(tail_file_limit) {
        let row = ranked_tail_row(res);
        let needed_footer = if shown_tail + 1 < total {
            footer_reserve
        } else {
            0
        };
        if tail.len() + row.len() + needed_footer > byte_budget {
            break;
        }
        tail.push_str(&row);
        shown_tail += 1;
    }
    if shown_tail == 0 {
        return (String::new(), false);
    }
    if total > shown_tail {
        tail.push_str(&format!(
            "- _Showing tail files 1-{shown_tail} of {total}; {} more files not shown. Continue by narrowing the query._\n",
            total - shown_tail
        ));
        (tail, false)
    } else {
        (tail, true)
    }
}

/// Single-call tight-budget search page for connection-capped clients: packs top compact detail
/// entries into the primary share, demotes remaining detail files to the front of the ranked
/// tail so no ranked file is dropped, renders `## Other matches` row-by-row, and appends
/// connected locations in whatever leftover bytes remain under `byte_cap`.
#[allow(clippy::too_many_arguments)]
fn build_tight_compact_page(
    compact_prefix: String,
    entries: Vec<compact::CompactEntry>,
    relations_by_file: &[Vec<String>],
    caller_annotations: Option<&crate::callers::DetailAnnotations>,
    results: &[crate::index::SearchResult],
    detail_indices: &[usize],
    remaining_results: &[&crate::index::SearchResult],
    call_candidate_text: &str,
    phrase_matches: &[crate::index::PhraseMatch],
    free_tail_rows: usize,
    is_stale: bool,
    byte_cap: usize,
) -> Option<SearchOutput> {
    let base_len = compact_prefix.len() + compact::LEGEND.len();
    if !entries.is_empty() && base_len + entries[0].text.len() > byte_cap {
        return None;
    }
    let has_more = !remaining_results.is_empty() || detail_indices.len() > entries.len();
    let all_entries_bytes: usize = entries.iter().map(|entry| entry.text.len()).sum();
    let need_tail_reserve = has_more || base_len + all_entries_bytes > byte_cap;
    let tail_reserve = if need_tail_reserve {
        (byte_cap * 40 / 100).min(3_800)
    } else {
        0
    };
    let detail_budget = byte_cap.saturating_sub(tail_reserve);
    let mut kept = 0usize;
    let mut used = base_len;
    for entry in &entries {
        let limit = if kept == 0 { byte_cap } else { detail_budget };
        if used + entry.text.len() > limit {
            break;
        }
        used += entry.text.len();
        kept += 1;
    }
    let kept_entries: Vec<compact::CompactEntry> = entries.into_iter().take(kept).collect();
    let mut page = compact::CompactPage::new(compact_prefix, kept_entries);

    let mut tail_results: Vec<&crate::index::SearchResult> = detail_indices
        .get(kept..)
        .into_iter()
        .flatten()
        .map(|index| &results[*index])
        .collect();
    tail_results.extend(remaining_results.iter().copied());

    let mut is_tail_complete = tail_results.is_empty();
    if !tail_results.is_empty() {
        let tail_budget = byte_cap.saturating_sub(page.text.len());
        let (tail, complete) = ranked_tail_bounded(&tail_results, tail_budget);
        if !tail.is_empty() {
            page.text.push_str(&tail);
            is_tail_complete = complete;
        } else {
            let note = tail_omission_note(tail_results.len());
            if page.text.len() + note.len() <= byte_cap {
                page.text.push_str(&note);
            }
        }
    }
    if !call_candidate_text.is_empty() && page.text.len() + call_candidate_text.len() <= byte_cap {
        page.text.push_str(call_candidate_text);
    }
    if is_tail_complete && !is_stale {
        append_phrase_matches(&mut page.text, phrase_matches, free_tail_rows, byte_cap);
    }
    let kept_relations = relations_by_file.get(..kept).unwrap_or(relations_by_file);
    Some(page.finish_bounded(kept_relations, caller_annotations, byte_cap))
}

/// Finalize files, ranked tail, truncation, candidates and relations before serialization.
/// Returns the output and the number of body blocks the retention mask actually replaced.
fn finish_detail(
    state: DetailState,
    filter: Option<jev::FilterOutcome>,
    call_candidates: Option<&jev::CallCandidates>,
) -> (SearchOutput, usize) {
    let DetailState {
        mut text,
        files,
        caller_annotations,
        query_tokens,
        results,
        detail_indices,
        remaining_indices,
        mut output_was_capped,
        detail_result_count,
        rendered_detail_count,
        byte_cap,
        published_snapshot,
        workspace_scope,
        caller_context_enabled,
        should_include_events,
        should_filter_test_code,
        is_warming,
        is_dead,
        has_refresh_error,
        search_started,
        candidates_elapsed,
        phrase_matches,
    } = state;
    let workspace_scope = workspace_scope.as_deref();
    // The title ends the prepared prefix, after any warming/stale/scope notices.
    let note_definition_offset = text.len();
    let remaining_results: Vec<&crate::index::SearchResult> = remaining_indices
        .iter()
        .map(|index| &results[*index])
        .collect();
    let mut retained_primary_bytes = usize::MAX;
    let byte_cap = display::delivery_byte_cap(byte_cap);
    let mut grouped_files = Vec::with_capacity(files.len());
    let mut rendered_omissions = 0;
    let mut omitted_bytes = 0;
    let mut display = display::DisplayContext::default();
    for (file_index, (mut file_output, is_partial_file)) in files.into_iter().enumerate() {
        if let Some(filter) = &filter {
            let before = file_output.written_len(is_partial_file);
            let omitted_symbols: Vec<_> = file_output
                .blocks()
                .iter()
                .enumerate()
                .filter(|(block_index, _)| {
                    filter.replacement_for(file_index, *block_index).is_some()
                })
                .filter_map(|(_, block)| block.symbol.clone())
                .collect();
            rendered_omissions += file_output
                .retain_blocks(|block_index, _| filter.replacement_for(file_index, block_index));
            file_output.drop_omitted_members(&omitted_symbols);
            file_output.drop_outline_if_all_omitted();
            omitted_bytes += before.saturating_sub(file_output.written_len(is_partial_file));
        }
        file_output.compact_display(&mut display);
        grouped_files.push((file_output, is_partial_file));
    }
    // Compact entries are planned from the selected bodies before any delivery deferral;
    // they are used only when the full page exceeds the compact threshold. The Jev path
    // keeps its existing layout.
    let compact_entries = (filter.is_none() && call_candidates.is_none()).then(|| {
        grouped_files
            .iter()
            .map(|(file, is_partial_file)| file.compact_entry(&query_tokens, *is_partial_file))
            .collect::<Vec<_>>()
    });
    // Reserve discovery/relationship space before allowing the client to clip the
    // middle of source. Candidate capture and Jev input used the original server cap.
    let reserved_bytes = (byte_cap / 8).min(12 * 1024);
    // An agent resends this page with every later request, so bodies beyond a third of one
    // call's delivery budget wait behind their read ranges; ranked headings stay.
    // Jev omissions shrink the page; the space they free is not refilled with deferred bodies.
    let primary_budget_bytes = byte_cap
        .saturating_sub(reserved_bytes)
        .min(byte_cap / SEARCH_PAGE_BODY_SHARE)
        .saturating_sub(omitted_bytes);
    let mut primary_bytes = text.len()
        + grouped_files
            .iter()
            .map(|(file, partial)| file.primary_bytes(*partial))
            .sum::<usize>();
    let primary_bytes_before_defer = primary_bytes;
    let is_tight_session_cap = crate::config::session_delivery_byte_cap().is_some();
    let mut deferred_bodies = 0;
    // Apply this additional guard only when the client explicitly tightens the server cap.
    // Connection-capped sessions with compact entries skip premature body deferral so narrow
    // hits <= byte_cap keep full bodies while broader hits transition cleanly to compact+tail.
    if byte_cap < crate::config::get().search_detail_byte_cap
        && (!is_tight_session_cap || compact_entries.is_none())
    {
        for (file_index, (file, _)) in grouped_files.iter_mut().enumerate().rev() {
            deferred_bodies +=
                file.defer_bodies(&mut primary_bytes, primary_budget_bytes, |block_index| {
                    filter
                        .as_ref()
                        .is_some_and(|filter| filter.is_delivery_protected(file_index, block_index))
                });
        }
        // Jev protection orders deferral; it does not lift the page budget.
        for (file, _) in grouped_files.iter_mut().rev() {
            deferred_bodies +=
                file.defer_bodies(&mut primary_bytes, primary_budget_bytes, |_| false);
        }
    }
    let compact_prefix = text.clone();
    let grouped_files = grouped_files
        .into_iter()
        .map(|(mut file, partial)| {
            file.write_primary(&mut text, partial);
            file
        })
        .collect::<Vec<_>>();
    let files_end = text.len();
    tracing::info!(
        delivery_byte_cap = byte_cap,
        deferred_bodies,
        "search delivery guard"
    );
    if let Some(note) = filter
        .as_ref()
        .and_then(|filter| filter.inline_note.as_deref())
    {
        // Only present when the omissions freed at least this much; it never displaces
        // base evidence.
        text.push_str(note);
    }
    // Detail files the planner could not fit; the tail is then not shown either.
    let is_planner_capped = output_was_capped;
    if output_was_capped {
        let omitted_detail_count = detail_result_count.saturating_sub(rendered_detail_count);
        if omitted_detail_count > 0 || !remaining_results.is_empty() {
            let note = tail_omission_note(omitted_detail_count + remaining_results.len());
            retained_primary_bytes = retained_primary_bytes
                .min(append_preserved_partial_note(&mut text, byte_cap, &note));
        }
    }

    // Ranked tail, byte-capped like the detail view.
    if !output_was_capped && !remaining_results.is_empty() {
        let tail = ranked_tail(&remaining_results);
        if text.len() + tail.len() <= byte_cap {
            text.push_str(&tail);
        } else {
            let note = tail_omission_note(remaining_results.len());
            retained_primary_bytes = retained_primary_bytes
                .min(append_preserved_partial_note(&mut text, byte_cap, &note));
            output_was_capped = true;
        }
    }

    let is_partial = output_was_capped || text.len() > byte_cap;
    let (mut text, retained_bytes) = finish_search_output(text, byte_cap, is_partial);
    retained_primary_bytes = retained_primary_bytes.min(retained_bytes);
    // Plan candidate text once before allocating relation space. Empty or ineligible
    // candidates must not reduce that space; nonempty candidates keep the existing reserve.
    let call_candidate_text = if let Some(candidates) = call_candidates {
        let start = text.len();
        jev::append_call_candidates(&mut text, candidates);
        text.split_off(start)
    } else {
        String::new()
    };
    // A clipped primary body no longer guarantees that all collected anchors
    // remain visible. It already carries the search-cap notice; skip relations.
    let relation_insertions = if !is_partial && !is_warming && !is_dead && !has_refresh_error {
        grouped::plan_relation_insertions(
            text.len(),
            &grouped_files,
            &published_snapshot,
            workspace_scope,
            grouped::RelationOptions {
                should_include_calls: caller_context_enabled,
                should_include_events,
                should_filter_test_code,
                byte_cap: if !call_candidate_text.is_empty() {
                    byte_cap.saturating_sub(4096)
                } else {
                    byte_cap
                },
            },
            &mut display,
        )
    } else {
        Vec::new()
    };
    // Tail rows the ranked tail left unused; none once the tail itself is clipped.
    let free_tail_rows =
        crate::config::DEFAULT_SEARCH_OVERVIEW_FILE_LIMIT.saturating_sub(remaining_results.len());
    // A partial page loses its tail or source to the cap; it is compacted when the full
    // detail files alone exceed the threshold. Its relations were skipped above, so the
    // compact page plans them over the same files.
    // When the delivery cap itself exceeds the compact threshold, checking
    // `primary_bytes_before_defer` prevents `defer_bodies` from shrinking a >32 KiB page
    // into a half-deferred deadzone just below 32 KiB.
    let exceeds_compact_before_defer = byte_cap > COMPACT_OUTPUT_THRESHOLD_BYTES
        && primary_bytes_before_defer > COMPACT_OUTPUT_THRESHOLD_BYTES;
    let should_compact = if is_tight_session_cap {
        primary_bytes_before_defer > byte_cap || is_partial || text.len() > byte_cap
    } else if is_partial {
        files_end > COMPACT_OUTPUT_THRESHOLD_BYTES || exceeds_compact_before_defer
    } else {
        text.len() > COMPACT_OUTPUT_THRESHOLD_BYTES || exceeds_compact_before_defer
    };
    let compact_entries = compact_entries.filter(|_| should_compact);
    let after_files = text.get(files_end..).unwrap_or_default().to_string();
    let compact_relations =
        if compact_entries.is_some() && is_partial && !is_warming && !is_dead && !has_refresh_error
        {
            grouped::plan_relation_insertions(
                0,
                &grouped_files,
                &published_snapshot,
                workspace_scope,
                grouped::RelationOptions {
                    should_include_calls: caller_context_enabled,
                    should_include_events,
                    should_filter_test_code,
                    byte_cap,
                },
                &mut display.clone(),
            )
        } else {
            relation_insertions.clone()
        };
    let relations_by_file = grouped_files
        .iter()
        .map(|file| {
            let insertions = file.section_insertions();
            compact_relations
                .iter()
                .rev()
                .filter(|(offset, _)| insertions.contains(offset))
                .map(|(_, relations)| relations.clone())
                .collect::<Vec<_>>()
        })
        .collect::<Vec<_>>();
    let mut output = SelectedSearchOutput {
        primary: text,
        note_definition_offset,
        files: grouped_files,
        retained_primary_bytes,
        relation_insertions,
        call_candidate_text: call_candidate_text.clone(),
    }
    .serialize(true);
    let phrase_start = output.text.len();
    if !is_partial && !is_warming && !is_dead && !has_refresh_error {
        append_phrase_matches(&mut output.text, &phrase_matches, free_tail_rows, byte_cap);
    }
    if let Some(entries) = compact_entries {
        if is_tight_session_cap {
            if let Some(tight_output) = build_tight_compact_page(
                compact_prefix,
                entries,
                &relations_by_file,
                caller_annotations.as_ref(),
                &results,
                &detail_indices,
                &remaining_results,
                &call_candidate_text,
                &phrase_matches,
                free_tail_rows,
                is_warming || is_dead || has_refresh_error,
                byte_cap,
            ) {
                output = tight_output;
            }
        } else {
            let mut page = compact::CompactPage::new(compact_prefix, entries);
            if !is_partial {
                // Everything after the files is byte-identical to the full page.
                page.text.push_str(&after_files);
                page.text.push_str(&call_candidate_text);
                page.text.push_str(&output.text[phrase_start..]);
            } else {
                // Preserve the ranked tail (including any detail files the planner could
                // not fit) whenever the compact page leaves room for it.
                let mut is_tail_shown = false;
                let tail_results: Vec<&crate::index::SearchResult> = if is_planner_capped {
                    detail_indices
                        .get(rendered_detail_count..)
                        .into_iter()
                        .flatten()
                        .map(|index| &results[*index])
                        .chain(remaining_results.iter().copied())
                        .collect()
                } else {
                    remaining_results.clone()
                };
                if !tail_results.is_empty() {
                    let tail = ranked_tail(&tail_results);
                    if page.text.len() + tail.len() <= byte_cap {
                        page.text.push_str(&tail);
                        is_tail_shown = true;
                    } else {
                        let tail_budget = byte_cap.saturating_sub(page.text.len());
                        let (bounded_tail, complete) =
                            ranked_tail_bounded(&tail_results, tail_budget);
                        if !bounded_tail.is_empty() {
                            page.text.push_str(&bounded_tail);
                            is_tail_shown = complete;
                        } else {
                            page.text.push_str(&tail_omission_note(tail_results.len()));
                        }
                    }
                }
                page.text.push_str(&call_candidate_text);
                if (is_tail_shown || remaining_results.is_empty() && !is_planner_capped)
                    && !is_warming
                    && !is_dead
                    && !has_refresh_error
                {
                    append_phrase_matches(
                        &mut page.text,
                        &phrase_matches,
                        free_tail_rows,
                        byte_cap,
                    );
                }
            }
            // A compact page that cannot itself fit keeps the full page.
            if page.text.len() <= byte_cap {
                output = page.finish(&relations_by_file, caller_annotations.as_ref(), byte_cap);
            }
        }
    }
    tracing::debug!(
        candidates_ms = candidates_elapsed.as_secs_f64() * 1000.0,
        output_ms = search_started
            .elapsed()
            .saturating_sub(candidates_elapsed)
            .as_secs_f64()
            * 1000.0,
        total_ms = search_started.elapsed().as_secs_f64() * 1000.0,
        "search tool timing"
    );
    (output, rendered_omissions)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::{CodeRange, ExtractedSymbol, SymbolFlags};

    fn selected_fixture() -> SelectedSearchOutput {
        let mut primary = "_Workspace scope: `src`._\n\n# codemap-search\n".to_string();
        let note_definition_offset = primary.len();
        let mut files = Vec::new();
        let mut relation_insertions = Vec::new();
        for (number, path) in ["경로/first.rs", "second.rs"].into_iter().enumerate() {
            let mut file = grouped::FileOutput::new(path, number + 1, None, 0, 64 * 1024);
            for index in 0..3 {
                let first = 10 * index + 1;
                let symbol = ExtractedSymbol {
                    name: format!("work{index}"),
                    kind: "fn".into(),
                    owner: None,
                    docstring: None,
                    range: CodeRange {
                        start_line: first,
                        start_col: 1,
                        end_line: first + 8,
                        end_col: 2,
                    },
                    flags: SymbolFlags {
                        has_todo: false,
                        has_fixme: false,
                        is_test: false,
                        is_exported: true,
                        is_deprecated: false,
                    },
                };
                assert!(file.start_symbol(&symbol, Some("")));
                assert!(file.push_annotation(&format!(
                    "  - _{}:_\n    - target — helper.rs:2 (precise)\n",
                    display::CALLEE_HEADERS[0]
                )));
                let body = format!("{first}→ fn work{index}() {{\n{}\n  - _calls (depth 1, source/import resolution checked):_\n_Body deferred by delivery budget, not a relevance judgment; read literal.rs offset 1 limit 2 to restore._\n}}", "한글 source evidence\n".repeat(80));
                assert!(file.plan_source_for_symbol(&body, "", &symbol, (first, first + 8), false));
                file.anchor(first, first + 8);
            }
            let mut bytes = file.primary_bytes(false);
            assert_eq!(file.defer_bodies(&mut bytes, 0, |index| index == 2), 2);
            let start = primary.len();
            file.write_primary(&mut primary, false);
            let insertion = start + primary[start..].find("\n### results\n").unwrap();
            relation_insertions.push((
                insertion,
                format!("\n#### Selected relation {number}\n- endpoint → other.rs:4\n"),
            ));
            files.push(file);
        }
        relation_insertions.reverse();
        SelectedSearchOutput {
            retained_primary_bytes: primary.len(),
            primary,
            note_definition_offset,
            files,
            relation_insertions,
            call_candidate_text: String::new(),
        }
    }

    fn expand_notes(text: &str) -> String {
        let mut expanded = text.replace("\n[D1] Body deferred by delivery budget, not a relevance judgment; listed reads restore unshown source.\n", "");
        let lines = expanded.split_inclusive('\n').map(|line| {
            if let Some(read) = line.strip_prefix("_Body deferred [D1]; read ").and_then(|line| line.strip_suffix("._\n")) {
                format!("_Body deferred by delivery budget, not a relevance judgment; read {read} to restore._\n")
            } else { line.to_string() }
        }).collect::<String>();
        expanded = lines;
        for label in 1..=3 {
            let prefix = format!("calls [C{label}] ");
            let definition = expanded.lines().find_map(|line| {
                let trimmed = line.trim().strip_prefix("- _")?.strip_suffix(":_")?;
                trimmed
                    .strip_prefix(&prefix)
                    .map(|suffix| (trimmed.to_string(), format!("calls {suffix}")))
            });
            if let Some((definition, original)) = definition {
                expanded = expanded
                    .replace(&definition, &original)
                    .replace(&format!("calls [C{label}]"), &original);
            }
        }
        expanded
    }

    fn assert_same_plan(selected: &SelectedSearchOutput) -> (SearchOutput, SearchOutput) {
        let unfolded = selected.serialize(false);
        let folded = selected.serialize(true);
        assert!(folded.text.len() <= unfolded.text.len());
        assert_eq!(expand_notes(&folded.text), unfolded.text);
        let observations = |output: &SearchOutput| {
            output
                .source_files
                .iter()
                .map(|file| (file.path.clone(), file.result_bytes))
                .collect::<Vec<_>>()
        };
        assert_eq!(observations(&folded), observations(&unfolded));
        let (original_text, original_ranges) = selected.write_selected(false);
        let (final_text, final_ranges) = selected.write_selected(true);
        for (before, after) in original_ranges.iter().zip(&final_ranges) {
            let bytes = |text: &str, ranges: &[std::ops::Range<usize>]| {
                ranges
                    .iter()
                    .map(|range| &text[range.clone()])
                    .collect::<String>()
            };
            assert_eq!(bytes(&original_text, before), bytes(&final_text, after));
        }
        println!(
            "fixture bytes: unfolded={}, folded={}, delta={}",
            unfolded.text.len(),
            folded.text.len(),
            folded.text.len() as isize - unfolded.text.len() as isize
        );
        (unfolded, folded)
    }

    #[test]
    fn test_note_folding_does_not_admit_omitted_tail() {
        let mut selected = selected_fixture();
        selected.relation_insertions.clear();
        let tail = format!("\n## Other matches\n- omitted.rs\n{}", "x".repeat(2970));
        let cap = selected.primary.len() + tail.len() - 1;
        assert!(selected.primary.len() + tail.len() > cap);
        let note = tail_omission_note(1);
        let retained = append_preserved_partial_note(&mut selected.primary, cap, &note);
        let (primary, limit) = finish_search_output(selected.primary, cap, true);
        selected.primary = primary;
        selected.retained_primary_bytes = retained.min(limit);
        let (_, folded) = assert_same_plan(&selected);
        assert!(
            folded.text.len() + tail.len() < cap,
            "saved bytes would admit the old tail"
        );
        assert!(folded.text.contains(&note));
        assert!(folded.text.contains(SEARCH_CAP_FOOTER));
        assert!(!folded.text.contains("omitted.rs"));
        let mut fitting = selected_fixture();
        fitting
            .primary
            .push_str("\n## Other matches\n- included.rs\n");
        let (_, folded) = assert_same_plan(&fitting);
        assert!(folded.text.contains("- included.rs"));
    }

    #[test]
    fn test_note_folding_does_not_refill_relation_budget() {
        use crate::parser::{ExtractedFile, StaticCollectionEdge, StaticCollectionEdgeKind};
        let range = |line| CodeRange {
            start_line: line,
            start_col: 1,
            end_line: line,
            end_col: 2,
        };
        let snapshot = crate::index::PublishedIndexSnapshot::from_files_and_edges(
            ["경로/first.rs", "second.rs"]
                .into_iter()
                .map(|path| {
                    let file = ExtractedFile {
                        file_path: path.into(),
                        total_lines: 30,
                        symbols: Vec::new(),
                        literals: Vec::new(),
                        docstrings: Vec::new(),
                        member_names: Vec::new(),
                        navigation: None,
                    };
                    let edges = (0..6)
                        .flat_map(|index| {
                            [
                                (StaticCollectionEdgeKind::Producer, "put", 21),
                                (StaticCollectionEdgeKind::Consumer, "get", 22),
                            ]
                            .into_iter()
                            .map(move |(kind, symbol, line)| StaticCollectionEdge {
                                kind,
                                collection_owner_type: "T".into(),
                                collection_field: format!("items_with_a_long_fixture_name_{index}"),
                                owner_expression: "self".into(),
                                source_owner: Some("T".into()),
                                source_owner_range: Some(range(1)),
                                source_symbol: Some(symbol.into()),
                                value: None,
                                range: range(line),
                            })
                        })
                        .collect();
                    (file, edges)
                })
                .collect(),
        );
        let mut plans = Vec::new();
        for candidate in ["", "\n## Call candidates\n- fixed.rs:3\n"] {
            let mut selected = selected_fixture();
            selected.call_candidate_text = candidate.into();
            let cap = selected.primary.len() + 5000;
            let relation_cap = cap - if candidate.is_empty() { 0 } else { 4096 };
            selected.relation_insertions = grouped::plan_relation_insertions(
                selected.primary.len(),
                &selected.files,
                &snapshot,
                None,
                grouped::RelationOptions {
                    should_include_calls: false,
                    should_include_events: false,
                    should_filter_test_code: false,
                    byte_cap: relation_cap,
                },
                &mut display::DisplayContext::default(),
            );
            let chosen = selected.relation_insertions.clone();
            assert_eq!(chosen.len(), 2);
            assert!(chosen.iter().all(|(_, text)| !text.is_empty()));
            let (unfolded, folded) = assert_same_plan(&selected);
            for (_, relation) in &chosen {
                assert_eq!(folded.text.matches(relation).count(), 1);
            }
            assert!(folded.text.ends_with(candidate));
            assert!(folded.text.len() < unfolded.text.len());
            assert!(folded.text.len() <= cap);
            assert_eq!(chosen, selected.relation_insertions);
            plans.push(chosen);
        }
        assert_ne!(
            plans[0], plans[1],
            "nonempty candidates keep their 4096-byte reserve"
        );
    }

    #[test]
    fn test_note_folding_preserves_partial_selection() {
        let mut selected = selected_fixture();
        selected.relation_insertions.clear();
        let last_source = selected.primary.rfind("한글 source").unwrap();
        let cap = last_source + 1 + SEARCH_CAP_FOOTER.len() + "\n```\n".len();
        let (primary, retained) = finish_search_output(selected.primary, cap, true);
        selected.primary = primary;
        selected.retained_primary_bytes = retained;
        let (_, folded) = assert_same_plan(&selected);
        assert!(folded.text.len() < cap);
        assert!(folded.text.ends_with(SEARCH_CAP_FOOTER));
        assert!(!folded.text.contains("Selected relation"));
        assert!(selected.primary.is_char_boundary(retained));
        // Tiny clipped headings cannot create a definition or a dangling reference.
        selected.primary = "# code".into();
        selected.retained_primary_bytes = 0;
        assert_eq!(selected.serialize(true).text, "# code");
        assert!(selected.serialize(true).source_files.is_empty());
    }

    #[test]
    fn test_note_folding_rebases_delivered_source_spans() {
        let mut selected = selected_fixture();
        selected.call_candidate_text = "\n## Call candidates\n- untouched.rs:9\n".into();
        let (unfolded, folded) = assert_same_plan(&selected);
        assert!(folded.text.len() < unfolded.text.len());
        let (_, old_ranges) = selected.write_selected(false);
        let (text, ranges) = selected.write_selected(true);
        assert_ne!(old_ranges, ranges);
        assert_eq!(folded.source_files.len(), 2);
        for (file, spans) in folded.source_files.iter().zip(&ranges) {
            assert_eq!(
                file.result_bytes,
                spans.iter().map(|range| range.len() as u64).sum::<u64>()
            );
            for span in spans {
                assert!(text[span.clone()].contains("한글 source"));
                assert!(!text[span.clone()].contains("_Body deferred [D1];"));
                assert!(text[span.clone()].contains("read literal.rs offset 1 limit 2 to restore"));
            }
        }
    }

    #[test]
    fn inline_cfg_test_blocks_are_excluded_from_search_unless_requested() {
        let temp = tempfile::tempdir().unwrap();
        let root_dir = temp.path().canonicalize().unwrap();
        let files = [
            (
                ".codemap/config.toml",
                "[update]\nconfig_auto_update = false\n[output.context.exclude]\nshould_include_test_code = false\n",
            ),
            (
                "crates/git/src/repository.rs",
                concat!(
                    "/// Computes the base branch diff for a repository.\n",
                    "pub fn compute_branch_diff_base() -> &'static str {\n",
                    "    \"branch_base_impl\"\n",
                    "}\n",
                    "\n",
                    "#[cfg(test)]\n",
                    "mod tests {\n",
                    "    #[test]\n",
                    "    fn test_merge_base_worktree_diff_with_branch_named_after_a_path() {\n",
                    "        let _ = \"branch diff gutter base\";\n",
                    "        let _ = super::compute_branch_diff_base();\n",
                    "    }\n",
                    "}\n",
                ),
            ),
            (
                "crates/unrelated/src/worker.rs",
                concat!(
                    "pub fn refresh_cache() {}\n",
                    "\n",
                    "#[cfg(test)]\n",
                    "mod tests {\n",
                    "    #[test]\n",
                    "    fn verify_branch_diff_gutter_base_fixture() {\n",
                    "        let _ = \"branch diff gutter base\";\n",
                    "    }\n",
                    "}\n",
                ),
            ),
            (
                "crates/editor/src/gutter.rs",
                concat!(
                    "pub fn render_gutter() -> &'static str {\n",
                    "    compute_branch_diff_base()\n",
                    "}\n",
                    "\n",
                    "#[cfg(test)]\n",
                    "mod tests {\n",
                    "    #[test]\n",
                    "    fn exercise_gutter_inline_only() {\n",
                    "        let _ = compute_branch_diff_base();\n",
                    "    }\n",
                    "}\n",
                ),
            ),
        ];
        for (rel, content) in files {
            let full = root_dir.join(rel);
            std::fs::create_dir_all(full.parent().unwrap()).unwrap();
            std::fs::write(&full, content).unwrap();
        }
        let root_cfg = crate::config::RootConfig::load(
            &root_dir,
            crate::config::FilesystemPermissions::default(),
        );
        let _root_scope = root_cfg.bind();
        let index_dir = root_dir.join(".codemap/index");
        let engine = crate::index::TantivySearchEngine::new(&index_dir.to_string_lossy()).unwrap();
        let searcher = engine.searcher_handle();
        let indexer = crate::index::spawn_indexer(engine);
        let supervisor = crate::index::EngineSupervisor::new(
            searcher,
            None,
            None,
            indexer,
            std::sync::Arc::new(crate::index::WatcherStatus::default()),
        );
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while supervisor.is_warming() {
            assert!(
                std::time::Instant::now() < deadline,
                "test indexer timed out warming up"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }

        let run_query = |query: &str| -> String {
            let args = serde_json::json!({
                "query": query,
            });
            run(&ToolContext {
                engine: &supervisor,
                arguments: &args,
            })
            .unwrap()
        };

        // Default config (`should_include_test_code = false`): production hits keep only
        // production symbols/snippets/callers, and inline-test-only files do not surface.
        let prod_out = run_query("branch diff gutter base");
        assert!(prod_out.contains("repository.rs"), "{prod_out}");
        assert!(prod_out.contains("compute_branch_diff_base"), "{prod_out}");
        assert!(
            !prod_out.contains("test_merge_base_worktree_diff_with_branch_named_after_a_path"),
            "{prod_out}"
        );
        assert!(!prod_out.contains("worker.rs"), "{prod_out}");
        assert!(
            !prod_out.contains("verify_branch_diff_gutter_base_fixture"),
            "{prod_out}"
        );
        assert!(
            !prod_out.contains("exercise_gutter_inline_only"),
            "{prod_out}"
        );

        // Explicit test query preserves inline `#[cfg(test)]` symbols cleanly.
        let explicit_test_out =
            run_query("test_merge_base_worktree_diff_with_branch_named_after_a_path");
        assert!(
            explicit_test_out
                .contains("test_merge_base_worktree_diff_with_branch_named_after_a_path"),
            "{explicit_test_out}"
        );

        // Disabling test exclusion (`should_include_test_code = true`) includes inline test blocks.
        let mut include_cfg = (*root_cfg.current()).clone();
        include_cfg.should_include_test_code = true;
        let _pin_include = crate::config::pin_test_config(include_cfg);
        let included_out = run_query("branch diff gutter base");
        assert!(included_out.contains("worker.rs"), "{included_out}");
        assert!(
            included_out.contains("test_merge_base_worktree_diff_with_branch_named_after_a_path")
                || included_out.contains("verify_branch_diff_gutter_base_fixture"),
            "{included_out}"
        );
    }
}
