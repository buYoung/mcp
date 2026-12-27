use super::path_role::{is_auxiliary_path, AUXILIARY_PATH_PATTERN, AUXILIARY_PATH_SCORE_WEIGHT};
use super::{SearchQueryContext, SearchRankingSignal, SearchResult, SearcherHandle};
use crate::parser::{ExtractedFile, ExtractedLiteral, ExtractedSymbol, QueryTokens};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use tantivy::collector::TopDocs;
use tantivy::query::{
    BooleanQuery, ConstScoreQuery, Occur, Query, QueryParser, RegexQuery, TermQuery,
};
use tantivy::schema::{Field, IndexRecordOption, Value};
use tantivy::{DocAddress, TantivyDocument, Term};

/// Runs a query-parse attempt and converts a panic into `None`. tantivy 0.26's
/// query grammar `panic!`s instead of returning `Err` on some adversarial inputs
/// — e.g. a bare `*` hits `expect("Exist query without a field isn't allowed")`.
/// A malformed search query must degrade gracefully (never-exit contract), not
/// abort the server, so callers treat `None` like a parse failure and fall back.
///
/// We deliberately do NOT swap the process-global panic hook to mute the message:
/// this is a stdio MCP server whose diagnostics go to stderr, a channel separate
/// from the JSON-RPC stdout, so a rare caught-panic line on stderr is harmless to
/// the protocol. Muting the hook globally — even briefly — would swallow panic
/// diagnostics from the indexer/watcher threads if they panic during this window,
/// which is a worse trade than one stray stderr line.
fn parse_query_catching_panic(
    run_parse: impl FnOnce() -> Result<Box<dyn tantivy::query::Query>, tantivy::query::QueryParserError>,
) -> Option<Result<Box<dyn tantivy::query::Query>, tantivy::query::QueryParserError>> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(run_parse)).ok()
}

/// Post-rank multiplier for files whose path looks like test/bench scaffolding. Tests and
/// benches repeat domain terms heavily, so raw BM25 term frequency lets them crowd the
/// defining sources out of the top ranks; implementations should surface first (the test
/// files stay in the results, just lower).
const TEST_PATH_SCORE_WEIGHT: f32 = 0.3;
/// Lowercase path tokens excluded in the secondary implementation recall pool when the query
/// does not ask for tests. Evaluated as O(1) TermQueries on `file_path_parts_field` instead of
/// a large FST RegexQuery over `file_path_field`.
const TEST_PATH_TERMS: &[&str] = &[
    "test",
    "tests",
    "testing",
    "bench",
    "benches",
    "mock",
    "mocks",
    "fixture",
    "fixtures",
    "testdata",
    "e2e",
    "spec",
    "specs",
    "stories",
];
/// Post-rank multiplier for files under `examples/` or `example/` directories unless the query
/// explicitly requests an example or targets the example's path or symbol directly.
const EXAMPLE_PATH_SCORE_WEIGHT: f32 = 0.3;
const EXAMPLE_PATH_PATTERN: &str = r"(?i)(.*/)?(examples|example)/.*";
const EXACT_PATH_SCORE_BOOST: f32 = 3.0;

/// Post-rank multiplier when a query term exactly equals a discriminative symbol name
/// defined in the file. An exact identifier in the query ("TransactionReadonly", "put_tb")
/// is the strongest signal the user wants its definition, yet under plain BM25 generic
/// co-terms ("error", "enum") can outvote it via term frequency in unrelated files.
const EXACT_NAME_SCORE_BOOST: f32 = 3.0;

/// Post-rank multiplier when a qualified-name query word (`encoding::base64::decode`, a `::`/`.`
/// path) exactly equals one of a file's string literals but the file has NO symbol-exact hit.
/// Legacy dispatch/lookup tables map such a name in a string literal (`"encoding::base64::decode"
/// => …`) that lives ONLY in the literal field (boost 1.0), so under plain BM25 it is buried far
/// below the exec path's owner-qualified symbols. This lifts the qualified-literal file enough to
/// land in the detail/tail beside the exec match — co-exposure, not re-rank: it is held strictly
/// BELOW `EXACT_NAME_SCORE_BOOST` (3.0) so a symbol-exact exec member always ranks first. Gated to
/// qualified (`::`/`.`) forms so a bare common word in a literal can't earn it.
const QUALIFIED_LITERAL_SCORE_BOOST: f32 = 1.6;
pub(super) const DOCSTRING_SCORE_BOOST: f32 = 2.0;
/// Lowest tier: a literal hit ranks a file in, but never outvotes a symbol or docstring match
/// for the same terms.
pub(super) const LITERAL_SCORE_BOOST: f32 = 1.0;
const DEFINITION_BODY_SCORE_BOOST: f32 = 0.75;
const REFERENCE_SCORE_BOOST: f32 = 1.5;
/// Language/extension hints are an additive prior applied after the existing exact-symbol,
/// symbol-evidence, and test-path adjustments. Keeping it additive makes the hint a tie-breaker
/// for close lexical matches while preserving exact-symbol dominance (`EXACT_NAME_SCORE_BOOST`).
const SAME_LANGUAGE_SCORE_BONUS: f32 = 2.0;
const CROSS_LANGUAGE_SCORE_PENALTY: f32 = 1.5;
const SAME_EXTENSION_SCORE_BONUS: f32 = 0.75;
/// Gates ONLY the qualified-literal score lift (#1) below. Held off pending Lever-B validation
/// (run cms-perf-improve-20260615): the lift's co-exposure mechanism is proven safe but its
/// weak-model payoff is unconfirmed. `qualified_literal_hit` is still computed and carried, so the
/// literal-exposure label (#2) and cross-path note (#4) stay live — only the rank promotion is
/// dormant. Flip back to `true` to re-enable the lift in one edit.
const ENABLE_QUALIFIED_LITERAL_BOOST: bool = false;

const SYMBOL_SIGNAL_SCORE_CAP: f32 = 1.6;

/// Secondary plain-token query for qualified names is a recall supplement, not the primary
/// ranking signal. Keep its raw score below the primary Tantivy query and let exact owner/member
/// evidence earn its way upward during post-ranking.
const QUALIFIED_TOKEN_SUPPLEMENT_SCORE_WEIGHT: f32 = 0.6;

const COMMON_EXACT_NAMES: &[&str] = &[
    "constructor",
    "definition",
    "function",
    "default",
    "handler",
    "manager",
    "service",
    "context",
    "options",
    "settings",
];

struct CandidateFile {
    raw_score: f32,
    file_path: String,
    total_lines: usize,
    symbols: Vec<ExtractedSymbol>,
    literals: Vec<ExtractedLiteral>,
}

struct SymbolMatch<'a> {
    exact_hit: bool,
    exact_boost_eligible: bool,
    term_match_count: usize,
    owner_match_count: usize,
    path_match_count: usize,
    signal_score: f32,
    symbol: &'a ExtractedSymbol,
}

#[derive(Debug, Clone, Default)]
struct NormalizedSearchQueryContext {
    language_hint: Option<&'static str>,
    extension_hint: Option<String>,
}

