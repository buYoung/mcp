//! Cross-cutting snapshot symbol state plus call-site attribution: the per-name symbol
//! index built once from the codemap snapshot, and the attribution helpers that map a
//! scan hit to its enclosing definition and exclude same-named-definition ranges.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::{OnceLock, RwLock};

use crate::parser::{ExtractedFile, ExtractedSymbol, LocalBinding};

use super::scan::ScanHit;

/// A per-symbol view of where every snapshot symbol of a given name lives, used to
/// resolve a bare callee name to its qualified form and to count definitions.
pub(super) struct SymbolIndex<'a> {
    backing: SymbolDefinitionsBacking<'a>,
    test_filter: Option<&'a super::test_code::TestCodeFilter>,
    macro_files: HashMap<&'a str, &'a crate::parser::MacroExpansionInfo>,
}

enum SymbolDefinitionsBacking<'a> {
    Owned(HashMap<&'a str, SymbolDefinitions<'a>>),
    Shared {
        snapshot: &'a [std::sync::Arc<ExtractedFile>],
        by_name: &'a CallableSymbolIndex,
        included: RwLock<HashMap<Box<str>, Vec<usize>>>,
    },
}

struct SymbolDefinitions<'a> {
    candidates: Vec<(&'a ExtractedFile, &'a ExtractedSymbol)>,
    included: OnceLock<Vec<usize>>,
}

impl<'a> SymbolIndex<'a> {
    pub(super) fn from_lookup(
        snapshot: &'a [std::sync::Arc<ExtractedFile>],
        call_lookup: &'a CallLookup,
        test_filter: Option<&'a super::test_code::TestCodeFilter>,
    ) -> Self {
        Self {
            backing: SymbolDefinitionsBacking::Shared {
                snapshot,
                by_name: call_lookup.callable_symbols(snapshot),
                included: RwLock::new(HashMap::new()),
            },
            test_filter,
            macro_files: call_lookup.macro_files(snapshot),
        }
    }

    pub(super) fn is_active_line(&self, path: &str, line: usize) -> bool {
        self.macro_files
            .get(path)
            .is_none_or(|info| info.is_active_line(line))
    }
    pub(super) fn includes(&self, path: &str, range: &crate::parser::CodeRange) -> bool {
        self.test_filter
            .is_none_or(|filter| !filter.is_excluded(path, range))
    }

    pub(super) fn definitions(&self, name: &str) -> Vec<(&'a ExtractedFile, &'a ExtractedSymbol)> {
        match &self.backing {
            SymbolDefinitionsBacking::Owned(by_name) => {
                let Some(definitions) = by_name.get(name) else {
                    return Vec::new();
                };
                if self.test_filter.is_none() {
                    return definitions.candidates.clone();
                }
                definitions
                    .included
                    .get_or_init(|| {
                        definitions
                            .candidates
                            .iter()
                            .enumerate()
                            .filter_map(|(index, (file, symbol))| {
                                self.includes(&file.file_path, &symbol.range)
                                    .then_some(index)
                            })
                            .collect()
                    })
                    .iter()
                    .map(|&index| definitions.candidates[index])
                    .collect()
            }
            SymbolDefinitionsBacking::Shared {
                snapshot,
                by_name,
                included,
            } => {
                let Some(positions) = by_name.get(name) else {
                    return Vec::new();
                };
                if self.test_filter.is_none() {
                    return positions
                        .iter()
                        .filter_map(|&(file_idx, sym_idx)| {
                            let file = snapshot.get(file_idx)?;
                            let symbol = file.symbols.get(sym_idx)?;
                            Some((&**file, symbol))
                        })
                        .collect();
                }
                if let Ok(cache) = included.read() {
                    if let Some(kept) = cache.get(name) {
                        return kept
                            .iter()
                            .filter_map(|&idx| {
                                let &(file_idx, sym_idx) = positions.get(idx)?;
                                let file = snapshot.get(file_idx)?;
                                let symbol = file.symbols.get(sym_idx)?;
                                Some((&**file, symbol))
                            })
                            .collect();
                    }
                }
                let kept: Vec<usize> = positions
                    .iter()
                    .enumerate()
                    .filter_map(|(idx, &(file_idx, sym_idx))| {
                        let file = snapshot.get(file_idx)?;
                        let symbol = file.symbols.get(sym_idx)?;
                        self.includes(&file.file_path, &symbol.range).then_some(idx)
                    })
                    .collect();
                let resolved = kept
                    .iter()
                    .filter_map(|&idx| {
                        let &(file_idx, sym_idx) = positions.get(idx)?;
                        let file = snapshot.get(file_idx)?;
                        let symbol = file.symbols.get(sym_idx)?;
                        Some((&**file, symbol))
                    })
                    .collect();
                if let Ok(mut cache) = included.write() {
                    cache.entry(name.into()).or_insert(kept);
                }
                resolved
            }
        }
    }

