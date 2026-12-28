//! 依赖图解析与安装（ensure / update）。

use std::collections::{BTreeMap, VecDeque};
use std::path::PathBuf;

use rustc_hash::{FxHashMap, FxHashSet};

use super::cache::ProjectCache;
use super::git_ops;
use super::home;
use super::lock::{self, LockEdge, LockFile, ROOT_PARENT};
use super::manifest::{Dependency, Project, RevSpec, read_deps_if_exists};
use super::registry;
use super::store::{self, Store};

/// 包身份：根或 content id。
pub type PackageId = String;

#[derive(Debug, Clone)]
pub struct ResolvedEdge {
    pub parent: PackageId,
    pub name: String,
    pub source: String,
    pub commit: String,
    pub tree: String,
    pub content_digest: String,
    pub package_id: String,
    /// toml 意图：branch 名（可追 tip）
    pub branch: Option<String>,
    /// toml 意图：tag `名（effective_rev` 为剥皮 SHA）
    pub tag: Option<String>,
    /// toml 意图：`rev =` commit pin
    pub pinned: bool,
}

#[derive(Debug, Default)]
pub struct ResolveReport {
    pub installed: Vec<String>,
    pub reused: Vec<String>,
    pub edges: Vec<ResolvedEdge>,
}

/// `(parent_id, dep_name) → 绑定`
#[derive(Debug, Clone)]
pub struct DepBinding {
    pub path: PathBuf,
    pub id: PackageId,
}

pub type DepMap = FxHashMap<(PackageId, String), DepBinding>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResolveMode {
    /// `run`：有一致 lock 则复现；否则按 toml+cache；lock 不一致则失败
    Run,
    /// `update`：忽略旧 lock 版本，追可追 tip，成功写 lock
    Update,
    /// 预览 update，不写盘
    DryRun,
}

pub struct EnsureOptions {
    pub mode: ResolveMode,
    /// `update <name>` 时只更新该根依赖子树；`None` = 全部
    pub only_root_dep: Option<String>,
    /// In a filesystem-sandboxed run, local `file://` dependencies would copy
    /// arbitrary host repositories into the readable dependency root.
    pub forbid_local_git: bool,
}

impl Default for EnsureOptions {
    fn default() -> Self {
        Self {
            mode: ResolveMode::Run,
            only_root_dep: None,
            forbid_local_git: false,
        }
    }
}

#[derive(Debug)]
pub struct EnsureResult {
    pub report: ResolveReport,
    pub dep_map: DepMap,
    pub wrote_lock: bool,
}

#[derive(Debug)]
pub enum ResolveError {
    LockStale,
    LockIntentChanged(String),
    Conflict {
        parent: String,
        name: String,
        prev: String,
        id: String,
    },
    CorruptLock {
        name: String,
        package_id: String,
        computed: String,
    },
    Other(String),
}

impl std::fmt::Display for ResolveError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::LockStale => write!(
                f,
                "Optive.lock is out of date with Optive.toml; run `Optive update` or `Optive up`"
            ),
            Self::LockIntentChanged(name) => write!(
                f,
                "Optive.lock is out of date for dependency `{name}` (intent changed); run `Optive update` without a name filter, or `Optive up`"
            ),
            Self::Conflict {
                parent,
                name,
                prev,
                id,
            } => write!(
                f,
                "dependency conflict: ({parent}, {name}) maps to both {prev} and {id}"
            ),
            Self::CorruptLock {
                name,
                package_id,
                computed,
            } => write!(
                f,
                "corrupt Optive.lock: edge {name} package_id {package_id} != source+commit id {computed}; delete Optive.lock and run `Optive update`"
            ),
            Self::Other(s) => write!(f, "{s}"),
        }
    }
}

impl std::error::Error for ResolveError {}

impl From<Box<dyn std::error::Error>> for ResolveError {
    fn from(e: Box<dyn std::error::Error>) -> Self {
        Self::Other(e.to_string())
    }
}

impl From<String> for ResolveError {
    fn from(s: String) -> Self {
        Self::Other(s)
    }
}

impl From<std::io::Error> for ResolveError {
    fn from(e: std::io::Error) -> Self {
        Self::Other(e.to_string())
    }
}

