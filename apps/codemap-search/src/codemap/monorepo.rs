use super::summary::{
    build_directory_summaries, significant_symbols, DirectorySummary, ExtractedFileSummary,
};

/// Conventional monorepo container directories. Monorepo-specific views treat their
/// immediate children as workspace scopes (`apps/api`, `packages/ui`, ...).
const WORKSPACE_CONTAINER_DIRS: &[&str] = &["apps", "packages", "crates", "libs", "services"];
/// Maximum scopes listed individually inside one workspace container (`crates/`, `packages/`,
/// etc.) before the container collapses into a single summary line.
const CONTAINER_COMPACT_THRESHOLD: usize = 24;
/// Maximum top-level source roots listed before smaller roots are folded into a summary line.
const TOP_LEVEL_COMPACT_THRESHOLD: usize = 24;
const TOP_LEVEL_COMPACT_KEEP: usize = 16;
const CONTAINER_PREVIEW_SCOPES: usize = 3;

fn immediate_child_under(path: &str, parent: &str) -> bool {
    let Some(remainder) = path.strip_prefix(parent).and_then(|p| p.strip_prefix('/')) else {
        return false;
    };
    !remainder.is_empty() && !remainder.contains('/')
}

fn conventional_workspace_scope_summaries(
    directories: &[DirectorySummary],
) -> Vec<&DirectorySummary> {
    directories
        .iter()
        .filter(|dir| {
            WORKSPACE_CONTAINER_DIRS
                .iter()
                .any(|container| immediate_child_under(&dir.path, container))
        })
        .collect()
}

fn workspace_scope_summaries(directories: &[DirectorySummary]) -> Vec<&DirectorySummary> {
    let scopes = conventional_workspace_scope_summaries(directories);
    if scopes.len() >= 2 {
        scopes
    } else {
        Vec::new()
    }
}

fn top_level_source_roots(directories: &[DirectorySummary]) -> Vec<&DirectorySummary> {
    directories
        .iter()
        .filter(|dir| !dir.path.contains('/'))
        .filter(|dir| !WORKSPACE_CONTAINER_DIRS.contains(&dir.path.as_str()))
        // Keep the documented repo-wide aliases unambiguous: a top-level directory
        // named after one is ordinary source content, but not a selectable scope.
        .filter(|dir| !is_all_workspace_scope_input(&dir.path))
        .collect()
}

/// The paths a monorepo root inventory offers as selectable scopes. Conventional workspace
/// children establish the monorepo boundary; top-level source roots then participate in that
/// same selection contract rather than being informational-only output.
fn selectable_scope_summaries(directories: &[DirectorySummary]) -> Vec<&DirectorySummary> {
    let mut scopes = workspace_scope_summaries(directories);
    if scopes.is_empty() && looks_like_monorepo_workspace() {
        scopes = conventional_workspace_scope_summaries(directories);
    }
    if !scopes.is_empty() {
        scopes.extend(top_level_source_roots(directories));
    }
    scopes.sort_by(|left, right| left.path.cmp(&right.path));
    scopes.dedup_by(|left, right| left.path == right.path);
    scopes
}

fn file_summaries(
    files: &[std::sync::Arc<crate::parser::ExtractedFile>],
) -> Vec<ExtractedFileSummary<'_>> {
    let mut files_summary: Vec<ExtractedFileSummary<'_>> = files
        .iter()
        .map(|file| ExtractedFileSummary {
            file_path: super::normalize_path(&file.file_path).into_owned(),
            total_lines: file.total_lines,
            symbol_count: significant_symbols(&file.symbols).count(),
            symbols: Vec::new(),
            outline: None,
        })
        .collect();
    files_summary.sort_by(|left, right| left.file_path.cmp(&right.file_path));
    files_summary
}

