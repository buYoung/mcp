//! Workspace Cargo crate dependency DAG for pruning impossible cross-crate Rust lookups
//! before invoking `SourceResolver` or scanning files on disk. Any crate whose `Cargo.toml`
//! cannot be parsed or is a virtual workspace root is treated conservatively as reaching all
//! crates (zero recall loss).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use crate::parser::ExtractedFile;

pub(crate) struct RustCrateGraph {
    canon_root: PathBuf,
    dir_to_crate: HashMap<PathBuf, Option<PathBuf>>,
    package_names: HashMap<PathBuf, String>,
    direct_deps: HashMap<PathBuf, HashMap<String, PathBuf>>,
    unparsed: HashSet<PathBuf>,
    /// Precomputed transitive dependency set per crate for O(1) reachability checks.
    reachable: HashMap<PathBuf, HashSet<PathBuf>>,
    /// Crates that transitively reach an unparsed crate (conservatively reach every crate).
    reaches_all: HashSet<PathBuf>,
}

impl RustCrateGraph {
    pub(crate) fn build(root: &Path, files: &[std::sync::Arc<ExtractedFile>]) -> Self {
        let canon_root = crate::workspace::canonicalize_path_lenient(root);
        let mut dir_to_crate: HashMap<PathBuf, Option<PathBuf>> = HashMap::new();
        let mut crate_dirs: HashSet<PathBuf> = HashSet::new();
        for file in files {
            if !file.file_path.ends_with(".rs") {
                continue;
            }
            let parent = Path::new(&file.file_path)
                .parent()
                .map(|p| canon_root.join(p))
                .unwrap_or_else(|| canon_root.clone());
            if let Some(crate_dir) = nearest_cargo_dir(&parent, &canon_root, &mut dir_to_crate) {
                crate_dirs.insert(crate_dir);
            }
        }
        let mut manifests: HashMap<PathBuf, Option<toml::Value>> = HashMap::new();
        let mut package_names: HashMap<PathBuf, String> = HashMap::new();
        let mut direct_deps: HashMap<PathBuf, HashMap<String, PathBuf>> = HashMap::new();
        let mut unparsed: HashSet<PathBuf> = HashSet::new();
        let mut queue: Vec<PathBuf> = crate_dirs.into_iter().collect();
        let mut parsed: HashSet<PathBuf> = HashSet::new();

        while let Some(crate_dir) = queue.pop() {
            if !parsed.insert(crate_dir.clone()) {
                continue;
            }
            let Some(value) = load_manifest(&crate_dir, &mut manifests).cloned() else {
                unparsed.insert(crate_dir);
                continue;
            };
            if value.get("package").is_none() && value.get("workspace").is_some() {
                // Virtual workspace root: keep conservative so non-package roots never over-prune.
                unparsed.insert(crate_dir);
                continue;
            }
            if let Some(name) = value
                .get("package")
                .and_then(|pkg| pkg.get("name"))
                .and_then(toml::Value::as_str)
            {
                package_names.insert(crate_dir.clone(), name.replace('-', "_"));
            }
            let mut deps: HashMap<String, PathBuf> = HashMap::new();
            let mut dep_tables: Vec<&toml::Table> = Vec::new();
            for section in ["dependencies", "dev-dependencies", "build-dependencies"] {
                if let Some(table) = value.get(section).and_then(toml::Value::as_table) {
                    dep_tables.push(table);
                }
            }
            if let Some(targets) = value.get("target").and_then(toml::Value::as_table) {
                for target_cfg in targets.values() {
                    for section in ["dependencies", "dev-dependencies", "build-dependencies"] {
                        if let Some(table) = target_cfg.get(section).and_then(toml::Value::as_table)
                        {
                            dep_tables.push(table);
                        }
                    }
                }
            }
            for table in dep_tables {
                for (key, dep) in table {
                    let norm_key = key.replace('-', "_");
                    let ws_lookup_key = dep
                        .get("package")
                        .and_then(toml::Value::as_str)
                        .unwrap_or(key)
                        .replace('-', "_");
                    let resolved =
                        if dep.get("workspace").and_then(toml::Value::as_bool) == Some(true) {
                            resolve_workspace_dep_path(
                                &crate_dir,
                                &canon_root,
                                &ws_lookup_key,
                                &mut manifests,
                            )
                        } else {
                            dep.get("path").and_then(toml::Value::as_str).map(|rel| {
                                crate::workspace::canonicalize_path_lenient(&crate_dir.join(rel))
                            })
                        };
                    if let Some(dep_dir) = resolved.filter(|p| p.starts_with(&canon_root)) {
                        if !parsed.contains(&dep_dir) {
                            queue.push(dep_dir.clone());
                        }
                        deps.insert(norm_key, dep_dir);
                    }
                }
            }
            direct_deps.insert(crate_dir, deps);
        }

        // Precompute transitive reachability once so per-file/per-import checks are O(1).
        let mut reachable: HashMap<PathBuf, HashSet<PathBuf>> =
            HashMap::with_capacity(parsed.len());
        let mut reaches_all: HashSet<PathBuf> = HashSet::new();
        for start in &parsed {
            let mut visited: HashSet<PathBuf> = HashSet::new();
            let mut stack: Vec<&Path> = vec![start.as_path()];
            let mut hit_unparsed = false;
            while let Some(current) = stack.pop() {
                if !visited.insert(current.to_path_buf()) {
                    continue;
                }
                if unparsed.contains(current) {
                    hit_unparsed = true;
                    break;
                }
                if let Some(deps) = direct_deps.get(current) {
                    for dep in deps.values() {
                        if !visited.contains(dep.as_path()) {
                            stack.push(dep.as_path());
                        }
                    }
                }
            }
            if hit_unparsed {
                reaches_all.insert(start.clone());
            } else {
                reachable.insert(start.clone(), visited);
            }
        }

        Self {
            canon_root,
            dir_to_crate,
            package_names,
            direct_deps,
            unparsed,
            reachable,
            reaches_all,
        }
    }