/// 建图并确保 pack 落盘；按模式读写 lock/cache。
pub fn ensure_graph(
    project: &Project,
    opts: EnsureOptions,
) -> Result<EnsureResult, Box<dyn std::error::Error>> {
    Ok(ensure_graph_inner(project, opts)?)
}

fn ensure_graph_inner(
    project: &Project,
    opts: EnsureOptions,
) -> Result<EnsureResult, ResolveError> {
    let existing_lock = LockFile::load(&project.lock_path()).map_err(ResolveError::from)?;
    let mut cache = ProjectCache::load(&project.cache_path());

    if opts.mode == ResolveMode::Run
        && let Some(ref lock) = existing_lock
    {
        if !lock.matches_root_intent(&project.manifest) {
            return Err(ResolveError::LockStale);
        }
        return ensure_from_lock(project, lock, &mut cache, opts.forbid_local_git);
    }

    ensure_from_queue(project, opts, existing_lock.as_ref(), &mut cache)
}

fn ensure_from_queue(
    project: &Project,
    opts: EnsureOptions,
    existing_lock: Option<&LockFile>,
    cache: &mut ProjectCache,
) -> Result<EnsureResult, ResolveError> {
    let lock_path = project.lock_path();
    let cache_path = project.cache_path();
    let force_fetch_tips = matches!(opts.mode, ResolveMode::Update | ResolveMode::DryRun)
        || project.manifest.track_latest;

    let mut report = ResolveReport::default();
    let mut binding: FxHashMap<(String, String), String> = FxHashMap::default();
    let mut dep_map: DepMap = FxHashMap::default();
    let mut queue: VecDeque<(String, String, Dependency)> = VecDeque::new();

    let dry = opts.mode == ResolveMode::DryRun;
    let mut store = if dry || home::use_local_deps() {
        None
    } else {
        Some(Store::open().map_err(ResolveError::from)?)
    };
    // LOCAL_DEPS：检测同名不同 id
    let mut local_name_ids: FxHashMap<String, String> = FxHashMap::default();

    for (name, dep) in &project.manifest.dependencies {
        if let Some(ref only) = opts.only_root_dep
            && name != only
        {
            // update <name>：其它根依赖整棵子树按 lock 原样物化，不 tip-fetch。
            if opts.mode == ResolveMode::Update
                && let Some(lock) = existing_lock
                && let Some(edge) = lock
                    .edges
                    .iter()
                    .find(|e| e.parent == ROOT_PARENT && e.name == *name)
            {
                if !lock::dependency_matches_lock_edge(dep, edge) {
                    return Err(ResolveError::LockIntentChanged(name.clone()));
                }
                materialize_lock_subtree(
                    project,
                    lock,
                    edge,
                    dry,
                    &mut store,
                    cache,
                    &mut binding,
                    &mut dep_map,
                    &mut report,
                    &mut local_name_ids,
                )?;
                continue;
            }
            // 有 only 过滤器但无 lock / 无该边：仍按 toml 解析该根（进 queue）。
        }
        queue.push_back((ROOT_PARENT.to_string(), name.clone(), dep.clone()));
    }

    while let Some((parent, name, dep)) = queue.pop_front() {
        let dep = bind_index_source(&name, dep)?;
        reject_local_git(&dep.git, opts.forbid_local_git)?;
        let commit = resolve_effective_rev(&dep, force_fetch_tips, cache, opts.mode)?;
        let source = store::normalize_git_url(&dep.git);
        reject_local_git(&source, opts.forbid_local_git)?;

        let id = store::content_id(&source, &commit);
        let key = (parent.clone(), name.clone());
        if let Some(prev) = binding.get(&key) {
            if prev != &id {
                return Err(ResolveError::Conflict {
                    parent: parent.clone(),
                    name: name.clone(),
                    prev: prev.clone(),
                    id: id.clone(),
                });
            }
            continue;
        }
        binding.insert(key.clone(), id.clone());

        let (path, identity) = if dry {
            // dry-run 不落盘，但给出 pack「将会占用」的真实 CAS 路径（由 id 决定，无需克隆）。
            (home::pack_dir().join(&id), None)
        } else if home::use_local_deps() {
            local_name_ids.insert(name.clone(), id.clone());
            let pack =
                store::ensure_local_pack(&project.deps_dir(), &name, &source, &commit, None)?;
            debug_assert_eq!(pack.identity.id, id);
            if pack.fresh {
                report.installed.push(name.clone());
            } else {
                report.reused.push(name.clone());
            }
            (pack.path, Some(pack.identity))
        } else {
            let st = store
                .as_mut()
                .expect("store initialized unless dry-run (theoretically unreachable)");
            let pack = store::ensure_pack(st, &source, &commit, None)?;
            debug_assert_eq!(pack.identity.id, id);
            if pack.fresh {
                report.installed.push(format!("{name}@{commit}"));
            } else {
                report.reused.push(name.clone());
            }
            (pack.path, Some(pack.identity))
        };

        if !dry {
            // 仅 tip/branch 写入 tip 缓存；tag/commit pin 不得污染 tip 槽。
            if matches!(dep.rev, RevSpec::Branch(_) | RevSpec::None) {
                cache.put(&source, dep.rev.branch_name(), &commit, Some(&id));
            }
        }

        dep_map.insert(
            (parent.clone(), name.clone()),
            DepBinding {
                path: path.clone(),
                id: id.clone(),
            },
        );
        report.edges.push(ResolvedEdge {
            parent: parent.clone(),
            name: name.clone(),
            source,
            commit: commit.clone(),
            tree: identity
                .as_ref()
                .map_or_else(String::new, |i| i.tree.clone()),
            content_digest: identity
                .as_ref()
                .map_or_else(String::new, |i| i.content_digest.clone()),
            package_id: id.clone(),
            branch: match &dep.rev {
                RevSpec::Branch(b) => Some(b.clone()),
                _ => None,
            },
            tag: match &dep.rev {
                RevSpec::Tag(t) | RevSpec::IndexVersion(t) => Some(t.clone()),
                _ => None,
            },
            pinned: matches!(dep.rev, RevSpec::Commit(_)),
        });

        // 子依赖：dry-run 也展开（读已有 pack 上的清单），以便 -v 能预览传递边；不落盘。
        let children = read_deps_if_exists(&path)?;
        for (cname, cdep) in children {
            queue.push_back((id.clone(), cname, cdep));
        }
    }

    let mut wrote_lock = false;

    if !dry {
        let lock = LockFile::new(
            report
                .edges
                .iter()
                .map(|e| LockEdge {
                    parent: e.parent.clone(),
                    name: e.name.clone(),
                    source: e.source.clone(),
                    commit: e.commit.clone(),
                    tree: e.tree.clone(),
                    content_digest: e.content_digest.clone(),
                    package_id: e.package_id.clone(),
                    branch: e.branch.clone(),
                    tag: e.tag.clone(),
                    pinned: e.pinned,
                })
                .collect(),
        );
        // run 无 lock 时也生成；update 总是写
        if opts.mode == ResolveMode::Update
            || opts.mode == ResolveMode::Run
            || existing_lock.is_some()
        {
            lock.save(&lock_path)?;
            wrote_lock = true;
        }
        cache.save(&cache_path)?;

        if let Some(ref mut st) = store {
            let ids: Vec<String> = report.edges.iter().map(|e| e.package_id.clone()).collect();
            let uniq: FxHashSet<String> = ids.into_iter().collect();
            let ids: Vec<String> = uniq.into_iter().collect();
            let key = project_key(project);
            st.set_project_refs(&key, &ids)?;
        }
    }

    Ok(EnsureResult {
        report,
        dep_map,
        wrote_lock,
    })
}