    pub(super) fn function_definition_count(&self, name: &str) -> usize {
        self.definitions(name)
            .iter()
            .filter(|(_, symbol)| symbol.kind == "fn")
            .count()
    }
}

type ModuleSymbolIndex = HashMap<Box<str>, Vec<(usize, usize)>>;
type CallableSymbolIndex = HashMap<Box<str>, Vec<(usize, usize)>>;
type CppMethodIndex = HashMap<(Box<str>, Box<str>), Vec<(usize, usize)>>;

/// Snapshot-level C/C++ and filename lookups built once per generation and reused across
/// per-request resolvers.
#[derive(Debug, Default)]
pub(super) struct CachedCppLookups {
    pub(super) by_file_name: HashMap<Box<str>, Vec<usize>>,
    pub(super) functions: HashMap<Box<str>, Vec<(usize, usize)>>,
    pub(super) cpp_classes: HashMap<Box<str>, Vec<(usize, usize)>>,
    pub(super) cpp_methods: CppMethodIndex,
}

impl CachedCppLookups {
    pub(super) fn build(snapshot: &[std::sync::Arc<ExtractedFile>]) -> Self {
        let mut lookups = Self::default();
        for (file_idx, file) in snapshot.iter().enumerate() {
            if let Some(name) = Path::new(&file.file_path)
                .file_name()
                .and_then(|name| name.to_str())
            {
                lookups
                    .by_file_name
                    .entry(name.into())
                    .or_default()
                    .push(file_idx);
            }
            if matches!(
                crate::lang::spec_for_path(Path::new(&file.file_path))
                    .map(|spec| spec.language_name()),
                Some("c" | "cpp")
            ) {
                for (sym_idx, symbol) in file.symbols.iter().enumerate() {
                    match (symbol.kind.as_str(), symbol.owner.as_deref()) {
                        ("fn", None) => lookups
                            .functions
                            .entry(symbol.name.as_str().into())
                            .or_default()
                            .push((file_idx, sym_idx)),
                        ("fn", Some(owner)) => lookups
                            .cpp_methods
                            .entry((owner.into(), symbol.name.as_str().into()))
                            .or_default()
                            .push((file_idx, sym_idx)),
                        ("class" | "struct", _) => lookups
                            .cpp_classes
                            .entry(symbol.name.as_str().into())
                            .or_default()
                            .push((file_idx, sym_idx)),
                        _ => {}
                    }
                }
            }
        }
        lookups
    }
}