impl NormalizedSearchQueryContext {
    fn from_context(context: &SearchQueryContext) -> Self {
        Self {
            language_hint: context
                .language_hint
                .as_deref()
                .and_then(crate::lang::normalize_language_hint),
            extension_hint: context
                .extension_hint
                .as_deref()
                .and_then(crate::lang::normalize_extension_hint),
        }
    }
}

/// A name specific enough that exact equality with a query term means intent: multi-token
/// identifiers (snake/camel compounds) or long single tokens. Short single-word names
/// ("new", "write", "Error") are too generic to treat as a definition request.
fn is_discriminative_name(name: &str) -> bool {
    name.len() >= 8 || crate::parser::split_identifier(name).len() >= 2
}

fn is_common_exact_name(name: &str, name_frequency: usize) -> bool {
    let lower = name.to_lowercase();
    COMMON_EXACT_NAMES.contains(&lower.as_str())
        || (crate::parser::split_identifier(name).len() <= 1 && name_frequency >= 3)
}

fn identifier_matches_term(ident: &str, term: &str) -> bool {
    if ident.eq_ignore_ascii_case(term) {
        return true;
    }
    let allow_prefix = term.len() >= 4;
    crate::parser::split_identifier(ident)
        .iter()
        .any(|sub| sub == term || (allow_prefix && sub.starts_with(term)))
}

fn term_hits_owner(sym: &ExtractedSymbol, term: &str) -> bool {
    sym.owner
        .as_ref()
        .is_some_and(|owner| identifier_matches_term(owner, term))
}

fn term_hits_path(path: &str, term: &str) -> bool {
    if term.contains('/') || term.contains('.') {
        return path.to_lowercase().contains(term);
    }
    path.split(['/', '\\', '.'])
        .filter(|segment| !segment.is_empty())
        .any(|segment| identifier_matches_term(segment, term))
}

fn owner_query_match(sym: &ExtractedSymbol, query: &QueryTokens) -> bool {
    query.tokens().iter().any(|term| term_hits_owner(sym, term))
}

fn owner_query_match_count(sym: &ExtractedSymbol, query: &QueryTokens) -> usize {
    query
        .tokens()
        .iter()
        .filter(|term| term_hits_owner(sym, term))
        .count()
}

fn whole_exact_name_hit(sym: &ExtractedSymbol, query: &QueryTokens) -> bool {
    let symbol_name = sym.name.to_lowercase();
    query.contains_word(&symbol_name) || query.contains_raw_word(&symbol_name)
}

fn subtoken_exact_name_hit(sym: &ExtractedSymbol, query: &QueryTokens) -> bool {
    let name_subtokens = crate::parser::split_identifier(&sym.name);
    name_subtokens.len() >= 2
        && name_subtokens
            .iter()
            .all(|subtoken| query.contains_token(subtoken))
}

fn exact_name_hit(sym: &ExtractedSymbol, query: &QueryTokens) -> bool {
    whole_exact_name_hit(sym, query) || subtoken_exact_name_hit(sym, query)
}

fn exact_boost_eligible(
    sym: &ExtractedSymbol,
    query: &QueryTokens,
    _file_path: &str,
    name_frequency: usize,
) -> bool {
    let whole_exact = whole_exact_name_hit(sym, query);
    let subtoken_exact = subtoken_exact_name_hit(sym, query);
    if !(whole_exact || subtoken_exact) {
        return false;
    }
    if !query.is_identifier_lookup()
        && !query
            .tokens()
            .iter()
            .all(|term| term_hits_symbol_name(sym, term))
    {
        return false;
    }
    let owner_match_count = owner_query_match_count(sym, query);
    let has_owner_evidence = owner_match_count > 0;
    if whole_exact
        && query.has_qualified_word()
        && !query.contains_raw_word(&sym.name.to_lowercase())
        && !has_owner_evidence
    {
        return false;
    }
    if subtoken_exact && !whole_exact && query.has_qualified_word() && !has_owner_evidence {
        return false;
    }
    if !is_discriminative_name(&sym.name) && !has_owner_evidence {
        return false;
    }
    if is_common_exact_name(&sym.name, name_frequency) && owner_match_count < 2 {
        return false;
    }
    true
}

/// One query term hits a symbol's NAME when it appears in the raw name, any split sub-token
/// of it, or — for owned members — the owner (enclosing-type) name or its sub-tokens. Name
/// evidence is what gates the partial-coverage promotion: a docstring-only partial match must
/// not unlock snippet rendering (observed: one file whose fn docstrings each grazed 3 of 5
/// query words rendered 11 snippets — 32KB — and starved the rest of the detail view).
/// Owner is folded in here (not just at index time) so an owner-qualified query like
/// "StorageFactory get" actually SELECTS the owned `get` symbol for the detail snippet,
/// matching the index-side owner tokens added to the symbol field.
fn term_hits_symbol_name(sym: &ExtractedSymbol, term: &str) -> bool {
    identifier_matches_term(&sym.name, term) || term_hits_owner(sym, term)
}

/// Minimum matched-term count for the partial-coverage promotion: half the query terms,
/// rounded up. Only consulted for 3+ term queries — at 1–2 terms it equals "all terms",
/// so the strict baseline already covers it.
fn partial_match_threshold(term_count: usize) -> usize {
    term_count.div_ceil(2)
}

fn symbol_name_frequencies(candidates: &[CandidateFile]) -> HashMap<String, usize> {
    let mut frequencies = HashMap::new();
    for candidate in candidates {
        for symbol in &candidate.symbols {
            *frequencies.entry(symbol.name.to_lowercase()).or_insert(0) += 1;
        }
    }
    frequencies
}

fn language_prior_adjustment(file_path: &str, context: &NormalizedSearchQueryContext) -> f32 {
    let candidate_path = Path::new(file_path);
    let candidate_extension = candidate_path
        .extension()
        .and_then(|value| value.to_str())
        .map(|value| value.to_ascii_lowercase());
    let candidate_language = crate::lang::language_name_for_path(candidate_path);

    let mut adjustment = 0.0;
    if let Some(language_hint) = context.language_hint {
        match candidate_language {
            Some(candidate_language) if candidate_language == language_hint => {
                adjustment += SAME_LANGUAGE_SCORE_BONUS;
            }
            Some(_) => {
                adjustment -= CROSS_LANGUAGE_SCORE_PENALTY;
            }
            None => {}
        }
    }
    if let Some(extension_hint) = context.extension_hint.as_deref() {
        if candidate_extension.as_deref() == Some(extension_hint) {
            adjustment += SAME_EXTENSION_SCORE_BONUS;
        }
    }
    adjustment
}