fn project_key(project: &Project) -> String {
    project.root.to_string_lossy().to_string()
}

fn reject_local_git(source: &str, forbid: bool) -> Result<(), ResolveError> {
    if forbid && source.trim().to_ascii_lowercase().starts_with("file://") {
        return Err(ResolveError::Other(
            "local file:// git dependencies are disabled while filesystem sandboxing is active; use an https/ssh dependency or run without --sandbox".into(),
        ));
    }
    Ok(())
}

fn ensure_from_lock(
    project: &Project,
    lock: &LockFile,
    cache: &mut ProjectCache,
    forbid_local_git: bool,
) -> Result<EnsureResult, ResolveError> {
    let mut report = ResolveReport::default();
    let mut dep_map: DepMap = FxHashMap::default();
    let mut store = if home::use_local_deps() {
        None
    } else {
        Some(Store::open().map_err(ResolveError::from)?)
    };
    let mut local_name_ids: FxHashMap<String, String> = FxHashMap::default();

    for edge in &lock.edges {
        reject_local_git(&edge.source, forbid_local_git)?;
        let computed = store::content_id(&edge.source, &edge.commit);
        if computed != edge.package_id {
            return Err(ResolveError::CorruptLock {
                name: edge.name.clone(),
                package_id: edge.package_id.clone(),
                computed,
            });
        }
        let expected = store::ExpectedPack {
            tree: &edge.tree,
            content_digest: &edge.content_digest,
        };
        let path = if home::use_local_deps() {
            local_name_ids.insert(edge.name.clone(), edge.package_id.clone());
            let pack = store::ensure_local_pack(
                &project.deps_dir(),
                &edge.name,
                &edge.source,
                &edge.commit,
                Some(expected),
            )?;
            if pack.fresh {
                report.installed.push(edge.name.clone());
            } else {
                report.reused.push(edge.name.clone());
            }
            pack.path
        } else {
            let st = store
                .as_mut()
                .expect("store initialized unless dry-run (theoretically unreachable)");
            let pack = store::ensure_pack(st, &edge.source, &edge.commit, Some(expected))?;
            if pack.fresh {
                report
                    .installed
                    .push(format!("{}@{}", edge.name, edge.commit));
            } else {
                report.reused.push(edge.name.clone());
            }
            pack.path
        };
        // 仅 tip/branch 写入 tip 缓存；tag/commit pin 不得污染 tip 槽。
        if !edge.pinned && edge.tag.is_none() {
            cache.put(
                &edge.source,
                edge.branch.as_deref(),
                &edge.commit,
                Some(&edge.package_id),
            );
        }
        dep_map.insert(
            (edge.parent.clone(), edge.name.clone()),
            DepBinding {
                path: path.clone(),
                id: edge.package_id.clone(),
            },
        );
        report.edges.push(ResolvedEdge {
            parent: edge.parent.clone(),
            name: edge.name.clone(),
            source: edge.source.clone(),
            commit: edge.commit.clone(),
            tree: edge.tree.clone(),
            content_digest: edge.content_digest.clone(),
            package_id: edge.package_id.clone(),
            branch: edge.branch.clone(),
            tag: edge.tag.clone(),
            pinned: edge.pinned,
        });
    }

    validate_transitive_lock_intents(lock, &dep_map)?;

    cache.save(&project.cache_path())?;
    if let Some(ref mut st) = store {
        let ids: FxHashSet<String> = lock.edges.iter().map(|e| e.package_id.clone()).collect();
        st.set_project_refs(&project_key(project), &ids.into_iter().collect::<Vec<_>>())?;
    }

    Ok(EnsureResult {
        report,
        dep_map,
        wrote_lock: false,
    })
}