fn filesystem_workspace_scope_paths() -> Vec<String> {
    let mut scopes = Vec::new();
    for container in WORKSPACE_CONTAINER_DIRS {
        let Ok(entries) = std::fs::read_dir(container) else {
            continue;
        };
        for entry in entries.filter_map(Result::ok) {
            if !entry.file_type().is_ok_and(|file_type| file_type.is_dir()) {
                continue;
            }
            scopes.push(format!(
                "{container}/{}",
                entry.file_name().to_string_lossy()
            ));
        }
    }
    scopes.sort();
    if scopes.len() >= 2 {
        scopes
    } else {
        Vec::new()
    }
}

pub fn is_all_workspace_scope_input(input: &str) -> bool {
    let trimmed = input.trim();
    if trimmed.eq_ignore_ascii_case("all")
        || trimmed.eq_ignore_ascii_case("root")
        || trimmed.eq_ignore_ascii_case("repo")
        || trimmed == "전체"
    {
        return true;
    }
    super::normalize_path(trimmed).is_empty()
}

/// Scope metadata belongs to one published index generation, not to an individual request.
#[derive(Debug, Clone)]
pub(crate) struct WorkspaceCatalog {
    total_files: usize,
    total_symbols: usize,
    scopes: Vec<DirectorySummary>,
    paths: Vec<String>,
    languages: std::collections::BTreeMap<String, Vec<(String, usize)>>,
    container_languages: std::collections::BTreeMap<String, Vec<(String, usize)>>,
}

impl WorkspaceCatalog {
    pub(crate) fn new(files: &[std::sync::Arc<crate::parser::ExtractedFile>]) -> Self {
        let summaries = file_summaries(files);
        let directories = build_directory_summaries(&summaries);
        let scopes: Vec<_> = selectable_scope_summaries(&directories)
            .into_iter()
            .cloned()
            .collect();
        let paths = if scopes.is_empty() {
            filesystem_workspace_scope_paths()
        } else {
            scopes.iter().map(|scope| scope.path.clone()).collect()
        };
        let mut counts: std::collections::BTreeMap<
            String,
            std::collections::BTreeMap<String, usize>,
        > = std::collections::BTreeMap::new();
        for file in files {
            let path = super::normalize_path(&file.file_path);
            let language = crate::lang::language_name_for_path(std::path::Path::new(path.as_ref()))
                .unwrap_or("other");
            for scope in &scopes {
                if path == scope.path || path.starts_with(&format!("{}/", scope.path)) {
                    *counts
                        .entry(scope.path.clone())
                        .or_default()
                        .entry(language.to_string())
                        .or_default() += 1;
                }
            }
        }
        let mut container_counts: std::collections::BTreeMap<
            String,
            std::collections::BTreeMap<String, usize>,
        > = std::collections::BTreeMap::new();
        for (scope_path, lang_counts) in &counts {
            if let Some(container) = WORKSPACE_CONTAINER_DIRS
                .iter()
                .copied()
                .find(|container| immediate_child_under(scope_path, container))
            {
                let entry = container_counts.entry(container.to_string()).or_default();
                for (language, count) in lang_counts {
                    *entry.entry(language.clone()).or_default() += count;
                }
            }
        }
        let top_languages = |counts: std::collections::BTreeMap<String, usize>| {
            let mut languages: Vec<_> = counts.into_iter().collect();
            languages.sort_by(|left, right| right.1.cmp(&left.1).then(left.0.cmp(&right.0)));
            languages.truncate(3);
            languages
        };
        let languages = counts
            .into_iter()
            .map(|(scope, counts)| (scope, top_languages(counts)))
            .collect();
        let container_languages = container_counts
            .into_iter()
            .map(|(container, counts)| (container, top_languages(counts)))
            .collect();
        Self {
            total_files: files.len(),
            total_symbols: summaries.iter().map(|file| file.symbol_count).sum(),
            scopes,
            paths,
            languages,
            container_languages,
        }
    }