fn score_symbol_match<'a>(
    sym: &'a ExtractedSymbol,
    query: &QueryTokens,
    file_path: &str,
    name_frequency: usize,
) -> Option<SymbolMatch<'a>> {
    if query.is_empty() {
        return None;
    }

    let mut term_match_count = 0;
    let mut name_match_count = 0;
    for term in query.tokens() {
        let name_hit = term_hits_symbol_name(sym, term);
        name_match_count += usize::from(name_hit);
        let term_hit = name_hit
            || sym
                .docstring
                .as_ref()
                .is_some_and(|d| d.to_lowercase().contains(term));
        term_match_count += usize::from(term_hit);
    }
    let owner_match_count = query
        .tokens()
        .iter()
        .filter(|term| term_hits_owner(sym, term))
        .count();
    let path_match_count = query
        .tokens()
        .iter()
        .filter(|term| term_hits_path(file_path, term))
        .count();

    let exact_hit = exact_name_hit(sym, query);
    let exact_boost_eligible = exact_boost_eligible(sym, query, file_path, name_frequency);
    let all_terms_hit = term_match_count == query.tokens().len();
    let partial_hit = query.tokens().len() >= 3
        && term_match_count >= partial_match_threshold(query.tokens().len())
        && name_match_count > 0;
    if !(exact_hit || all_terms_hit || partial_hit) {
        return None;
    }

    let has_strong_symbol_evidence = owner_match_count > 0;
    let coverage = term_match_count as f32 / query.tokens().len().max(1) as f32;
    let signal_score = if has_strong_symbol_evidence {
        (coverage * 0.2)
            + if exact_boost_eligible { 0.1 } else { 0.0 }
            + if owner_match_count > 0 { 0.18 } else { 0.0 }
            + if path_match_count > 0 { 0.05 } else { 0.0 }
    } else {
        0.0
    };

    Some(SymbolMatch {
        exact_hit,
        exact_boost_eligible,
        term_match_count,
        owner_match_count,
        path_match_count,
        signal_score,
        symbol: sym,
    })
}