/// Indexed files by the names their recorded calls and imports use. Built once per published
/// generation, so a live caller lookup visits only the files that can hold a caller.
#[derive(Debug, Clone, Default)]
pub(crate) struct CallLookup {
    /// Snapshot positions, ascending, of the files whose recorded calls use each name.
    files_by_call: HashMap<Box<str>, Vec<usize>>,
    /// Snapshot positions, ascending, of the files importing each declared name.
    files_by_import: HashMap<Box<str>, Vec<usize>>,
    /// Caller-scanned files without recorded calls, or outside source resolution, which a scan
    /// reads by text.
    unrecorded: Vec<usize>,
    /// Supported files by workspace-relative path, for O(1) per-request lookup.
    files_by_path: HashMap<Box<str>, usize>,
    /// Snapshot positions of files with active macro expansion info.
    macro_file_positions: Vec<usize>,
    /// Rust/Go symbols by name as `(file_index, symbol_index)`, built on first module lookup.
    module_symbols: std::sync::Arc<OnceLock<ModuleSymbolIndex>>,
    /// Callable symbols (`fn`/`method`) by name as `(file_index, symbol_index)`, built lazily.
    callable_symbols: std::sync::Arc<OnceLock<CallableSymbolIndex>>,
    /// C/C++ declarations and filename suffix lookups, built lazily on first C/C++ lookup.
    cpp_lookups: std::sync::Arc<OnceLock<CachedCppLookups>>,
    /// Names of indexed container/type declarations, built on first receiver-type check.
    type_names: std::sync::Arc<OnceLock<HashSet<Box<str>>>>,
    /// Names declared or imported in the snapshot, with whether a trait/interface has the name.
    declared_names: std::sync::Arc<OnceLock<HashMap<Box<str>, bool>>>,
    /// Language-partitioned call and owner file frequencies, built lazily on first callee trailer.
    callee_fan_in: std::sync::Arc<OnceLock<CalleeFanIn>>,
}

/// Snapshot-wide language-partitioned call and owner file counts for ranking specific domain
/// callees ahead of ubiquitous infrastructure primitives in `outside_callees`.
#[derive(Debug, Default)]
pub(crate) struct CalleeFanIn {
    files_by_language: HashMap<&'static str, usize>,
    call_files: HashMap<&'static str, HashMap<Box<str>, usize>>,
    free_call_files: HashMap<&'static str, HashMap<Box<str>, usize>>,
    owner_files: HashMap<&'static str, HashMap<Box<str>, usize>>,
}

fn base_owner_ident(owner: &str) -> &str {
    let before_generic = owner.split('<').next().unwrap_or(owner).trim();
    before_generic
        .rsplit([':', '.'])
        .find(|part| !part.is_empty())
        .unwrap_or(before_generic)
}

fn is_owner_ident_token(token: &str) -> bool {
    !token.is_empty()
        && !matches!(
            token,
            "self"
                | "Self"
                | "mut"
                | "ref"
                | "dyn"
                | "impl"
                | "fn"
                | "const"
                | "pub"
                | "crate"
                | "super"
                | "let"
                | "var"
                | "type"
                | "struct"
                | "enum"
                | "trait"
                | "interface"
        )
}

fn push_type_tokens<'a>(text: &'a str, out: &mut HashSet<&'a str>) {
    for token in text.split(|c: char| !(c.is_alphanumeric() || c == '_')) {
        if is_owner_ident_token(token) {
            out.insert(token);
        }
    }
}