    pub(crate) fn is_ambiguous(&self, input: &str) -> bool {
        if is_all_workspace_scope_input(input) {
            return false;
        }
        let normalized = super::normalize_path(input);
        let scopes = &self.paths;
        if scopes.iter().any(|scope| {
            normalized == scope.as_str() || normalized.starts_with(&format!("{scope}/"))
        }) {
            return false;
        }
        let head = normalized.split('/').next().unwrap_or_default();
        scopes
            .iter()
            .filter(|scope| scope.rsplit('/').next() == Some(head))
            .take(2)
            .count()
            > 1
    }

    pub(crate) fn resolve_path(&self, input: &str) -> Option<String> {
        if is_all_workspace_scope_input(input) {
            return None;
        }
        let normalized = super::normalize_path(input).into_owned();
        let scopes = &self.paths;
        if scopes.iter().any(|scope| {
            normalized == scope.as_str() || normalized.starts_with(&format!("{scope}/"))
        }) {
            return Some(normalized);
        }
        let (head, tail) = normalized
            .split_once('/')
            .map_or((normalized.as_str(), ""), |(head, tail)| (head, tail));
        let mut matches = scopes
            .iter()
            .filter(|scope| scope.rsplit('/').next() == Some(head))
            .collect::<Vec<_>>();
        if self.is_ambiguous(input) {
            return None;
        }
        if matches.is_empty() {
            return None;
        }
        let scope = matches.remove(0);
        if tail.is_empty() {
            Some(scope.clone())
        } else {
            Some(format!("{scope}/{tail}"))
        }
    }

    pub(crate) fn scope_for_input(&self, input: &str) -> Option<String> {
        if is_all_workspace_scope_input(input) {
            return None;
        }
        let normalized = self.resolve_path(input)?;
        self.paths
            .iter()
            .filter(|scope| {
                normalized == scope.as_str() || normalized.starts_with(&format!("{scope}/"))
            })
            .max_by_key(|scope| scope.len())
            .cloned()
    }

    /// Search keeps the resolved subdirectory; workspace identity remains separate.
    /// A file selects its containing directory, matching directory-scope semantics.
    pub(crate) fn search_scope_for_input(&self, input: &str) -> Option<String> {
        let normalized = self.resolve_path(input)?;
        let path = std::path::Path::new(&normalized);
        if path.is_file() {
            path.parent()
                .map(|parent| parent.to_string_lossy().into_owned())
        } else {
            Some(normalized)
        }
    }

    pub(crate) fn root_view(&self) -> Option<String> {
        (!self.scopes.is_empty()).then(|| self.to_string())
    }
}

pub fn is_ambiguous_workspace_scope_input(
    files: &[std::sync::Arc<crate::parser::ExtractedFile>],
    input: &str,
) -> bool {
    WorkspaceCatalog::new(files).is_ambiguous(input)
}

pub fn resolve_workspace_path_input(
    files: &[std::sync::Arc<crate::parser::ExtractedFile>],
    input: &str,
) -> Option<String> {
    WorkspaceCatalog::new(files).resolve_path(input)
}

pub fn workspace_scope_for_input(
    files: &[std::sync::Arc<crate::parser::ExtractedFile>],
    input: &str,
) -> Option<String> {
    WorkspaceCatalog::new(files).scope_for_input(input)
}

pub fn looks_like_monorepo_workspace() -> bool {
    !filesystem_workspace_scope_paths().is_empty()
}

fn format_languages(languages: Option<&Vec<(String, usize)>>) -> String {
    languages
        .map(|languages| {
            languages
                .iter()
                .map(|(language, count)| format!("{language} {count}"))
                .collect::<Vec<_>>()
                .join(", ")
        })
        .unwrap_or_default()
}

