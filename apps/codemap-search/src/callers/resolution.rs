//! Source-scoped Rust/Go lookup. A unique repository-wide spelling is not a target.
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use tree_sitter::{Node, Point};

#[cfg(test)]
use crate::parser::CodeExtractor;
use crate::parser::{CallSite, CodeRange, ExtractedFile, ExtractedSymbol, ImportKind};

use super::source::SourceSyntax;

mod local;
pub(crate) use local::{may_reach_unnamed, ImportReach};
mod rust_cfg;
mod rust_files;
use rust_cfg::Condition;

#[derive(Clone, Copy)]
pub(crate) struct Target<'a> {
    pub file: &'a ExtractedFile,
    pub symbol: &'a ExtractedSymbol,
    pub is_precise: bool,
}

/// How the calls recorded at one scanned line relate to a declaration.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum CallerMatch {
    /// A call at the line resolves to the declaration.
    Target,
    /// A call at the line has a receiver or binding that source resolution cannot confirm.
    Unresolved,
    /// Every call at the line resolves elsewhere, or no call is recorded there.
    Other,
}

struct Source {
    text: String,
    syntax: SourceSyntax,
    extracted: ExtractedFile,
}

/// What loading a source reads, shared by the threads that load sources together.
struct SourceLoader<'r, 'a> {
    root: &'a Path,
    stored_sources: Option<&'a HashMap<String, String>>,
    files: &'a [std::sync::Arc<ExtractedFile>],
    call_lookup: Option<&'a super::CallLookup>,
    files_by_path: Option<&'r HashMap<&'a str, &'a ExtractedFile>>,
    test_filter: &'r super::test_code::TestCodeFilter,
}

impl<'a> SourceLoader<'_, 'a> {
    fn file_by_path(&self, path: &str) -> Option<&'a ExtractedFile> {
        if let Some(lookup) = self.call_lookup {
            return lookup
                .file_index(path)
                .and_then(|idx| self.files.get(idx))
                .map(|file| &**file);
        }
        self.files_by_path
            .as_ref()
            .and_then(|by_path| by_path.get(path).copied())
    }

    fn read_source(&self, file: &str) -> Option<String> {
        match self.stored_sources {
            Some(sources) => sources.get(file).cloned(),
            None => super::read_workspace_file(file, self.root),
        }
    }

    /// `file` with its test code masked, its extraction and its syntax.
    fn load(&self, file: &str) -> Option<Source> {
        self.read_source(file).and_then(|text| {
            let digest = crate::implementations::digest(text.as_bytes());
            let mut bytes = text.into_bytes();
            let masked = self.test_filter.mask_source(file, &mut bytes);
            let text = String::from_utf8(bytes).ok()?;
            let (extracted, reused_tree) = match self.indexed_extraction(file, &digest) {
                Some(mut extracted) => {
                    if masked {
                        self.test_filter.filter_extracted(file, &mut extracted);
                    }
                    (extracted, None)
                }
                None => crate::parser::TreeSitterExtractor::new()
                    .extract_for_resolution_with_tree(&text, file)
                    .ok()?,
            };
            let syntax = match reused_tree {
                Some(tree) => SourceSyntax::from_tree(tree),
                None => SourceSyntax::parse(file, text.as_bytes())?,
            };
            Some(Source {
                text,
                syntax,
                extracted,
            })
        })
    }

    /// The indexed extraction of `file` when the index read the same source, `digest`, as
    /// extracting it again for resolution would: no parse is needed. Files the index expanded
    /// or preprocessed differ from their source and are extracted again.
    fn indexed_extraction(&self, file: &str, digest: &str) -> Option<ExtractedFile> {
        let indexed = self.file_by_path(file)?;
        let navigation = indexed.navigation.as_ref()?;
        if navigation.macro_expansion.is_some()
            || navigation.implementations.as_ref()?.source_digest != digest
        {
            return None;
        }
        Some(ExtractedFile {
            file_path: indexed.file_path.clone(),
            total_lines: indexed.total_lines,
            symbols: indexed.symbols.clone(),
            literals: indexed.literals.clone(),
            docstrings: indexed.docstrings.clone(),
            member_names: indexed.member_names.clone(),
            navigation: Some(crate::parser::NavigationFile {
                implementations: None,
                macro_expansion: None,
                calls: navigation.calls.clone(),
                references: navigation.references.clone(),
                local_bindings: navigation.local_bindings.clone(),
                imports: navigation.imports.clone(),
                renamed_exports: navigation.renamed_exports.clone(),
                key_sites: Vec::new(),
            }),
        })
    }
}

pub(crate) struct SourceResolver<'a> {
    files: &'a [std::sync::Arc<ExtractedFile>],
    call_lookup: Option<&'a super::CallLookup>,
    files_by_path: Option<HashMap<&'a str, &'a ExtractedFile>>,
    root: &'a Path,
    names: RefCell<Option<HashMap<&'a str, Vec<Target<'a>>>>>,
    sources: RefCell<HashMap<String, Option<Rc<Source>>>>,
    manifests: RefCell<HashMap<PathBuf, Option<Rc<toml::Value>>>>,
    /// Indexed files by the paths lookups named, since each lookup resolves links on disk.
    file_lookups: RefCell<HashMap<PathBuf, Option<&'a ExtractedFile>>>,
    /// Indexed files by the paths module lookups named before their links were resolved.
    linked_files: RefCell<HashMap<PathBuf, Option<&'a ExtractedFile>>>,
    /// The nearest manifest of each name above each starting directory.
    nearest_files: RefCell<HashMap<(PathBuf, String), Option<PathBuf>>>,
    test_filter: super::test_code::TestCodeFilter,
    target_os: Option<String>,
    file_conditions: RefCell<HashMap<String, Condition>>,
    stored_sources: Option<&'a HashMap<String, String>>,
    dependency_ranges: RefCell<Vec<(String, CodeRange)>>,
    /// Nearest tsconfig module-path settings per importing directory.
    module_paths: RefCell<HashMap<PathBuf, Option<Rc<local::ModulePaths>>>>,
    /// Names of indexed type declarations, built on first use.
    type_names: RefCell<Option<Rc<HashSet<&'a str>>>>,
    /// Names that indexed files declare or import under, each with whether a trait or an
    /// interface has it, built on first use.
    declared_names: RefCell<Option<Rc<HashMap<&'a str, bool>>>>,
    /// Indexed Dart libraries by their path below `lib/`, built on first use.
    dart_libraries: RefCell<Option<Rc<crate::implementations::DartLibraries>>>,
    /// Lookups for calls into other files, built on first use.
    module_lookups: RefCell<Option<Rc<local::ModuleLookups<'a>>>>,
    /// Declarations each module exports by name, followed through re-exports.
    export_origins: RefCell<HashMap<(String, String), local::ExportLookup<'a>>>,
    /// Workspace package manifests by declared name, read on first use.
    workspace_packages: RefCell<Option<Rc<local::WorkspacePackages>>>,
    /// Typed member calls proven by the implementation index of the same snapshot.
    implementations: Option<&'a crate::implementations::ImplementationIndex>,
    /// Whether each proof file still holds the indexed source generation.
    indexed_generations: RefCell<HashMap<String, bool>>,
    /// Canonicalized workspace root, computed once on demand.
    canonical_root: RefCell<Option<PathBuf>>,
    /// Nearest directory holding `go.mod` or `go.work` (or `self.root`) per file directory.
    go_anchor_dirs: RefCell<HashMap<PathBuf, PathBuf>>,
    /// Parsed `go.mod` info per directory, read at most once per directory.
    go_mods: RefCell<HashMap<PathBuf, Option<Rc<GoModInfo>>>>,
    /// Parsed `go.work` `use` `(module, dir)` pairs per directory, read at most once per directory.
    go_works: RefCell<HashMap<PathBuf, Option<Rc<GoWorkModules>>>>,
    /// Resolved Go import directory keyed by `(anchor_dir, import_path)`.
    go_import_paths: RefCell<HashMap<(PathBuf, String), Option<PathBuf>>>,
    /// Workspace-relative directory resolved for a `(anchor_dir, go_import_path)` pair.
    go_import_dirs: RefCell<HashMap<(PathBuf, String), Option<String>>>,
    /// Non-test `.go` files grouped by parent directory, built lazily once per resolver.
    go_dir_files: RefCell<Option<HashMap<PathBuf, Vec<&'a ExtractedFile>>>>,
    /// Cached declared Go package name per directory.
    go_dir_packages: RefCell<HashMap<PathBuf, Option<String>>>,
    /// Cached inferred RHS types for Go `:=` / untyped `var` bindings `(file, decl_start, name)`.
    go_rhs_types: RefCell<HashMap<(String, usize, String), Option<String>>>,
    /// Per-file cached Rust scope index (imports, mod items, local defs, unknown cfg bindings).
    rust_file_indexes: RefCell<HashMap<String, Rc<rust_files::RustFileIndex>>>,
    /// Cached `rust_root` results with their proof dependencies.
    rust_roots: RefCell<HashMap<String, CachedPath>>,
    /// Cached `rust_dependency` results with their proof dependencies.
    rust_deps: RefCell<HashMap<(String, String), CachedPath>>,
    /// Memoized module-scope Rust lookups `(file_path, scope_key, path, kind)` -> `(target, deps)`.
    rust_scope_lookups: RefCell<RustScopeLookupCache<'a>>,
    /// Active stack of module-scope Rust lookups (key -> stack index) for SCC-safe cycle breaking.
    active_rust_lookups: RefCell<ActiveRustLookups>,
}

/// Parsed `module` and local `replace` prefixes from a single `go.mod` file.
struct GoModInfo {
    module: Option<String>,
    replaces: Vec<(String, PathBuf)>,
}

/// Workspace-relative directory and manifest lookup caches used during Go import resolution.
type GoWorkModules = Vec<(String, PathBuf)>;
type DepRanges = Vec<(String, CodeRange)>;
type CachedPath = (Option<PathBuf>, DepRanges);
type RustLookupKey = (String, rust_files::ScopeKey, String, &'static str);
type RustScopeLookupCache<'a> = HashMap<RustLookupKey, (Option<Target<'a>>, DepRanges)>;
type ActiveRustLookups = HashMap<RustLookupKey, usize>;

#[derive(Clone, Copy)]
struct RustLookupStatus {
    hit_depth: bool,
    min_cycle_idx: usize,
}

impl RustLookupStatus {
    const fn clean() -> Self {
        Self {
            hit_depth: false,
            min_cycle_idx: usize::MAX,
        }
    }

    const fn depth_limit() -> Self {
        Self {
            hit_depth: true,
            min_cycle_idx: usize::MAX,
        }
    }

    const fn cycle(back_idx: usize) -> Self {
        Self {
            hit_depth: false,
            min_cycle_idx: back_idx,
        }
    }

    fn merge(&mut self, other: Self) {
        self.hit_depth |= other.hit_depth;
        if other.min_cycle_idx < self.min_cycle_idx {
            self.min_cycle_idx = other.min_cycle_idx;
        }
    }
}

fn clean_join(base: &Path, rel: &str) -> PathBuf {
    let trimmed = rel.trim_start_matches("./");
    if trimmed.is_empty() || trimmed == "." {
        base.to_path_buf()
    } else if !trimmed.contains("..") {
        base.join(trimmed)
    } else {
        crate::workspace::canonicalize_path_lenient(&base.join(rel))
    }
}

fn strip_go_import_prefix<'a>(import: &'a str, module: &str) -> Option<&'a str> {
    import
        .strip_prefix(module)
        .filter(|suffix| suffix.is_empty() || suffix.starts_with('/'))
        .map(|suffix| suffix.trim_start_matches('/'))
}

pub(crate) fn supports(path: &str) -> bool {
    supports_modules(path) || local::supports(path)
}

pub(super) fn supports_modules(path: &str) -> bool {
    matches!(
        Path::new(path).extension().and_then(|ext| ext.to_str()),
        Some("rs" | "go")
    )
}

fn node_at<'a>(source: &'a Source, range: &CodeRange) -> Option<Node<'a>> {
    let start = Point::new(
        range.start_line.checked_sub(1)?,
        range.start_col.checked_sub(1)?,
    );
    let end = Point::new(
        range.end_line.checked_sub(1)?,
        range.end_col.checked_sub(1)?,
    );
    let mut node = source
        .syntax
        .tree_for_range(range)?
        .root_node()
        .descendant_for_point_range(start, end)?;
    while !crate::parser::node_matches_source_range(node, source.text.as_bytes(), range) {
        node = node.parent()?;
    }
    Some(node)
}

fn contains(outer: Node, inner: Node) -> bool {
    outer.start_byte() <= inner.start_byte() && inner.end_byte() <= outer.end_byte()
}

fn text<'a>(node: Node, source: &'a Source) -> Option<&'a str> {
    node.utf8_text(source.text.as_bytes()).ok()
}

fn scope(mut node: Node) -> Node {
    while let Some(parent) = node.parent() {
        node = parent;
        if matches!(node.kind(), "source_file" | "block" | "declaration_list") {
            break;
        }
    }
    node
}

fn module_names(mut node: Node, source: &Source) -> Vec<String> {
    let mut names = Vec::new();
    while let Some(parent) = node.parent() {
        node = parent;
        if node.kind() == "mod_item" {
            if let Some(name) = node
                .child_by_field_name("name")
                .and_then(|name| text(name, source))
            {
                names.push(name.to_string());
            }
        }
    }
    names.reverse();
    names
}

fn node_range(node: Node) -> CodeRange {
    CodeRange {
        start_line: node.start_position().row + 1,
        start_col: node.start_position().column + 1,
        end_line: node.end_position().row + 1,
        end_col: node.end_position().column + 1,
    }
}

fn module_body(mut node: Node) -> Node {
    while let Some(parent) = node.parent() {
        node = parent;
        if node.kind() == "mod_item" {
            return node.child_by_field_name("body").unwrap_or(node);
        }
    }
    node
}

fn lexical_scopes(mut node: Node) -> Vec<Node> {
    let mut scopes = Vec::new();
    loop {
        if matches!(node.kind(), "block" | "declaration_list" | "source_file") {
            scopes.push(node);
            if node
                .parent()
                .is_some_and(|parent| parent.kind() == "mod_item")
            {
                break;
            }
        }
        let Some(parent) = node.parent() else { break };
        node = parent;
    }
    scopes
}

fn pattern_has_name(node: Node, source: &Source, name: &str) -> bool {
    if matches!(node.kind(), "identifier" | "type_identifier" | "self")
        && text(node, source) == Some(name)
    {
        return true;
    }
    let mut cursor = node.walk();
    let found = node
        .named_children(&mut cursor)
        .any(|child| pattern_has_name(child, source, name));
    found
}