impl CalleeFanIn {
    fn build(snapshot: &[std::sync::Arc<ExtractedFile>]) -> Self {
        let mut fan_in = Self::default();
        for file in snapshot {
            let Some(lang) = language_family(Path::new(&file.file_path)) else {
                continue;
            };
            *fan_in.files_by_language.entry(lang).or_default() += 1;

            let mut seen_calls: HashSet<&str> = HashSet::new();
            let mut seen_free_calls: HashSet<&str> = HashSet::new();
            let mut seen_owners: HashSet<&str> = HashSet::new();

            for symbol in &file.symbols {
                if let Some(owner) = symbol.owner.as_deref() {
                    let base = base_owner_ident(owner);
                    if is_owner_ident_token(base) {
                        seen_owners.insert(base);
                    }
                }
                if crate::declarations::container(symbol) && is_owner_ident_token(&symbol.name) {
                    seen_owners.insert(symbol.name.as_str());
                }
            }
            if let Some(navigation) = &file.navigation {
                for call in &navigation.calls {
                    seen_calls.insert(call.name.as_str());
                    if let Some(receiver) = call.receiver.as_deref() {
                        push_type_tokens(receiver, &mut seen_owners);
                    } else {
                        seen_free_calls.insert(call.name.as_str());
                    }
                }
                for import in &navigation.imports {
                    if let Some(imported) = import.imported_name.as_deref() {
                        if is_owner_ident_token(imported) {
                            seen_owners.insert(imported);
                        }
                    }
                    if is_owner_ident_token(&import.local_name) {
                        seen_owners.insert(import.local_name.as_str());
                    }
                }
                for binding in &navigation.local_bindings {
                    if let Some(ty) = binding.type_name.as_deref() {
                        push_type_tokens(ty, &mut seen_owners);
                    }
                    if let Some(ty) = binding.value_type.as_deref() {
                        push_type_tokens(ty, &mut seen_owners);
                    }
                }
                for reference in &navigation.references {
                    if is_owner_ident_token(&reference.name) {
                        seen_owners.insert(reference.name.as_str());
                    }
                }
            }

            let call_map = fan_in.call_files.entry(lang).or_default();
            for name in seen_calls {
                if let Some(count) = call_map.get_mut(name) {
                    *count += 1;
                } else {
                    call_map.insert(name.into(), 1);
                }
            }
            let free_map = fan_in.free_call_files.entry(lang).or_default();
            for name in seen_free_calls {
                if let Some(count) = free_map.get_mut(name) {
                    *count += 1;
                } else {
                    free_map.insert(name.into(), 1);
                }
            }
            let owner_map = fan_in.owner_files.entry(lang).or_default();
            for owner in seen_owners {
                if let Some(count) = owner_map.get_mut(owner) {
                    *count += 1;
                } else {
                    owner_map.insert(owner.into(), 1);
                }
            }
        }
        fan_in
    }

    pub(crate) fn language_file_count(&self, target_path: &str) -> usize {
        language_family(Path::new(target_path))
            .and_then(|lang| self.files_by_language.get(lang).copied())
            .unwrap_or(0)
    }

    /// Estimated workspace file fan-in for a resolved callee definition:
    /// - for methods (`owner = Some(T)`): bounded by `min(files calling method name, files referencing owner T)`,
    ///   preserving generic method names (`new`, `update`) on rare domain owners while flagging
    ///   ubiquitous framework primitives (`Entity::read`, `Context::spawn`);
    /// - for free functions (`owner = None`): distinct files invoking the name unqualified.
    pub(crate) fn effective_fan_in(&self, target_path: &str, symbol: &ExtractedSymbol) -> usize {
        let Some(lang) = language_family(Path::new(target_path)) else {
            return 0;
        };
        match symbol.owner.as_deref() {
            Some(owner) => {
                let calls = self
                    .call_files
                    .get(lang)
                    .and_then(|map| map.get(symbol.name.as_str()))
                    .copied()
                    .unwrap_or(0);
                let owners = self
                    .owner_files
                    .get(lang)
                    .and_then(|map| map.get(base_owner_ident(owner)))
                    .copied()
                    .unwrap_or(0);
                calls.min(owners.max(1))
            }
            None => self
                .free_call_files
                .get(lang)
                .and_then(|map| map.get(symbol.name.as_str()))
                .copied()
                .unwrap_or(0),
        }
    }
}

impl CallLookup {
    pub(crate) fn build(snapshot: &[std::sync::Arc<ExtractedFile>]) -> Self {
        let mut lookup = Self::default();
        for (position, file) in snapshot.iter().enumerate() {
            let is_supported = super::resolution::supports(&file.file_path);
            if is_supported {
                lookup
                    .files_by_path
                    .insert(file.file_path.as_str().into(), position);
            }
            if file
                .macro_expansion()
                .is_some_and(|info| info.is_expanded())
            {
                lookup.macro_file_positions.push(position);
            }
            if (file.navigation.is_none() || !is_supported)
                && crate::lang::supports_caller_scan(Path::new(&file.file_path))
            {
                lookup.unrecorded.push(position);
            }
            let Some(navigation) = &file.navigation else {
                continue;
            };
            let add = |map: &mut HashMap<Box<str>, Vec<usize>>, name: &str| {
                let positions = map.entry(name.into()).or_default();
                if positions.last() != Some(&position) {
                    positions.push(position);
                }
            };
            for call in &navigation.calls {
                add(&mut lookup.files_by_call, &call.name);
            }
            for name in navigation
                .imports
                .iter()
                .filter_map(|import| import.imported_name.as_deref())
            {
                add(&mut lookup.files_by_import, name);
            }
        }
        lookup
    }