impl std::fmt::Display for WorkspaceCatalog {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        writeln!(formatter, "# Root Codemap Overview")?;
        writeln!(formatter)?;
        writeln!(formatter, "- **Total Files**: {}", self.total_files)?;
        writeln!(formatter, "- **Total Symbols**: {}", self.total_symbols)?;
        writeln!(formatter)?;
        writeln!(formatter, "## Workspace Scopes")?;
        let mut by_container: std::collections::BTreeMap<&str, Vec<&DirectorySummary>> =
            std::collections::BTreeMap::new();
        let mut top_level: Vec<&DirectorySummary> = Vec::new();
        for scope in &self.scopes {
            if let Some(container) = WORKSPACE_CONTAINER_DIRS
                .iter()
                .copied()
                .find(|container| immediate_child_under(&scope.path, container))
            {
                by_container.entry(container).or_default().push(scope);
            } else {
                top_level.push(scope);
            }
        }

        let mut rows: Vec<(String, String)> = Vec::new();
        let mut is_compacted = false;
        let format_scope = |scope: &DirectorySummary| {
            let languages = format_languages(self.languages.get(&scope.path));
            format!(
                "- {} ({} files, {} symbols) — languages: {}",
                scope.path, scope.file_count, scope.symbol_count, languages
            )
        };

        for (container, children) in by_container {
            if children.len() > CONTAINER_COMPACT_THRESHOLD {
                is_compacted = true;
                let files: usize = children.iter().map(|s| s.file_count).sum();
                let symbols: usize = children.iter().map(|s| s.symbol_count).sum();
                let mut by_size = children.clone();
                by_size.sort_by(|left, right| {
                    right
                        .file_count
                        .cmp(&left.file_count)
                        .then(right.symbol_count.cmp(&left.symbol_count))
                        .then(left.path.cmp(&right.path))
                });
                let preview: Vec<&str> = by_size
                    .iter()
                    .take(CONTAINER_PREVIEW_SCOPES)
                    .map(|s| s.path.as_str())
                    .collect();
                let omitted = children.len().saturating_sub(preview.len());
                let languages = format_languages(self.container_languages.get(container));
                let key = format!("{container}/*");
                let line = format!(
                    "- {key} ({} scopes, {files} files, {symbols} symbols; largest: {}, +{omitted} more) — languages: {languages}",
                    children.len(),
                    preview.join(", "),
                );
                rows.push((key, line));
            } else {
                for scope in children {
                    rows.push((scope.path.clone(), format_scope(scope)));
                }
            }
        }

        let mut omitted_top_level: Option<(usize, usize, usize)> = None;
        if top_level.len() > TOP_LEVEL_COMPACT_THRESHOLD {
            is_compacted = true;
            let mut by_size = top_level;
            by_size.sort_by(|left, right| {
                right
                    .file_count
                    .cmp(&left.file_count)
                    .then(right.symbol_count.cmp(&left.symbol_count))
                    .then(left.path.cmp(&right.path))
            });
            for scope in by_size.iter().take(TOP_LEVEL_COMPACT_KEEP) {
                rows.push((scope.path.clone(), format_scope(scope)));
            }
            let rest = &by_size[TOP_LEVEL_COMPACT_KEEP..];
            omitted_top_level = Some((
                rest.len(),
                rest.iter().map(|s| s.file_count).sum(),
                rest.iter().map(|s| s.symbol_count).sum(),
            ));
        } else {
            for scope in top_level {
                rows.push((scope.path.clone(), format_scope(scope)));
            }
        }

        rows.sort_by(|left, right| left.0.cmp(&right.0));
        for (_, line) in rows {
            writeln!(formatter, "{line}")?;
        }
        if let Some((count, files, symbols)) = omitted_top_level {
            writeln!(
                formatter,
                "- ... ({count} smaller top-level scopes, {files} files, {symbols} symbols)"
            )?;
        }
        if is_compacted {
            writeln!(formatter)?;
            writeln!(
                formatter,
                "_Compact scope view ({} selectable scopes total). Use repo-wide `search` or `find` to discover specific scopes; every child path under a summarized container remains a valid `workspace_scope`._",
                self.scopes.len()
            )?;
        }
        Ok(())
    }
}