fn symbol_signal_multiplier(scored_symbols: &[SymbolMatch<'_>]) -> f32 {
    let best_signal = scored_symbols
        .iter()
        .map(|scored| scored.signal_score)
        .fold(0.0_f32, f32::max);
    (1.0 + best_signal).min(SYMBOL_SIGNAL_SCORE_CAP)
}

fn composite_coverage_multiplier(
    symbols: &[ExtractedSymbol],
    scored: &[SymbolMatch<'_>],
    path: &str,
    query: &QueryTokens,
) -> f32 {
    if query.is_identifier_lookup() || query.is_empty() {
        return 1.0;
    }
    let best = scored
        .iter()
        .map(|symbol| symbol.term_match_count)
        .max()
        .unwrap_or(0) as f32
        / query.tokens().len() as f32;
    let combined = query
        .tokens()
        .iter()
        .filter(|term| {
            term_hits_path(path, term)
                || symbols.iter().any(|symbol| {
                    term_hits_symbol_name(symbol, term)
                        || symbol
                            .docstring
                            .as_ref()
                            .is_some_and(|doc| doc.to_lowercase().contains((*term).as_str()))
                })
        })
        .count() as f32
        / query.tokens().len() as f32;
    0.25 + 0.75 * (0.75 * best + 0.25 * combined)
}

fn candidate_from_doc(
    searcher: &tantivy::Searcher,
    handle: &SearcherHandle,
    score: f32,
    doc_address: DocAddress,
    score_weight: f32,
) -> Result<CandidateFile, String> {
    let doc = searcher
        .doc::<TantivyDocument>(doc_address)
        .map_err(|e| e.to_string())?;

    let file_path = doc
        .get_first(handle.file_path_field)
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();

    let extracted_json = doc
        .get_first(handle.extracted_json_field)
        .and_then(|v| v.as_str())
        .unwrap_or("{}");

    let extracted_file: ExtractedFile =
        serde_json::from_str(extracted_json).unwrap_or_else(|_| ExtractedFile {
            file_path: file_path.clone(),
            total_lines: 0,
            symbols: Vec::new(),
            literals: Vec::new(),
            docstrings: Vec::new(),
            member_names: Vec::new(),
            navigation: None,
        });

    Ok(CandidateFile {
        raw_score: score * score_weight,
        file_path,
        total_lines: extracted_file.total_lines,
        symbols: extracted_file.symbols,
        literals: extracted_file.literals,
    })
}

fn has_owner_exact_symbol(candidate: &CandidateFile, query: &QueryTokens) -> bool {
    candidate.symbols.iter().any(|sym| {
        owner_query_match(sym, query) && exact_boost_eligible(sym, query, &candidate.file_path, 1)
    })
}

/// A query raw_word counts as "qualified" when it carries a path separator (`::` or `.`) — the
/// shape of a fully-qualified dispatch/lookup name (`encoding::base64::decode`). Bare words are
/// excluded so the qualified-literal boost can never fire on a common single token.
fn is_qualified_word(raw_word: &str) -> bool {
    raw_word.contains("::") || raw_word.contains('.')
}

/// The qualified-name literal in `literals` that EXACTLY equals a qualified query raw_word, if any.
/// Drives [`QUALIFIED_LITERAL_SCORE_BOOST`] and the renderer's literal-aware tail label. Exact
/// whole-value equality (not substring) on the lowercased literal text keeps a constants table that
/// merely contains the path as a fragment from earning the boost; the qualified gate keeps a bare
/// common word out. Returns the original-cased literal text for display. Takes the literal slice
/// (not the whole candidate) so it can run after `candidate.symbols` has been moved out.
fn qualified_literal_exact_hit(
    literals: &[ExtractedLiteral],
    query: &QueryTokens,
) -> Option<String> {
    let qualified_words: Vec<&String> = query
        .raw_words()
        .iter()
        .filter(|raw_word| is_qualified_word(raw_word))
        .collect();
    if qualified_words.is_empty() {
        return None;
    }
    literals
        .iter()
        .find(|lit| {
            let lit_lower = lit.text.to_lowercase();
            qualified_words
                .iter()
                .any(|raw_word| lit_lower == **raw_word)
        })
        .map(|lit| lit.text.clone())
}

fn should_supplement_qualified_query(query: &QueryTokens) -> bool {
    query.raw_words().iter().any(|raw_word| {
        raw_word.contains("::")
            || raw_word
                .split_once('.')
                .is_some_and(|(_, member)| member.starts_with('_') || member.ends_with('_'))
    })
}

/// True for paths that look like test/bench scaffolding rather than implementation.
fn is_test_like_path(path: &str) -> bool {
    let lower = path.to_lowercase();
    let in_test_dir = [
        "tests/",
        "test/",
        "testing/",
        "benches/",
        "bench/",
        "__tests__/",
        "mocks/",
        "mock/",
        "__mocks__/",
        "fixtures/",
        "fixture/",
        "testdata/",
        "e2e/",
    ]
    .iter()
    .any(|dir| lower.starts_with(dir) || lower.contains(&format!("/{dir}")));
    let file_name = lower.rsplit('/').next().unwrap_or(&lower);
    let stem = file_name.split('.').next().unwrap_or(file_name);
    in_test_dir
        || stem == "test"
        || stem == "tests"
        || stem.starts_with("test_")
        || stem.ends_with("_test")
        || stem.ends_with("_tests")
        || stem.ends_with("_test_helper")
        || stem.ends_with("_test_helpers")
        || stem.ends_with("_spec")
        || stem.ends_with("_specs")
        || stem.ends_with("_mock")
        || stem.ends_with("_mocks")
        || file_name.contains(".test.")
        || file_name.contains(".spec.")
        || file_name.contains(".mock.")
        || file_name.contains(".stories.")
}

/// True when the query explicitly asks for tests, specs, or benchmarks.
fn query_requests_tests(query: &QueryTokens) -> bool {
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

struct InlineTestSplit {
    had_excluded: bool,
    excluded_symbols: Vec<ExtractedSymbol>,
    excluded_literals: Vec<ExtractedLiteral>,
}

fn is_line_in_inline_test(
    filter: &crate::callers::test_code::TestCodeFilter,
    file_path: &str,
    line: usize,
    excluded_symbols: &[ExtractedSymbol],
) -> bool {
    let probe = crate::parser::CodeRange {
        start_line: line,
        start_col: 1,
        end_line: line,
        end_col: 1,
    };
    filter.is_excluded(file_path, &probe)
        || excluded_symbols
            .iter()
            .any(|sym| sym.range.start_line <= line && line <= sym.range.end_line_inclusive())
}

/// Strips inline test-region symbols and literals (e.g. Rust `#[cfg(test)] mod tests`) from a
/// non-test production candidate, leaving whole test files untouched so `is_test_like_path` and
/// explicit test-file queries preserve their existing ranking behavior.
fn strip_inline_test_items(
    candidate: &mut CandidateFile,
    filter: &crate::callers::test_code::TestCodeFilter,
    root: &Path,
) -> InlineTestSplit {
    let rel_path = Path::new(&candidate.file_path)
        .strip_prefix(root)
        .ok()
        .and_then(Path::to_str)
        .unwrap_or(candidate.file_path.as_str());
    if filter.is_file_excluded(rel_path) || is_test_like_path(rel_path) {
        return InlineTestSplit {
            had_excluded: false,
            excluded_symbols: Vec::new(),
            excluded_literals: Vec::new(),
        };
    }
    let filter_path = if Path::new(&candidate.file_path).is_absolute() {
        candidate.file_path.as_str()
    } else {
        rel_path
    };
    let mut kept_symbols = Vec::with_capacity(candidate.symbols.len());
    let mut excluded_symbols = Vec::new();
    for symbol in std::mem::take(&mut candidate.symbols) {
        if filter.is_excluded(filter_path, &symbol.range) {
            excluded_symbols.push(symbol);
        } else {
            kept_symbols.push(symbol);
        }
    }
    candidate.symbols = kept_symbols;

    let mut kept_literals = Vec::with_capacity(candidate.literals.len());
    let mut excluded_literals = Vec::new();
    for literal in std::mem::take(&mut candidate.literals) {
        if is_line_in_inline_test(filter, filter_path, literal.line, &excluded_symbols) {
            excluded_literals.push(literal);
        } else {
            kept_literals.push(literal);
        }
    }
    candidate.literals = kept_literals;

    InlineTestSplit {
        had_excluded: !excluded_symbols.is_empty() || !excluded_literals.is_empty(),
        excluded_symbols,
        excluded_literals,
    }
}

fn literal_matches_query(lit: &ExtractedLiteral, query_tokens: &QueryTokens) -> bool {
    if query_tokens.is_empty() {
        return false;
    }
    let lit_lower = lit.text.to_lowercase();
    let term_match_count = query_tokens
        .tokens()
        .iter()
        .filter(|term| lit_lower.contains((*term).as_str()))
        .count();
    term_match_count == query_tokens.tokens().len()
        || query_tokens.contains_word(&lit_lower)
        || (query_tokens.tokens().len() >= 3
            && term_match_count >= partial_match_threshold(query_tokens.tokens().len()))
}

/// Counts how many distinct query tokens appear in a file's non-test (masked) source or path.
/// Returns `None` when the file cannot be read on disk or the query has no word tokens so
/// callers fail open rather than dropping valid results.
fn production_query_token_coverage(
    filter: &crate::callers::test_code::TestCodeFilter,
    root: &Path,
    file_path: &str,
    query: &QueryTokens,
) -> Option<usize> {
    if query.tokens().is_empty() {
        return None;
    }
    let full_path = root.join(file_path);
    let mut bytes = std::fs::read(&full_path).ok()?;
    filter.mask_source(file_path, &mut bytes);
    let masked = String::from_utf8_lossy(&bytes);
    let masked_tokens: HashSet<String> = masked
        .split(|ch: char| !ch.is_ascii_alphanumeric() && ch != '_')
        .filter(|word| !word.is_empty())
        .flat_map(|word| {
            let mut parts = crate::parser::split_identifier(word);
            let lower = word.to_ascii_lowercase();
            if parts.len() != 1 || parts[0] != lower {
                parts.push(lower);
            }
            parts
        })
        .collect();
    let rel_path = Path::new(file_path)
        .strip_prefix(root)
        .ok()
        .and_then(Path::to_str)
        .unwrap_or(file_path);
    let covered = query
        .tokens()
        .iter()
        .filter(|token| {
            let term = (*token).as_str();
            term_hits_path(rel_path, term)
                || masked_tokens.contains(term)
                || (term.len() >= 4 && masked_tokens.iter().any(|tok| tok.starts_with(term)))
        })
        .count();
    Some(covered)
}

/// True for paths inside an `examples/` or `example/` directory (excluding the file basename).
fn is_example_path(path: &str) -> bool {
    let normalized = path.replace('\\', "/");
    let mut parts = normalized.split('/');
    let _file_name = parts.next_back();
    parts.any(|segment| {
        segment.eq_ignore_ascii_case("examples") || segment.eq_ignore_ascii_case("example")
    })
}

/// True when the query explicitly mentions `example` or `examples`.
fn query_requests_examples(query: &QueryTokens) -> bool {
    query
        .tokens()
        .iter()
        .any(|token| matches!(token.as_str(), "example" | "examples"))
        || query
            .raw_words()
            .iter()
            .any(|word| matches!(word.as_str(), "example" | "examples"))
}

/// True when a query word explicitly names a path with a directory separator matching `file_path`.
fn has_slashed_path_target(file_path: &str, query: &QueryTokens) -> bool {
    let file_path = file_path.to_lowercase();
    query.raw_words().iter().any(|word| {
        let word = word
            .trim_matches(['`', '\'', '"', '(', ')', ','])
            .trim_start_matches("./");
        let word = word
            .split_once(':')
            .filter(|(_, line)| line.chars().all(|c| c.is_ascii_digit() || c == '-'))
            .map_or(word, |(path, _)| path);
        word.contains('/')
            && (word == file_path
                || file_path.ends_with(&format!("/{word}"))
                || word.ends_with(&format!("/{file_path}")))
    })
}

pub(super) fn restrict_to_scope(
    query: Box<dyn Query>,
    path_field: Field,
    workspace_scope: Option<&str>,
) -> Result<Box<dyn Query>, String> {
    let Some(scope) = workspace_scope else {
        return Ok(query);
    };
    // file_path is already a STRING field, so no index migration is needed. The
    // slash boundary prevents apps/api from admitting apps/api-extra. Filtering
    // contributes zero score and applies before TopDocs limits the candidate pool.
    let filter = RegexQuery::from_pattern(&format!("{}(/.*)?", regex::escape(scope)), path_field)
        .map_err(|error| error.to_string())?;
    Ok(Box::new(BooleanQuery::new(vec![
        (Occur::Must, query),
        (
            Occur::Must,
            Box::new(ConstScoreQuery::new(Box::new(filter), 0.0)),
        ),
    ])))
}

fn has_explicit_path_target(file_path: &str, query: &QueryTokens) -> bool {
    let file_path = file_path.to_lowercase();
    let file_name = file_path.rsplit('/').next().unwrap_or(&file_path);
    query.raw_words().iter().any(|word| {
        let word = word
            .trim_matches(['`', '\'', '"', '(', ')', ','])
            .trim_start_matches("./");
        let word = word
            .split_once(':')
            .filter(|(_, line)| line.chars().all(|c| c.is_ascii_digit() || c == '-'))
            .map_or(word, |(path, _)| path);
        word == file_path
            || word == file_name
            || std::path::Path::new(file_name)
                .file_stem()
                .and_then(|stem| stem.to_str())
                == Some(word)
            || (word.contains('/')
                && (file_path.ends_with(&format!("/{word}"))
                    || word.ends_with(&format!("/{file_path}"))))
    })
}

fn explicit_path_recall_query(query: &QueryTokens, field: Field) -> Option<Box<dyn Query>> {
    let patterns: Vec<_> = query
        .raw_words()
        .iter()
        .take(8)
        .filter_map(|word| {
            let word = word
                .trim_matches(['`', '\'', '"', '(', ')', ','])
                .trim_start_matches("./");
            let word = word
                .rsplit_once(':')
                .filter(|(_, line)| line.chars().all(|ch| ch.is_ascii_digit()))
                .map_or(word, |(path, _)| path);
            if word.is_empty()
                || word.len() > 512
                || matches!(word, "and" | "or" | "not")
                || !word
                    .chars()
                    .all(|ch| ch.is_alphanumeric() || matches!(ch, '_' | '-' | '.' | '/'))
            {
                return None;
            }
            Some(format!("({})(\\.[^./]+)?", regex::escape(word)))
        })
        .collect();
    if patterns.is_empty() {
        return None;
    }
    // The path is indexed as one STRING term. Filename/stem recall cannot depend
    // on common body terms surviving the primary BM25 candidate cutoff.
    RegexQuery::from_pattern(&format!("(?i)(.*/)?({})", patterns.join("|")), field)
        .ok()
        .map(|query| Box::new(query) as Box<dyn Query>)
}

fn has_exact_symbol_target(
    candidate: &CandidateFile,
    query_str: &str,
    query: &QueryTokens,
    name_frequencies: &HashMap<String, usize>,
) -> bool {
    let raw = query_str
        .trim()
        .trim_matches(['`', '\'', '"'])
        .to_lowercase();
    candidate.symbols.iter().any(|symbol| {
        let name = symbol.name.to_lowercase();
        raw == name
            || (whole_exact_name_hit(symbol, query)
                && exact_boost_eligible(
                    symbol,
                    query,
                    &candidate.file_path,
                    name_frequencies.get(&name).copied().unwrap_or(1),
                ))
    })
}

fn has_quoted_literal_target(candidate: &CandidateFile, query_str: &str) -> bool {
    let quoted_query = query_str.to_lowercase();
    candidate.literals.iter().any(|literal| {
        let value = literal.text.to_lowercase();
        !value.is_empty()
            && ['"', '\'', '`']
                .iter()
                .any(|quote| quoted_query.contains(&format!("{quote}{value}{quote}")))
    })
}

fn has_exact_symbol_or_literal_target(
    candidate: &CandidateFile,
    query_str: &str,
    query: &QueryTokens,
    name_frequencies: &HashMap<String, usize>,
) -> bool {
    if has_exact_symbol_target(candidate, query_str, query, name_frequencies) {
        return true;
    }
    let raw = query_str
        .trim()
        .trim_matches(['`', '\'', '"'])
        .to_lowercase();
    let quoted_query = query_str.to_lowercase();
    candidate.literals.iter().any(|literal| {
        let value = literal.text.to_lowercase();
        !value.is_empty()
            && (raw == value
                || ['"', '\'', '`']
                    .iter()
                    .any(|quote| quoted_query.contains(&format!("{quote}{value}{quote}"))))
    })
}

fn has_explicit_target(
    candidate: &CandidateFile,
    query_str: &str,
    query: &QueryTokens,
    name_frequencies: &HashMap<String, usize>,
) -> bool {
    has_explicit_path_target(&candidate.file_path, query)
        || has_exact_symbol_or_literal_target(candidate, query_str, query, name_frequencies)
}

/// True when an example file is explicitly targeted by the query (`example`/`examples`, a
/// slashed path such as `examples/3d/solari.rs`, an exact symbol defined in it, or a quoted
/// string literal). Bare single-word filename stems and unquoted multi-word demo UI/log literals
/// in conceptual queries do NOT bypass example demotion.
fn has_explicit_example_target(
    candidate: &CandidateFile,
    query_str: &str,
    query: &QueryTokens,
    name_frequencies: &HashMap<String, usize>,
) -> bool {
    query_requests_examples(query)
        || has_slashed_path_target(&candidate.file_path, query)
        || has_exact_symbol_target(candidate, query_str, query, name_frequencies)
        || has_quoted_literal_target(candidate, query_str)
}

impl SearcherHandle {
    /// BM25 search over the committed index snapshot. Reads index/reader/field handles
    /// only — moved verbatim from the former `TantivySearchEngine::search`.
    pub fn search(&self, query_str: &str, limit: usize) -> Result<Vec<SearchResult>, String> {
        self.search_with_context(query_str, limit, &SearchQueryContext::default())
    }

    pub fn search_with_context(
        &self,
        query_str: &str,
        limit: usize,
        context: &SearchQueryContext,
    ) -> Result<Vec<SearchResult>, String> {
        self.search_with_context_in_scope(query_str, limit, context, None)
    }

    pub(crate) fn search_with_context_in_scope(
        &self,
        query_str: &str,
        limit: usize,
        context: &SearchQueryContext,
        workspace_scope: Option<&str>,
    ) -> Result<Vec<SearchResult>, String> {
        let search_started = std::time::Instant::now();
        let stored_scope = self.path_display.stored_scope(workspace_scope);
        let workspace_scope = stored_scope.as_deref();
        if query_str.len() > 10000 {
            return Err("Query too long".to_string());
        }
        let searcher = self.reader.searcher();
        let normalized_context = NormalizedSearchQueryContext::from_context(context);

        let mut query_parser = QueryParser::for_index(
            &self.index,
            vec![
                self.symbol_field,
                self.docstring_field,
                self.file_path_parts_field,
                self.literal_field,
                self.definition_body_field,
                self.reference_field,
                self.format_text_field,
            ],
        );

        query_parser.set_field_boost(self.symbol_field, 4.0);
        query_parser.set_field_boost(self.docstring_field, DOCSTRING_SCORE_BOOST);
        query_parser.set_field_boost(self.file_path_parts_field, 1.0);
        query_parser.set_field_boost(self.literal_field, LITERAL_SCORE_BOOST);
        query_parser.set_field_boost(self.definition_body_field, DEFINITION_BODY_SCORE_BOOST);
        query_parser.set_field_boost(self.reference_field, REFERENCE_SCORE_BOOST);
        query_parser.set_field_boost(self.format_text_field, 0.5);

        if query_str.trim().is_empty() {
            return Ok(Vec::new());
        }

        let query_tokens = QueryTokens::parse(query_str);
        let should_filter_inline_tests =
            !crate::config::get().should_include_test_code && !query_requests_tests(&query_tokens);
        let inline_test_filter = should_filter_inline_tests.then(|| {
            let root =
                crate::workspace::root_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));
            (
                crate::callers::test_code::TestCodeFilter::from_config(&root),
                root,
            )
        });
        let primary_fetch_limit = if inline_test_filter.is_some() {
            limit.max(16)
        } else {
            limit
        };

        // The shared tokenizer's plain term query. If the tokenizer found no identifier
        // terms, special characters become spaces. `None` means nothing is searchable.
        let plain_query = || -> Result<Option<Box<dyn Query>>, String> {
            let escaped = if query_tokens.is_empty() {
                query_str
                    .to_lowercase()
                    .chars()
                    .map(|c| {
                        if c.is_alphanumeric() || c.is_whitespace() {
                            c
                        } else {
                            ' '
                        }
                    })
                    .collect()
            } else {
                query_tokens.search_text().to_string()
            };
            if escaped.trim().is_empty() {
                return Ok(None);
            }
            match parse_query_catching_panic(|| query_parser.parse_query(&escaped)) {
                Some(Ok(q)) => Ok(Some(q)),
                // The plain fallback has no meaningful exclusion-only query.
                // Tantivy also reports this when its analyzer drops every token.
                Some(Err(tantivy::query::QueryParserError::AllButQueryForbidden)) | None => {
                    Ok(None)
                }
                Some(Err(e)) => Err(e.to_string()),
            }
        };

        let query = match parse_query_catching_panic(|| query_parser.parse_query(query_str)) {
            Some(Ok(q)) => q,
            // Primary parse failed or panicked (e.g. a bare `*` in tantivy 0.26).
            _ => match plain_query()? {
                Some(q) => q,
                None => return Ok(Vec::new()),
            },
        };

        let query = restrict_to_scope(query, self.file_path_field, workspace_scope)?;
        let top_docs = match searcher.search(
            &query,
            &TopDocs::with_limit(primary_fetch_limit).order_by_score(),
        ) {
            Ok(top_docs) => top_docs,
            // A parsed query can still fail to run: tantivy 0.27 turns `symbol:*` into an
            // exists query that requires a fast field. Search its plain terms instead.
            Err(_) => {
                let Some(plain) = plain_query()? else {
                    return Ok(Vec::new());
                };
                let plain = restrict_to_scope(plain, self.file_path_field, workspace_scope)?;
                searcher
                    .search(
                        &plain,
                        &TopDocs::with_limit(primary_fetch_limit).order_by_score(),
                    )
                    .map_err(|e| e.to_string())?
            }
        };

        let mut candidates = Vec::new();
        let mut seen_paths = HashSet::new();
        let mut accepted_addresses = HashSet::new();
        let mut candidate_decodes = 0usize;
        let mut skipped_duplicate_decodes = 0usize;

        for (score, doc_address) in top_docs {
            candidate_decodes += 1;
            let candidate = candidate_from_doc(&searcher, self, score, doc_address, 1.0)?;
            seen_paths.insert(candidate.file_path.clone());
            accepted_addresses.insert(doc_address);
            candidates.push(candidate);
        }

        if should_supplement_qualified_query(&query_tokens)
            && query_tokens.search_text().trim() != query_str.trim()
        {
            if let Some(Ok(token_query)) =
                parse_query_catching_panic(|| query_parser.parse_query(query_tokens.search_text()))
            {
                let token_query =
                    restrict_to_scope(token_query, self.file_path_field, workspace_scope)?;
                let supplemental_top_docs = searcher
                    .search(&token_query, &TopDocs::with_limit(limit).order_by_score())
                    .map_err(|e| e.to_string())?;
                for (score, doc_address) in supplemental_top_docs {
                    if accepted_addresses.contains(&doc_address) {
                        skipped_duplicate_decodes += 1;
                        continue;
                    }
                    candidate_decodes += 1;
                    let candidate = candidate_from_doc(
                        &searcher,
                        self,
                        score,
                        doc_address,
                        QUALIFIED_TOKEN_SUPPLEMENT_SCORE_WEIGHT,
                    )?;
                    if seen_paths.contains(&candidate.file_path) {
                        continue;
                    }
                    if has_owner_exact_symbol(&candidate, &query_tokens) {
                        // Rejected supplements must remain eligible for implementation recall.
                        accepted_addresses.insert(doc_address);
                        seen_paths.insert(candidate.file_path.clone());
                        candidates.push(candidate);
                    }
                }
            }
        }

        let recall_started = std::time::Instant::now();
        let primary_name_frequencies = symbol_name_frequencies(&candidates);
        let is_general_query = query_tokens.words().len() > 1
            && !candidates.iter().any(|candidate| {
                if is_example_path(&candidate.file_path) {
                    has_explicit_example_target(
                        candidate,
                        query_str,
                        &query_tokens,
                        &primary_name_frequencies,
                    )
                } else {
                    has_explicit_target(
                        candidate,
                        query_str,
                        &query_tokens,
                        &primary_name_frequencies,
                    )
                }
            });
        let has_auxiliary = candidates
            .iter()
            .any(|candidate| is_auxiliary_path(&candidate.file_path));
        let has_demoted_example = !query_requests_examples(&query_tokens)
            && candidates
                .iter()
                .any(|candidate| is_example_path(&candidate.file_path));
        let has_demoted_test = !query_requests_tests(&query_tokens)
            && candidates
                .iter()
                .any(|candidate| is_test_like_path(&candidate.file_path));
        if is_general_query && (has_auxiliary || has_demoted_example || has_demoted_test) {
            // The primary pool remains intact. This second pool prevents repeated generated
            // declarations, locale keys, tests/mocks, and `examples/` files from exhausting
            // recall before post-ranking runs.
            let mut clauses: Vec<(Occur, Box<dyn Query>)> = vec![(Occur::Must, query.box_clone())];
            if has_auxiliary {
                let auxiliary =
                    RegexQuery::from_pattern(AUXILIARY_PATH_PATTERN, self.file_path_field)
                        .map_err(|error| error.to_string())?;
                clauses.push((Occur::MustNot, Box::new(auxiliary)));
            }
            if has_demoted_example {
                let examples = RegexQuery::from_pattern(EXAMPLE_PATH_PATTERN, self.file_path_field)
                    .map_err(|error| error.to_string())?;
                clauses.push((Occur::MustNot, Box::new(examples)));
            }
            if has_demoted_test {
                for term in TEST_PATH_TERMS {
                    let query = TermQuery::new(
                        Term::from_field_text(self.file_path_parts_field, term),
                        IndexRecordOption::Basic,
                    );
                    clauses.push((Occur::MustNot, Box::new(query)));
                }
            }
            let implementation_query = BooleanQuery::new(clauses);
            for (score, address) in searcher
                .search(
                    &implementation_query,
                    &TopDocs::with_limit(limit.min(100)).order_by_score(),
                )
                .map_err(|error| error.to_string())?
            {
                if accepted_addresses.contains(&address) {
                    skipped_duplicate_decodes += 1;
                    continue;
                }
                candidate_decodes += 1;
                let candidate = candidate_from_doc(&searcher, self, score, address, 1.0)?;
                if seen_paths.insert(candidate.file_path.clone()) {
                    accepted_addresses.insert(address);
                    candidates.push(candidate);
                }
            }
        }
        if let Some(path_query) = explicit_path_recall_query(&query_tokens, self.file_path_field) {
            let path_query = BooleanQuery::new(vec![
                (Occur::Must, query.box_clone()),
                (Occur::Must, path_query),
            ]);
            for (score, address) in searcher
                .search(
                    &path_query,
                    &TopDocs::with_limit(limit.clamp(1, 64)).order_by_score(),
                )
                .map_err(|error| error.to_string())?
            {
                if accepted_addresses.contains(&address) {
                    continue;
                }
                candidate_decodes += 1;
                let candidate = candidate_from_doc(&searcher, self, score, address, 1.0)?;
                if seen_paths.insert(candidate.file_path.clone()) {
                    accepted_addresses.insert(address);
                    candidates.push(candidate);
                }
            }
        }
        let recall_elapsed = recall_started.elapsed();
        let ranking_started = std::time::Instant::now();
        let inline_splits: Vec<InlineTestSplit> = if let Some((filter, root)) = &inline_test_filter
        {
            candidates
                .iter_mut()
                .map(|candidate| strip_inline_test_items(candidate, filter, root))
                .collect()
        } else {
            Vec::new()
        };
        let name_frequencies = symbol_name_frequencies(&candidates);
        let mut results = Vec::new();

        for (candidate_index, candidate) in candidates.into_iter().enumerate() {
            let has_explicit_target =
                has_explicit_target(&candidate, query_str, &query_tokens, &name_frequencies);
            let is_example = is_example_path(&candidate.file_path);
            let explicit_example = is_example
                && has_explicit_example_target(
                    &candidate,
                    query_str,
                    &query_tokens,
                    &name_frequencies,
                );
            let mut path_weight: f32 = if is_test_like_path(&candidate.file_path)
                && !query_requests_tests(&query_tokens)
                && !has_explicit_path_target(&candidate.file_path, &query_tokens)
            {
                TEST_PATH_SCORE_WEIGHT
            } else if is_example && !explicit_example {
                EXAMPLE_PATH_SCORE_WEIGHT
            } else {
                1.0
            };
            if !has_explicit_target && is_auxiliary_path(&candidate.file_path) {
                path_weight = path_weight.min(AUXILIARY_PATH_SCORE_WEIGHT);
            }
            let all_symbols = candidate.symbols;

            // Matched-symbol selection. All-terms is the precision baseline, but agent
            // queries carry glue words ("definition", "handler") no symbol can match,
            // which used to classify nearly every multi-word query as fallback — killing
            // snippets and caller/callee annotations. Two promotions relax it:
            //  - exact name/sub-token subset: a query names the symbol directly;
            //  - partial coverage: in a 3+ term query, a symbol matching at least half
            //    the terms is matched (glue words no longer veto everything).
            // Selection is ordered by exact/boost/signal strength first, so the renderer's
            // symbol cap keeps the strongest evidence instead of line order.
            let mut scored_symbols: Vec<SymbolMatch<'_>> = all_symbols
                .iter()
                .filter_map(|sym| {
                    let frequency = name_frequencies
                        .get(&sym.name.to_lowercase())
                        .copied()
                        .unwrap_or(0);
                    score_symbol_match(sym, &query_tokens, &candidate.file_path, frequency)
                })
                .collect();
            scored_symbols.sort_by(|a, b| {
                (if query_tokens.is_identifier_lookup() {
                    std::cmp::Ordering::Equal
                } else {
                    b.term_match_count.cmp(&a.term_match_count)
                })
                .then(b.exact_boost_eligible.cmp(&a.exact_boost_eligible))
                .then(b.exact_hit.cmp(&a.exact_hit))
                .then(b.term_match_count.cmp(&a.term_match_count))
                .then(b.owner_match_count.cmp(&a.owner_match_count))
                .then(b.path_match_count.cmp(&a.path_match_count))
                .then_with(|| {
                    b.signal_score
                        .partial_cmp(&a.signal_score)
                        .unwrap_or(std::cmp::Ordering::Equal)
                })
                .then(a.symbol.range.start_line.cmp(&b.symbol.range.start_line))
            });

            // Matched-literal selection mirrors the symbol promotions: all-terms baseline,
            // plus an exact-value hit (a term that IS the whole literal, e.g. "8000") and
            // half-coverage for 3+ term queries (an error-message literal shouldn't be
            // vetoed by one glue word). Match decisions use `text`; `line` is carried
            // through for the detail view to render `[L<n>]`.
            let qualified_literal_hit =
                qualified_literal_exact_hit(&candidate.literals, &query_tokens);
            let matched_literals: Vec<ExtractedLiteral> = candidate
                .literals
                .into_iter()
                .filter(|lit| literal_matches_query(lit, &query_tokens))
                .collect();

            if let Some((filter, root)) = &inline_test_filter {
                let split = &inline_splits[candidate_index];
                if split.had_excluded && scored_symbols.is_empty() && matched_literals.is_empty() {
                    if let Some(prod_covered) = production_query_token_coverage(
                        filter,
                        root,
                        &candidate.file_path,
                        &query_tokens,
                    ) {
                        if prod_covered == 0 {
                            continue;
                        }
                        let excluded_had_hit = split.excluded_symbols.iter().any(|sym| {
                            let frequency = name_frequencies
                                .get(&sym.name.to_lowercase())
                                .copied()
                                .unwrap_or(0);
                            score_symbol_match(sym, &query_tokens, &candidate.file_path, frequency)
                                .is_some()
                        }) || split
                            .excluded_literals
                            .iter()
                            .any(|lit| literal_matches_query(lit, &query_tokens));
                        let min_prod_tokens = if query_tokens.tokens().len() == 2 {
                            2
                        } else {
                            partial_match_threshold(query_tokens.tokens().len())
                        };
                        if excluded_had_hit
                            && prod_covered < min_prod_tokens
                            && !has_explicit_path_target(&candidate.file_path, &query_tokens)
                        {
                            path_weight = path_weight.min(TEST_PATH_SCORE_WEIGHT);
                        }
                    }
                }
            }

            // Post-rank adjustment (see the constants above): an exact discriminative
            // symbol-name hit boosts the file, a bounded symbol-evidence multiplier blends in
            // owner/path/coverage signals, and a test/bench-looking path demotes it. Primary
            // BM25 still supplies the base candidate set; qualified-name supplemental hits can
            // add owner/exact candidates, then final results are truncated back to `limit`.
            let ranking_signal = scored_symbols.first().map(|scored| {
                let same_name_candidate_count = name_frequencies
                    .get(&scored.symbol.name.to_lowercase())
                    .copied()
                    .unwrap_or(1);
                SearchRankingSignal {
                    symbol_name: scored.symbol.name.clone(),
                    symbol_owner: scored.symbol.owner.clone(),
                    exact_name_hit: scored.exact_hit,
                    exact_boost_applied: scored.exact_boost_eligible,
                    matched_token_count: scored.term_match_count,
                    query_token_count: query_tokens.tokens().len(),
                    owner_match_count: scored.owner_match_count,
                    path_match_count: scored.path_match_count,
                    same_name_candidate_count,
                }
            });
            let exact_name_hit = scored_symbols
                .iter()
                .any(|scored| scored.exact_boost_eligible);
            let mut adjusted_score = candidate.raw_score;
            if exact_name_hit {
                adjusted_score *= EXACT_NAME_SCORE_BOOST;
            } else if ENABLE_QUALIFIED_LITERAL_BOOST && qualified_literal_hit.is_some() {
                // held pending Lever-B validation (run cms-perf-improve-20260615); field retained
                // for literal exposure (#2) + cross-path note (#4)
                adjusted_score *= QUALIFIED_LITERAL_SCORE_BOOST;
            }
            adjusted_score *= symbol_signal_multiplier(&scored_symbols);
            adjusted_score *= composite_coverage_multiplier(
                &all_symbols,
                &scored_symbols,
                &candidate.file_path,
                &query_tokens,
            );
            adjusted_score *= path_weight;
            adjusted_score += language_prior_adjustment(&candidate.file_path, &normalized_context);
            // Apply the filename preference after the language prior, so equally
            // named files retain the caller's language/extension preference. Demoted examples do
            // not receive a bare-stem path boost on conceptual queries.
            if has_explicit_path_target(&candidate.file_path, &query_tokens)
                && (!is_example || explicit_example)
            {
                adjusted_score *= EXACT_PATH_SCORE_BOOST;
            }
            let mut matched_symbols: Vec<ExtractedSymbol> = scored_symbols
                .into_iter()
                .map(|scored| scored.symbol.clone())
                .collect();
            // The doc ranked in via some field (symbol/docstring/path). If the symbol
            // selection is empty (e.g. matched via docstring or path tokens), fall
            // back to the file's own symbols so the detail view never renders an empty
            // file header (Child 03 — OR/AND render consistency).
            let symbol_fallback = matched_symbols.is_empty();
            if symbol_fallback {
                matched_symbols = all_symbols;
            }

            results.push(SearchResult {
                file_path: candidate.file_path,
                score: adjusted_score,
                total_lines: candidate.total_lines,
                matched_symbols,
                matched_literals,
                symbol_fallback,
                ranking_signal,
                qualified_literal_hit,
            });
        }

        // Re-sort by the adjusted scores (BM25 order only holds for the raw scores).
        results.sort_by(|a, b| {
            b.score
                .partial_cmp(&a.score)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then(a.file_path.cmp(&b.file_path))
        });
        results.truncate(limit);

        tracing::debug!(
            total_ms = search_started.elapsed().as_secs_f64() * 1000.0,
            implementation_recall_ms = recall_elapsed.as_secs_f64() * 1000.0,
            ranking_ms = ranking_started.elapsed().as_secs_f64() * 1000.0,
            candidate_decodes,
            skipped_duplicate_decodes,
            scope = workspace_scope.unwrap_or("all"),
            results = results.len(),
            "search candidate timings"
        );
        for result in &mut results {
            result.file_path = self
                .path_display
                .display(std::mem::take(&mut result.file_path));
        }

        Ok(results)
    }
}

#[cfg(test)]
mod tests {
    use crate::index::engine::SearchEngine;
    use crate::index::TantivySearchEngine;
    use std::fs;

    #[test]
    fn examples_are_demoted_behind_production_unless_explicitly_requested() {
        let dir = tempfile::tempdir().unwrap();
        let files = [
            (
                "examples/3d/solari.rs",
                concat!(
                    "/// Solari raytracing blas light demo.\n",
                    "pub fn setup_solari_demo_scene() {\n",
                    "    let _ = \"solari raytracing blas light\";\n",
                    "}\n",
                    "pub fn solari_raytracing_light() {}\n",
                ),
            ),
            (
                "crates/bevy_solari/src/scene/blas.rs",
                concat!(
                    "/// Build bottom-level acceleration structures for Solari raytracing lights.\n",
                    "pub fn build_solari_blas_light() {}\n",
                ),
            ),
            (
                "examples/helpers/theme.rs",
                concat!(
                    "/// Color picker theme helper example.\n",
                    "pub fn theme_color_picker_demo() {}\n",
                ),
            ),
            (
                "crates/bevy_feathers/src/dark_theme.rs",
                concat!(
                    "/// Dark theme tokens for the feathers color picker.\n",
                    "pub fn create_dark_theme() {}\n",
                ),
            ),
        ];
        let mut abs_paths = Vec::new();
        for (rel, body) in files {
            let full = dir.path().join(rel);
            fs::create_dir_all(full.parent().unwrap()).unwrap();
            fs::write(&full, body).unwrap();
            abs_paths.push(full.to_string_lossy().into_owned());
        }
        let mut engine =
            TantivySearchEngine::new(dir.path().join("index").to_str().unwrap()).unwrap();
        let refs: Vec<&str> = abs_paths.iter().map(String::as_str).collect();
        engine.index_files(&refs).unwrap();

        // Conceptual queries rank production crates ahead of `examples/` even when an example's
        // filename stem (`solari`, `theme`) appears in the query.
        let solari = engine.search("solari raytracing blas light", 10).unwrap();
        assert!(
            solari[0]
                .file_path
                .ends_with("crates/bevy_solari/src/scene/blas.rs"),
            "expected production blas.rs first, got: {:#?}",
            solari
                .iter()
                .map(|r| (&r.file_path, r.score))
                .collect::<Vec<_>>()
        );

        let theme = engine.search("color picker theme", 10).unwrap();
        assert!(
            theme[0]
                .file_path
                .ends_with("crates/bevy_feathers/src/dark_theme.rs"),
            "expected production dark_theme.rs first, got: {:#?}",
            theme
                .iter()
                .map(|r| (&r.file_path, r.score))
                .collect::<Vec<_>>()
        );

        // Explicit example queries, slashed paths, and exact example symbols bypass demotion.
        let explicit_word = engine.search("solari example", 10).unwrap();
        assert!(
            explicit_word[0]
                .file_path
                .ends_with("examples/3d/solari.rs"),
            "expected example first for 'solari example', got: {:#?}",
            explicit_word
                .iter()
                .map(|r| (&r.file_path, r.score))
                .collect::<Vec<_>>()
        );

        let explicit_path = engine.search("examples/3d/solari.rs", 10).unwrap();
        assert!(
            explicit_path[0]
                .file_path
                .ends_with("examples/3d/solari.rs"),
            "expected example first for explicit path, got: {:#?}",
            explicit_path
                .iter()
                .map(|r| (&r.file_path, r.score))
                .collect::<Vec<_>>()
        );

        let explicit_symbol = engine.search("setup_solari_demo_scene", 10).unwrap();
        assert!(
            explicit_symbol[0]
                .file_path
                .ends_with("examples/3d/solari.rs"),
            "expected example first for exact symbol, got: {:#?}",
            explicit_symbol
                .iter()
                .map(|r| (&r.file_path, r.score))
                .collect::<Vec<_>>()
        );

        let quoted_literal = engine
            .search("\"solari raytracing blas light\"", 10)
            .unwrap();
        assert!(
            quoted_literal[0]
                .file_path
                .ends_with("examples/3d/solari.rs"),
            "expected example first for quoted literal, got: {:#?}",
            quoted_literal
                .iter()
                .map(|r| (&r.file_path, r.score))
                .collect::<Vec<_>>()
        );
    }
}