    pub(crate) fn file_index(&self, path: &str) -> Option<usize> {
        self.files_by_path.get(path).copied()
    }

    pub(crate) fn callee_fan_in(&self, snapshot: &[std::sync::Arc<ExtractedFile>]) -> &CalleeFanIn {
        self.callee_fan_in
            .get_or_init(|| CalleeFanIn::build(snapshot))
    }

    pub(super) fn has_navigation_calls(&self) -> bool {
        !self.files_by_call.is_empty()
    }

    pub(super) fn callable_symbols(
        &self,
        snapshot: &[std::sync::Arc<ExtractedFile>],
    ) -> &CallableSymbolIndex {
        self.callable_symbols.get_or_init(|| {
            let mut by_name: CallableSymbolIndex = HashMap::new();
            for (file_idx, file) in snapshot.iter().enumerate() {
                for (sym_idx, symbol) in file.symbols.iter().enumerate() {
                    if is_callable_symbol(symbol) {
                        by_name
                            .entry(symbol.name.as_str().into())
                            .or_default()
                            .push((file_idx, sym_idx));
                    }
                }
            }
            by_name
        })
    }

    pub(super) fn cpp_lookups(
        &self,
        snapshot: &[std::sync::Arc<ExtractedFile>],
    ) -> &CachedCppLookups {
        self.cpp_lookups
            .get_or_init(|| CachedCppLookups::build(snapshot))
    }

    pub(super) fn macro_files<'a>(
        &self,
        snapshot: &'a [std::sync::Arc<ExtractedFile>],
    ) -> HashMap<&'a str, &'a crate::parser::MacroExpansionInfo> {
        self.macro_file_positions
            .iter()
            .filter_map(|&pos| {
                let file = snapshot.get(pos)?;
                let info = file.macro_expansion().filter(|info| info.is_expanded())?;
                Some((file.file_path.as_str(), info))
            })
            .collect()
    }

    pub(super) fn module_symbols(
        &self,
        snapshot: &[std::sync::Arc<ExtractedFile>],
    ) -> &HashMap<Box<str>, Vec<(usize, usize)>> {
        self.module_symbols.get_or_init(|| {
            let mut by_name: HashMap<Box<str>, Vec<(usize, usize)>> = HashMap::new();
            for (file_idx, file) in snapshot.iter().enumerate() {
                if !super::resolution::supports_modules(&file.file_path) {
                    continue;
                }
                for (sym_idx, symbol) in file.symbols.iter().enumerate() {
                    by_name
                        .entry(symbol.name.as_str().into())
                        .or_default()
                        .push((file_idx, sym_idx));
                }
            }
            by_name
        })
    }

    pub(super) fn type_names(
        &self,
        snapshot: &[std::sync::Arc<ExtractedFile>],
    ) -> &HashSet<Box<str>> {
        self.type_names.get_or_init(|| {
            snapshot
                .iter()
                .flat_map(|file| &file.symbols)
                .filter(|symbol| crate::declarations::container(symbol))
                .map(|symbol| symbol.name.as_str().into())
                .collect()
        })
    }

    pub(super) fn declared_names(
        &self,
        snapshot: &[std::sync::Arc<ExtractedFile>],
    ) -> &HashMap<Box<str>, bool> {
        self.declared_names.get_or_init(|| {
            let mut names: HashMap<Box<str>, bool> = HashMap::new();
            for file in snapshot {
                for symbol in &file.symbols {
                    let is_contract = matches!(symbol.kind.as_str(), "trait" | "interface");
                    if let Some(existing) = names.get_mut(symbol.name.as_str()) {
                        *existing |= is_contract;
                    } else {
                        names.insert(symbol.name.as_str().into(), is_contract);
                    }
                }
                for import in file.navigation.iter().flat_map(|nav| &nav.imports) {
                    if !names.contains_key(import.local_name.as_str()) {
                        names.insert(import.local_name.as_str().into(), false);
                    }
                }
            }
            names
        })
    }

    /// Ascending snapshot positions of the files whose recorded calls use one of `calls` or that
    /// import one of `imports`, plus, with `with_unrecorded`, the files read by text.
    pub(super) fn files<'n>(
        &self,
        calls: impl IntoIterator<Item = &'n str>,
        imports: impl IntoIterator<Item = &'n str>,
        with_unrecorded: bool,
    ) -> Vec<usize> {
        let mut positions: Vec<usize> = calls
            .into_iter()
            .filter_map(|name| self.files_by_call.get(name))
            .chain(
                imports
                    .into_iter()
                    .filter_map(|name| self.files_by_import.get(name)),
            )
            .flatten()
            .copied()
            .chain(
                with_unrecorded
                    .then_some(&self.unrecorded)
                    .into_iter()
                    .flatten()
                    .copied(),
            )
            .collect();
        positions.sort_unstable();
        positions.dedup();
        positions
    }
}