pub fn generate_root_view(
    files: &[std::sync::Arc<crate::parser::ExtractedFile>],
) -> Option<String> {
    WorkspaceCatalog::new(files).root_view()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::{CodeRange, ExtractedFile, ExtractedSymbol, SymbolFlags};
    use std::sync::Arc;

    fn mock_file(path: &str, sym: &str) -> Arc<ExtractedFile> {
        Arc::new(ExtractedFile {
            file_path: path.to_string(),
            total_lines: 10,
            symbols: vec![ExtractedSymbol {
                name: sym.to_string(),
                kind: "fn".to_string(),
                range: CodeRange {
                    start_line: 1,
                    start_col: 1,
                    end_line: 1,
                    end_col: 10,
                },
                docstring: None,
                flags: SymbolFlags {
                    has_todo: false,
                    has_fixme: false,
                    is_test: false,
                    is_exported: true,
                    is_deprecated: false,
                },
                owner: None,
            }],
            literals: Vec::new(),
            docstrings: Vec::new(),
            member_names: Vec::new(),
            navigation: None,
        })
    }

    #[test]
    fn large_workspace_container_compacts_while_preserving_selection_and_top_level_roots() {
        let mut files = vec![
            mock_file("pkg/core.go", "run"),
            mock_file("public/app.ts", "mount"),
            mock_file("examples/demo.rs", "main"),
        ];
        for idx in 0..35 {
            let count = if idx == 7 {
                5
            } else if idx == 2 {
                3
            } else {
                1
            };
            for f in 0..count {
                files.push(mock_file(
                    &format!("crates/bevy_mod_{idx:02}/src/f{f}.rs"),
                    &format!("sym_{idx}_{f}"),
                ));
            }
        }
        let catalog = WorkspaceCatalog::new(&files);
        let rendered = catalog.root_view().expect("monorepo catalog renders");
        assert!(rendered.contains("- crates/* (35 scopes,"), "{rendered}");
        assert!(
            rendered.contains("largest: crates/bevy_mod_07, crates/bevy_mod_02,"),
            "{rendered}"
        );
        assert!(
            rendered.contains("- pkg (1 files, 1 symbols)"),
            "{rendered}"
        );
        assert!(
            rendered.contains("- public (1 files, 1 symbols)"),
            "{rendered}"
        );
        assert!(
            rendered.contains("Use repo-wide `search` or `find`"),
            "{rendered}"
        );
        assert!(
            !rendered.contains("- crates/bevy_mod_30 ("),
            "individual small crates should not be dumped verbatim:\n{rendered}"
        );
        // Every summarized crate remains selectable by path or unique basename.
        assert_eq!(
            catalog.scope_for_input("crates/bevy_mod_30").as_deref(),
            Some("crates/bevy_mod_30")
        );
        assert_eq!(
            catalog.scope_for_input("bevy_mod_30").as_deref(),
            Some("crates/bevy_mod_30")
        );
    }

    #[test]
    fn small_and_medium_monorepos_keep_every_scope_verbatim() {
        let files = vec![
            mock_file("apps/provisioning/sync.go", "sync"),
            mock_file("apps/dashboard/view.go", "view"),
            mock_file("packages/grafana-ui/button.ts", "Button"),
            mock_file("pkg/server.go", "serve"),
            mock_file("public/index.ts", "boot"),
        ];
        let catalog = WorkspaceCatalog::new(&files);
        let rendered = catalog.root_view().expect("monorepo catalog renders");
        assert!(
            rendered.contains("- apps/provisioning (1 files, 1 symbols) — languages: go 1"),
            "{rendered}"
        );
        assert!(
            rendered.contains("- pkg (1 files, 1 symbols) — languages: go 1"),
            "{rendered}"
        );
        assert!(!rendered.contains("Compact scope view"), "{rendered}");
    }
}