/// The root manifest is checked by `LockFile::matches_root_intent`; verify every
/// non-root edge against the installed parent's own `Optive.toml` as well, so a
/// lock-only edit cannot substitute a transitive dependency.
fn validate_transitive_lock_intents(lock: &LockFile, dep_map: &DepMap) -> Result<(), ResolveError> {
    let mut parent_roots: FxHashMap<String, PathBuf> = FxHashMap::default();
    for binding in dep_map.values() {
        parent_roots
            .entry(binding.id.clone())
            .or_insert_with(|| binding.path.clone());
    }
    let mut checked = FxHashSet::default();
    for first in lock.edges.iter().filter(|edge| edge.parent != ROOT_PARENT) {
        if !checked.insert(first.parent.clone()) {
            continue;
        }
        let Some(root) = parent_roots.get(&first.parent) else {
            return Err(ResolveError::Other(format!(
                "Optive.lock edge `{}` references unknown parent package `{}`; regenerate the lock with `Optive update`",
                first.name, first.parent
            )));
        };
        let declared = read_deps_if_exists(root).map_err(ResolveError::from)?;
        let locked: BTreeMap<&str, &LockEdge> = lock
            .edges
            .iter()
            .filter(|edge| edge.parent == first.parent)
            .map(|edge| (edge.name.as_str(), edge))
            .collect();
        if declared.len() != locked.len() {
            return Err(ResolveError::Other(format!(
                "Optive.lock is out of date for package `{}` (transitive dependency set differs from its Optive.toml); run `Optive update`",
                first.parent
            )));
        }
        for (name, dep) in &declared {
            let Some(edge) = locked.get(name.as_str()) else {
                return Err(ResolveError::Other(format!(
                    "Optive.lock is missing transitive dependency `{name}` declared by package `{}`; run `Optive update`",
                    first.parent
                )));
            };
            if !lock::dependency_matches_lock_edge(dep, edge) {
                return Err(ResolveError::Other(format!(
                    "Optive.lock intent for transitive dependency `{name}` of package `{}` changed; run `Optive update`",
                    first.parent
                )));
            }
        }
    }
    Ok(())
}