#[derive(Default)]
pub(super) struct NavigationIndex<'a> {
    pub(super) has_calls: bool,
    call_lookup: Option<&'a CallLookup>,
    files_by_path: Option<HashMap<&'a str, usize>>,
}

impl<'a> NavigationIndex<'a> {
    pub(super) fn file_index(&self, path: &str) -> Option<usize> {
        if let Some(lookup) = self.call_lookup {
            if let Some(idx) = lookup.file_index(path) {
                return Some(idx);
            }
        }
        self.files_by_path
            .as_ref()
            .and_then(|by_path| by_path.get(path).copied())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SourceHintResolution {
    UnsupportedSourceForm,
    SourceUnresolved,
}

pub(super) fn build_symbol_index<'a>(
    snapshot: &'a [std::sync::Arc<ExtractedFile>],
    test_filter: Option<&'a super::test_code::TestCodeFilter>,
) -> SymbolIndex<'a> {
    let mut by_name: HashMap<&str, SymbolDefinitions<'_>> = HashMap::new();
    for file in snapshot {
        for symbol in file
            .symbols
            .iter()
            .filter(|symbol| is_callable_symbol(symbol))
        {
            by_name
                .entry(&symbol.name)
                .or_insert_with(|| SymbolDefinitions {
                    candidates: Vec::new(),
                    included: OnceLock::new(),
                })
                .candidates
                .push((file, symbol));
        }
    }
    SymbolIndex {
        backing: SymbolDefinitionsBacking::Owned(by_name),
        test_filter,
        // Expanded files keep original-source calls on active lines only; scan hits elsewhere
        // in them are discarded through this map.
        macro_files: snapshot
            .iter()
            .filter_map(|file| {
                Some((
                    file.file_path.as_str(),
                    file.macro_expansion().filter(|info| info.is_expanded())?,
                ))
            })
            .collect(),
    }
}

pub(super) fn build_navigation_index<'a>(
    snapshot: &'a [std::sync::Arc<ExtractedFile>],
    call_lookup: Option<&'a CallLookup>,
) -> NavigationIndex<'a> {
    if let Some(lookup) = call_lookup {
        return NavigationIndex {
            has_calls: lookup.has_navigation_calls(),
            call_lookup: Some(lookup),
            files_by_path: None,
        };
    }
    let has_calls = snapshot.iter().any(|file| {
        file.navigation
            .as_ref()
            .is_some_and(|navigation| !navigation.calls.is_empty())
    });
    let files_by_path = snapshot
        .iter()
        .enumerate()
        .map(|(file_index, file)| (file.file_path.as_str(), file_index))
        .collect();
    NavigationIndex {
        has_calls,
        call_lookup: None,
        files_by_path: Some(files_by_path),
    }
}

fn is_callable_symbol(sym: &ExtractedSymbol) -> bool {
    sym.kind == "fn" || sym.kind == "method"
}