fn parameter_has_name(parameter: Node, source: &Source, name: &str) -> bool {
    let mut cursor = parameter.walk();
    matches!(parameter.kind(), "identifier" | "self") && text(parameter, source) == Some(name)
        || parameter
            .child_by_field_name("pattern")
            .is_some_and(|pattern| pattern_has_name(pattern, source, name))
        || parameter
            .children_by_field_name("name", &mut cursor)
            .any(|pattern| pattern_has_name(pattern, source, name))
}

fn binding_scope(mut node: Node) -> Node {
    while let Some(parent) = node.parent() {
        node = parent;
        match node.kind() {
            "for_expression" | "while_expression" => {
                return node.child_by_field_name("body").unwrap_or(node)
            }
            "if_expression" => return node.child_by_field_name("consequence").unwrap_or(node),
            "block" | "source_file" | "match_arm" => return node,
            _ => {}
        }
    }
    node
}

fn has_generic_parameter(mut node: Node, source: &Source, name: &str) -> bool {
    loop {
        if let Some(parameters) = node.child_by_field_name("type_parameters") {
            let mut cursor = parameters.walk();
            if parameters
                .named_children(&mut cursor)
                .any(|parameter| parameter_has_name(parameter, source, name))
            {
                return true;
            }
        }
        let Some(parent) = node.parent() else {
            return false;
        };
        node = parent;
    }
}

fn unique<'a>(targets: Vec<Target<'a>>) -> Option<Target<'a>> {
    let mut seen = HashSet::new();
    let targets: Vec<_> = targets
        .into_iter()
        .filter(|target| {
            seen.insert((
                &target.file.file_path,
                target.symbol.range.start_line,
                target.symbol.range.start_col,
            ))
        })
        .collect();
    (targets.len() == 1).then(|| targets[0])
}

impl<'a> SourceResolver<'a> {
    pub(crate) fn new(files: &'a [std::sync::Arc<ExtractedFile>], root: &'a Path) -> Self {
        Self::construct(files, root, None)
    }

    /// Reuse snapshot-level file, module-symbol, type-name, and declared-name maps built once per
    /// published generation so per-request construction is O(1).
    pub(crate) fn with_lookup(
        files: &'a [std::sync::Arc<ExtractedFile>],
        root: &'a Path,
        call_lookup: &'a super::CallLookup,
    ) -> Self {
        Self::construct(files, root, Some(call_lookup))
    }

    fn construct(
        files: &'a [std::sync::Arc<ExtractedFile>],
        root: &'a Path,
        call_lookup: Option<&'a super::CallLookup>,
    ) -> Self {
        let files_by_path = call_lookup.is_none().then(|| {
            files
                .iter()
                .filter(|file| supports(&file.file_path))
                .map(|file| (file.file_path.as_str(), &**file))
                .collect()
        });
        Self {
            files,
            call_lookup,
            files_by_path,
            root,
            names: RefCell::new(None),
            sources: RefCell::new(HashMap::new()),
            manifests: RefCell::new(HashMap::new()),
            file_lookups: RefCell::new(HashMap::new()),
            linked_files: RefCell::new(HashMap::new()),
            nearest_files: RefCell::new(HashMap::new()),
            test_filter: super::test_code::TestCodeFilter::from_config(root),
            target_os: crate::config::get().analysis_target_os.clone(),
            file_conditions: RefCell::new(HashMap::new()),
            stored_sources: None,
            dependency_ranges: RefCell::new(Vec::new()),
            module_paths: RefCell::new(HashMap::new()),
            type_names: RefCell::new(None),
            declared_names: RefCell::new(None),
            dart_libraries: RefCell::new(None),
            module_lookups: RefCell::new(None),
            export_origins: RefCell::new(HashMap::new()),
            workspace_packages: RefCell::new(None),
            implementations: None,
            indexed_generations: RefCell::new(HashMap::new()),
            canonical_root: RefCell::new(None),
            go_anchor_dirs: RefCell::new(HashMap::new()),
            go_mods: RefCell::new(HashMap::new()),
            go_works: RefCell::new(HashMap::new()),
            go_import_paths: RefCell::new(HashMap::new()),
            go_import_dirs: RefCell::new(HashMap::new()),
            go_dir_files: RefCell::new(None),
            go_dir_packages: RefCell::new(HashMap::new()),
            go_rhs_types: RefCell::new(HashMap::new()),
            rust_file_indexes: RefCell::new(HashMap::new()),
            rust_roots: RefCell::new(HashMap::new()),
            rust_deps: RefCell::new(HashMap::new()),
            rust_scope_lookups: RefCell::new(HashMap::new()),
            active_rust_lookups: RefCell::new(HashMap::new()),
        }
    }