/// 将 lock 中以 `root_edge` 为根的整棵子树按钉死 rev 物化，不 tip-fetch、不重读 pack toml。
#[allow(clippy::too_many_arguments)]
fn materialize_lock_subtree(
    project: &Project,
    lock: &LockFile,
    root_edge: &LockEdge,
    dry: bool,
    store: &mut Option<Store>,
    cache: &mut ProjectCache,
    binding: &mut FxHashMap<(String, String), String>,
    dep_map: &mut DepMap,
    report: &mut ResolveReport,
    local_name_ids: &mut FxHashMap<String, String>,
) -> Result<(), ResolveError> {
    let mut q: VecDeque<&LockEdge> = VecDeque::new();
    q.push_back(root_edge);
    // 按 (parent, name) 去重，保留菱形依赖的多条入边。
    let mut seen_keys: FxHashSet<(String, String)> = FxHashSet::default();

    while let Some(edge) = q.pop_front() {
        let key = (edge.parent.clone(), edge.name.clone());
        if !seen_keys.insert(key.clone()) {
            continue;
        }
        let computed = store::content_id(&edge.source, &edge.commit);
        if computed != edge.package_id {
            return Err(ResolveError::CorruptLock {
                name: edge.name.clone(),
                package_id: edge.package_id.clone(),
                computed,
            });
        }
        if let Some(prev) = binding.get(&key) {
            if prev != &edge.package_id {
                return Err(ResolveError::Conflict {
                    parent: edge.parent.clone(),
                    name: edge.name.clone(),
                    prev: prev.clone(),
                    id: edge.package_id.clone(),
                });
            }
        } else {
            binding.insert(key.clone(), edge.package_id.clone());
        }

        let path = if dry {
            home::pack_dir().join(&edge.package_id)
        } else if home::use_local_deps() {
            local_name_ids.insert(edge.name.clone(), edge.package_id.clone());
            let pack = store::ensure_local_pack(
                &project.deps_dir(),
                &edge.name,
                &edge.source,
                &edge.commit,
                Some(store::ExpectedPack {
                    tree: &edge.tree,
                    content_digest: &edge.content_digest,
                }),
            )?;
            if pack.fresh {
                report.installed.push(edge.name.clone());
            } else {
                report.reused.push(edge.name.clone());
            }
            pack.path
        } else {
            let st = store
                .as_mut()
                .expect("store initialized unless dry-run (theoretically unreachable)");
            let pack = store::ensure_pack(
                st,
                &edge.source,
                &edge.commit,
                Some(store::ExpectedPack {
                    tree: &edge.tree,
                    content_digest: &edge.content_digest,
                }),
            )?;
            if pack.fresh {
                report
                    .installed
                    .push(format!("{}@{}", edge.name, edge.commit));
            } else {
                report.reused.push(edge.name.clone());
            }
            pack.path
        };

        if !dry && !edge.pinned && edge.tag.is_none() {
            cache.put(
                &edge.source,
                edge.branch.as_deref(),
                &edge.commit,
                Some(&edge.package_id),
            );
        }
        dep_map.insert(
            (edge.parent.clone(), edge.name.clone()),
            DepBinding {
                path,
                id: edge.package_id.clone(),
            },
        );
        report.edges.push(ResolvedEdge {
            parent: edge.parent.clone(),
            name: edge.name.clone(),
            source: edge.source.clone(),
            commit: edge.commit.clone(),
            tree: edge.tree.clone(),
            content_digest: edge.content_digest.clone(),
            package_id: edge.package_id.clone(),
            branch: edge.branch.clone(),
            tag: edge.tag.clone(),
            pinned: edge.pinned,
        });

        for child in lock.edges.iter().filter(|e| e.parent == edge.package_id) {
            q.push_back(child);
        }
    }
    Ok(())
}