pub(super) fn lookup_global_callable_candidates<'a>(
    name: &str,
    index: &'a SymbolIndex<'a>,
) -> Vec<(&'a ExtractedFile, &'a ExtractedSymbol)> {
    index.definitions(name)
}

/// Name-only fallback must not join unrelated language runtimes, or Rust/C-family
/// object member access to a free function. Module-qualified calls remain eligible.
pub(super) fn definition_is_compatible(
    source_path: &str,
    is_member_access: bool,
    definition_path: &str,
    symbol: &ExtractedSymbol,
) -> bool {
    let language = language_family(Path::new(source_path));
    language == language_family(Path::new(definition_path))
        && !(is_member_access
            && matches!(language, Some("rust" | "c_family"))
            && symbol.owner.is_none())
}

pub(crate) fn language_family(path: &Path) -> Option<&'static str> {
    crate::lang::spec_for_path(path).map(|spec| match spec.language_name() {
        "javascript" | "typescript" | "vue" | "astro" | "svelte" => "ecmascript",
        "c" | "cpp" => "c_family",
        language => language,
    })
}

pub(super) fn lookup_compatible_candidates<'a>(
    name: &str,
    source_path: &str,
    is_member_access: bool,
    index: &'a SymbolIndex<'a>,
) -> Vec<(&'a ExtractedFile, &'a ExtractedSymbol)> {
    lookup_global_callable_candidates(name, index)
        .into_iter()
        .filter(|(file, symbol)| {
            definition_is_compatible(source_path, is_member_access, &file.file_path, symbol)
        })
        .collect()
}

pub(super) fn infer_owner_hint(receiver: &str, locals: &[LocalBinding]) -> Option<String> {
    locals
        .iter()
        .find(|binding| binding.name == receiver)
        .and_then(|binding| {
            binding
                .value_type
                .clone()
                .or_else(|| binding.type_name.clone())
        })
}

pub(super) fn lookup_by_owner_and_name<'a>(
    owner: &str,
    name: &str,
    index: &'a SymbolIndex<'a>,
) -> Vec<(&'a ExtractedFile, &'a ExtractedSymbol)> {
    lookup_global_callable_candidates(name, index)
        .into_iter()
        .filter(|(_, sym)| sym.owner.as_deref() == Some(owner))
        .collect()
}