    fn crate_for(&self, file_path: &str) -> Option<&Path> {
        let parent = Path::new(file_path)
            .parent()
            .map(|p| self.canon_root.join(p))
            .unwrap_or_else(|| self.canon_root.clone());
        self.dir_to_crate
            .get(&parent)
            .and_then(|found| found.as_deref())
    }

    fn can_reach(&self, from: &Path, target: &Path) -> bool {
        if from == target || self.reaches_all.contains(from) {
            return true;
        }
        self.reachable
            .get(from)
            .is_none_or(|deps| deps.contains(target))
    }

    pub(crate) fn same_crate(&self, a_path: &str, b_path: &str) -> bool {
        let Some(a_crate) = self.crate_for(a_path) else {
            return true;
        };
        let Some(b_crate) = self.crate_for(b_path) else {
            return true;
        };
        if self.unparsed.contains(a_crate) || self.unparsed.contains(b_crate) {
            return true;
        }
        a_crate == b_crate
    }

    pub(crate) fn can_file_reach(&self, importer_path: &str, target_path: &str) -> bool {
        let Some(target_crate) = self.crate_for(target_path) else {
            return true;
        };
        let Some(importer_crate) = self.crate_for(importer_path) else {
            return true;
        };
        self.can_reach(importer_crate, target_crate)
    }

    pub(crate) fn may_import_target(
        &self,
        importer_path: &str,
        import_source: Option<&str>,
        target_path: &str,
    ) -> bool {
        let Some(target_crate) = self.crate_for(target_path) else {
            return true;
        };
        let Some(importer_crate) = self.crate_for(importer_path) else {
            return true;
        };
        if !self.can_reach(importer_crate, target_crate) {
            return false;
        }
        let Some(source) = import_source else {
            return true;
        };
        let head = source
            .trim()
            .trim_start_matches("::")
            .split("::")
            .next()
            .unwrap_or_default();
        if matches!(head, "std" | "core" | "alloc") {
            return false;
        }
        if matches!(head, "" | "crate" | "super" | "self") {
            return true;
        }
        if self
            .package_names
            .get(importer_crate)
            .is_some_and(|name| name == head)
        {
            return true;
        }
        if let Some(dep_crate) = self
            .direct_deps
            .get(importer_crate)
            .and_then(|deps| deps.get(head))
        {
            return self.can_reach(dep_crate, target_crate);
        }
        true
    }
}

fn nearest_cargo_dir(
    start: &Path,
    canon_root: &Path,
    cache: &mut HashMap<PathBuf, Option<PathBuf>>,
) -> Option<PathBuf> {
    if let Some(found) = cache.get(start) {
        return found.clone();
    }
    let mut visited = Vec::new();
    let mut current = start.to_path_buf();
    let found = loop {
        if let Some(cached) = cache.get(&current) {
            break cached.clone();
        }
        visited.push(current.clone());
        if current.join("Cargo.toml").is_file() {
            break Some(current);
        }
        if current == canon_root || !current.pop() || !current.starts_with(canon_root) {
            break None;
        }
    };
    for dir in visited {
        cache.insert(dir, found.clone());
    }
    found
}

fn load_manifest<'a>(
    dir: &Path,
    cache: &'a mut HashMap<PathBuf, Option<toml::Value>>,
) -> Option<&'a toml::Value> {
    if !cache.contains_key(dir) {
        let parsed = std::fs::read_to_string(dir.join("Cargo.toml"))
            .ok()
            .and_then(|text| toml::from_str::<toml::Value>(&text).ok());
        cache.insert(dir.to_path_buf(), parsed);
    }
    cache.get(dir).and_then(Option::as_ref)
}

fn resolve_workspace_dep_path(
    crate_dir: &Path,
    canon_root: &Path,
    norm_key: &str,
    manifests: &mut HashMap<PathBuf, Option<toml::Value>>,
) -> Option<PathBuf> {
    let mut dir = crate_dir.to_path_buf();
    loop {
        if let Some(rel) = load_manifest(&dir, manifests).and_then(|value| {
            value
                .get("workspace")?
                .get("dependencies")?
                .as_table()?
                .iter()
                .find(|(key, _)| key.replace('-', "_") == norm_key)
                .and_then(|(_, dep)| dep.get("path")?.as_str().map(str::to_string))
        }) {
            return Some(crate::workspace::canonicalize_path_lenient(&dir.join(rel)));
        }
        if dir == canon_root || !dir.pop() || !dir.starts_with(canon_root) {
            return None;
        }
    }
}