fn bind_index_source(name: &str, mut dep: Dependency) -> Result<Dependency, ResolveError> {
    if matches!(dep.rev, RevSpec::IndexVersion(_)) && dep.git.is_empty() {
        dep.git = registry::lookup_pack_url(name).map_err(ResolveError::from)?;
    }
    Ok(dep)
}

fn resolve_effective_rev(
    dep: &Dependency,
    force_fetch_tips: bool,
    cache: &ProjectCache,
    mode: ResolveMode,
) -> Result<String, ResolveError> {
    let commit = match &dep.rev {
        RevSpec::Commit(r) => store::normalize_commit_id(r).map_err(ResolveError::from)?,
        // tag → 剥皮为 commit SHA，保证 CAS id / lock 可复现。
        RevSpec::Tag(t) => git_ops::resolve_tag_commit(&dep.git, t)?,
        RevSpec::IndexVersion(v) => git_ops::resolve_version_commit(&dep.git, v)?,
        RevSpec::Branch(b) => {
            if force_fetch_tips || mode == ResolveMode::DryRun {
                git_ops::resolve_remote_tip(&dep.git, Some(b))?
            } else if let Some(c) = cache.get_commit(&dep.git, Some(b)) {
                c.to_string()
            } else {
                git_ops::resolve_remote_tip(&dep.git, Some(b))?
            }
        }
        RevSpec::None => {
            if force_fetch_tips || mode == ResolveMode::DryRun {
                git_ops::resolve_remote_tip(&dep.git, None)?
            } else if let Some(c) = cache.get_commit(&dep.git, None) {
                c.to_string()
            } else {
                git_ops::resolve_remote_tip(&dep.git, None)?
            }
        }
    };
    store::normalize_commit_id(&commit).map_err(ResolveError::from)
}

/// 预览 update 变更（根依赖）。
pub fn dry_run_summary(
    project: &Project,
    verbose: bool,
) -> Result<Vec<String>, Box<dyn std::error::Error>> {
    let old = LockFile::load(&project.lock_path())?;
    let result = ensure_graph(
        project,
        EnsureOptions {
            mode: ResolveMode::DryRun,
            only_root_dep: None,
            forbid_local_git: false,
        },
    )?;
    let mut lines = Vec::new();
    let old_root: BTreeMap<String, String> = old
        .as_ref()
        .map(|l| {
            l.root_edges()
                .map(|e| (e.name.clone(), e.commit.clone()))
                .collect()
        })
        .unwrap_or_default();

    for e in &result.report.edges {
        if e.parent != ROOT_PARENT && !verbose {
            continue;
        }
        let prev = old_root
            .get(&e.name)
            .map_or("(none)", std::string::String::as_str);
        if e.parent == ROOT_PARENT {
            if prev == e.commit.as_str() {
                lines.push(format!("{}: {} (unchanged)", e.name, e.commit));
            } else {
                lines.push(format!("{}: {prev} -> {}", e.name, e.commit));
            }
        } else if verbose {
            lines.push(format!("  {} -> {} @ {}", e.parent, e.name, e.commit));
        }
    }
    if lines.is_empty() {
        lines.push("(no changes)".into());
    }
    Ok(lines)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commit_rev_is_normalized_before_lock_and_pack() {
        let upper = "AB".repeat(20);
        let dep =
            Dependency::pinned_commit("https://example.com/shared.git", format!("  {upper}  "));
        let cache = ProjectCache::load(std::path::Path::new("__optive_missing_project_cache__"));
        let rev = resolve_effective_rev(&dep, false, &cache, ResolveMode::Run).unwrap();
        assert_eq!(rev, "ab".repeat(20));
        let source = store::normalize_git_url(&dep.git);
        let id = store::content_id(&source, &rev);
        assert_eq!(id, store::content_id(&source, &upper));
    }

    #[test]
    fn invalid_commit_rev_is_rejected() {
        let dep = Dependency::pinned_commit("https://example.com/shared.git", "abc123");
        let cache = ProjectCache::load(std::path::Path::new("__optive_missing_project_cache__"));
        assert!(resolve_effective_rev(&dep, false, &cache, ResolveMode::Run).is_err());
    }
}