fn normalize_relative_path(path: &Path) -> String {
    path.components()
        .filter_map(|component| match component {
            std::path::Component::Normal(part) => Some(part.to_string_lossy().to_string()),
            std::path::Component::ParentDir => Some("..".to_string()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("/")
}

fn source_candidate_paths(
    importing_file: &str,
    source: &str,
) -> Result<Vec<String>, SourceHintResolution> {
    if !(source.starts_with("./") || source.starts_with("../")) {
        return Err(SourceHintResolution::UnsupportedSourceForm);
    }
    let base_dir = Path::new(importing_file)
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_default();
    let base = base_dir.join(source);
    const SCRIPT_EXTENSIONS: [&str; 4] = ["ts", "tsx", "js", "jsx"];
    let extensions: &[&str] = match Path::new(importing_file)
        .extension()
        .and_then(|extension| extension.to_str())
    {
        Some("cs") => &["cs"],
        Some("php") => &["php"],
        Some("rb") => &["rb"],
        Some("lua") => &["lua"],
        _ => &SCRIPT_EXTENSIONS,
    };
    let mut candidates = Vec::new();
    if base.extension().is_some() {
        candidates.push(normalize_relative_path(&base));
    } else {
        for ext in extensions {
            candidates.push(normalize_relative_path(&base.with_extension(ext)));
        }
        for ext in extensions {
            candidates.push(normalize_relative_path(&base.join(format!("index.{ext}"))));
        }
    }
    Ok(candidates)
}

pub(super) fn lookup_source_hint_candidates<'a>(
    name: &str,
    importing_file: &str,
    source: &str,
    snapshot: &'a [std::sync::Arc<ExtractedFile>],
    navigation_index: &NavigationIndex<'_>,
) -> Result<Vec<(&'a ExtractedFile, &'a ExtractedSymbol)>, SourceHintResolution> {
    let candidates = source_candidate_paths(importing_file, source)?;
    let matched_files: Vec<usize> = candidates
        .iter()
        .filter_map(|candidate| navigation_index.file_index(candidate))
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    if matched_files.len() != 1 {
        return Err(SourceHintResolution::SourceUnresolved);
    }
    let file_index = matched_files[0];
    let file = &snapshot[file_index];
    Ok(file
        .symbols
        .iter()
        .filter(|sym| sym.name == name && is_callable_symbol(sym) && sym.flags.is_exported)
        .map(|sym| (&**file, sym))
        .collect())
}

/// Whether a hit falls inside the line range of ANY `fn` definition carrying `name` in the
/// hit's own file. A definition header (`fn name(`) classifies as a call site, and a call
/// inside a same-named body is (self-)recursion — both must be filtered from caller lists.
/// For a unique name this is exactly the old own-range exclusion; for a common name it also
/// covers the sibling definitions.
pub(super) fn is_within_same_named_fn(hit: &ScanHit, name: &str, index: &SymbolIndex<'_>) -> bool {
    index.definitions(name).iter().any(|(file, def)| {
        def.kind == "fn"
            && file.file_path == hit.file_path
            && def.range.start_line <= hit.line_number
            && hit.line_number <= def.range.end_line_inclusive()
    })
}

/// The innermost `fn`-scope symbol whose inclusive line range contains `line` in `file`.
/// Smallest span wins (innermost nesting), tie-broken by `range_strictly_contains`. The
/// inclusive test (`start <= line <= end`) keeps single-line callables attributable.
pub(super) fn enclosing_fn(file: &ExtractedFile, line: usize) -> Option<&ExtractedSymbol> {
    let mut best: Option<&ExtractedSymbol> = None;
    for sym in &file.symbols {
        if sym.kind != "fn" {
            continue;
        }
        let (start, end) = (sym.range.start_line, sym.range.end_line_inclusive());
        if start <= line && line <= end {
            best = match best {
                None => Some(sym),
                Some(current) => {
                    // Prefer the strictly-inner one; on equal spans keep the first found.
                    if crate::parser::range_strictly_contains(&current.range, &sym.range) {
                        Some(sym)
                    } else {
                        Some(current)
                    }
                }
            };
        }
    }
    best
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::callers::fixtures::{file, sym};

    #[test]
    fn test_enclosing_fn_inclusive_single_line() {
        // A one-line arrow function: start == end. The inclusive test must attribute a call
        // on that exact line to it (the strict-contains test would drop it).
        let f = file(
            "a.ts",
            vec![
                sym("handler", "fn", 10, 10, None),
                sym("outer", "fn", 1, 50, None),
            ],
        );
        let encl = enclosing_fn(&f, 10).unwrap();
        // The innermost (smallest span) wins: handler (10-10), not outer (1-50).
        assert_eq!(encl.name, "handler");
    }

    #[test]
    fn test_enclosing_fn_innermost_wins() {
        let f = file(
            "a.rs",
            vec![
                sym("outer", "fn", 1, 100, None),
                sym("inner", "fn", 40, 60, None),
            ],
        );
        assert_eq!(enclosing_fn(&f, 50).unwrap().name, "inner");
        assert_eq!(enclosing_fn(&f, 5).unwrap().name, "outer");
        assert!(enclosing_fn(&f, 200).is_none());
    }

    #[test]
    fn relative_import_candidates_follow_the_importing_language() {
        for (importing_file, expected, unexpected) in [
            ("src/use.cs", "src/target.cs", "src/target.ts"),
            ("src/use.php", "src/target.php", "src/target.ts"),
            ("src/use.rb", "src/target.rb", "src/target.ts"),
            ("src/use.lua", "src/target.lua", "src/target.ts"),
        ] {
            let candidates = source_candidate_paths(importing_file, "./target").unwrap();
            assert!(candidates.iter().any(|candidate| candidate == expected));
            assert!(!candidates.iter().any(|candidate| candidate == unexpected));
        }
    }
}