    fn file_by_path(&self, path: &str) -> Option<&'a ExtractedFile> {
        if let Some(lookup) = self.call_lookup {
            return lookup
                .file_index(path)
                .and_then(|idx| self.files.get(idx))
                .map(|file| &**file);
        }
        self.files_by_path
            .as_ref()
            .and_then(|by_path| by_path.get(path).copied())
    }

    fn targets_named(&self, name: &str) -> Vec<Target<'a>> {
        if let Some(lookup) = self.call_lookup {
            return lookup
                .module_symbols(self.files)
                .get(name)
                .into_iter()
                .flatten()
                .filter_map(|&(file_idx, sym_idx)| {
                    let file = self.files.get(file_idx)?;
                    let symbol = file.symbols.get(sym_idx)?;
                    Some(Target {
                        file,
                        symbol,
                        is_precise: true,
                    })
                })
                .collect();
        }
        let mut names = self.names.borrow_mut();
        let map = names.get_or_insert_with(|| {
            let mut by_name: HashMap<&'a str, Vec<Target<'a>>> = HashMap::new();
            for file in self
                .files
                .iter()
                .filter(|file| supports_modules(&file.file_path))
            {
                for symbol in &file.symbols {
                    by_name
                        .entry(symbol.name.as_str())
                        .or_default()
                        .push(Target {
                            file,
                            symbol,
                            is_precise: true,
                        });
                }
            }
            by_name
        });
        map.get(name).cloned().unwrap_or_default()
    }

    /// Also resolve typed member calls proven by `index`, built from the same `files`.
    pub(crate) fn with_implementations(
        mut self,
        index: &'a crate::implementations::ImplementationIndex,
    ) -> Self {
        self.implementations = Some(index);
        self
    }

    pub(crate) fn from_stored_sources(
        files: &'a [std::sync::Arc<ExtractedFile>],
        root: &'a Path,
        sources: &'a HashMap<String, String>,
    ) -> Self {
        let mut resolver = Self::new(files, root);
        resolver.stored_sources = Some(sources);
        resolver.test_filter = super::test_code::TestCodeFilter::including_tests(root);
        resolver
    }

    fn read_source(&self, file: &str) -> Option<String> {
        self.loader().read_source(file)
    }

    pub(crate) fn reset_dependency_tracking(&self) {
        self.dependency_ranges.borrow_mut().clear();
    }
    pub(crate) fn source_dependencies(&self) -> Vec<(String, CodeRange)> {
        self.dependency_ranges.borrow().clone()
    }
    fn record_dependency(&self, file: &str, range: &CodeRange) {
        if !self
            .stored_sources
            .is_some_and(|sources| sources.contains_key(file))
        {
            return;
        }
        let mut dependencies = self.dependency_ranges.borrow_mut();
        if dependencies.len() < 65
            && !dependencies
                .iter()
                .any(|(path, existing)| path == file && existing == range)
        {
            dependencies.push((file.to_string(), range.clone()));
        }
    }

    fn with_isolated_deps<T>(&self, f: impl FnOnce() -> T) -> (T, Vec<(String, CodeRange)>) {
        if self.stored_sources.is_none() {
            return (f(), Vec::new());
        }
        let saved = std::mem::take(&mut *self.dependency_ranges.borrow_mut());
        let result = f();
        let captured = std::mem::replace(&mut *self.dependency_ranges.borrow_mut(), saved);
        (result, captured)
    }

    fn replay_deps(&self, deps: &[(String, CodeRange)]) {
        if self.stored_sources.is_none() || deps.is_empty() {
            return;
        }
        let mut dependencies = self.dependency_ranges.borrow_mut();
        for (file, range) in deps {
            if dependencies.len() >= 65 {
                break;
            }
            if !dependencies
                .iter()
                .any(|(path, existing)| path == file && existing == range)
            {
                dependencies.push((file.clone(), range.clone()));
            }
        }
    }

    /// Borrow the already parsed Rust source for additional source-grounded facts.
    #[cfg(test)]
    pub(crate) fn inspect_rust<T>(
        &self,
        path: &str,
        inspect: impl FnOnce(&str, &tree_sitter::Tree) -> T,
    ) -> Option<T> {
        if !path.ends_with(".rs") {
            return None;
        }
        let source = self.source(path)?;
        Some(inspect(&source.text, &source.syntax.tree))
    }

    pub(crate) fn condition_at(&self, file: &str, range: &CodeRange) -> Option<bool> {
        self.record_dependency(file, range);
        let source = self.source(file)?;
        let node = node_at(&source, range)?;
        match self.rust_node_condition(file, &source, node) {
            Condition::True => Some(true),
            Condition::False => Some(false),
            Condition::Feature | Condition::Unknown => None,
        }
    }

    /// Whether a Rust item at `range` is unconditional within its own file while its enclosing
    /// module/crate chain is gated solely by Cargo `feature = "..."` predicates. Items carrying
    /// their own `#[cfg(...)]` or any non-feature `cfg` return `false`.
    pub(crate) fn is_rust_feature_module_item(&self, file: &str, range: &CodeRange) -> bool {
        if !file.ends_with(".rs") {
            return false;
        }
        self.record_dependency(file, range);
        let Some(source) = self.source(file) else {
            return false;
        };
        let Some(node) = node_at(&source, range) else {
            return false;
        };
        rust_cfg::condition(node, &source.text, self.target_os.as_deref()) == Condition::True
            && self.rust_node_condition(file, &source, node) == Condition::Feature
    }

    pub(crate) fn preproc_conditions_at(
        &self,
        language: &str,
        file: &str,
        range: &CodeRange,
    ) -> Vec<String> {
        let Some(source) = self.source(file) else {
            return Vec::new();
        };
        let Some(node) = node_at(&source, range) else {
            return Vec::new();
        };
        crate::implementations::preproc_conditions_for_node(language, node, source.text.as_bytes())
    }

    pub(crate) fn declared_receiver_type(
        &self,
        file: &ExtractedFile,
        call: &CallSite,
        receiver: &str,
    ) -> Option<String> {
        let source = self.source(&file.file_path)?;
        let node = node_at(&source, &call.range)?;
        self.local_binding(file, node, receiver)?
            .as_type()
            .and_then(|(name, is_explicit)| is_explicit.then_some(name))
    }

    fn source(&self, file: &str) -> Option<Rc<Source>> {
        self.record_dependency(
            file,
            &CodeRange {
                start_line: 1,
                start_col: 1,
                end_line: 1,
                end_col: 1,
            },
        );
        if let Some(source) = self.sources.borrow().get(file) {
            return source.clone();
        }
        let source = self.loader().load(file).map(Rc::new);
        self.sources
            .borrow_mut()
            .insert(file.to_string(), source.clone());
        source
    }

    /// Loads, on all cores, the sources of `files` not loaded yet, each as `source` would, so
    /// later `source` calls find them loaded.
    pub(crate) fn preload_sources(&self, files: &[&str]) {
        self.preload_sources_until(files, None);
    }

    /// Loads uncached sources in parallel, stopping between small chunks once `deadline` expires
    /// so preloading never stalls past a trailer time limit.
    pub(crate) fn preload_sources_until(
        &self,
        files: &[&str],
        deadline: Option<std::time::Instant>,
    ) {
        let missing: Vec<&str> = {
            let sources = self.sources.borrow();
            let mut seen = HashSet::new();
            files
                .iter()
                .copied()
                .filter(|file| !sources.contains_key(*file) && seen.insert(*file))
                .collect()
        };
        if missing.is_empty() {
            return;
        }
        let threads = crate::parallel::threads();
        let chunk_size = if deadline.is_some() {
            threads.clamp(1, 8)
        } else {
            missing.len()
        };
        let loader = self.loader();
        for chunk in missing.chunks(chunk_size) {
            if deadline.is_some_and(|d| std::time::Instant::now() >= d) {
                break;
            }
            let loaded =
                crate::parallel::map_in_order(chunk, threads, || (), |(), file| loader.load(file));
            let mut sources = self.sources.borrow_mut();
            for (&file, source) in chunk.iter().zip(loaded) {
                sources.insert(file.to_string(), source.map(Rc::new));
            }
        }
    }

    fn loader(&self) -> SourceLoader<'_, 'a> {
        SourceLoader {
            root: self.root,
            stored_sources: self.stored_sources,
            files: self.files,
            call_lookup: self.call_lookup,
            files_by_path: self.files_by_path.as_ref(),
            test_filter: &self.test_filter,
        }
    }

    /// The indexed file `path` names once its links on disk are resolved.
    fn linked_file(&self, path: &Path) -> Option<&'a ExtractedFile> {
        if let Some(found) = self.linked_files.borrow().get(path) {
            return *found;
        }
        let found = self.file(&crate::workspace::canonicalize_path_lenient(path));
        self.linked_files
            .borrow_mut()
            .insert(path.to_path_buf(), found);
        found
    }

    fn file(&self, path: &Path) -> Option<&'a ExtractedFile> {
        if let Some(found) = self.file_lookups.borrow().get(path) {
            return *found;
        }
        let key = crate::workspace::workspace_relative_key(path, self.root);
        let found = self.file_by_path(key.as_str());
        self.file_lookups
            .borrow_mut()
            .insert(path.to_path_buf(), found);
        found
    }

    fn nearest(&self, path: &str, name: &str) -> Option<PathBuf> {
        let start = self.root.join(path).parent()?.to_path_buf();
        let key = (start, name.to_string());
        if let Some(found) = self.nearest_files.borrow().get(&key) {
            return found.clone();
        }
        let mut directory = key.0.clone();
        let found = loop {
            let candidate = directory.join(name);
            let exists = self.stored_sources.map_or_else(
                || candidate.is_file(),
                |sources| {
                    sources.contains_key(&crate::workspace::workspace_relative_key(
                        &candidate, self.root,
                    ))
                },
            );
            if exists {
                break Some(directory.join(name));
            }
            if directory == self.root || !directory.starts_with(self.root) || !directory.pop() {
                break None;
            }
        };
        self.nearest_files.borrow_mut().insert(key, found.clone());
        found
    }

    fn manifest(&self, path: &Path) -> Option<Rc<toml::Value>> {
        // Only stored sources record dependencies, so live lookups skip resolving the key.
        if self.stored_sources.is_some() {
            self.record_dependency(
                &crate::workspace::workspace_relative_key(path, self.root),
                &CodeRange {
                    start_line: 1,
                    start_col: 1,
                    end_line: 1,
                    end_col: 1,
                },
            );
        }
        if let Some(value) = self.manifests.borrow().get(path) {
            return value.clone();
        }
        let content = match self.stored_sources {
            Some(sources) => sources
                .get(&crate::workspace::workspace_relative_key(path, self.root))
                .cloned(),
            None => std::fs::read_to_string(path).ok(),
        };
        let value = content
            .and_then(|text| toml::from_str(&text).ok())
            .map(Rc::new);
        self.manifests
            .borrow_mut()
            .insert(path.to_path_buf(), value.clone());
        value
    }

    fn rust_root(&self, file: &str) -> Option<PathBuf> {
        if let Some((cached, deps)) = self.rust_roots.borrow().get(file).cloned() {
            self.replay_deps(&deps);
            return cached;
        }
        let (result, deps) = self.with_isolated_deps(|| self.rust_root_uncached(file));
        self.replay_deps(&deps);
        self.rust_roots
            .borrow_mut()
            .insert(file.to_string(), (result.clone(), deps));
        result
    }

    fn rust_root_uncached(&self, file: &str) -> Option<PathBuf> {
        if let Some(manifest) = self.nearest(file, "Cargo.toml") {
            let directory = manifest.parent()?;
            let source_path = self.root.join(file);
            if source_path == directory.join("src/main.rs") {
                return Some(source_path);
            }
            if let Some(path) = self
                .manifest(&manifest)
                .and_then(|value| value.get("lib")?.get("path")?.as_str().map(str::to_string))
            {
                let candidate = directory.join(path);
                if self.file(&candidate).is_some() {
                    let lib_dir = candidate.parent().unwrap_or(directory);
                    if !source_path.starts_with(lib_dir)
                        || source_path.starts_with(directory.join("src/bin"))
                        || source_path.starts_with(directory.join("tests"))
                        || source_path.starts_with(directory.join("examples"))
                        || source_path.starts_with(directory.join("benches"))
                    {
                        return Some(source_path);
                    }
                    return Some(candidate);
                }
            }
            for name in ["src/lib.rs", "src/main.rs"] {
                let candidate = directory.join(name);
                if self.file(&candidate).is_some() {
                    if !source_path.starts_with(directory.join("src"))
                        || source_path.starts_with(directory.join("src/bin"))
                    {
                        return Some(source_path);
                    }
                    return Some(candidate);
                }
            }
        }
        let directory = self.root.join(file).parent()?.to_path_buf();
        for name in ["lib.rs", "main.rs", "mod.rs"] {
            let candidate = directory.join(name);
            if self.file(&candidate).is_some() {
                return Some(candidate);
            }
        }
        Some(self.root.join(file))
    }

    fn rust_dependency(&self, file: &str, name: &str) -> Option<PathBuf> {
        let key = (file.to_string(), name.to_string());
        if let Some((cached, deps)) = self.rust_deps.borrow().get(&key).cloned() {
            self.replay_deps(&deps);
            return cached;
        }
        let (result, deps) = self.with_isolated_deps(|| self.rust_dependency_uncached(file, name));
        self.replay_deps(&deps);
        self.rust_deps
            .borrow_mut()
            .insert(key, (result.clone(), deps));
        result
    }

    fn rust_dependency_uncached(&self, file: &str, name: &str) -> Option<PathBuf> {
        let manifest = self.nearest(file, "Cargo.toml")?;
        let value = self.manifest(&manifest)?;
        let dependency = ["dependencies", "dev-dependencies"]
            .iter()
            .find_map(|section| {
                value
                    .get(section)?
                    .as_table()?
                    .iter()
                    .find(|(key, _)| key.replace('-', "_") == name)
                    .map(|(_, value)| value.clone())
            })?;
        let (directory, dependency) = if dependency.get("workspace").and_then(toml::Value::as_bool)
            == Some(true)
        {
            let mut directory = manifest.parent()?.to_path_buf();
            loop {
                let candidate = directory.join("Cargo.toml");
                if let Some(dependency) = self.manifest(&candidate).and_then(|value| {
                    value
                        .get("workspace")?
                        .get("dependencies")?
                        .as_table()?
                        .iter()
                        .find(|(key, _)| key.replace('-', "_") == name)
                        .map(|(_, value)| value.clone())
                }) {
                    break (directory, dependency);
                }
                if directory == self.root || !directory.pop() || !directory.starts_with(self.root) {
                    return None;
                }
            }
        } else {
            (manifest.parent()?.to_path_buf(), dependency)
        };
        let path = directory.join(dependency.get("path")?.as_str()?);
        let path = crate::workspace::canonicalize_path_lenient(&path);
        if !self.is_under_workspace(&path) {
            return None;
        }
        let lib = self
            .manifest(&path.join("Cargo.toml"))
            .and_then(|value| value.get("lib")?.get("path")?.as_str().map(str::to_string))
            .unwrap_or_else(|| "src/lib.rs".to_string());
        Some(path.join(lib))
    }

    fn go_package(&self, file: &str) -> Option<String> {
        let source = self.source(file)?;
        let root = source.syntax.tree.root_node();
        let mut cursor = root.walk();
        let package = root
            .named_children(&mut cursor)
            .find(|node| node.kind() == "package_clause")
            .and_then(|node| node.named_child(0))
            .and_then(|node| text(node, &source).map(str::to_string));
        package
    }

    /// Workspace-relative directory (with `/` separators, `""` for the root) that a Go import
    /// path maps to via `go.mod`, `replace`, or `go.work`, cached per `(importer_dir, import)`.
    fn canonical_root_path(&self) -> PathBuf {
        let mut cached = self.canonical_root.borrow_mut();
        cached
            .get_or_insert_with(|| crate::workspace::canonicalize_path_lenient(self.root))
            .clone()
    }

    fn is_under_workspace(&self, path: &Path) -> bool {
        path.starts_with(self.root) || path.starts_with(self.canonical_root_path())
    }

    fn read_manifest_text(&self, path: &Path) -> Option<String> {
        if let Some(sources) = self.stored_sources {
            let key = crate::workspace::workspace_relative_key(path, self.root);
            if let Some(content) = sources.get(&key) {
                return Some(content.clone());
            }
        }
        std::fs::read_to_string(path).ok()
    }

    fn go_mod_info(&self, dir: &Path) -> Option<Rc<GoModInfo>> {
        if let Some(cached) = self.go_mods.borrow().get(dir) {
            return cached.clone();
        }
        let info = self.read_manifest_text(&dir.join("go.mod")).map(|content| {
            let mut module = None;
            let mut replaces = Vec::new();
            for raw in content.lines() {
                let line = raw.split("//").next().unwrap_or("").trim();
                if line.is_empty() {
                    continue;
                }
                if module.is_none() {
                    if let Some(rest) = line.strip_prefix("module ") {
                        let name = rest.trim().trim_matches('"');
                        if !name.is_empty() {
                            module = Some(name.to_string());
                        }
                        continue;
                    }
                }
                let replace_line = line.strip_prefix("replace ").unwrap_or(line);
                if let Some((mod_part, target_part)) = replace_line.split_once("=>") {
                    let Some(mod_name) = mod_part.split_whitespace().next() else {
                        continue;
                    };
                    let Some(replacement) = target_part.split_whitespace().next() else {
                        continue;
                    };
                    if replacement.starts_with('.') {
                        let target = clean_join(dir, replacement);
                        if self.is_under_workspace(&target) {
                            replaces.push((mod_name.to_string(), target));
                        }
                    }
                }
            }
            Rc::new(GoModInfo { module, replaces })
        });
        self.go_mods
            .borrow_mut()
            .insert(dir.to_path_buf(), info.clone());
        info
    }

    fn go_work_modules(&self, dir: &Path) -> Option<Rc<GoWorkModules>> {
        if let Some(cached) = self.go_works.borrow().get(dir) {
            return cached.clone();
        }
        let modules = self
            .read_manifest_text(&dir.join("go.work"))
            .map(|content| {
                let mut entries = Vec::new();
                let mut in_use = false;
                for raw in content.lines() {
                    let line = raw.split("//").next().unwrap_or("").trim();
                    if line.is_empty() {
                        continue;
                    }
                    let use_dir = if let Some(rest) = line.strip_prefix("use ") {
                        let rest = rest.trim();
                        if rest == "(" {
                            in_use = true;
                            None
                        } else {
                            Some(rest.trim_matches('"'))
                        }
                    } else if line == "use(" {
                        in_use = true;
                        None
                    } else if in_use && line == ")" {
                        in_use = false;
                        None
                    } else if in_use {
                        Some(line.trim_matches('"'))
                    } else {
                        None
                    };
                    let Some(use_dir) = use_dir.filter(|d| !d.is_empty()) else {
                        continue;
                    };
                    let mod_dir = clean_join(dir, use_dir);
                    if !self.is_under_workspace(&mod_dir) {
                        continue;
                    }
                    if let Some(info) = self.go_mod_info(&mod_dir) {
                        if let Some(module) = &info.module {
                            entries.push((module.clone(), mod_dir));
                        }
                    }
                }
                Rc::new(entries)
            });
        self.go_works
            .borrow_mut()
            .insert(dir.to_path_buf(), modules.clone());
        modules
    }

    fn go_anchor_dir(&self, file: &str) -> PathBuf {
        let start = self
            .root
            .join(file)
            .parent()
            .unwrap_or(self.root)
            .to_path_buf();
        if let Some(cached) = self.go_anchor_dirs.borrow().get(&start) {
            return cached.clone();
        }
        let mut visited = Vec::new();
        let mut dir = start;
        let anchor = loop {
            if let Some(cached) = self.go_anchor_dirs.borrow().get(&dir) {
                break cached.clone();
            }
            if self.go_mod_info(&dir).is_some() || self.go_work_modules(&dir).is_some() {
                break dir;
            }
            visited.push(dir.clone());
            if dir == self.root || !dir.pop() || !dir.starts_with(self.root) {
                break self.root.to_path_buf();
            }
        };
        let mut cache = self.go_anchor_dirs.borrow_mut();
        cache.insert(anchor.clone(), anchor.clone());
        for path in visited {
            cache.insert(path, anchor.clone());
        }
        anchor
    }

    pub(crate) fn go_import_rel_dir(&self, file: &str, import: &str) -> Option<String> {
        let anchor = self.go_anchor_dir(file);
        let key = (anchor, import.to_string());
        if let Some(cached) = self.go_import_dirs.borrow().get(&key) {
            return cached.clone();
        }
        let resolved = self
            .go_import_directory_from(&key.0, import)
            .and_then(|path| {
                let rel = path
                    .strip_prefix(self.root)
                    .ok()
                    .or_else(|| path.strip_prefix(self.canonical_root_path()).ok())?;
                Some(
                    rel.to_string_lossy()
                        .replace('\\', "/")
                        .trim_matches('/')
                        .to_string(),
                )
            });
        self.go_import_dirs
            .borrow_mut()
            .insert(key, resolved.clone());
        resolved
    }

    fn go_import_directory(&self, file: &str, import: &str) -> Option<PathBuf> {
        let anchor = self.go_anchor_dir(file);
        self.go_import_directory_from(&anchor, import)
    }

    fn go_import_directory_from(&self, anchor: &Path, import: &str) -> Option<PathBuf> {
        let key = (anchor.to_path_buf(), import.to_string());
        if let Some(cached) = self.go_import_paths.borrow().get(&key) {
            return cached.clone();
        }
        let mut resolved = None;
        if let Some(info) = self.go_mod_info(anchor) {
            if let Some(module) = info.module.as_deref() {
                if let Some(suffix) = strip_go_import_prefix(import, module) {
                    resolved = Some(if suffix.is_empty() {
                        anchor.to_path_buf()
                    } else {
                        anchor.join(suffix)
                    });
                }
            }
        }
        if resolved.is_none() {
            let mut directory = anchor.to_path_buf();
            loop {
                if let Some(info) = self.go_mod_info(&directory) {
                    if let Some((_, target, suffix)) =
                        info.replaces.iter().find_map(|(m, target)| {
                            strip_go_import_prefix(import, m).map(|suffix| (m, target, suffix))
                        })
                    {
                        resolved = Some(if suffix.is_empty() {
                            target.clone()
                        } else {
                            target.join(suffix)
                        });
                        break;
                    }
                }
                if let Some(modules) = self.go_work_modules(&directory) {
                    if let Some((_, mod_dir, suffix)) = modules.iter().find_map(|(m, mod_dir)| {
                        strip_go_import_prefix(import, m).map(|suffix| (m, mod_dir, suffix))
                    }) {
                        resolved = Some(if suffix.is_empty() {
                            mod_dir.clone()
                        } else {
                            mod_dir.join(suffix)
                        });
                        break;
                    }
                }
                if directory == self.root || !directory.pop() || !directory.starts_with(self.root) {
                    break;
                }
            }
        }
        self.go_import_paths
            .borrow_mut()
            .insert(key, resolved.clone());
        resolved
    }

    fn candidates(&self, name: &str, kind: &str) -> Vec<Target<'a>> {
        self.targets_named(name)
            .into_iter()
            .filter(|target| supports_modules(&target.file.file_path))
            .filter(|target| match kind {
                "call" => target.symbol.kind == "fn" && target.symbol.owner.is_none(),
                "type" => matches!(
                    target.symbol.kind.as_str(),
                    "struct" | "enum" | "type" | "trait" | "interface" | "union"
                ),
                "const" => matches!(target.symbol.kind.as_str(), "const" | "static"),
                "macro" => target.symbol.kind == "fn" && target.symbol.owner.is_none(),
                _ => false,
            })
            .collect()
    }

    fn is_current_target(&self, target: Target<'_>) -> bool {
        let Some(source) = self.source(&target.file.file_path) else {
            return false;
        };
        let Some(mut node) = node_at(&source, &target.symbol.range) else {
            return false;
        };
        if !self
            .rust_node_condition(&target.file.file_path, &source, node)
            .is_resolvable()
        {
            return false;
        }
        if matches!(
            node.kind(),
            "type_declaration" | "var_declaration" | "const_declaration"
        ) {
            let mut cursor = node.walk();
            let declarations: Vec<_> = node
                .named_children(&mut cursor)
                .filter(|child| child.child_by_field_name("name").is_some())
                .collect();
            if declarations.len() != 1 {
                return false;
            }
            node = declarations[0];
        }
        while node.child_by_field_name("name").is_none() {
            let Some(parent) = node
                .parent()
                .filter(|parent| parent.byte_range() == node.byte_range())
            else {
                return false;
            };
            node = parent;
        }
        if node
            .child_by_field_name("name")
            .and_then(|name| text(name, &source))
            != Some(&target.symbol.name)
        {
            return false;
        }
        match target.symbol.kind.as_str() {
            "fn" => matches!(
                node.kind(),
                "function_item"
                    | "function_declaration"
                    | "method_declaration"
                    | "method_elem"
                    | "macro_definition"
            ),
            "const" | "static" => {
                matches!(node.kind(), "const_item" | "static_item" | "const_spec")
            }
            _ => matches!(
                node.kind(),
                "struct_item"
                    | "enum_item"
                    | "type_item"
                    | "trait_item"
                    | "union_item"
                    | "type_spec"
                    | "type_alias"
            ),
        }
    }

    pub(crate) fn resolve_name(
        &self,
        file: &ExtractedFile,
        range: &CodeRange,
        name: &str,
        kind: &str,
    ) -> Option<Target<'a>> {
        if !supports_modules(&file.file_path) {
            return None;
        }
        let file = self.file_by_path(file.file_path.as_str())?;
        self.lookup(file, range, name, kind, 0)
    }

    pub(crate) fn calls(&self, file: &ExtractedFile) -> Vec<CallSite> {
        self.source(&file.file_path)
            .and_then(|source| {
                source.extracted.navigation.as_ref().map(|navigation| {
                    navigation
                        .calls
                        .iter()
                        .filter(|call| {
                            node_at(&source, &call.range).is_some_and(|node| {
                                self.rust_node_condition(&file.file_path, &source, node)
                                    != Condition::False
                            })
                        })
                        .cloned()
                        .collect()
                })
            })
            .unwrap_or_default()
    }

    pub(super) fn caller_name(&self, file: &ExtractedFile, line: usize) -> Option<String> {
        let source = self.source(&file.file_path)?;
        super::symbols::enclosing_fn(&source.extracted, line)
            .map(|symbol| super::qualified_name(symbol, &file.file_path))
    }

    /// Whether a Rust function/method is strictly crate-local (private or `pub(crate)` /
    /// `pub(super)` / `pub(in ...)` and NOT a trait or trait-impl method), so no other crate in
    /// the workspace can ever call it.
    pub(crate) fn is_rust_crate_local_symbol(
        &self,
        file_path: &str,
        sym: &ExtractedSymbol,
    ) -> bool {
        if !file_path.ends_with(".rs") || sym.kind != "fn" {
            return false;
        }
        let Some(source) = self.source(file_path) else {
            return false;
        };
        let Some(mut node) = node_at(&source, &sym.range) else {
            return false;
        };
        while node.kind() != "function_item" {
            let Some(parent) = node.parent() else {
                return false;
            };
            if parent.byte_range() != node.byte_range() {
                return false;
            }
            node = parent;
        }
        let mut cursor = node.walk();
        let visibility = node
            .named_children(&mut cursor)
            .find(|child| child.kind() == "visibility_modifier");
        if let Some(vis) = visibility {
            // Plain `pub` may be reachable across crates (or re-exported); scoped `pub(...)`
            // stays within the current crate.
            if !text(vis, &source).is_some_and(|raw| raw.contains('(')) {
                return false;
            }
        }
        let mut ancestor = node.parent();
        while let Some(parent) = ancestor {
            if parent.kind() == "trait_item" {
                return false;
            }
            if parent.kind() == "impl_item" {
                if parent.child_by_field_name("trait").is_some() {
                    return false;
                }
                break;
            }
            ancestor = parent.parent();
        }
        true
    }

    pub(super) fn caller_match(
        &self,
        file: &ExtractedFile,
        name: &str,
        line: usize,
        target_file: &str,
        target: &ExtractedSymbol,
    ) -> CallerMatch {
        let Some(source) = self.source(&file.file_path) else {
            return CallerMatch::Other;
        };
        let Some(navigation) = source.extracted.navigation.as_ref() else {
            return CallerMatch::Other;
        };
        let mut is_unresolved = false;
        for call in navigation.calls.iter().filter(|call| {
            call.name == name && call.range.start_line <= line && line <= call.range.end_line
        }) {
            if !node_at(&source, &call.range).is_some_and(|node| {
                self.rust_node_condition(&file.file_path, &source, node) != Condition::False
            }) {
                continue;
            }
            match self.resolve_call(file, call) {
                Some(resolved)
                    if resolved.file.file_path == target_file
                        && resolved.symbol.range == target.range
                        && resolved.symbol.name == target.name =>
                {
                    return CallerMatch::Target;
                }
                Some(_) => {}
                // Source evidence that the call reaches another definition is not a doubt.
                None if self.rules_out_local_call(file, call, target_file, target) => {}
                None => is_unresolved = true,
            }
        }
        if is_unresolved {
            CallerMatch::Unresolved
        } else {
            CallerMatch::Other
        }
    }

    fn lookup(
        &self,
        file: &'a ExtractedFile,
        range: &CodeRange,
        path: &str,
        kind: &str,
        depth: usize,
    ) -> Option<Target<'a>> {
        self.record_dependency(&file.file_path, range);
        if depth > 16 {
            return None;
        }
        let source = self.source(&file.file_path)?;
        let at = node_at(&source, range)?;
        if !self
            .rust_node_condition(&file.file_path, &source, at)
            .is_resolvable()
        {
            return None;
        }
        if has_generic_parameter(at, &source, path.split([':', '.']).next()?) {
            return None;
        }
        if file.file_path.ends_with(".go") {
            return self.go_lookup(file, range, path, kind, depth);
        }
        self.rust_lookup(file, range, path, kind, depth)
    }

    fn go_file_package_fast(&self, file: &ExtractedFile) -> Option<String> {
        if let Some(ns) = file
            .navigation
            .as_ref()
            .and_then(|nav| nav.implementations.as_ref())
            .and_then(|imp| imp.units.first())
            .map(|unit| unit.namespace.as_str())
            .filter(|ns| !ns.is_empty())
        {
            return Some(ns.to_string());
        }
        self.go_package(&file.file_path)
    }

    fn go_directory_package(&self, directory: &Path) -> Option<String> {
        if let Some(cached) = self.go_dir_packages.borrow().get(directory) {
            return cached.clone();
        }
        let dir_files: Vec<&'a ExtractedFile> = {
            let mut map = self.go_dir_files.borrow_mut();
            let by_dir = map.get_or_insert_with(|| {
                let mut grouped: HashMap<PathBuf, Vec<&'a ExtractedFile>> = HashMap::new();
                for file in self.files {
                    if file.file_path.ends_with(".go") && !file.file_path.ends_with("_test.go") {
                        if let Some(parent) = self.root.join(&file.file_path).parent() {
                            grouped.entry(parent.to_path_buf()).or_default().push(file);
                        }
                    }
                }
                grouped
            });
            by_dir.get(directory).cloned().unwrap_or_default()
        };
        let mut package: Option<String> = None;
        for file in dir_files {
            let Some(found) = self.go_file_package_fast(file) else {
                continue;
            };
            match &package {
                None => package = Some(found),
                Some(prev) if prev != &found => {
                    package = None;
                    break;
                }
                Some(_) => {}
            }
        }
        self.go_dir_packages
            .borrow_mut()
            .insert(directory.to_path_buf(), package.clone());
        package
    }

    fn go_lookup_in_directory(
        &self,
        directory: &Path,
        package: Option<&str>,
        name: &str,
        kind: &str,
    ) -> Option<Target<'a>> {
        let candidates: Vec<_> = self
            .candidates(name, kind)
            .into_iter()
            .filter(|target| {
                target.file.file_path.ends_with(".go")
                    && self.root.join(&target.file.file_path).parent() == Some(directory)
                    && self.go_package(&target.file.file_path).as_deref() == package
                    && target.symbol.flags.is_exported
                    && self.is_current_target(*target)
            })
            .collect();
        let mut visible = Vec::new();
        for target in candidates {
            let Some(target_source) = self.source(&target.file.file_path) else {
                continue;
            };
            let Some(declaration) = node_at(&target_source, &target.symbol.range) else {
                continue;
            };
            if scope(declaration).kind() == "source_file" {
                visible.push(target);
            }
        }
        unique(visible)
    }

    fn go_lookup(
        &self,
        file: &'a ExtractedFile,
        range: &CodeRange,
        path: &str,
        kind: &str,
        depth: usize,
    ) -> Option<Target<'a>> {
        let source = self.source(&file.file_path)?;
        let (directory, name, imported) = if let Some((alias, name)) = path.split_once('.') {
            if name.contains('.') {
                return None;
            }
            let imports = &source.extracted.navigation.as_ref()?.imports;
            let resolved_dir = imports
                .iter()
                .find(|import| import.local_name == alias)
                .and_then(|import| {
                    self.go_import_directory(&file.file_path, import.source.as_deref()?)
                })
                .or_else(|| {
                    // Go package name can differ from its directory or major-version suffix
                    // (e.g. `.../pkg/foo-bar` with `package foobar`, or `.../foo/v2` with
                    // `package foo`). Match unaliased imports by declared target package name.
                    let matches: Vec<PathBuf> = imports
                        .iter()
                        .filter(|import| {
                            import.kind == ImportKind::Named
                                && import.imported_name.as_deref()
                                    == Some(import.local_name.as_str())
                        })
                        .filter_map(|import| {
                            let dir = self
                                .go_import_directory(&file.file_path, import.source.as_deref()?)?;
                            (self.go_directory_package(&dir).as_deref() == Some(alias))
                                .then_some(dir)
                        })
                        .collect();
                    (matches.len() == 1).then(|| matches.into_iter().next().unwrap())
                })?;
            (resolved_dir, name, true)
        } else {
            if source
                .extracted
                .navigation
                .as_ref()
                .is_some_and(|navigation| {
                    navigation
                        .imports
                        .iter()
                        .any(|import| import.local_name == path)
                })
            {
                // Imports belong to the file block and shadow package-level declarations.
                return None;
            }
            (
                self.root.join(&file.file_path).parent()?.to_path_buf(),
                path,
                false,
            )
        };
        let package = if imported {
            Some(self.go_directory_package(&directory)?)
        } else {
            self.go_package(&file.file_path)
        };
        let candidates: Vec<_> = self
            .candidates(name, kind)
            .into_iter()
            .filter(|target| {
                target.file.file_path.ends_with(".go")
                    && self.root.join(&target.file.file_path).parent() == Some(directory.as_path())
                    && self.go_package(&target.file.file_path) == package
                    && (!imported || target.symbol.flags.is_exported)
                    && self.is_current_target(*target)
            })
            .collect();
        let at = node_at(&source, range)?;
        let mut visible = Vec::new();
        let mut nearest_scope = usize::MAX;
        for target in candidates {
            let target_source = self.source(&target.file.file_path)?;
            let declaration = node_at(&target_source, &target.symbol.range)?;
            let lexical = scope(declaration);
            let scope_size = if lexical.kind() == "source_file" {
                usize::MAX
            } else if !imported
                && target.file.file_path == file.file_path
                && contains(lexical, at)
                && declaration.end_byte() <= at.start_byte()
            {
                lexical.end_byte() - lexical.start_byte()
            } else {
                continue;
            };
            if scope_size < nearest_scope {
                visible.clear();
                nearest_scope = scope_size;
            }
            if scope_size == nearest_scope {
                visible.push(target);
            }
        }
        let _ = depth;
        if let Some(found) = unique(visible) {
            return Some(found);
        }
        // Go dot imports (`import . "pkg"`) expose exported declarations directly in file scope.
        if !imported {
            if let Some(navigation) = source.extracted.navigation.as_ref() {
                let dot_targets: Vec<_> = navigation
                    .imports
                    .iter()
                    .filter(|import| import.kind == ImportKind::Glob)
                    .filter_map(|import| {
                        let dir =
                            self.go_import_directory(&file.file_path, import.source.as_deref()?)?;
                        let pkg = self.go_directory_package(&dir)?;
                        self.go_lookup_in_directory(&dir, Some(&pkg), name, kind)
                    })
                    .collect();
                if let Some(found) = unique(dot_targets) {
                    return Some(found);
                }
            }
        }
        None
    }

    fn rust_lookup(
        &self,
        file: &'a ExtractedFile,
        range: &CodeRange,
        path: &str,
        kind: &str,
        depth: usize,
    ) -> Option<Target<'a>> {
        let static_kind = match kind {
            "call" => "call",
            "type" => "type",
            "const" => "const",
            "macro" => "macro",
            _ => return None,
        };
        let source = self.source(&file.file_path)?;
        let at = node_at(&source, range)?;
        self.rust_lookup_at(file, &source, at, path, static_kind, depth)
            .0
    }

    fn rust_lookup_step(
        &self,
        file: &'a ExtractedFile,
        range: &CodeRange,
        path: &str,
        kind: &'static str,
        depth: usize,
    ) -> (Option<Target<'a>>, RustLookupStatus) {
        self.record_dependency(&file.file_path, range);
        if depth > 16 {
            return (None, RustLookupStatus::depth_limit());
        }
        let Some(source) = self.source(&file.file_path) else {
            return (None, RustLookupStatus::clean());
        };
        let Some(at) = node_at(&source, range) else {
            return (None, RustLookupStatus::clean());
        };
        if !self
            .rust_node_condition(&file.file_path, &source, at)
            .is_resolvable()
        {
            return (None, RustLookupStatus::clean());
        }
        if path
            .split([':', '.'])
            .next()
            .is_some_and(|head| has_generic_parameter(at, &source, head))
        {
            return (None, RustLookupStatus::clean());
        }
        self.rust_lookup_at(file, &source, at, path, kind, depth)
    }

    fn rust_lookup_at_root(
        &self,
        file: &'a ExtractedFile,
        path: &str,
        kind: &'static str,
        depth: usize,
    ) -> (Option<Target<'a>>, RustLookupStatus) {
        let Some(source) = self.source(&file.file_path) else {
            return (None, RustLookupStatus::clean());
        };
        let root = source.syntax.tree.root_node();
        self.rust_lookup_step(
            file,
            &CodeRange {
                start_line: 1,
                start_col: 1,
                end_line: root.end_position().row + 1,
                end_col: root.end_position().column + 1,
            },
            path,
            kind,
            depth,
        )
    }

    fn rust_lookup_at(
        &self,
        file: &'a ExtractedFile,
        source: &Source,
        at: Node<'_>,
        path: &str,
        kind: &'static str,
        depth: usize,
    ) -> (Option<Target<'a>>, RustLookupStatus) {
        let scopes = lexical_scopes(at);
        let Some((&mod_scope, inner_blocks)) = scopes.split_last() else {
            return (None, RustLookupStatus::clean());
        };
        if inner_blocks.is_empty() {
            return self.rust_lookup_module_scope(file, source, mod_scope, path, kind, depth);
        }
        let file_index = self.rust_file_index(file, source);
        let nav_imports = source
            .extracted
            .navigation
            .as_ref()
            .map(|nav| nav.imports.as_slice())
            .unwrap_or(&[]);
        if let Some((head, tail)) = path.split_once("::") {
            if matches!(head, "crate" | "self" | "super") {
                return self.rust_lookup_module_scope(file, source, mod_scope, path, kind, depth);
            }
            for &lexical in inner_blocks {
                if let Some(outcome) = self.rust_lookup_qualified_in_scope(
                    file,
                    source,
                    &file_index,
                    nav_imports,
                    lexical,
                    head,
                    tail,
                    kind,
                    depth,
                ) {
                    return outcome;
                }
            }
            return self.rust_lookup_module_scope(file, source, mod_scope, path, kind, depth);
        }
        for &lexical in inner_blocks {
            if let Some(outcome) = self.rust_lookup_unqualified_in_scope(
                file,
                &file_index,
                nav_imports,
                lexical,
                path,
                kind,
                depth,
            ) {
                return outcome;
            }
        }
        self.rust_lookup_module_scope(file, source, mod_scope, path, kind, depth)
    }

    fn rust_lookup_module_scope(
        &self,
        file: &'a ExtractedFile,
        source: &Source,
        mod_scope: Node<'_>,
        path: &str,
        kind: &'static str,
        depth: usize,
    ) -> (Option<Target<'a>>, RustLookupStatus) {
        let key = (
            file.file_path.clone(),
            rust_files::scope_key(mod_scope),
            path.to_string(),
            kind,
        );
        if let Some((target, deps)) = self.rust_scope_lookups.borrow().get(&key).cloned() {
            self.replay_deps(&deps);
            return (target, RustLookupStatus::clean());
        }
        let my_idx = {
            let mut active = self.active_rust_lookups.borrow_mut();
            if let Some(&back_idx) = active.get(&key) {
                return (None, RustLookupStatus::cycle(back_idx));
            }
            let idx = active.len();
            active.insert(key.clone(), idx);
            idx
        };

        let ((target, status), deps) = self.with_isolated_deps(|| {
            let file_index = self.rust_file_index(file, source);
            let nav_imports = source
                .extracted
                .navigation
                .as_ref()
                .map(|nav| nav.imports.as_slice())
                .unwrap_or(&[]);
            if let Some((head, tail)) = path.split_once("::") {
                if head == "crate" {
                    let Some(root_path) = self.rust_root(&file.file_path) else {
                        return (None, RustLookupStatus::clean());
                    };
                    let Some(root_file) = self.file(&root_path) else {
                        return (None, RustLookupStatus::clean());
                    };
                    return self.rust_lookup_at_root(root_file, tail, kind, depth + 1);
                }
                if head == "self" {
                    return self.rust_lookup_step(
                        file,
                        &node_range(module_body(mod_scope)),
                        tail,
                        kind,
                        depth + 1,
                    );
                }
                if head == "super" {
                    if !module_names(mod_scope, source).is_empty() {
                        let Some(parent) = module_body(mod_scope).parent() else {
                            return (None, RustLookupStatus::clean());
                        };
                        return self.rust_lookup_step(
                            file,
                            &node_range(module_body(parent)),
                            tail,
                            kind,
                            depth + 1,
                        );
                    }
                    let current = self.root.join(&file.file_path);
                    let parent = if current.file_name().and_then(|n| n.to_str()) == Some("mod.rs") {
                        current.parent().and_then(Path::parent)
                    } else {
                        current.parent()
                    };
                    let Some(parent) = parent else {
                        return (None, RustLookupStatus::clean());
                    };
                    let Some(destination) = self
                        .module_file(parent)
                        .or_else(|| self.rust_root(&file.file_path))
                    else {
                        return (None, RustLookupStatus::clean());
                    };
                    let Some(dest_file) = self.file(&destination) else {
                        return (None, RustLookupStatus::clean());
                    };
                    return self.rust_lookup_at_root(dest_file, tail, kind, depth + 1);
                }
                if let Some(outcome) = self.rust_lookup_qualified_in_scope(
                    file,
                    source,
                    &file_index,
                    nav_imports,
                    mod_scope,
                    head,
                    tail,
                    kind,
                    depth,
                ) {
                    return outcome;
                }
                let Some(dependency) = self.rust_dependency(&file.file_path, head) else {
                    return (None, RustLookupStatus::clean());
                };
                let Some(dep_file) = self.file(&dependency) else {
                    return (None, RustLookupStatus::clean());
                };
                return self.rust_lookup_at_root(dep_file, tail, kind, depth + 1);
            }
            self.rust_lookup_unqualified_in_scope(
                file,
                &file_index,
                nav_imports,
                mod_scope,
                path,
                kind,
                depth,
            )
            .unwrap_or((None, RustLookupStatus::clean()))
        });

        self.active_rust_lookups.borrow_mut().remove(&key);
        self.replay_deps(&deps);

        // Cache whenever the search was not truncated by depth and depended on no strict
        // ancestor above `my_idx` (closed SCC).
        if !status.hit_depth && status.min_cycle_idx >= my_idx {
            self.rust_scope_lookups
                .borrow_mut()
                .insert(key, (target, deps));
            return (target, RustLookupStatus::clean());
        }
        (target, status)
    }

    #[allow(clippy::too_many_arguments)]
    fn rust_lookup_qualified_in_scope(
        &self,
        file: &'a ExtractedFile,
        source: &Source,
        file_index: &rust_files::RustFileIndex,
        nav_imports: &[crate::parser::ImportEntry],
        lexical: Node<'_>,
        head: &str,
        tail: &str,
        kind: &'static str,
        depth: usize,
    ) -> Option<(Option<Target<'a>>, RustLookupStatus)> {
        let entry = file_index.scopes.get(&rust_files::scope_key(lexical))?;
        if entry.unknown_bindings.contains(head) {
            return Some((None, RustLookupStatus::clean()));
        }
        let imports = entry
            .named_imports
            .get(head)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        if imports.len() > 1 || imports.iter().any(|&(_, cond)| !cond.is_resolvable()) {
            return Some((None, RustLookupStatus::clean()));
        }
        let modules = entry.mod_items.get(head).map(Vec::as_slice).unwrap_or(&[]);
        let has_type = entry.type_names_in_scope.contains(head);
        if imports.is_empty() && modules.is_empty() && !has_type {
            return None;
        }
        let mut status = RustLookupStatus::clean();
        let mut targets = Vec::new();
        for &(idx, _) in imports {
            if let Some(import) = nav_imports.get(idx) {
                if let Some(src) = import.source.as_deref() {
                    let (target, child_status) = self.rust_lookup_step(
                        file,
                        &import.range,
                        &format!("{src}::{tail}"),
                        kind,
                        depth + 1,
                    );
                    status.merge(child_status);
                    targets.extend(target);
                }
            }
        }
        for mod_range in modules {
            if let Some(module) = node_at(source, mod_range) {
                let (target, child_status) = if let Some(body) = module.child_by_field_name("body")
                {
                    self.rust_lookup_step(file, &node_range(body), tail, kind, depth + 1)
                } else if let Some(dest_file) = self
                    .module_destination(file, source, module)
                    .and_then(|path| self.file(&path))
                {
                    self.rust_lookup_at_root(dest_file, tail, kind, depth + 1)
                } else {
                    (None, RustLookupStatus::clean())
                };
                status.merge(child_status);
                targets.extend(target);
            }
        }
        // A local type/import/module shadows a crate with the same spelling,
        // including when its target is absent from the filtered snapshot.
        Some((unique(targets), status))
    }

    #[allow(clippy::too_many_arguments)]
    fn rust_lookup_unqualified_in_scope(
        &self,
        file: &'a ExtractedFile,
        file_index: &rust_files::RustFileIndex,
        nav_imports: &[crate::parser::ImportEntry],
        lexical: Node<'_>,
        path: &str,
        kind: &'static str,
        depth: usize,
    ) -> Option<(Option<Target<'a>>, RustLookupStatus)> {
        let entry = file_index.scopes.get(&rust_files::scope_key(lexical))?;
        if entry.unknown_bindings.contains(path) {
            return Some((None, RustLookupStatus::clean()));
        }
        let mut targets: Vec<Target<'a>> = entry
            .local_defs
            .get(path)
            .into_iter()
            .flatten()
            .filter(|&&(bucket, _)| bucket == kind)
            .map(|&(_, sym_idx)| Target {
                file,
                symbol: &file.symbols[sym_idx],
                is_precise: true,
            })
            .collect();
        let imports = entry
            .named_imports
            .get(path)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        if imports.len() > 1 || imports.iter().any(|&(_, cond)| !cond.is_resolvable()) {
            return Some((None, RustLookupStatus::clean()));
        }
        let has_local_name = !targets.is_empty() || !imports.is_empty();
        let mut status = RustLookupStatus::clean();
        for &(idx, _) in imports {
            let Some(src) = nav_imports.get(idx).and_then(|i| i.source.as_deref()) else {
                return Some((None, status));
            };
            let (target, child_status) =
                self.rust_lookup_step(file, &nav_imports[idx].range, src, kind, depth + 1);
            status.merge(child_status);
            targets.extend(target);
        }
        if has_local_name {
            return Some((unique(targets), status));
        }
        let globs = entry.glob_imports.as_slice();
        if !globs.is_empty() {
            for &(idx, cond) in globs {
                // Skip OS/target-gated globs that cannot be resolved without a target OS
                // instead of aborting sibling unconditional globs in the same module.
                if !cond.is_resolvable() {
                    continue;
                }
                if let Some(import) = nav_imports.get(idx) {
                    if let Some(src) = import.source.as_deref() {
                        let (target, child_status) = self.rust_lookup_step(
                            file,
                            &import.range,
                            &format!("{src}::{path}"),
                            kind,
                            depth + 1,
                        );
                        status.merge(child_status);
                        targets.extend(target);
                    }
                }
            }
            return Some((unique(targets), status));
        }
        None
    }

    fn module_destination(
        &self,
        file: &ExtractedFile,
        source: &Source,
        module: Node,
    ) -> Option<PathBuf> {
        let mut directory = self.rust_module_directory(&file.file_path)?;
        for name in module_names(module, source) {
            directory.push(name);
        }
        let mut previous = module.prev_named_sibling();
        while let Some(attribute) = previous {
            if attribute.kind().contains("comment") {
                previous = attribute.prev_named_sibling();
                continue;
            }
            if attribute.kind() != "attribute_item" {
                break;
            }
            let attribute_text = text(attribute, source)?;
            if attribute_text.trim_start().starts_with("#[path") {
                let path = attribute_text.split('"').nth(1)?;
                if path.contains('\\') {
                    return None;
                }
                return Some(crate::workspace::canonicalize_path_lenient(
                    &directory.join(path),
                ));
            }
            previous = attribute.prev_named_sibling();
        }
        self.module_file(&directory.join(text(module.child_by_field_name("name")?, source)?))
    }

    fn rust_module_directory(&self, file: &str) -> Option<PathBuf> {
        let path = self.root.join(file);
        if self.rust_root(file).as_deref() == Some(path.as_path())
            || matches!(path.file_name()?.to_str()?, "lib.rs" | "main.rs" | "mod.rs")
        {
            Some(path.parent()?.to_path_buf())
        } else {
            Some(path.with_extension(""))
        }
    }

    fn module_file(&self, path: &Path) -> Option<PathBuf> {
        let candidates: Vec<_> = [path.with_extension("rs"), path.join("mod.rs")]
            .into_iter()
            .filter(|path| self.file(path).is_some())
            .collect();
        (candidates.len() == 1).then(|| candidates[0].clone())
    }

    fn lookup_at_root(
        &self,
        file: &'a ExtractedFile,
        path: &str,
        kind: &str,
        depth: usize,
    ) -> Option<Target<'a>> {
        let source = self.source(&file.file_path)?;
        let root = source.syntax.tree.root_node();
        self.lookup(
            file,
            &CodeRange {
                start_line: 1,
                start_col: 1,
                end_line: root.end_position().row + 1,
                end_col: root.end_position().column + 1,
            },
            path,
            kind,
            depth,
        )
    }

    pub(crate) fn resolve_call(&self, file: &ExtractedFile, call: &CallSite) -> Option<Target<'a>> {
        let file = self.file_by_path(file.file_path.as_str())?;
        if local::supports(&file.file_path) {
            // Members of the enclosing type take precedence over functions of other files.
            return self
                .resolve_local_call(file, call)
                .or_else(|| self.cpp_member_call(file, call))
                .or_else(|| self.dispatched_call(file, call))
                .or_else(|| self.module_function(file, call));
        }
        let source = self.source(&file.file_path)?;
        let node = node_at(&source, &call.range)?;
        if !self
            .rust_node_condition(&file.file_path, &source, node)
            .is_resolvable()
        {
            return None;
        }
        if node.kind() == "macro_invocation" {
            let path = node
                .child_by_field_name("macro")
                .and_then(|path| text(path, &source))?;
            return self.lookup(file, &call.range, path, "macro", 0);
        }
        if node.kind() != "call_expression" {
            return None;
        }
        let mut function = node.child_by_field_name("function")?;
        while matches!(
            function.kind(),
            "generic_function" | "parenthesized_expression"
        ) || (file.file_path.ends_with(".go")
            && matches!(
                function.kind(),
                "index_expression" | "index_list_expression"
            ))
        {
            function = function
                .child_by_field_name("function")
                .or_else(|| function.child_by_field_name("operand"))
                .or_else(|| function.named_child(0))?;
        }
        if matches!(function.kind(), "identifier" | "scoped_identifier") {
            let path = text(function, &source)?;
            if self.local_binding(file, node, path).is_some() {
                return None;
            }
            if let Some(target) = self.lookup(file, &call.range, path, "call", 0) {
                return Some(target);
            }
            if let Some((owner, name)) = path.rsplit_once("::") {
                let owner = if owner == "Self" {
                    self.self_type(node, &source)?
                } else {
                    owner.to_string()
                };
                if let Some(owner) = self.lookup(file, &call.range, &owner, "type", 0) {
                    if let Some(target) = self.method(owner, name, true) {
                        return Some(target);
                    }
                }
            }
            if file.file_path.ends_with(".rs") {
                return self.dispatched_call(file, call);
            }
            return None;
        }
        if !matches!(function.kind(), "field_expression" | "selector_expression") {
            return None;
        }
        if function
            .child_by_field_name("field")
            .and_then(|field| text(field, &source))
            != Some(&call.name)
        {
            return None;
        }
        let receiver = function
            .child_by_field_name("value")
            .or_else(|| function.child_by_field_name("operand"))?;
        let receiver_text = text(receiver, &source)?;
        if file.file_path.ends_with(".go")
            && self.local_binding(file, node, receiver_text).is_none()
        {
            if let Some(target) = self.lookup(
                file,
                &call.range,
                &format!("{receiver_text}.{}", call.name),
                "call",
                0,
            ) {
                return Some(target);
            }
        }
        let is_go = file.file_path.ends_with(".go");
        let is_rust = file.file_path.ends_with(".rs");
        let binding = self.local_binding(file, node, receiver_text);
        let mut go_interface_owners = Vec::new();
        if let Some(binding) = binding.as_ref() {
            if binding.is_precise {
                for (typ, is_option_wrapper) in binding.candidate_types(is_rust) {
                    if let Some(owner) = self.lookup(file, &call.range, &typ, "type", 0) {
                        if let Some(target) = self.method(owner, &call.name, binding.is_precise) {
                            return Some(target);
                        }
                        if is_go && owner.symbol.kind == "interface" {
                            go_interface_owners.push(owner);
                        }
                    }
                    if is_option_wrapper && is_std_option_method(&call.name) {
                        break;
                    }
                }
            }
        }
        if is_rust || is_go {
            if let Some(target) = self.dispatched_call(file, call) {
                return Some(target);
            }
        }
        // Polymorphic Go interfaces (2+ concrete implementations) stay unresolved by
        // `dispatched_call`; fall back to the interface's own `method_elem` declaration.
        for owner in go_interface_owners {
            if let Some(target) = self.go_interface_method(owner, &call.name) {
                return Some(target);
            }
        }
        None
    }

    fn method(&self, owner: Target<'a>, name: &str, is_precise: bool) -> Option<Target<'a>> {
        let owner_rust_root = owner
            .file
            .file_path
            .ends_with(".rs")
            .then(|| self.rust_root(&owner.file.file_path))
            .flatten();
        unique(
            self.targets_named(name)
                .into_iter()
                .filter(|target| {
                    target.symbol.kind == "fn"
                        && target.symbol.owner.as_deref() == Some(&owner.symbol.name)
                        && (target.file.file_path == owner.file.file_path
                            || owner_rust_root.as_deref().is_some_and(|root| {
                                target.file.file_path.ends_with(".rs")
                                    && self.rust_root(&target.file.file_path).as_deref()
                                        == Some(root)
                            })
                            || owner.file.file_path.ends_with(".go")
                                && Path::new(&target.file.file_path).parent()
                                    == Path::new(&owner.file.file_path).parent()
                                && self.go_package(&target.file.file_path)
                                    == self.go_package(&owner.file.file_path))
                        && self.is_current_target(*target)
                        && self.is_inherent_method(*target, owner)
                })
                .map(|mut target| {
                    target.is_precise = is_precise;
                    target
                })
                .collect(),
        )
    }

    fn go_interface_method(&self, owner: Target<'a>, name: &str) -> Option<Target<'a>> {
        let candidates: Vec<_> = self
            .targets_named(name)
            .into_iter()
            .filter(|target| {
                target.file.file_path == owner.file.file_path
                    && target.symbol.kind == "fn"
                    && target.symbol.owner.as_deref() == Some(&owner.symbol.name)
                    && self.is_current_target(*target)
                    && self.is_go_interface_method_elem(*target, owner)
            })
            .map(|mut target| {
                target.is_precise = true;
                target
            })
            .collect();
        unique(candidates)
    }

    fn is_go_interface_method_elem(&self, target: Target<'a>, owner: Target<'a>) -> bool {
        let Some(source) = self.source(&target.file.file_path) else {
            return false;
        };
        let Some(mut node) = node_at(&source, &target.symbol.range) else {
            return false;
        };
        if node.kind() != "method_elem" {
            return false;
        }
        while let Some(parent) = node.parent() {
            node = parent;
            if node.kind() == "type_spec" {
                let range = CodeRange {
                    start_line: node.start_position().row + 1,
                    start_col: node.start_position().column + 1,
                    end_line: node.end_position().row + 1,
                    end_col: node.end_position().column + 1,
                };
                return range == owner.symbol.range;
            }
        }
        false
    }

    fn is_inherent_method(&self, target: Target<'a>, owner: Target<'a>) -> bool {
        let Some(source) = self.source(&target.file.file_path) else {
            return false;
        };
        let Some(mut node) = node_at(&source, &target.symbol.range) else {
            return false;
        };
        if target.file.file_path.ends_with(".go") {
            let typ = node
                .child_by_field_name("receiver")
                .and_then(|receiver| receiver.named_child(0))
                .and_then(|parameter| parameter.child_by_field_name("type"));
            return node.kind() == "method_declaration"
                && typ
                    .and_then(|typ| text(typ, &source))
                    .and_then(|typ| {
                        Binding {
                            typ: Some(typ.to_string()),
                            is_precise: true,
                        }
                        .as_type()
                    })
                    .and_then(|(typ, _)| {
                        self.resolve_name(target.file, &target.symbol.range, &typ, "type")
                    })
                    .is_some_and(|resolved| {
                        resolved.file.file_path == owner.file.file_path
                            && resolved.symbol.range == owner.symbol.range
                    });
        }
        while let Some(parent) = node.parent() {
            node = parent;
            if node.kind() == "impl_item" {
                if node.child_by_field_name("trait").is_some() {
                    return false;
                }
                let Some(typ) = node.child_by_field_name("type") else {
                    return false;
                };
                let Some(name) =
                    text(typ, &source).map(|text| text.split('<').next().unwrap_or(text).trim())
                else {
                    return false;
                };
                let range = CodeRange {
                    start_line: typ.start_position().row + 1,
                    start_col: typ.start_position().column + 1,
                    end_line: typ.end_position().row + 1,
                    end_col: typ.end_position().column + 1,
                };
                return self
                    .resolve_name(target.file, &range, name, "type")
                    .is_some_and(|resolved| {
                        resolved.file.file_path == owner.file.file_path
                            && resolved.symbol.range == owner.symbol.range
                    });
            }
        }
        false
    }

    fn self_type(&self, mut node: Node, source: &Source) -> Option<String> {
        while let Some(parent) = node.parent() {
            node = parent;
            if node.kind() == "impl_item" {
                return node
                    .child_by_field_name("type")
                    .and_then(|typ| text(typ, source))
                    .map(str::to_string);
            }
        }
        None
    }

    fn local_binding(&self, file: &ExtractedFile, call: Node, name: &str) -> Option<Binding> {
        let source = self.source(&file.file_path)?;
        if name == "self" && file.file_path.ends_with(".rs") {
            return self.self_type(call, &source).map(|typ| Binding {
                typ: Some(typ),
                is_precise: true,
            });
        }
        let mut bindings = Vec::new();
        if let Some(navigation) = &source.extracted.navigation {
            for binding in navigation
                .local_bindings
                .iter()
                .filter(|binding| binding.name == name)
            {
                let Some(node) = node_at(&source, &binding.range) else {
                    continue;
                };
                if node
                    .child_by_field_name("pattern")
                    .is_some_and(|pattern| !pattern_has_name(pattern, &source, name))
                {
                    continue;
                }
                let lexical = binding_scope(node);
                if node.end_byte() <= call.start_byte() && contains(lexical, call) {
                    let explicit_type = node
                        .child_by_field_name("type")
                        .and_then(|typ| text(typ, &source))
                        .map(str::to_string)
                        .or_else(|| {
                            if !file.file_path.ends_with(".go") {
                                return None;
                            }
                            let key = (file.file_path.clone(), node.start_byte(), name.to_string());
                            if let Some(cached) = self.go_rhs_types.borrow().get(&key) {
                                return cached.clone();
                            }
                            let resolved = self.go_binding_rhs_type(file, &source, node, name);
                            self.go_rhs_types.borrow_mut().insert(key, resolved.clone());
                            resolved
                        });
                    let inferred = binding.type_name.clone().or_else(|| {
                        binding
                            .value_type
                            .clone()
                            .filter(|typ| typ.chars().next().is_some_and(char::is_uppercase))
                    });
                    bindings.push((
                        lexical.end_byte() - lexical.start_byte(),
                        node.end_byte(),
                        Binding {
                            typ: explicit_type.clone().or(inferred),
                            is_precise: explicit_type.is_some(),
                        },
                    ));
                }
            }
        }
        let mut ancestor = call.parent();
        while let Some(node) = ancestor {
            if matches!(
                node.kind(),
                "function_item"
                    | "function_declaration"
                    | "method_declaration"
                    | "closure_expression"
                    | "func_literal"
            ) {
                for field in ["parameters", "receiver"] {
                    if let Some(parameters) = node.child_by_field_name(field) {
                        let mut cursor = parameters.walk();
                        for parameter in parameters.named_children(&mut cursor) {
                            if parameter_has_name(parameter, &source, name) {
                                let typ = parameter
                                    .child_by_field_name("type")
                                    .and_then(|typ| text(typ, &source))
                                    .map(str::to_string);
                                let lexical = node.child_by_field_name("body").unwrap_or(node);
                                bindings.push((
                                    lexical.end_byte() - lexical.start_byte(),
                                    parameter.end_byte(),
                                    Binding {
                                        typ,
                                        is_precise: true,
                                    },
                                ));
                            }
                        }
                    }
                }
            }
            ancestor = node.parent();
        }
        bindings
            .into_iter()
            .max_by_key(|(size, position, _)| (std::cmp::Reverse(*size), *position))
            .map(|(_, _, binding)| binding)
    }

    /// Extract a statically proven Go type for `name` from a `short_var_declaration` (`:=`)
    /// or untyped `var_spec` initializer: `&Type{}`, `Type{}`, `new(Type)`, `x.(Type)`, or
    /// a direct workspace constructor call (`NewFoo(...)` / `pkg.NewFoo(...)`).
    fn go_binding_rhs_type(
        &self,
        file: &ExtractedFile,
        source: &Source,
        decl: Node,
        name: &str,
    ) -> Option<String> {
        let file = self.file_by_path(&file.file_path)?;
        let (lhs_index, lhs_count, rhs_list) = match decl.kind() {
            "short_var_declaration" => {
                let left = decl.child_by_field_name("left")?;
                let mut cursor = left.walk();
                let lhs_nodes: Vec<Node> = left.named_children(&mut cursor).collect();
                let idx = lhs_nodes
                    .iter()
                    .position(|child| text(*child, source) == Some(name))?;
                (idx, lhs_nodes.len(), decl.child_by_field_name("right")?)
            }
            "var_spec" => {
                let mut cursor = decl.walk();
                let lhs_nodes: Vec<Node> =
                    decl.children_by_field_name("name", &mut cursor).collect();
                let idx = lhs_nodes
                    .iter()
                    .position(|child| text(*child, source) == Some(name))?;
                (idx, lhs_nodes.len(), decl.child_by_field_name("value")?)
            }
            _ => return None,
        };
        let mut cursor = rhs_list.walk();
        let rhs_nodes: Vec<Node> = rhs_list.named_children(&mut cursor).collect();
        let expr = if rhs_nodes.len() == lhs_count {
            rhs_nodes[lhs_index]
        } else if rhs_nodes.len() == 1 {
            rhs_nodes[0]
        } else {
            return None;
        };
        let mut expr = expr;
        while expr.kind() == "parenthesized_expression" {
            expr = expr.named_child(0)?;
        }
        if expr.kind() == "unary_expression"
            && expr
                .child_by_field_name("operator")
                .and_then(|op| text(op, source))
                == Some("&")
        {
            expr = expr.child_by_field_name("operand")?;
        }
        match expr.kind() {
            "composite_literal" if rhs_nodes.len() == lhs_count => expr
                .child_by_field_name("type")
                .and_then(|typ| text(typ, source))
                .map(str::to_string),
            "type_assertion_expression" if lhs_index == 0 => expr
                .child_by_field_name("type")
                .and_then(|typ| text(typ, source))
                .map(str::to_string),
            "call_expression" => {
                let mut func = expr.child_by_field_name("function")?;
                while matches!(
                    func.kind(),
                    "parenthesized_expression" | "index_expression" | "index_list_expression"
                ) {
                    func = func
                        .child_by_field_name("operand")
                        .or_else(|| func.named_child(0))?;
                }
                let func_text = text(func, source)?;
                if func_text == "new" && rhs_nodes.len() == lhs_count {
                    let args = expr.child_by_field_name("arguments")?;
                    if args.named_child_count() == 1 {
                        return args
                            .named_child(0)
                            .and_then(|arg| text(arg, source))
                            .map(str::to_string);
                    }
                    return None;
                }
                // Direct package/same-package constructor call (`NewSvc()` or `pkg.NewSvc()`).
                if !matches!(func.kind(), "identifier" | "selector_expression") {
                    return None;
                }
                let call_range = CodeRange {
                    start_line: expr.start_position().row + 1,
                    start_col: expr.start_position().column + 1,
                    end_line: expr.end_position().row + 1,
                    end_col: expr.end_position().column + 1,
                };
                let target = self.go_lookup(file, &call_range, func_text, "call", 0)?;
                let target_source = self.source(&target.file.file_path)?;
                let target_node = node_at(&target_source, &target.symbol.range)?;
                if !matches!(
                    target_node.kind(),
                    "function_declaration" | "method_declaration"
                ) {
                    return None;
                }
                let result = target_node.child_by_field_name("result")?;
                let ret_type_node = if result.kind() == "parameter_list" {
                    let mut rc = result.walk();
                    let params: Vec<Node> = result.named_children(&mut rc).collect();
                    let param = params.get(lhs_index)?;
                    param.child_by_field_name("type").or(Some(*param))?
                } else if lhs_index == 0 {
                    result
                } else {
                    return None;
                };
                let raw_ret = text(ret_type_node, &target_source)?;
                let stripped = strip_type_prefix(raw_ret);
                let head = stripped.split('[').next()?.trim();
                if !is_valid_type_path(head) || head == "error" {
                    return None;
                }
                if head.contains('.') {
                    return Some(head.to_string());
                }
                // Re-qualify with the caller's package alias when target lives in another package.
                if let Some((pkg_alias, _)) = func_text.split_once('.') {
                    Some(format!("{pkg_alias}.{head}"))
                } else {
                    Some(head.to_string())
                }
            }
            _ => None,
        }
    }
}

struct Binding {
    typ: Option<String>,
    is_precise: bool,
}

const RUST_DEREF_WRAPPERS: &[&str] = &[
    "Res",
    "ResMut",
    "Box",
    "Arc",
    "Rc",
    "Option",
    "Mut",
    "Ref",
    "NonSend",
    "NonSendMut",
];

fn is_std_option_method(name: &str) -> bool {
    matches!(
        name,
        "unwrap"
            | "unwrap_or"
            | "unwrap_or_else"
            | "unwrap_or_default"
            | "expect"
            | "is_some"
            | "is_none"
            | "as_ref"
            | "as_mut"
            | "as_deref"
            | "as_deref_mut"
            | "map"
            | "map_or"
            | "map_or_else"
            | "and_then"
            | "or_else"
            | "ok_or"
            | "ok_or_else"
            | "take"
            | "replace"
            | "filter"
            | "flatten"
            | "cloned"
            | "copied"
            | "insert"
            | "get_or_insert"
            | "get_or_insert_with"
    )
}

fn strip_type_prefix(raw: &str) -> &str {
    let mut typ = raw.trim();
    loop {
        let next = typ.trim_start_matches(['&', '*']).trim_start();
        let next = if let Some(rest) = next.strip_prefix('\'') {
            let after_lifetime =
                rest.trim_start_matches(|ch: char| ch.is_alphanumeric() || ch == '_');
            if after_lifetime.starts_with(char::is_whitespace) {
                after_lifetime.trim_start()
            } else {
                next
            }
        } else {
            next
        };
        let next = next
            .strip_prefix("mut ")
            .or_else(|| next.strip_prefix("const "))
            .map_or(next, str::trim_start);
        if next == typ {
            break;
        }
        typ = next;
    }
    typ
}

fn split_top_level_generic_args(inner: &str) -> Vec<&str> {
    let mut args = Vec::new();
    let mut depth = 0usize;
    let mut start = 0usize;
    for (idx, ch) in inner.char_indices() {
        match ch {
            '<' | '(' | '[' => depth += 1,
            '>' | ')' | ']' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => {
                let piece = inner[start..idx].trim();
                if !piece.is_empty() {
                    args.push(piece);
                }
                start = idx + 1;
            }
            _ => {}
        }
    }
    let tail = inner[start..].trim();
    if !tail.is_empty() {
        args.push(tail);
    }
    args
}

fn is_valid_type_path(typ: &str) -> bool {
    !typ.is_empty()
        && typ
            .chars()
            .all(|ch| ch.is_alphanumeric() || matches!(ch, '_' | ':' | '.'))
}

impl Binding {
    fn as_type(&self) -> Option<(String, bool)> {
        let typ = strip_type_prefix(self.typ.as_deref()?);
        let typ = typ.split(['<', '[']).next()?.trim();
        is_valid_type_path(typ).then(|| (typ.to_string(), self.is_precise))
    }

    /// Ordered candidate type paths for receiver resolution. Always yields the outer type first
    /// (so wrapper methods like `Res::is_changed` win when defined), followed on Rust by the
    /// unwrapped payload types of single-payload `Deref`/wrapper generics (`Res<'w, T>`,
    /// `ResMut<T>`, `Box<T>`, `Arc<T>`, `Rc<T>`, `Option<T>`, `Mut<T>`, `Ref<T>`, `NonSend<T>`,
    /// `NonSendMut<T>`). The second tuple field marks an `Option` wrapper boundary.
    fn candidate_types(&self, is_rust: bool) -> Vec<(String, bool)> {
        let Some(mut current) = self.typ.as_deref() else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for _ in 0..8 {
            let trimmed = strip_type_prefix(current);
            let (head, inner) = match trimmed.split_once('<') {
                Some((head, rest)) => (head.trim(), rest.trim_end().strip_suffix('>')),
                None => match trimmed.split_once('[') {
                    Some((head, rest)) => (head.trim(), rest.trim_end().strip_suffix(']')),
                    None => (trimmed, None),
                },
            };
            if !is_valid_type_path(head) {
                break;
            }
            let bare = head.rsplit("::").next().unwrap_or(head);
            let is_option = is_rust && bare == "Option";
            if !out.iter().any(|(existing, _)| existing == head) {
                out.push((head.to_string(), is_option));
            }
            if !is_rust || !RUST_DEREF_WRAPPERS.contains(&bare) {
                break;
            }
            let Some(inner) = inner else {
                break;
            };
            let payload_args: Vec<&str> = split_top_level_generic_args(inner)
                .into_iter()
                .filter(|arg| !arg.starts_with('\''))
                .collect();
            if payload_args.len() != 1 {
                break;
            }
            current = payload_args[0];
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project(files: &[(&str, &str)]) -> (tempfile::TempDir, Vec<std::sync::Arc<ExtractedFile>>) {
        let root = tempfile::tempdir().unwrap();
        let extractor = crate::parser::TreeSitterExtractor::new();
        let mut snapshot = Vec::new();
        for (path, source) in files {
            let full = root.path().join(path);
            std::fs::create_dir_all(full.parent().unwrap()).unwrap();
            std::fs::write(full, source).unwrap();
            if supports(path) {
                snapshot.push(std::sync::Arc::new(
                    extractor.extract(source, path).unwrap(),
                ));
            }
        }
        (root, snapshot)
    }

    #[test]
    fn unchanged_indexed_files_reuse_their_extraction_and_edited_files_extract_again() {
        let root = tempfile::tempdir().unwrap();
        let path = "src/module.ts";
        let indexed_text = "export function first() {}\n";
        std::fs::create_dir_all(root.path().join("src")).unwrap();
        std::fs::write(root.path().join(path), indexed_text).unwrap();
        let extractor = crate::parser::TreeSitterExtractor::new();
        let (mut indexed, _) = extractor.extract_for_index(indexed_text, path).unwrap();
        // Marks the indexed copy, so the test sees which extraction resolution used.
        indexed.total_lines = 99;
        let files = vec![std::sync::Arc::new(indexed)];
        let unchanged = SourceResolver::new(&files, root.path());
        assert_eq!(unchanged.source(path).unwrap().extracted.total_lines, 99);
        let edited_text = "export function first() {}\nexport function second() {}\n";
        std::fs::write(root.path().join(path), edited_text).unwrap();
        let edited = SourceResolver::new(&files, root.path());
        assert_eq!(
            edited.source(path).unwrap().extracted,
            extractor.extract_for_resolution(edited_text, path).unwrap()
        );
    }

    fn call<'a>(file: &'a ExtractedFile, name: &str) -> &'a CallSite {
        file.navigation
            .as_ref()
            .unwrap()
            .calls
            .iter()
            .find(|call| call.name == name)
            .unwrap()
    }

    #[test]
    fn rust_explicit_os_selects_conditional_modules_reexports_and_calls() {
        let (root, files) = project(&[
            ("Cargo.toml", "[package]\nname='example'\nversion='0.1.0'\n"),
            ("src/lib.rs", "mod platform; mod client;\n"),
            ("src/platform/mod.rs", "#[cfg(target_os=\"macos\")]\npub mod macos;\n#[cfg(not(target_os=\"macos\"))]\npub mod windows;\n#[cfg(target_os=\"macos\")]\npub use self::macos::run;\n#[cfg(not(target_os=\"macos\"))]\npub use self::windows::run;\n"),
            ("src/platform/macos.rs", "pub fn run() {}\n"),
            ("src/platform/windows.rs", "pub fn run() {}\n"),
            ("src/client.rs", "use crate::platform::run as renamed;\npub fn caller() {\n #[cfg(target_os=\"macos\")] { renamed(); }\n #[cfg(not(target_os=\"macos\"))] { renamed(); }\n}\n"),
        ]);
        let client = files
            .iter()
            .find(|f| f.file_path == "src/client.rs")
            .unwrap();
        assert_eq!(
            client
                .navigation
                .as_ref()
                .unwrap()
                .calls
                .iter()
                .filter(|c| c.name == "renamed")
                .count(),
            2
        );
        for target in [None, Some("macos"), Some("windows"), Some("linux")] {
            let mut resolver = SourceResolver::new(&files, root.path());
            resolver.target_os = target.map(str::to_string);
            let calls = resolver.calls(client);
            let calls: Vec<_> = calls.iter().filter(|c| c.name == "renamed").collect();
            if target.is_none() {
                assert_eq!(calls.len(), 2);
                assert!(calls
                    .iter()
                    .all(|c| resolver.resolve_call(client, c).is_none()));
            } else {
                assert_eq!(calls.len(), 1);
                let resolved = resolver.resolve_call(client, calls[0]).unwrap();
                let expected = if target == Some("macos") {
                    "src/platform/macos.rs"
                } else {
                    "src/platform/windows.rs"
                };
                assert_eq!(resolved.file.file_path, expected);
            }
        }
    }

    #[test]
    fn rust_unknown_conditions_and_conflicting_aliases_do_not_create_links() {
        let (root, files) = project(&[
            (
                "src/lib.rs",
                concat!(
                    "mod a; mod b;\n",
                    "#[cfg(custom_backend)] use crate::a::run as uncertain;\n",
                    "#[cfg(feature=\"ui\")] use crate::a::run as dual;\n",
                    "#[cfg(not(feature=\"ui\"))] use crate::b::run as dual;\n",
                    "use crate::a::run as conflict;\n",
                    "use crate::b::run as conflict;\n",
                    "fn entry() { uncertain(); dual(); conflict(); }\n",
                ),
            ),
            ("src/a.rs", "pub fn run() {}\n"),
            ("src/b.rs", "pub fn run() {}\n"),
        ]);
        let resolver = SourceResolver::new(&files, root.path());
        assert_eq!(
            files
                .iter()
                .flat_map(|f| &f.symbols)
                .filter(|s| s.name == "run")
                .count(),
            2
        );
        let calls = resolver.calls(&files[0]);
        assert_eq!(calls.len(), 3);
        assert!(calls
            .iter()
            .all(|call| resolver.resolve_call(&files[0], call).is_none()));
    }

    #[test]
    fn rust_feature_gated_modules_and_calls_resolve_without_breaking_conflicts() {
        let (root, files) = project(&[
            (
                "Cargo.toml",
                "[package]\nname='inspector'\nversion='0.1.0'\n",
            ),
            (
                "src/lib.rs",
                concat!(
                    "#[cfg(feature = \"remote\")]\n",
                    "pub mod remote;\n",
                    "#[cfg(feature = \"remote\")]\n",
                    "pub fn connect() { remote::source::poll(); }\n",
                    "#[cfg(feature = \"a\")]\n",
                    "fn branch() {}\n",
                    "#[cfg(not(feature = \"a\"))]\n",
                    "fn branch() {}\n",
                    "pub fn ambiguous() { branch(); }\n",
                ),
            ),
            ("src/remote/mod.rs", "pub mod source;\npub mod world;\n"),
            (
                "src/remote/source.rs",
                "use crate::remote::world::sync_world;\npub fn poll() { sync_world(); }\n",
            ),
            ("src/remote/world.rs", "pub fn sync_world() {}\n"),
        ]);
        let resolver = SourceResolver::new(&files, root.path());
        let lib = files.iter().find(|f| f.file_path == "src/lib.rs").unwrap();
        let source = files
            .iter()
            .find(|f| f.file_path == "src/remote/source.rs")
            .unwrap();
        let world = files
            .iter()
            .find(|f| f.file_path == "src/remote/world.rs")
            .unwrap();

        // Calls inside and into a `#[cfg(feature = "...")]` module resolve cleanly.
        let poll_target = resolver.resolve_call(lib, call(lib, "poll")).unwrap();
        assert_eq!(poll_target.file.file_path, "src/remote/source.rs");
        assert_eq!(poll_target.symbol.name, "poll");
        let sync_target = resolver
            .resolve_call(source, call(source, "sync_world"))
            .unwrap();
        assert_eq!(sync_target.file.file_path, "src/remote/world.rs");
        assert_eq!(sync_target.symbol.name, "sync_world");

        // Strict proof consumers (`condition_at`) still observe feature-gated code as conditional.
        assert_eq!(
            resolver.condition_at(&source.file_path, &source.symbols[0].range),
            None
        );
        assert_eq!(
            resolver.condition_at(&world.file_path, &world.symbols[0].range),
            None
        );

        // Mutually-exclusive feature branches remain unresolved (no arbitrary winner).
        assert!(resolver.resolve_call(lib, call(lib, "branch")).is_none());
    }

    #[test]
    fn rust_dispatched_field_calls_and_cross_file_inherent_impls_resolve() {
        let _config = crate::config::pin_test_config(crate::config::ResolvedConfig::default());
        let entries = [
            ("Cargo.toml", "[package]\nname='engine'\nversion='0.1.0'\n"),
            ("src/lib.rs", "pub mod types;\npub mod ops;\n"),
            (
                "src/types.rs",
                "pub struct Store;\nimpl Store { pub fn flush(&self) {} }\npub struct Worker { pub store: Store }\n",
            ),
            (
                "src/ops.rs",
                concat!(
                    "use crate::types::Worker;\n",
                    "impl Worker {\n",
                    "    pub fn step(&self) {}\n",
                    "    pub fn run(&self) {\n",
                    "        self.step();\n",
                    "        self.store.flush();\n",
                    "    }\n",
                    "}\n",
                    "pub fn drive<'a>(worker: &'a mut Worker) {\n",
                    "    worker.step();\n",
                    "    worker.store.flush();\n",
                    "}\n",
                ),
            ),
        ];
        let (root, files) = project(&entries);
        let sources: HashMap<String, String> = entries
            .iter()
            .map(|(path, src)| ((*path).to_string(), (*src).to_string()))
            .collect();
        let files_arc = std::sync::Arc::new(files);
        let impl_index = crate::implementations::ImplementationIndex::build_at(
            std::sync::Arc::clone(&files_arc),
            &sources,
            root.path(),
        );
        let resolver =
            SourceResolver::new(&files_arc, root.path()).with_implementations(&impl_index);
        let ops = files_arc
            .iter()
            .find(|f| f.file_path == "src/ops.rs")
            .unwrap();

        let step_calls: Vec<_> = resolver
            .calls(ops)
            .into_iter()
            .filter(|c| c.name == "step")
            .collect();
        assert_eq!(step_calls.len(), 2);
        for c in &step_calls {
            let target = resolver
                .resolve_call(ops, c)
                .expect("expected cross-file inherent impl");
            assert_eq!(target.file.file_path, "src/ops.rs");
            assert_eq!(target.symbol.name, "step");
            assert!(target.is_precise);
        }

        let flush_calls: Vec<_> = resolver
            .calls(ops)
            .into_iter()
            .filter(|c| c.name == "flush")
            .collect();
        assert_eq!(flush_calls.len(), 2);
        for c in &flush_calls {
            let target = resolver
                .resolve_call(ops, c)
                .expect("expected dispatched field method call");
            assert_eq!(target.file.file_path, "src/types.rs");
            assert_eq!(target.symbol.name, "flush");
            assert!(target.is_precise);
        }
    }

    #[test]
    fn rust_group_alias_and_inline_module_use_the_declared_source() {
        let (root, files) = project(&[
            ("Cargo.toml", "[package]\nname='example'\nversion='0.1.0'\n"),
            ("src/lib.rs", "mod a; mod b; use crate::a::{run as renamed, nested::{VALUE}}; pub fn entry() { renamed(); }\n"),
            ("src/a.rs", "pub fn run() {} pub mod nested { pub const VALUE: u32 = 1; }\n"),
            ("src/b.rs", "pub fn run() {}\n"),
        ]);
        let resolver = SourceResolver::new(&files, root.path());
        let entry = &files[0];
        let target = resolver
            .resolve_call(entry, call(entry, "renamed"))
            .unwrap();
        assert_eq!(target.file.file_path, "src/a.rs");
        assert_eq!(target.symbol.name, "run");
        assert!(target.is_precise);
        let imported = resolver
            .resolve_name(entry, &call(entry, "renamed").range, "VALUE", "const")
            .unwrap();
        assert_eq!(imported.file.file_path, "src/a.rs");
        assert_eq!(imported.symbol.name, "VALUE");
        assert!(!entry
            .navigation
            .as_ref()
            .unwrap()
            .imports
            .iter()
            .any(|import| import.local_name.contains('}')));
    }

    #[test]
    fn rust_methods_do_not_cross_same_named_inline_types_or_local_shadowing() {
        let (root, files) = project(&[(
            "lib.rs",
            r#"
mod left { pub struct Worker; impl Worker { pub fn run(&self) {} } }
mod right { pub struct Worker; impl Worker { pub fn run(&self) {} } }
use left::Worker;
pub fn entry(worker: &Worker) { worker.run(); }
pub fn shadow(worker: &Worker) { let worker = "string"; worker.run(); }
"#,
        )]);
        let resolver = SourceResolver::new(&files, root.path());
        let calls: Vec<_> = files[0]
            .navigation
            .as_ref()
            .unwrap()
            .calls
            .iter()
            .filter(|call| call.name == "run")
            .collect();
        let target = resolver.resolve_call(&files[0], calls[0]).unwrap();
        assert_eq!(target.symbol.range.start_line, 2);
        assert!(resolver.resolve_call(&files[0], calls[1]).is_none());
    }

    #[test]
    fn go_imports_and_receivers_do_not_join_foreign_packages_or_test_packages() {
        let (root, files) = project(&[
            ("go.mod", "module example.local/app\n"),
            ("main.go", "package main\nimport alias \"example.local/app/worker\"\nfunc entry(value *alias.Worker) { alias.Run(); value.Work(); }\n"),
            ("worker/worker.go", "package worker\ntype Worker struct {}\nfunc Run() {}\nfunc (*Worker) Work() {}\n"),
            ("worker/external_test.go", "package worker_test\nfunc Run() {}\n"),
            ("other/worker.go", "package other\ntype Worker struct {}\nfunc Run() {}\nfunc (*Worker) Work() {}\n"),
        ]);
        let resolver = SourceResolver::new(&files, root.path());
        for name in ["Run", "Work"] {
            let target = resolver
                .resolve_call(&files[0], call(&files[0], name))
                .unwrap_or_else(|| panic!("expected source target for {name}"));
            assert_eq!(target.file.file_path, "worker/worker.go");
            assert!(target.is_precise);
        }
    }

    #[test]
    fn go_constants_respect_package_and_lexical_scope() {
        let (root, files) = project(&[
            ("main.go", "package main\nfunc other() { const VALUE = 1; _ = VALUE }\nfunc caller() int { return VALUE }\nfunc local() int { const VALUE = 3; return VALUE }\n"),
            ("constants.go", "package main\nconst VALUE = 2\n"),
        ]);
        let resolver = SourceResolver::new(&files, root.path());
        for (name, path) in [("caller", "constants.go"), ("local", "main.go")] {
            let symbol = files[0]
                .symbols
                .iter()
                .find(|symbol| symbol.name == name)
                .unwrap();
            let source = resolver.source("main.go").unwrap();
            let function = node_at(&source, &symbol.range).unwrap();
            let body = function.child_by_field_name("body").unwrap();
            let mut cursor = body.walk();
            let statement = body
                .named_children(&mut cursor)
                .find(|node| node.kind() == "statement_list")
                .unwrap();
            let reference = statement
                .named_child((statement.named_child_count() - 1).try_into().unwrap())
                .unwrap();
            let target = resolver
                .resolve_name(&files[0], &node_range(reference), "VALUE", "const")
                .unwrap();
            assert_eq!(target.file.file_path, path);
        }
    }

    #[test]
    fn rust_binary_crate_paths_do_not_resolve_into_the_library() {
        let (root, files) = project(&[
            ("Cargo.toml", "[package]\nname='example'\nversion='0.1.0'\n"),
            ("src/lib.rs", "pub fn run() {}\n"),
            ("src/main.rs", "fn main() { crate::run(); }\nfn run() {}\n"),
        ]);
        let resolver = SourceResolver::new(&files, root.path());
        let target = resolver
            .resolve_call(&files[1], call(&files[1], "run"))
            .unwrap();
        assert_eq!(target.file.file_path, "src/main.rs");
    }

    #[test]
    fn go_import_name_shadows_a_constant_in_another_file() {
        let (root, files) = project(&[
            ("main.go", "package main\nimport VALUE \"strings\"\nfunc caller() { _ = VALUE.Clone(\"x\") }\n"),
            ("constants.go", "package main\nconst VALUE = 2\n"),
        ]);
        let resolver = SourceResolver::new(&files, root.path());
        assert!(resolver
            .resolve_name(&files[0], &call(&files[0], "Clone").range, "VALUE", "const")
            .is_none());
    }

    #[test]
    fn inferred_receivers_remain_unresolved_while_explicit_types_keep_locations() {
        let (root, files) = project(&[(
            "lib.rs",
            concat!(
                "struct Worker; impl Worker { fn new() -> Self { Self } fn run(&self) {} }\n",
                "fn entry() {\n  let inferred = Worker::new(); inferred.run();\n",
                "  let explicit: Worker = Worker::new(); explicit.run();\n}\n",
            ),
        )]);
        let resolver = SourceResolver::new(&files, root.path());
        let calls: Vec<_> = resolver
            .calls(&files[0])
            .into_iter()
            .filter(|call| call.name == "run")
            .collect();
        assert_eq!(calls.len(), 2);
        assert!(resolver.resolve_call(&files[0], &calls[0]).is_none());
        let target = resolver.resolve_call(&files[0], &calls[1]).unwrap();
        assert_eq!(target.symbol.owner.as_deref(), Some("Worker"));
        assert!(target.is_precise);
    }

    #[test]
    fn callback_parameters_and_generic_types_do_not_resolve_as_global_definitions() {
        let (root, files) = project(&[("lib.rs", concat!(
            "struct Worker; impl Worker { fn trim(&self) {} }\n",
            "fn target() {}\n",
            "fn callbacks(value: Worker) { let callback = |target: fn(), value: &str| { target(); value.trim(); }; }\n",
            "trait Runner { fn act(&self); }\n",
            "struct T; impl T { fn act(&self) {} }\n",
            "fn generic<T: Runner>(value: T) { value.act(); }\n",
        ))]);
        let resolver = SourceResolver::new(&files, root.path());
        for name in ["target", "trim", "act"] {
            assert!(
                resolver
                    .resolve_call(&files[0], call(&files[0], name))
                    .is_none(),
                "unexpected global target for {name}"
            );
        }
        let (root, files) = project(&[(
            "main.go",
            concat!(
                "package main\nfunc Target() {}\n",
                "func callback() { _ = func(Target func()) { Target() } }\n",
                "type T struct{}\nfunc (T) Act() {}\n",
                "type Runner interface { Act() }\n",
                "func generic[T Runner](value T) { value.Act() }\n",
            ),
        )]);
        let resolver = SourceResolver::new(&files, root.path());
        for name in ["Target", "Act"] {
            assert!(
                resolver
                    .resolve_call(&files[0], call(&files[0], name))
                    .is_none(),
                "unexpected global Go target for {name}"
            );
        }
    }

    #[test]
    fn inner_local_bindings_override_closure_parameters_without_leaking_loop_bindings() {
        let (root, files) = project(&[(
            "lib.rs",
            concat!(
                "struct Worker; impl Worker { fn trim(&self) {} }\n",
                "fn target() {}\n",
                "fn entry() {\n",
                "  let callback = |value: &str| { let value: Worker = Worker; value.trim(); };\n",
                "  for target in [1, 2] {}\n",
                "  target();\n",
                "}\n",
            ),
        )]);
        let resolver = SourceResolver::new(&files, root.path());
        for name in ["trim", "target"] {
            let target = resolver
                .resolve_call(&files[0], call(&files[0], name))
                .unwrap();
            assert_eq!(target.symbol.name, name);
        }
    }

    #[test]
    fn stale_import_and_local_binding_are_checked_against_current_source() {
        let original = "mod left1; mod right; use crate::left1::run; fn entry() { run(); }\n";
        let (root, files) = project(&[
            ("Cargo.toml", "[package]\nname='example'\nversion='0.1.0'\n"),
            ("src/lib.rs", original),
            ("src/left1.rs", "pub fn run() {}\n"),
            ("src/right.rs", "pub fn run() {}\n"),
        ]);
        std::fs::write(
            root.path().join("src/lib.rs"),
            original.replace("use crate::left1", "use crate::right"),
        )
        .unwrap();
        let resolver = SourceResolver::new(&files, root.path());
        let target = resolver
            .resolve_call(&files[0], call(&files[0], "run"))
            .unwrap();
        assert_eq!(target.file.file_path, "src/right.rs");

        let original = "fn target() {}\nfn entry() {\n                        \n    target();\n}\n";
        let (root, files) = project(&[("lib.rs", original)]);
        std::fs::write(
            root.path().join("lib.rs"),
            original.replace("                        ", "    let target = || {};  "),
        )
        .unwrap();
        let resolver = SourceResolver::new(&files, root.path());
        assert!(resolver
            .resolve_call(&files[0], call(&files[0], "target"))
            .is_none());
    }

    #[test]
    fn stale_symbol_spelling_is_not_confirmed_by_matching_ranges() {
        let (root, files) = project(&[("lib.rs", "fn before() {}\nfn caller() { before(); }\n")]);
        std::fs::write(
            root.path().join("lib.rs"),
            "fn afterx() {}\nfn caller() { before(); }\n",
        )
        .unwrap();
        let resolver = SourceResolver::new(&files, root.path());
        assert!(resolver
            .resolve_call(&files[0], call(&files[0], "before"))
            .is_none());
    }

    #[test]
    fn rust_unresolvable_os_glob_does_not_abort_unconditional_sibling_globs() {
        let (root, files) = project(&[
            ("Cargo.toml", "[package]\nname='app'\nversion='0.1.0'\n"),
            (
                "src/lib.rs",
                concat!(
                    "#![cfg_attr(docsrs, feature(doc_cfg))]\n",
                    "mod plugin;\n",
                    "#[cfg(any(unix, windows))]\n",
                    "mod ctrl_c;\n",
                    "pub use plugin::*;\n",
                    "#[cfg(any(unix, windows))]\n",
                    "pub use ctrl_c::*;\n",
                    "mod caller;\n",
                ),
            ),
            ("src/plugin.rs", "pub fn register() {}\n"),
            ("src/ctrl_c.rs", "pub fn handle_signal() {}\n"),
            (
                "src/caller.rs",
                "use crate::{register, handle_signal};\npub fn run() { register(); handle_signal(); }\n",
            ),
        ]);
        let resolver = SourceResolver::new(&files, root.path());
        let caller = files
            .iter()
            .find(|f| f.file_path == "src/caller.rs")
            .unwrap();
        let target = resolver
            .resolve_call(caller, call(caller, "register"))
            .expect("unconditional sibling glob should resolve");
        assert_eq!(target.file.file_path, "src/plugin.rs");
        assert_eq!(target.symbol.name, "register");
        // OS-gated glob symbol remains unresolved when target_os is unset.
        assert!(resolver
            .resolve_call(caller, call(caller, "handle_signal"))
            .is_none());
    }

    #[test]
    fn rust_wrapper_receivers_unwrap_payload_while_preferring_outer_methods() {
        let (root, files) = project(&[
            ("Cargo.toml", "[package]\nname='ecs'\nversion='0.1.0'\n"),
            (
                "src/lib.rs",
                concat!(
                    "pub struct Res<'w, T>(&'w T);\n",
                    "impl<'w, T> Res<'w, T> { pub fn is_changed(&self) -> bool { true } }\n",
                    "pub struct ResMut<'w, T>(&'w mut T);\n",
                    "pub struct Assets<T>(T);\n",
                    "impl<T> Assets<T> { pub fn get_mut(&mut self) {} }\n",
                    "pub struct RemoteSource;\n",
                    "impl RemoteSource {\n",
                    "    pub fn is_changed(&self) -> bool { false }\n",
                    "    pub fn poll(&self) {}\n",
                    "    pub fn unwrap(&self) {}\n",
                    "}\n",
                    "pub fn sys<'w>(\n",
                    "    res: Res<'w, RemoteSource>,\n",
                    "    mut mats: ResMut<'w, Assets<RemoteSource>>,\n",
                    "    boxed: Box<&'w mut RemoteSource>,\n",
                    "    opt: Option<RemoteSource>,\n",
                    ") {\n",
                    "    let _ = res.is_changed();\n",
                    "    res.poll();\n",
                    "    mats.get_mut();\n",
                    "    boxed.poll();\n",
                    "    opt.unwrap();\n",
                    "    opt.poll();\n",
                    "}\n",
                ),
            ),
        ]);
        let resolver = SourceResolver::new(&files, root.path());
        let lib = &files[0];
        let calls = resolver.calls(lib);

        let is_changed = calls.iter().find(|c| c.name == "is_changed").unwrap();
        let target = resolver.resolve_call(lib, is_changed).unwrap();
        assert_eq!(target.symbol.owner.as_deref(), Some("Res"));

        let get_mut = calls.iter().find(|c| c.name == "get_mut").unwrap();
        let target = resolver.resolve_call(lib, get_mut).unwrap();
        assert_eq!(target.symbol.owner.as_deref(), Some("Assets"));

        let polls: Vec<_> = calls.iter().filter(|c| c.name == "poll").collect();
        assert_eq!(polls.len(), 3);
        for c in polls {
            let target = resolver.resolve_call(lib, c).unwrap();
            assert_eq!(target.symbol.owner.as_deref(), Some("RemoteSource"));
        }

        // Standard Option::unwrap must not falsely resolve to RemoteSource::unwrap.
        let unwrap_call = calls.iter().find(|c| c.name == "unwrap").unwrap();
        assert!(resolver.resolve_call(lib, unwrap_call).is_none());
    }
}
