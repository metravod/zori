//! Dry-run-first retention inventory and conservative garbage collection.
//!
//! The collector is deliberately offline: it does not mutate a live control
//! plane and it never treats control metadata as proof of quiescence. Every
//! destructive decision is derived from terminal run evidence, object age,
//! zori-owned naming/layout boundaries, a fresh kernel-lock probe and a second
//! validation immediately before deletion.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::path::{Component, Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result};
use clap::ValueEnum;
use serde::{Deserialize, Serialize};

use crate::artifacts;
use crate::state::{RunStatus, TaskStatus};

pub const DEFAULT_MIN_AGE_SECS: u64 = 7 * 24 * 60 * 60;
const REPORT_SCHEMA: u32 = 1;

/// Resource families the operator asks GC to evaluate. With no explicit
/// selection all families are evaluated; a whole-run candidate supersedes its
/// contained worktree/branch/cache actions so bytes are never double counted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, ValueEnum)]
#[serde(rename_all = "kebab-case")]
pub enum GcKind {
    RunDir,
    Worktree,
    Branch,
    Cache,
}

impl GcKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::RunDir => "run-dir",
            Self::Worktree => "worktree",
            Self::Branch => "branch",
            Self::Cache => "cache",
        }
    }
}

#[derive(Debug, Clone)]
pub struct GcOptions {
    pub runs_root: PathBuf,
    pub min_age_secs: u64,
    pub kinds: BTreeSet<GcKind>,
    /// Optional exact run-id filter. Empty means every zori-looking run.
    pub run_ids: Vec<String>,
    /// Injectable clock for deterministic tests; `None` uses wall time.
    pub now: Option<u64>,
}

impl GcOptions {
    pub fn new(runs_root: PathBuf) -> Self {
        Self {
            runs_root,
            min_age_secs: DEFAULT_MIN_AGE_SECS,
            kinds: GcKind::all(),
            run_ids: Vec::new(),
            now: None,
        }
    }
}

impl GcKind {
    pub fn all() -> BTreeSet<Self> {
        [Self::RunDir, Self::Worktree, Self::Branch, Self::Cache]
            .into_iter()
            .collect()
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct GcControlInfo {
    pub state: String,
    pub path: PathBuf,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct GcTotals {
    pub runs: usize,
    pub ignored_entries: usize,
    pub actions: usize,
    pub candidates: usize,
    pub candidate_bytes: u64,
    pub protected: usize,
    pub deleted: usize,
    pub deleted_bytes: u64,
    pub failed: usize,
    pub warnings: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct GcWarning {
    pub path: PathBuf,
    pub message: String,
}

/// One inventoried zori-owned resource. `bytes` is an estimate of file data
/// reachable without following symlinks. Git branches intentionally have no
/// byte attribution: zori deletes only the namespaced ref and never runs a
/// repository-wide object GC inside a user repository.
#[derive(Debug, Clone, Serialize)]
pub struct GcResource {
    pub id: String,
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attempt: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repo: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub newest_at: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub checked_out_in: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub protections: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub evidence: Vec<String>,
    #[serde(skip)]
    scan_errors: usize,
    #[serde(skip)]
    scanned: bool,
}

impl GcResource {
    fn new(id: String, kind: &str) -> Self {
        Self {
            id,
            kind: kind.to_string(),
            task_id: None,
            attempt: None,
            path: None,
            repo: None,
            branch: None,
            bytes: None,
            newest_at: None,
            checked_out_in: None,
            protections: Vec::new(),
            evidence: Vec::new(),
            scan_errors: 0,
            scanned: false,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct GcRunInventory {
    pub run_id: String,
    pub path: PathBuf,
    pub status: String,
    pub evidence: String,
    pub lock: String,
    pub terminal: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub activity_at: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub age_seconds: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bytes: Option<u64>,
    pub scan_errors: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub protections: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub caches: Vec<GcResource>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub worktrees: Vec<GcResource>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub branches: Vec<GcResource>,
}

#[derive(Debug, Clone, Serialize)]
pub struct GcAction {
    pub id: String,
    pub kind: String,
    pub run_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repo: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bytes: Option<u64>,
    pub reason: String,
    /// Dry-run values are `candidate` or `protected`; after apply candidates
    /// become `deleted` or `failed` while protected actions remain untouched.
    pub status: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub protections: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub resources: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip)]
    exec: Option<ExecPlan>,
}

impl GcAction {
    fn candidate_bytes(&self) -> u64 {
        self.bytes.unwrap_or(0)
    }
}

#[derive(Debug, Clone)]
enum ExecPlan {
    Cache {
        path: PathBuf,
    },
    Worktree {
        repo: PathBuf,
        path: PathBuf,
    },
    Branch {
        repo: PathBuf,
        branch: String,
    },
    Run {
        path: PathBuf,
        worktrees: Vec<WorktreeExec>,
        branches: Vec<BranchExec>,
    },
}

#[derive(Debug, Clone)]
struct WorktreeExec {
    repo: PathBuf,
    path: PathBuf,
}

#[derive(Debug, Clone)]
struct BranchExec {
    repo: PathBuf,
    branch: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct GcReport {
    pub schema: u32,
    pub mode: String,
    pub runs_root: PathBuf,
    pub generated_at: u64,
    pub min_age_secs: u64,
    pub kinds: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub run_ids: Vec<String>,
    pub control: GcControlInfo,
    pub totals: GcTotals,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<GcWarning>,
    pub runs: Vec<GcRunInventory>,
    pub actions: Vec<GcAction>,
}

impl GcReport {
    pub fn candidates(&self) -> usize {
        self.actions
            .iter()
            .filter(|action| action.status == "candidate")
            .count()
    }

    pub fn candidate_bytes(&self) -> u64 {
        self.actions
            .iter()
            .filter(|action| action.status == "candidate")
            .map(GcAction::candidate_bytes)
            .sum()
    }
}

#[derive(Debug, Clone, Copy, Default)]
struct TreeStats {
    bytes: u64,
    newest_at: Option<u64>,
    errors: usize,
    symlinks: usize,
}

pub fn collect(options: &GcOptions) -> Result<GcReport> {
    let now = options.now.unwrap_or_else(now_secs);
    let runs_root = artifacts::absolute(&options.runs_root);
    let meta = std::fs::symlink_metadata(&runs_root).with_context(|| {
        format!(
            "runs root {} does not exist or is not readable",
            runs_root.display()
        )
    })?;
    anyhow::ensure!(
        meta.is_dir() && !meta.file_type().is_symlink(),
        "runs root {} is not a real directory",
        runs_root.display()
    );

    let control = inspect_control(&runs_root);
    let mut warnings = Vec::new();
    let mut inspections = Vec::new();
    let mut ignored_entries = 0usize;
    for entry in std::fs::read_dir(&runs_root)
        .with_context(|| format!("reading runs root {}", runs_root.display()))?
    {
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) => {
                warnings.push(GcWarning {
                    path: runs_root.clone(),
                    message: format!("unreadable directory entry: {error}"),
                });
                continue;
            }
        };
        let path = entry.path();
        if entry.file_name() == OsStr::new(crate::control::CONTROL_FILE_NAME) {
            continue;
        }
        let file_type = match entry.file_type() {
            Ok(file_type) => file_type,
            Err(error) => {
                warnings.push(GcWarning {
                    path: path.clone(),
                    message: format!("cannot inspect entry type: {error}"),
                });
                continue;
            }
        };
        if !file_type.is_dir() || file_type.is_symlink() {
            ignored_entries += 1;
            continue;
        }
        if !looks_like_zori_run(&path) {
            ignored_entries += 1;
            continue;
        }
        let run_id = entry.file_name().to_string_lossy().into_owned();
        if !options.run_ids.is_empty() && !options.run_ids.iter().any(|wanted| wanted == &run_id) {
            continue;
        }
        inspections.push(inspect_run(&path, options, now, &mut warnings, true));
    }
    inspections.sort_by(|a, b| a.inventory.run_id.cmp(&b.inventory.run_id));
    if !options.run_ids.is_empty() {
        let seen: BTreeSet<&str> = inspections
            .iter()
            .map(|inspection| inspection.inventory.run_id.as_str())
            .collect();
        for wanted in &options.run_ids {
            if !seen.contains(wanted.as_str()) {
                warnings.push(GcWarning {
                    path: runs_root.join(wanted),
                    message: "requested run id was not found as a zori run".into(),
                });
            }
        }
    }

    let mut actions = Vec::new();
    for inspection in &inspections {
        actions.extend(plan_run_actions(inspection, options, now));
    }

    let mut runs: Vec<GcRunInventory> = inspections
        .into_iter()
        .map(|inspection| inspection.inventory)
        .collect();
    runs.sort_by(|a, b| a.run_id.cmp(&b.run_id));

    let totals = totals(&runs, &actions, ignored_entries, warnings.len());
    Ok(GcReport {
        schema: REPORT_SCHEMA,
        mode: "dry-run".into(),
        runs_root,
        generated_at: now,
        min_age_secs: options.min_age_secs,
        kinds: options
            .kinds
            .iter()
            .map(|kind| kind.as_str().to_string())
            .collect(),
        run_ids: options.run_ids.clone(),
        control,
        totals,
        warnings,
        runs,
        actions,
    })
}

fn totals(
    runs: &[GcRunInventory],
    actions: &[GcAction],
    ignored_entries: usize,
    warnings: usize,
) -> GcTotals {
    let candidates = actions
        .iter()
        .filter(|action| action.status == "candidate")
        .count();
    let candidate_bytes = actions
        .iter()
        .filter(|action| action.status == "candidate")
        .map(GcAction::candidate_bytes)
        .sum();
    let protected = actions
        .iter()
        .filter(|action| action.status == "protected")
        .count();
    GcTotals {
        runs: runs.len(),
        ignored_entries,
        actions: actions.len(),
        candidates,
        candidate_bytes,
        protected,
        deleted: 0,
        deleted_bytes: 0,
        failed: 0,
        warnings,
    }
}

/// Apply a previously collected plan. Every candidate is revalidated against
/// the filesystem immediately before its destructive step. Failures are
/// reported per action and do not stop independent actions.
pub fn apply(report: &mut GcReport) {
    report.mode = "apply".into();
    let now = now_secs();
    let options = GcOptions {
        runs_root: report.runs_root.clone(),
        min_age_secs: report.min_age_secs,
        kinds: report
            .kinds
            .iter()
            .filter_map(|kind| match kind.as_str() {
                "run-dir" => Some(GcKind::RunDir),
                "worktree" => Some(GcKind::Worktree),
                "branch" => Some(GcKind::Branch),
                "cache" => Some(GcKind::Cache),
                _ => None,
            })
            .collect(),
        // The selected action set is already fixed in the report; revalidation
        // must not silently widen it if the operator's original filter is lost.
        run_ids: Vec::new(),
        now: Some(now),
    };

    // Worktrees must be unregistered before their branches; caches and whole
    // runs are independent after that ordering. Whole-run deletion is last so
    // provenance remains available while external Git refs are cleaned.
    let order = |action: &GcAction| match action.kind.as_str() {
        "worktree" => 0,
        "branch" => 1,
        "cache" => 2,
        "run-dir" => 3,
        _ => 4,
    };
    let mut indices: Vec<usize> = (0..report.actions.len()).collect();
    indices.sort_by_key(|index| order(&report.actions[*index]));

    let mut deleted = 0usize;
    let mut deleted_bytes = 0u64;
    let mut failed = 0usize;
    for index in indices {
        let mut action = std::mem::replace(
            &mut report.actions[index],
            GcAction {
                id: String::new(),
                kind: String::new(),
                run_id: String::new(),
                task_id: None,
                path: None,
                repo: None,
                branch: None,
                bytes: None,
                reason: String::new(),
                status: String::new(),
                protections: Vec::new(),
                resources: Vec::new(),
                error: None,
                exec: None,
            },
        );
        if action.status != "candidate" {
            report.actions[index] = action;
            continue;
        }
        let bytes = action.bytes.unwrap_or(0);
        let run_path = report.runs_root.join(&action.run_id);
        let result = match ensure_run_terminal_inactive(&run_path, &options) {
            Ok(()) => match action.exec.clone() {
                Some(ExecPlan::Cache { path }) => apply_cache(&path, &options),
                Some(ExecPlan::Worktree { repo, path }) => {
                    apply_worktree(&repo, &path, &run_path, &options)
                }
                Some(ExecPlan::Branch { repo, branch }) => {
                    apply_branch(&repo, &branch, &run_path, &options)
                }
                Some(ExecPlan::Run {
                    path,
                    worktrees,
                    branches,
                }) => apply_run(&path, &worktrees, &branches, &options),
                None => Err(anyhow::anyhow!("action has no executable plan")),
            },
            Err(error) => Err(error),
        };
        match result {
            Ok(()) => {
                action.status = "deleted".into();
                deleted += 1;
                deleted_bytes = deleted_bytes.saturating_add(bytes);
            }
            Err(error) => {
                action.status = "failed".into();
                action.error = Some(format!("{error:#}"));
                failed += 1;
            }
        }
        report.actions[index] = action;
    }
    report.totals.deleted = deleted;
    report.totals.deleted_bytes = deleted_bytes;
    report.totals.failed = failed;
    report.totals.candidates = 0;
    report.totals.candidate_bytes = 0;
}

enum JsonFile<T> {
    Parsed(T),
    Missing,
    Unreadable(String),
    Invalid(String),
}

/// Stream JSON directly from the file instead of materializing a second full
/// byte/string copy merely to parse it. Large historical state and manifest
/// files are already part of the resource problem GC is meant to control.
fn read_json_file<T: serde::de::DeserializeOwned>(path: &Path) -> JsonFile<T> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() => {}
        Ok(_) => return JsonFile::Invalid("not a regular JSON file".into()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return JsonFile::Missing,
        Err(error) => return JsonFile::Unreadable(error.to_string()),
    }
    let file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return JsonFile::Missing,
        Err(error) => return JsonFile::Unreadable(error.to_string()),
    };
    match serde_json::from_reader(file) {
        Ok(value) => JsonFile::Parsed(value),
        Err(error) => JsonFile::Invalid(error.to_string()),
    }
}

fn inspect_control(runs_root: &Path) -> GcControlInfo {
    let path = crate::control::control_file_path(runs_root);
    match read_json_file::<crate::control::ControlFile>(&path) {
        JsonFile::Missing => GcControlInfo {
            state: "absent".into(),
            path,
            endpoint: None,
            pid: None,
            detail: None,
        },
        JsonFile::Unreadable(error) => GcControlInfo {
            state: "unreadable".into(),
            path,
            endpoint: None,
            pid: None,
            detail: Some(error),
        },
        JsonFile::Parsed(meta) if crate::control::pid_is_alive(meta.pid) => GcControlInfo {
            state: "live".into(),
            path,
            endpoint: Some(meta.endpoint),
            pid: Some(meta.pid),
            detail: Some(
                "control server record is live; per-run kernel locks remain the authoritative protection"
                    .into(),
            ),
        },
        JsonFile::Parsed(meta) => GcControlInfo {
            state: "stale".into(),
            path,
            endpoint: Some(meta.endpoint),
            pid: Some(meta.pid),
            detail: Some("recorded control pid is not alive".into()),
        },
        JsonFile::Invalid(error) => GcControlInfo {
            state: "invalid".into(),
            path,
            endpoint: None,
            pid: None,
            detail: Some(error),
        },
    }
}

fn looks_like_zori_run(path: &Path) -> bool {
    [
        "state.json",
        "manifest.json",
        "flow.yml",
        "chat.yml",
        "tasks",
        "worktrees",
        "zori-owned",
        "sessions",
    ]
    .iter()
    .any(|name| path.join(name).exists())
}

struct RunInspection {
    inventory: GcRunInventory,
}

fn inspect_run(
    path: &Path,
    options: &GcOptions,
    now: u64,
    warnings: &mut Vec<GcWarning>,
    probe_lock: bool,
) -> RunInspection {
    let run_id = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    // Discover child objects first, then scan the run while pruning those
    // roots. Their already-collected aggregate stats are folded back exactly
    // once. This avoids multiplying GC I/O by the size of retained worktrees
    // and cargo caches while preserving whole-run byte/activity accounting.
    let pre_metadata = inspect_run_metadata(path, &run_id, options, now, None, probe_lock);
    let mut discovery_protections = Vec::new();
    let caches = discover_caches(path, &run_id, now, warnings, &mut discovery_protections);
    let worktrees = discover_worktrees(
        path,
        &run_id,
        pre_metadata.manifest.as_ref(),
        now,
        warnings,
        &mut discovery_protections,
    );
    let branches = discover_branches(
        &run_id,
        &worktrees,
        pre_metadata.manifest.as_ref(),
        warnings,
    );

    let mut child_roots = BTreeSet::new();
    child_roots.extend(
        caches
            .iter()
            .filter(|resource| resource.scanned)
            .filter_map(|resource| resource.path.clone()),
    );
    child_roots.extend(
        worktrees
            .iter()
            .filter(|resource| resource.scanned)
            .filter_map(|resource| resource.path.clone()),
    );
    let mut stats = tree_stats_excluding(path, &child_roots);
    for resource in caches.iter().chain(worktrees.iter()) {
        if let Some(bytes) = resource.bytes {
            stats.bytes = stats.bytes.saturating_add(bytes);
        }
        if let Some(newest) = resource.newest_at {
            stats.newest_at = Some(stats.newest_at.unwrap_or(0).max(newest));
        }
        stats.errors = stats.errors.saturating_add(resource.scan_errors);
    }

    let mut metadata =
        inspect_run_metadata(path, &run_id, options, now, stats.newest_at, probe_lock);
    metadata.protections.extend(discovery_protections);
    metadata.protections.sort();
    metadata.protections.dedup();
    if stats.errors > 0 {
        metadata.protections.insert(
            0,
            format!(
                "scan-incomplete:{} entr{} unreadable",
                stats.errors,
                if stats.errors == 1 { "y" } else { "ies" }
            ),
        );
    }

    let inventory = GcRunInventory {
        run_id: run_id.clone(),
        path: path.to_path_buf(),
        status: metadata.status.clone(),
        evidence: metadata.evidence.clone(),
        lock: metadata.lock.clone(),
        terminal: metadata.terminal,
        activity_at: metadata.activity_at,
        age_seconds: metadata.age_seconds,
        bytes: Some(stats.bytes),
        scan_errors: stats.errors,
        protections: metadata.protections.clone(),
        caches,
        worktrees,
        branches,
    };
    RunInspection { inventory }
}

struct RunMetadata {
    manifest: Option<artifacts::Manifest>,
    terminal: bool,
    status: String,
    evidence: String,
    lock: String,
    activity_at: Option<u64>,
    age_seconds: Option<u64>,
    protections: Vec<String>,
}

/// Evaluate only control evidence: state/manifest status, timestamps and the
/// kernel ownership lock. This is deliberately cheap enough to repeat before
/// every destructive action; recursive size/object scans happen once in the
/// inventory pass (or in the one composite whole-run revalidation).
fn inspect_run_metadata(
    path: &Path,
    run_id: &str,
    options: &GcOptions,
    now: u64,
    fallback_activity: Option<u64>,
    probe_lock: bool,
) -> RunMetadata {
    let mut protections = Vec::new();
    let mut evidence = Vec::new();
    let state = read_state_meta(path, run_id, &mut protections);
    if state.is_some() {
        evidence.push("state.json");
    }
    let manifest = read_manifest(path, run_id, &mut protections);
    if manifest.is_some() {
        evidence.push("manifest.json");
    }

    let is_crew = state
        .as_ref()
        .is_some_and(|s| s.kind == crate::state::RunKind::Crew)
        || manifest
            .as_ref()
            .is_some_and(|m| m.kind == crate::state::RunKind::Crew)
        || (state.is_none() && flow_yaml_is_crew(path));
    if is_crew {
        protections.push("crew-run-protected".to_string());
    }

    let lock = if probe_lock {
        probe_run_lock(path)
    } else {
        "held-by-gc".to_string()
    };
    if probe_lock && lock != "free" {
        protections.push(format!("run-lock-{lock}"));
    }

    let (terminal, status) = if is_crew {
        let label = state
            .as_ref()
            .map(|s| run_status_label(s.status).to_string())
            .unwrap_or_else(|| "crew".to_string());
        (false, label)
    } else if let Some(state) = &state {
        let nonterminal: Vec<&str> = state
            .nodes
            .values()
            .filter(|node| !node.status.is_terminal())
            .map(|node| node.status.label())
            .collect();
        let run_terminal = matches!(
            state.status,
            RunStatus::Completed | RunStatus::Failed | RunStatus::Stopped
        );
        if !nonterminal.is_empty() {
            protections.push(format!("nonterminal-node-status:{}", nonterminal.join(",")));
        }
        if !run_terminal {
            protections.push(format!("run-status-{}", run_status_label(state.status)));
        }
        if manifest.as_ref().is_some_and(manifest_has_open_attempt) {
            protections.push("manifest-open-attempt-conflicts-with-state".into());
        }
        (
            run_terminal && nonterminal.is_empty(),
            run_status_label(state.status).to_string(),
        )
    } else if let Some(manifest) = &manifest {
        let terminal = manifest_terminal_evidence(manifest);
        if !terminal {
            protections.push("incomplete-or-active-manifest-evidence".to_string());
        }
        (terminal, "inferred-from-manifest".to_string())
    } else {
        protections.push("missing-terminal-evidence".to_string());
        (false, "unknown".to_string())
    };

    let mut activity_at = state.as_ref().map(state_activity_at).unwrap_or(0);
    if let Some(manifest) = &manifest {
        activity_at = activity_at.max(manifest_activity_at(manifest));
    }
    // Metadata timestamps are the trusted semantic clock; filesystem mtimes
    // are weaker evidence but still operator-visible object activity. Use the
    // newest of both rather than only falling back when metadata is absent:
    // copying or editing an old terminal run must not make it instantly
    // deletable merely because its embedded timestamps stayed old.
    if let Some(scanned) = fallback_activity {
        activity_at = activity_at.max(scanned);
    }
    let activity = (activity_at != 0).then_some(activity_at);
    let mut age_seconds = None;
    if let Some(activity_at) = activity {
        if activity_at > now {
            protections.push("timestamps-in-future".to_string());
        } else {
            let age = now.saturating_sub(activity_at);
            age_seconds = Some(age);
            if age < options.min_age_secs {
                protections.push(format!(
                    "recent-activity:{}s<{}s",
                    age, options.min_age_secs
                ));
            }
        }
    } else {
        protections.push("activity-age-unknown".to_string());
    }

    RunMetadata {
        manifest,
        terminal,
        status,
        evidence: if evidence.is_empty() {
            "layout-only".into()
        } else {
            evidence.join("+")
        },
        lock,
        activity_at: activity,
        age_seconds,
        protections,
    }
}

fn read_state_meta(
    path: &Path,
    run_id: &str,
    protections: &mut Vec<String>,
) -> Option<RunStateMeta> {
    let state_path = path.join("state.json");
    match read_json_file::<RunStateMeta>(&state_path) {
        JsonFile::Missing => None,
        JsonFile::Unreadable(error) => {
            protections.push(format!("state-unreadable:{error}"));
            None
        }
        JsonFile::Parsed(state) if state.run_id == run_id => Some(state),
        JsonFile::Parsed(state) => {
            protections.push(format!("state-run-id-mismatch:{}", state.run_id));
            None
        }
        JsonFile::Invalid(error) => {
            protections.push(format!("state-invalid:{error}"));
            None
        }
    }
}

fn read_manifest(
    path: &Path,
    run_id: &str,
    protections: &mut Vec<String>,
) -> Option<artifacts::Manifest> {
    let manifest_path = path.join("manifest.json");
    match read_json_file::<artifacts::Manifest>(&manifest_path) {
        JsonFile::Missing => None,
        JsonFile::Unreadable(error) => {
            protections.push(format!("manifest-unreadable:{error}"));
            None
        }
        JsonFile::Parsed(manifest) if manifest.run_id == run_id => Some(manifest),
        JsonFile::Parsed(manifest) => {
            protections.push(format!("manifest-run-id-mismatch:{}", manifest.run_id));
            None
        }
        JsonFile::Invalid(error) => {
            protections.push(format!("manifest-invalid:{error}"));
            None
        }
    }
}

fn manifest_has_open_attempt(manifest: &artifacts::Manifest) -> bool {
    manifest.tasks.values().any(|entry| {
        entry
            .attempts
            .values()
            .any(|attempt| attempt.ended_at.is_none())
    })
}

fn manifest_terminal_evidence(manifest: &artifacts::Manifest) -> bool {
    if manifest.tasks.is_empty() {
        return false;
    }
    // Use the union of the planned graph and every recorded task. Dynamic
    // orchestration can add nodes after admission; trusting levels alone
    // would let an unlisted active attempt disappear from manifest-only
    // terminal evidence.
    let expected: BTreeSet<&str> = manifest
        .levels
        .iter()
        .flatten()
        .map(String::as_str)
        .chain(manifest.tasks.keys().map(String::as_str))
        .collect();
    !expected.is_empty()
        && expected.iter().all(|task| {
            manifest.tasks.get(*task).is_some_and(|entry| {
                !entry.attempts.is_empty()
                    && entry
                        .attempts
                        .values()
                        .all(|attempt| attempt.ended_at.is_some())
            })
        })
}

fn run_status_label(status: RunStatus) -> &'static str {
    match status {
        RunStatus::Created => "created",
        RunStatus::Running => "running",
        RunStatus::Completed => "completed",
        RunStatus::Failed => "failed",
        RunStatus::Stopped => "stopped",
    }
}

#[derive(Debug, Deserialize)]
struct FlowModePeek {
    #[serde(default)]
    mode: crate::config::FlowMode,
}

fn flow_yaml_is_crew(path: &Path) -> bool {
    let flow_path = path.join("flow.yml");
    std::fs::read_to_string(flow_path)
        .ok()
        .and_then(|text| serde_yaml::from_str::<FlowModePeek>(&text).ok())
        .is_some_and(|peek| peek.mode == crate::config::FlowMode::Crew)
}

#[derive(Debug, Deserialize)]
struct RunStateMeta {
    run_id: String,
    #[serde(default)]
    kind: crate::state::RunKind,
    status: RunStatus,
    created_at: u64,
    updated_at: u64,
    #[serde(default)]
    activity_at: Option<u64>,
    #[serde(default)]
    nodes: BTreeMap<String, NodeStateMeta>,
}

#[derive(Debug, Deserialize)]
struct NodeStateMeta {
    status: TaskStatus,
    #[serde(default)]
    recovered_at: Option<u64>,
    #[serde(default)]
    queued_at: Option<u64>,
    #[serde(default)]
    started_at: Option<u64>,
    #[serde(default)]
    finished_at: Option<u64>,
    #[serde(default)]
    attempts: Vec<NodeAttemptMeta>,
}

#[derive(Debug, Deserialize)]
struct NodeAttemptMeta {
    started_at: u64,
    #[serde(default)]
    ended_at: Option<u64>,
    #[serde(default)]
    queued_at: Option<u64>,
    #[serde(default)]
    execution_ended_at: Option<u64>,
    #[serde(default)]
    waiting_ended_at: Option<u64>,
}

fn state_activity_at(state: &RunStateMeta) -> u64 {
    let mut latest = state
        .created_at
        .max(state.updated_at)
        .max(state.activity_at.unwrap_or(0));
    for node in state.nodes.values() {
        for value in [
            node.recovered_at,
            node.queued_at,
            node.started_at,
            node.finished_at,
        ]
        .into_iter()
        .flatten()
        {
            latest = latest.max(value);
        }
        for attempt in &node.attempts {
            latest = latest.max(attempt.started_at);
            for value in [
                attempt.ended_at,
                attempt.queued_at,
                attempt.execution_ended_at,
                attempt.waiting_ended_at,
            ]
            .into_iter()
            .flatten()
            {
                latest = latest.max(value);
            }
        }
    }
    latest
}

fn manifest_activity_at(manifest: &artifacts::Manifest) -> u64 {
    let mut latest = manifest.created_at;
    for entry in manifest.tasks.values() {
        for attempt in entry.attempts.values() {
            for value in [
                attempt.started_at,
                attempt.ended_at,
                attempt.details.queued_at,
            ]
            .into_iter()
            .flatten()
            {
                latest = latest.max(value);
            }
            if let Some(process) = &attempt.details.process {
                latest = latest.max(process.exited_at);
            }
        }
    }
    latest
}

fn probe_run_lock(path: &Path) -> String {
    #[cfg(unix)]
    let opened = std::fs::File::open(path);
    #[cfg(not(unix))]
    let opened = {
        let lock = path.join(".console.lock");
        if lock.exists() {
            std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(lock)
        } else {
            return "free".to_string();
        }
    };
    match opened {
        Ok(file) => match file.try_lock() {
            Ok(()) => {
                let _ = file.unlock();
                "free".into()
            }
            Err(error) => format!("held-or-unreadable:{error}"),
        },
        Err(error) => format!("held-or-unreadable:{error}"),
    }
}

/// Existence test that does not follow a dangling symlink. `Path::exists`
/// would report such a symlink as absent and could accidentally turn a
/// boundary violation into a harmless-looking cache miss.
fn path_present(path: &Path) -> bool {
    match std::fs::symlink_metadata(path) {
        Ok(_) => true,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
        // Permission/other errors are not proof of absence; downstream lstat
        // validation and scan accounting must still see the object.
        Err(_) => true,
    }
}

fn disk_bytes(meta: &std::fs::Metadata) -> u64 {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        meta.blocks().saturating_mul(512)
    }
    #[cfg(not(unix))]
    {
        meta.len()
    }
}

fn tree_stats(root: &Path) -> TreeStats {
    tree_stats_excluding(root, &BTreeSet::new())
}

fn tree_stats_excluding(root: &Path, excluded_roots: &BTreeSet<PathBuf>) -> TreeStats {
    let mut stats = TreeStats::default();
    let mut stack = vec![root.to_path_buf()];
    while let Some(path) = stack.pop() {
        if path != root && excluded_roots.contains(&path) {
            continue;
        }
        let meta = match std::fs::symlink_metadata(&path) {
            Ok(meta) => meta,
            Err(_) => {
                if path == root {
                    return stats;
                }
                stats.errors += 1;
                continue;
            }
        };
        stats.bytes = stats.bytes.saturating_add(disk_bytes(&meta));
        if let Ok(modified) = meta.modified() {
            if let Ok(duration) = modified.duration_since(std::time::UNIX_EPOCH) {
                let secs = duration.as_secs();
                stats.newest_at = Some(stats.newest_at.unwrap_or(0).max(secs));
            }
        }
        if meta.file_type().is_symlink() {
            stats.symlinks += 1;
        } else if meta.is_dir() {
            match std::fs::read_dir(&path) {
                Ok(entries) => {
                    for entry in entries {
                        match entry {
                            Ok(entry) => stack.push(entry.path()),
                            Err(_) => stats.errors += 1,
                        }
                    }
                }
                Err(_) => stats.errors += 1,
            }
        }
    }
    stats
}

fn discovery_warning(
    warnings: &mut Vec<GcWarning>,
    discovery_protections: &mut Vec<String>,
    path: &Path,
    protection: &str,
    message: String,
) {
    warnings.push(GcWarning {
        path: path.to_path_buf(),
        message,
    });
    discovery_protections.push(protection.to_string());
}

fn discover_caches(
    run_path: &Path,
    run_id: &str,
    now: u64,
    warnings: &mut Vec<GcWarning>,
    discovery_protections: &mut Vec<String>,
) -> Vec<GcResource> {
    let owned_root = run_path.join("zori-owned");
    match std::fs::symlink_metadata(&owned_root) {
        Ok(meta) if meta.is_dir() && !meta.file_type().is_symlink() => {}
        Ok(meta) => {
            let kind = if meta.file_type().is_symlink() {
                "zori-owned-root-symlinked"
            } else {
                "zori-owned-root-not-directory"
            };
            discovery_warning(
                warnings,
                discovery_protections,
                &owned_root,
                kind,
                format!("zori-owned root is not a real directory: {kind}"),
            );
            return Vec::new();
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
        Err(error) => {
            discovery_warning(
                warnings,
                discovery_protections,
                &owned_root,
                "zori-owned-root-unreadable",
                format!("cannot inspect zori-owned root: {error}"),
            );
            return Vec::new();
        }
    }
    let inventory_root = owned_root.join("inventory");
    match std::fs::symlink_metadata(&inventory_root) {
        Ok(meta) if meta.is_dir() && !meta.file_type().is_symlink() => {}
        Ok(meta) => {
            let kind = if meta.file_type().is_symlink() {
                "inventory-root-symlinked"
            } else {
                "inventory-root-not-directory"
            };
            discovery_warning(
                warnings,
                discovery_protections,
                &inventory_root,
                kind,
                format!("env inventory root is not a real directory: {kind}"),
            );
            return Vec::new();
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
        Err(error) => {
            discovery_warning(
                warnings,
                discovery_protections,
                &inventory_root,
                "inventory-root-unreadable",
                format!("cannot inspect env inventory root: {error}"),
            );
            return Vec::new();
        }
    }
    if let Err(problem) = validate_no_symlink_components(run_path, &inventory_root) {
        discovery_warning(
            warnings,
            discovery_protections,
            &inventory_root,
            "inventory-path-boundary-invalid",
            format!("env inventory path boundary is unsafe: {problem}"),
        );
        return Vec::new();
    }

    let mut resources = Vec::<GcResource>::new();
    let mut builds = BTreeMap::<PathBuf, GcResource>::new();
    let task_entries = match std::fs::read_dir(&inventory_root) {
        Ok(entries) => entries,
        Err(error) => {
            discovery_warning(
                warnings,
                discovery_protections,
                &inventory_root,
                "inventory-unreadable",
                format!("cannot read env inventory: {error}"),
            );
            return Vec::new();
        }
    };
    for task_entry in task_entries {
        let task_entry = match task_entry {
            Ok(entry) => entry,
            Err(error) => {
                discovery_warning(
                    warnings,
                    discovery_protections,
                    &inventory_root,
                    "inventory-entry-unreadable",
                    format!("cannot read env inventory entry: {error}"),
                );
                continue;
            }
        };
        let task_dir = task_entry.path();
        let task_meta = match std::fs::symlink_metadata(&task_dir) {
            Ok(meta) => meta,
            Err(error) => {
                discovery_warning(
                    warnings,
                    discovery_protections,
                    &task_dir,
                    "inventory-task-unreadable",
                    format!("cannot inspect env inventory task entry: {error}"),
                );
                continue;
            }
        };
        if task_meta.file_type().is_symlink() || !task_meta.is_dir() {
            discovery_warning(
                warnings,
                discovery_protections,
                &task_dir,
                "inventory-task-layout-invalid",
                "env inventory task entry is symlinked or not a directory".into(),
            );
            continue;
        }
        let sanitized_task = task_entry.file_name().to_string_lossy().into_owned();
        let attempt_entries = match std::fs::read_dir(&task_dir) {
            Ok(entries) => entries,
            Err(error) => {
                discovery_warning(
                    warnings,
                    discovery_protections,
                    &task_dir,
                    "inventory-task-unreadable",
                    format!("cannot read env inventory task dir: {error}"),
                );
                continue;
            }
        };
        for attempt_entry in attempt_entries {
            let attempt_entry = match attempt_entry {
                Ok(entry) => entry,
                Err(error) => {
                    discovery_warning(
                        warnings,
                        discovery_protections,
                        &task_dir,
                        "inventory-attempt-entry-unreadable",
                        format!("cannot read env inventory attempt entry: {error}"),
                    );
                    continue;
                }
            };
            let inventory_path = attempt_entry.path();
            if inventory_path.extension() != Some(OsStr::new("json")) {
                continue;
            }
            match std::fs::symlink_metadata(&inventory_path) {
                Ok(meta) if meta.is_file() && !meta.file_type().is_symlink() => {}
                Ok(meta) => {
                    let kind = if meta.file_type().is_symlink() {
                        "inventory-record-symlinked"
                    } else {
                        "inventory-record-not-file"
                    };
                    discovery_warning(
                        warnings,
                        discovery_protections,
                        &inventory_path,
                        kind,
                        format!("env inventory record is not a regular file: {kind}"),
                    );
                    continue;
                }
                Err(error) => {
                    discovery_warning(
                        warnings,
                        discovery_protections,
                        &inventory_path,
                        "inventory-record-unreadable",
                        format!("cannot inspect env inventory record: {error}"),
                    );
                    continue;
                }
            }
            let record = match read_json_file::<EnvInventory>(&inventory_path) {
                JsonFile::Parsed(record) => record,
                JsonFile::Missing => {
                    discovery_warning(
                        warnings,
                        discovery_protections,
                        &inventory_path,
                        "inventory-record-vanished",
                        "env inventory record vanished during scan".into(),
                    );
                    continue;
                }
                JsonFile::Unreadable(error) => {
                    discovery_warning(
                        warnings,
                        discovery_protections,
                        &inventory_path,
                        "inventory-record-unreadable",
                        format!("cannot read env inventory record: {error}"),
                    );
                    continue;
                }
                JsonFile::Invalid(error) => {
                    discovery_warning(
                        warnings,
                        discovery_protections,
                        &inventory_path,
                        "inventory-record-invalid",
                        format!("invalid env inventory record: {error}"),
                    );
                    continue;
                }
            };
            let record_protection =
                validate_env_inventory(&record, run_id, &sanitized_task, &inventory_path);
            let tmp_rel = record.paths.tmp.clone();
            if record_protection.is_empty() {
                if let Some(resource) = cache_resource(
                    run_path,
                    &record,
                    "attempt-tmp",
                    &tmp_rel,
                    now,
                    record_protection.clone(),
                ) {
                    resources.push(resource);
                }
                let build_rel = record.paths.build.clone();
                let build_path = valid_run_relative_path(&build_rel).map(|rel| run_path.join(rel));
                if let Some(existing) = build_path.as_ref().and_then(|path| builds.get_mut(path)) {
                    let evidence = format!("inventory:{}", inventory_path.display());
                    if !existing.evidence.contains(&evidence) {
                        existing.evidence.push(evidence);
                    }
                } else if let Some(mut build) = cache_resource(
                    run_path,
                    &record,
                    "task-build",
                    &build_rel,
                    now,
                    record_protection.clone(),
                ) {
                    build.attempt = None;
                    build
                        .evidence
                        .push(format!("inventory:{}", inventory_path.display()));
                    if let Some(path) = build.path.clone() {
                        builds.insert(path, build);
                    }
                }
            } else {
                // A malformed record must not disappear silently: it neither
                // authorises touching anything nor leaves whole-run retention
                // free to orphan state whose ownership cannot be reconstructed.
                discovery_warning(
                    warnings,
                    discovery_protections,
                    &inventory_path,
                    "inventory-record-contract-invalid",
                    format!("env inventory rejected: {}", record_protection.join(", ")),
                );
            }
        }
    }
    resources.extend(builds.into_values());
    resources.sort_by(|a, b| a.id.cmp(&b.id));
    resources
}

fn cache_resource(
    run_path: &Path,
    record: &EnvInventory,
    kind: &str,
    relative: &str,
    now: u64,
    initial_protections: Vec<String>,
) -> Option<GcResource> {
    let relative_path = valid_run_relative_path(relative)?;
    let path = run_path.join(&relative_path);
    let id = if kind == "attempt-tmp" {
        format!("cache:{}:{}:{}", record.task_id, record.attempt, kind)
    } else {
        format!("cache:{}:{}", record.task_id, kind)
    };
    let mut resource = GcResource::new(id, kind);
    resource.task_id = Some(record.task_id.clone());
    resource.attempt = (kind == "attempt-tmp").then(|| record.attempt.clone());
    resource.path = Some(path.clone());
    resource.protections = initial_protections;
    resource.evidence.push("schema-1 env inventory".into());
    if !path_present(&path) {
        resource.protections.push("already-absent".into());
        return Some(resource);
    }
    if let Err(problem) = validate_no_symlink_components(run_path, &path) {
        resource.protections.push(problem);
        return Some(resource);
    }
    if !std::fs::symlink_metadata(&path)
        .map(|meta| meta.is_dir())
        .unwrap_or(false)
    {
        resource.protections.push("not-a-directory".into());
        return Some(resource);
    }
    let stats = tree_stats(&path);
    resource.bytes = Some(stats.bytes);
    resource.newest_at = stats.newest_at;
    resource.scan_errors = stats.errors;
    resource.scanned = true;
    if stats.errors > 0 {
        resource
            .protections
            .push(format!("scan-incomplete:{} entries", stats.errors));
    }
    if stats.symlinks > 0 {
        resource.evidence.push(format!(
            "{} symlink(s) counted without following",
            stats.symlinks
        ));
    }
    if let Some(newest) = stats.newest_at {
        if newest > now {
            resource.protections.push("timestamps-in-future".into());
        }
    }
    Some(resource)
}

#[derive(Debug, Deserialize)]
struct EnvInventory {
    schema: u8,
    run_id: String,
    task_id: String,
    attempt: String,
    ownership: String,
    disposable: bool,
    user_source_allowed: bool,
    paths: EnvInventoryPaths,
    retention: EnvInventoryRetention,
    #[serde(default)]
    env_defaults: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct EnvInventoryPaths {
    owned: String,
    tmp: String,
    build: String,
    cargo_target: String,
}

#[derive(Debug, Deserialize)]
struct EnvInventoryRetention {
    tmp: EnvInventoryRetentionRule,
    build: EnvInventoryRetentionRule,
    cargo_target: EnvInventoryRetentionRule,
}

#[derive(Debug, Deserialize)]
struct EnvInventoryRetentionRule {
    scope: String,
    reusable_across_attempts: bool,
    safe_to_remove_after: String,
}

fn validate_env_inventory(
    record: &EnvInventory,
    run_id: &str,
    sanitized_task: &str,
    inventory_path: &Path,
) -> Vec<String> {
    let mut problems = Vec::new();
    if record.schema != 1 {
        problems.push(format!("schema-{}-unsupported", record.schema));
    }
    if record.run_id != run_id {
        problems.push("run-id-mismatch".into());
    }
    if artifacts::sanitize_component(&record.task_id) != sanitized_task {
        problems.push("task-path-mismatch".into());
    }
    let stem_matches = inventory_path
        .file_stem()
        .map(|stem| stem.to_string_lossy())
        .is_some_and(|stem| stem == artifacts::sanitize_component(&record.attempt));
    if !stem_matches {
        problems.push("attempt-path-mismatch".into());
    }
    if record.ownership != "zori" || !record.disposable || record.user_source_allowed {
        problems.push("ownership-contract-mismatch".into());
    }
    let expected_owned = PathBuf::from("zori-owned");
    let sanitized_attempt = artifacts::sanitize_component(&record.attempt);
    let expected_tmp = expected_owned
        .join("tmp")
        .join(sanitized_task)
        .join(&sanitized_attempt);
    let expected_build = expected_owned.join("build").join(sanitized_task);
    let expected_cargo = expected_build.join("cargo-target");
    if valid_run_relative_path(&record.paths.owned).as_deref() != Some(expected_owned.as_path()) {
        problems.push("owned-path-mismatch".into());
    }
    if valid_run_relative_path(&record.paths.tmp).as_deref() != Some(expected_tmp.as_path()) {
        problems.push("tmp-path-mismatch".into());
    }
    if valid_run_relative_path(&record.paths.build).as_deref() != Some(expected_build.as_path()) {
        problems.push("build-path-mismatch".into());
    }
    if valid_run_relative_path(&record.paths.cargo_target).as_deref()
        != Some(expected_cargo.as_path())
    {
        problems.push("cargo-target-path-mismatch".into());
    }
    for (name, path) in [
        ("owned", &record.paths.owned),
        ("tmp", &record.paths.tmp),
        ("build", &record.paths.build),
        ("cargo_target", &record.paths.cargo_target),
    ] {
        match valid_run_relative_path(path) {
            Some(relative)
                if relative.starts_with("zori-owned")
                    && !relative.starts_with("zori-owned/inventory") => {}
            _ => problems.push(format!("{name}-escapes-zori-owned-boundary")),
        }
    }
    if record.retention.tmp.scope != "attempt"
        || record.retention.tmp.reusable_across_attempts
        || record.retention.tmp.safe_to_remove_after != "attempt-terminal"
    {
        problems.push("tmp-retention-contract-mismatch".into());
    }
    for (name, rule) in [
        ("build", &record.retention.build),
        ("cargo-target", &record.retention.cargo_target),
    ] {
        if rule.scope != "task"
            || !rule.reusable_across_attempts
            || rule.safe_to_remove_after != "task-inactive"
        {
            problems.push(format!("{name}-retention-contract-mismatch"));
        }
    }
    if record.env_defaults.is_empty() {
        problems.push("env-defaults-missing".into());
    }
    problems
}

fn valid_run_relative_path(path: &str) -> Option<PathBuf> {
    let relative = PathBuf::from(path);
    if relative.as_os_str().is_empty() || relative.is_absolute() {
        return None;
    }
    let mut clean = PathBuf::new();
    for component in relative.components() {
        match component {
            Component::Normal(part) => clean.push(part),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    if clean.as_os_str().is_empty() {
        None
    } else {
        Some(clean)
    }
}

fn validate_no_symlink_components(
    run_path: &Path,
    target: &Path,
) -> std::result::Result<(), String> {
    let relative = target
        .strip_prefix(run_path)
        .map_err(|_| "path-escapes-run".to_string())?;
    let mut current = run_path.to_path_buf();
    for component in relative.components() {
        current.push(component.as_os_str());
        match std::fs::symlink_metadata(&current) {
            Ok(meta) if meta.file_type().is_symlink() => {
                return Err(format!("symlink-component:{}", current.display()));
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Err("path-component-missing".into());
            }
            Err(error) => return Err(format!("path-unreadable:{error}")),
        }
    }
    Ok(())
}

#[derive(Debug, Deserialize)]
struct WorktreeProvenance {
    mode: String,
    repo_root: Option<PathBuf>,
    branch: Option<String>,
    path: Option<PathBuf>,
}

fn discover_worktrees(
    run_path: &Path,
    run_id: &str,
    manifest: Option<&artifacts::Manifest>,
    now: u64,
    warnings: &mut Vec<GcWarning>,
    discovery_protections: &mut Vec<String>,
) -> Vec<GcResource> {
    let mut provenance = BTreeMap::<String, WorktreeProvenance>::new();
    let tasks_root = run_path.join("tasks");
    match std::fs::symlink_metadata(&tasks_root) {
        Ok(meta) if meta.is_dir() && !meta.file_type().is_symlink() => {
            match std::fs::read_dir(&tasks_root) {
                Ok(entries) => {
                    for entry in entries {
                        let entry = match entry {
                            Ok(entry) => entry,
                            Err(error) => {
                                discovery_warning(
                                    warnings,
                                    discovery_protections,
                                    &tasks_root,
                                    "task-entry-unreadable",
                                    format!(
                                        "cannot read task entry while scanning provenance: {error}"
                                    ),
                                );
                                continue;
                            }
                        };
                        let key = entry.file_name().to_string_lossy().into_owned();
                        let task_dir = entry.path();
                        let task_meta = match std::fs::symlink_metadata(&task_dir) {
                            Ok(meta) => meta,
                            Err(error) => {
                                discovery_warning(
                                    warnings,
                                    discovery_protections,
                                    &task_dir,
                                    "task-entry-unreadable",
                                    format!("cannot inspect task provenance directory: {error}"),
                                );
                                continue;
                            }
                        };
                        if task_meta.file_type().is_symlink() || !task_meta.is_dir() {
                            discovery_warning(
                                warnings,
                                discovery_protections,
                                &task_dir,
                                "task-provenance-layout-invalid",
                                "task provenance entry is symlinked or not a directory".into(),
                            );
                            continue;
                        }
                        let provenance_path = task_dir.join("worktree.json");
                        let provenance_meta = match std::fs::symlink_metadata(&provenance_path) {
                            Ok(meta) => meta,
                            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                            Err(error) => {
                                discovery_warning(
                                    warnings,
                                    discovery_protections,
                                    &provenance_path,
                                    "worktree-provenance-unreadable",
                                    format!("cannot inspect worktree provenance: {error}"),
                                );
                                continue;
                            }
                        };
                        if provenance_meta.file_type().is_symlink() || !provenance_meta.is_file() {
                            discovery_warning(
                                warnings,
                                discovery_protections,
                                &provenance_path,
                                "worktree-provenance-layout-invalid",
                                "worktree provenance is symlinked or not a regular file".into(),
                            );
                            continue;
                        }
                        match read_json_file::<WorktreeProvenance>(&provenance_path) {
                            JsonFile::Parsed(record) if record.mode == "worktree" => {
                                provenance.insert(key, record);
                            }
                            JsonFile::Parsed(_) | JsonFile::Missing => {}
                            JsonFile::Unreadable(error) => discovery_warning(
                                warnings,
                                discovery_protections,
                                &provenance_path,
                                "worktree-provenance-unreadable",
                                format!("unreadable worktree provenance: {error}"),
                            ),
                            JsonFile::Invalid(error) => discovery_warning(
                                warnings,
                                discovery_protections,
                                &provenance_path,
                                "worktree-provenance-invalid",
                                format!("invalid worktree provenance: {error}"),
                            ),
                        }
                    }
                }
                Err(error) => discovery_warning(
                    warnings,
                    discovery_protections,
                    &tasks_root,
                    "task-provenance-unreadable",
                    format!("cannot read task provenance directories: {error}"),
                ),
            }
        }
        Ok(_) => discovery_warning(
            warnings,
            discovery_protections,
            &tasks_root,
            "task-provenance-layout-invalid",
            "tasks provenance root is symlinked or not a directory".into(),
        ),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => discovery_warning(
            warnings,
            discovery_protections,
            &tasks_root,
            "task-provenance-unreadable",
            format!("cannot inspect task provenance root: {error}"),
        ),
    }

    let mut names = BTreeSet::new();
    let worktrees_root = run_path.join("worktrees");
    match std::fs::symlink_metadata(&worktrees_root) {
        Ok(meta) if meta.is_dir() && !meta.file_type().is_symlink() => {
            match std::fs::read_dir(&worktrees_root) {
                Ok(entries) => {
                    for entry in entries {
                        let entry = match entry {
                            Ok(entry) => entry,
                            Err(error) => {
                                discovery_warning(
                                    warnings,
                                    discovery_protections,
                                    &worktrees_root,
                                    "worktrees-entry-unreadable",
                                    format!("cannot read retained worktree entry: {error}"),
                                );
                                continue;
                            }
                        };
                        let name = entry.file_name().to_string_lossy().into_owned();
                        match std::fs::symlink_metadata(entry.path()) {
                            Ok(meta) if meta.file_type().is_symlink() => {
                                names.insert(name.clone());
                                discovery_warning(
                                    warnings,
                                    discovery_protections,
                                    &entry.path(),
                                    "worktree-entry-symlinked",
                                    format!("retained worktree entry '{name}' is a symlink"),
                                );
                            }
                            Ok(meta) => {
                                // Zori itself writes `worktrees/README.md`
                                // (cleanup instructions) into every real
                                // worktree run. That exact regular file is
                                // documentation, not a retained checkout, so
                                // it must not become a phantom worktree.
                                // Anything else — including a directory or
                                // non-regular file with that name — is still
                                // inventoried conservatively.
                                if !(name == "README.md" && meta.is_file()) {
                                    names.insert(name.clone());
                                }
                            }
                            Err(error) => {
                                names.insert(name.clone());
                                discovery_warning(
                                    warnings,
                                    discovery_protections,
                                    &entry.path(),
                                    "worktree-entry-unreadable",
                                    format!("cannot inspect retained worktree entry: {error}"),
                                );
                            }
                        }
                    }
                }
                Err(error) => discovery_warning(
                    warnings,
                    discovery_protections,
                    &worktrees_root,
                    "worktrees-unreadable",
                    format!("cannot read retained worktrees: {error}"),
                ),
            }
        }
        Ok(_) => discovery_warning(
            warnings,
            discovery_protections,
            &worktrees_root,
            "worktrees-layout-invalid",
            "retained worktrees root is symlinked or not a directory".into(),
        ),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => discovery_warning(
            warnings,
            discovery_protections,
            &worktrees_root,
            "worktrees-unreadable",
            format!("cannot inspect retained worktrees root: {error}"),
        ),
    }
    names.extend(provenance.keys().cloned());

    let repos_from_manifest: Vec<PathBuf> = manifest
        .map(|manifest| manifest.base_commits.keys().cloned().collect())
        .unwrap_or_default();
    let mut result = Vec::new();
    for name in names {
        let path = worktrees_root.join(&name);
        let id = format!("worktree:{name}");
        let mut resource = GcResource::new(id, "worktree");
        resource.task_id = Some(name.clone());
        resource.path = Some(path.clone());
        resource.evidence.push("zori worktree layout".into());
        let expected_branch = format!("zori/{run_id}/{name}");
        let record = provenance.get(&name);
        if let Some(record) = record {
            resource.evidence.push("worktree.json".into());
            if record.branch.as_deref() != Some(expected_branch.as_str()) {
                resource
                    .protections
                    .push("branch-provenance-mismatch".into());
            }
            if let Some(cwd) = &record.path {
                let cwd = artifacts::absolute(cwd);
                if cwd != path && !cwd.starts_with(&path) {
                    resource.protections.push("cwd-outside-worktree".into());
                }
            }
            if let Some(repo) = &record.repo_root {
                resource.repo = Some(artifacts::absolute(repo));
            }
        } else {
            resource
                .protections
                .push("missing-worktree-provenance".into());
            if repos_from_manifest.len() == 1 {
                resource.repo = Some(repos_from_manifest[0].clone());
                resource
                    .evidence
                    .push("single manifest base_commits repo fallback".into());
            }
        }
        resource.branch = Some(expected_branch.clone());
        if path_present(&path)
            && !std::fs::symlink_metadata(&path)
                .map(|meta| meta.is_dir())
                .unwrap_or(false)
        {
            resource.protections.push("not-a-directory".into());
        }
        if let Some(repo) = resource.repo.clone() {
            validate_worktree_git_binding(&repo, &path, &expected_branch, &mut resource, warnings);
        } else if path_present(&path) {
            resource
                .protections
                .push("missing-repository-evidence".into());
        }
        if let Err(problem) = validate_no_symlink_components(run_path, &path) {
            if problem != "path-component-missing" || path_present(&path) {
                resource.protections.push(problem);
            }
        }
        let stats = if path_present(&path) {
            tree_stats(&path)
        } else {
            TreeStats::default()
        };
        if path_present(&path) {
            resource.bytes = Some(stats.bytes);
            resource.newest_at = stats.newest_at;
            resource.scan_errors = stats.errors;
            resource.scanned = true;
            if stats.errors > 0 {
                resource
                    .protections
                    .push(format!("scan-incomplete:{} entries", stats.errors));
            }
            if stats.newest_at.is_some_and(|newest| newest > now) {
                resource.protections.push("timestamps-in-future".into());
            }
        } else {
            resource.bytes = Some(0);
            resource.evidence.push("checkout already absent".into());
        }
        result.push(resource);
    }
    result
}

fn validate_worktree_git_binding(
    repo: &Path,
    path: &Path,
    expected_branch: &str,
    resource: &mut GcResource,
    warnings: &mut Vec<GcWarning>,
) {
    if !repo.is_dir() {
        resource
            .protections
            .push("repository-missing-or-inaccessible".into());
        return;
    }
    let entries = match git_worktree_entries(repo) {
        Ok(entries) => entries,
        Err(error) => {
            resource
                .protections
                .push(format!("worktree-registry-unreadable:{error:#}"));
            warnings.push(GcWarning {
                path: repo.to_path_buf(),
                message: format!("cannot inspect worktree registry: {error:#}"),
            });
            return;
        }
    };
    let absolute_path = artifacts::absolute(path);
    let registered = entries.iter().find(|entry| entry.path == absolute_path);
    if let Some(entry) = registered {
        if entry.branch.as_deref() != Some(expected_branch) {
            resource.protections.push(format!(
                "registered-branch-mismatch:{}",
                entry.branch.as_deref().unwrap_or("detached")
            ));
        } else {
            resource
                .evidence
                .push("registered in repository with expected zori branch".into());
        }
    }
    if path_present(path) {
        if !path.join(".git").is_file() {
            resource.protections.push("not-a-linked-worktree".into());
            return;
        }
        if registered.is_none() {
            // A registration can already be gone after a partial manual cleanup.
            // The directory itself is still inside the run, but before treating it
            // as zori-owned we verify that its Git metadata belongs to the same
            // repository and expected namespace rather than to an arbitrary user repo.
            match (git_common_dir(path), git_common_dir(repo)) {
                (Ok(worktree_common), Ok(repo_common)) if worktree_common == repo_common => {
                    resource
                        .evidence
                        .push("unregistered checkout shares repository git dir".into());
                    match git_text(path, &[OsStr::new("branch"), OsStr::new("--show-current")]) {
                        Ok(current) if current.trim() == expected_branch => {
                            resource.evidence.push(
                                "unregistered checkout still has expected zori branch".into(),
                            );
                        }
                        Ok(current) => resource.protections.push(format!(
                            "unregistered-checkout-branch-mismatch:{}",
                            if current.trim().is_empty() {
                                "detached"
                            } else {
                                current.trim()
                            }
                        )),
                        Err(error) => resource
                            .protections
                            .push(format!("checkout-branch-unreadable:{error:#}")),
                    }
                }
                (Ok(_), Ok(_)) => resource
                    .protections
                    .push("worktree-belongs-to-different-repository".into()),
                (Err(error), _) | (_, Err(error)) => resource
                    .protections
                    .push(format!("git-binding-unreadable:{error:#}")),
            }
        }
    }
}

fn git_common_dir(path: &Path) -> Result<PathBuf> {
    let text = git_text(
        path,
        &[
            OsStr::new("rev-parse"),
            OsStr::new("--path-format=absolute"),
            OsStr::new("--git-common-dir"),
        ],
    )?;
    Ok(artifacts::absolute(Path::new(text.trim())))
}

fn discover_branches(
    run_id: &str,
    worktrees: &[GcResource],
    manifest: Option<&artifacts::Manifest>,
    warnings: &mut Vec<GcWarning>,
) -> Vec<GcResource> {
    let prefix = format!("zori/{run_id}/");
    let mut repos = BTreeSet::new();
    for worktree in worktrees {
        if let Some(repo) = &worktree.repo {
            repos.insert(repo.clone());
        }
    }
    if let Some(manifest) = manifest {
        repos.extend(manifest.base_commits.keys().cloned());
    }

    let mut by_name = BTreeMap::<String, GcResource>::new();
    for repo in repos {
        let repo = artifacts::absolute(&repo);
        if !repo.is_dir() {
            let mut resource = branch_resource(&repo, &format!("{prefix}*"), "branch");
            resource
                .protections
                .push("repository-missing-or-inaccessible".into());
            by_name.insert(format!("{}:missing", repo.display()), resource);
            continue;
        }
        let pattern = format!("{prefix}*");
        let output = git_output(
            &repo,
            &[
                OsStr::new("branch"),
                OsStr::new("--list"),
                OsStr::new(&pattern),
                OsStr::new("--format=%(refname:short)"),
            ],
        );
        let output = match output {
            Ok(output) => output,
            Err(error) => {
                warnings.push(GcWarning {
                    path: repo.clone(),
                    message: format!("cannot enumerate zori branches: {error:#}"),
                });
                let mut resource =
                    branch_resource(&repo, &format!("{prefix}<scan-unknown>"), "branch");
                resource
                    .protections
                    .push("branch-enumeration-failed".into());
                by_name.insert(format!("{}:scan-failed", repo.display()), resource);
                continue;
            }
        };
        if !output.status.success() {
            warnings.push(GcWarning {
                path: repo.clone(),
                message: format!(
                    "cannot enumerate zori branches: {}",
                    String::from_utf8_lossy(&output.stderr).trim()
                ),
            });
            let mut resource = branch_resource(&repo, &format!("{prefix}<scan-unknown>"), "branch");
            resource
                .protections
                .push("branch-enumeration-failed".into());
            by_name.insert(format!("{}:scan-failed", repo.display()), resource);
            continue;
        }
        let checkouts = match git_worktree_entries(&repo) {
            Ok(checkouts) => Some(checkouts),
            Err(error) => {
                warnings.push(GcWarning {
                    path: repo.clone(),
                    message: format!("cannot enumerate Git worktree checkouts: {error:#}"),
                });
                None
            }
        };
        for line in String::from_utf8_lossy(&output.stdout).lines() {
            let branch = line.trim();
            if branch.is_empty() || !branch.starts_with(&prefix) {
                continue;
            }
            let suffix = branch.strip_prefix(&prefix).unwrap_or(branch);
            let mut resource = branch_resource(&repo, branch, "branch");
            resource.task_id = Some(suffix.to_string());
            resource
                .evidence
                .push("exact zori/<run-id>/ ref namespace".into());
            resource.newest_at = branch_reference_newest(&repo, branch);
            if resource.newest_at.is_none() {
                resource.protections.push("branch-age-unknown".into());
            }
            match &checkouts {
                Some(checkouts) => {
                    if let Some(checked_out) = checkouts
                        .iter()
                        .find(|entry| entry.branch.as_deref() == Some(branch))
                    {
                        resource.checked_out_in = Some(checked_out.path.clone());
                    }
                }
                None => resource
                    .protections
                    .push("worktree-checkout-enumeration-failed".into()),
            }
            by_name.insert(format!("{}:{branch}", repo.display()), resource);
        }
    }

    // Propagate the repository association back to worktree inventory and mark
    // structural mismatches. This deliberately stays evidence-based: no branch
    // outside the exact zori/<run>/ namespace is ever even enumerated.
    for worktree in worktrees {
        if let (Some(repo), Some(branch)) = (&worktree.repo, &worktree.branch) {
            let key = format!("{}:{branch}", artifacts::absolute(repo).display());
            by_name.entry(key).or_insert_with(|| {
                let mut missing = branch_resource(repo, branch, "branch");
                missing.task_id = worktree.task_id.clone();
                missing.protections.push("branch-missing".into());
                missing
            });
        }
    }
    by_name.into_values().collect()
}

fn metadata_mtime_secs(path: &Path) -> Option<u64> {
    std::fs::symlink_metadata(path)
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|duration| duration.as_secs())
}

fn branch_reference_newest(repo: &Path, branch: &str) -> Option<u64> {
    // A ref can be created or reset seconds ago while pointing at a commit
    // whose author/committer timestamp is ancient. Branch recency therefore
    // has to come from ref storage, not from the commit date. Loose refs and
    // per-branch reflogs are branch-specific evidence; packed-refs is a
    // conservative fallback because its mtime may reflect unrelated packing.
    // If a backend such as reftable does not expose either form through the
    // filesystem, return None: callers translate unknown age into protection
    // instead of falling back to a misleading commit timestamp.
    if let Ok(common) = git_common_dir(repo) {
        let specific = [
            common.join("refs/heads").join(branch),
            common.join("logs/refs/heads").join(branch),
        ]
        .iter()
        .filter_map(|path| metadata_mtime_secs(path))
        .max();
        if specific.is_some() {
            return specific;
        }
        if let Some(packed) = metadata_mtime_secs(&common.join("packed-refs")) {
            return Some(packed);
        }
    }
    None
}

fn branch_resource(repo: &Path, branch: &str, kind: &str) -> GcResource {
    let mut resource = GcResource::new(format!("branch:{}:{branch}", repo.display()), kind);
    resource.repo = Some(repo.to_path_buf());
    resource.branch = Some(branch.to_string());
    resource.bytes = None;
    resource
}

#[derive(Debug)]
struct GitWorktreeEntry {
    path: PathBuf,
    branch: Option<String>,
}

fn git_worktree_entries(repo: &Path) -> Result<Vec<GitWorktreeEntry>> {
    let output = git_output(
        repo,
        &[
            OsStr::new("worktree"),
            OsStr::new("list"),
            OsStr::new("--porcelain"),
        ],
    )?;
    anyhow::ensure!(
        output.status.success(),
        "git worktree list failed: {}",
        String::from_utf8_lossy(&output.stderr).trim()
    );
    let text = String::from_utf8_lossy(&output.stdout);
    let mut entries = Vec::new();
    let mut path: Option<PathBuf> = None;
    let mut branch: Option<String> = None;
    let mut flush = |path: &mut Option<PathBuf>, branch: &mut Option<String>| {
        if let Some(path) = path.take() {
            entries.push(GitWorktreeEntry {
                path,
                branch: branch.take(),
            });
        }
    };
    for line in text.lines() {
        if line.is_empty() {
            flush(&mut path, &mut branch);
        } else if let Some(value) = line.strip_prefix("worktree ") {
            flush(&mut path, &mut branch);
            path = Some(artifacts::absolute(Path::new(value)));
        } else if let Some(value) = line.strip_prefix("branch refs/heads/") {
            branch = Some(value.to_string());
        }
    }
    flush(&mut path, &mut branch);
    Ok(entries)
}

fn git_output(repo: &Path, args: &[&OsStr]) -> Result<std::process::Output> {
    let mut command = Command::new("git");
    command.arg("-C").arg(repo).args(args);
    // Repository selection must come solely from the explicit `-C` path and
    // zori's provenance. Inherited GIT_DIR/GIT_COMMON_DIR/GIT_WORK_TREE (or
    // less obvious GIT_CONFIG_* overrides) can otherwise redirect deletion
    // into an unrelated repository. Likewise never forward zori bearer/auth
    // material to a child process that does not need it.
    for (key, _) in std::env::vars_os() {
        let name = key.to_string_lossy();
        if name.starts_with("GIT_") || name.starts_with("ZORI_") {
            command.env_remove(&key);
        }
    }
    command
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("LC_ALL", "C")
        .output()
        .with_context(|| format!("spawning git in {}", repo.display()))
}

fn git_text(repo: &Path, args: &[&OsStr]) -> Result<String> {
    let output = git_output(repo, args)?;
    anyhow::ensure!(
        output.status.success(),
        "git failed: {}",
        String::from_utf8_lossy(&output.stderr).trim()
    );
    String::from_utf8(output.stdout).context("git output is not UTF-8")
}

fn composite_run_protections(run: &GcRunInventory, min_age_secs: u64, now: u64) -> Vec<String> {
    let mut protections = run.protections.clone();
    for worktree in &run.worktrees {
        if !worktree.protections.is_empty() {
            protections.push(format!(
                "worktree:{}:{}",
                worktree.id,
                worktree.protections.join(",")
            ));
        }
        if object_recent(worktree.newest_at, min_age_secs, now) {
            protections.push(format!(
                "worktree:{}:recent-object-modification",
                worktree.id
            ));
        }
        if worktree.repo.is_none() && worktree.bytes.unwrap_or(0) > 0 {
            protections.push(format!(
                "worktree:{}:missing-repository-evidence",
                worktree.id
            ));
        }
    }
    for branch in &run.branches {
        if let Some(checked_out) = &branch.checked_out_in {
            let attached_to_zori_worktree = run.worktrees.iter().any(|worktree| {
                worktree
                    .path
                    .as_ref()
                    .is_some_and(|path| artifacts::absolute(path) == *checked_out)
            });
            if !attached_to_zori_worktree {
                protections.push(format!(
                    "branch:{}:checked-out-outside-zori-worktree:{}",
                    branch.id,
                    checked_out.display()
                ));
            }
        }
        let critical: Vec<String> = branch
            .protections
            .iter()
            .filter(|protection| protection.as_str() != "branch-missing")
            .cloned()
            .collect();
        if !critical.is_empty() {
            protections.push(format!("branch:{}:{}", branch.id, critical.join(",")));
        }
        if object_recent(branch.newest_at, min_age_secs, now) {
            protections.push(format!("branch:{}:recent-branch-reference", branch.id));
        }
    }
    for cache in &run.caches {
        let critical: Vec<String> = cache
            .protections
            .iter()
            .filter(|protection| protection.as_str() != "already-absent")
            .cloned()
            .collect();
        if !critical.is_empty() {
            protections.push(format!("cache:{}:{}", cache.id, critical.join(",")));
        }
        if object_recent(cache.newest_at, min_age_secs, now) {
            protections.push(format!("cache:{}:recent-object-modification", cache.id));
        }
    }
    protections.sort();
    protections.dedup();
    protections
}

fn plan_run_actions(inspection: &RunInspection, options: &GcOptions, now: u64) -> Vec<GcAction> {
    let mut actions = Vec::new();
    let run = &inspection.inventory;
    let run_protection = run.protections.clone();
    let run_eligible = run.terminal && run_protection.is_empty();
    let run_selected = options.kinds.contains(&GcKind::RunDir);
    let mut composite_covers_children = false;

    if run_selected {
        let protections = composite_run_protections(run, options.min_age_secs, now);
        let mut worktrees = Vec::new();
        let mut branches = Vec::new();
        for worktree in &run.worktrees {
            if let (Some(repo), Some(path)) = (&worktree.repo, &worktree.path) {
                worktrees.push(WorktreeExec {
                    repo: repo.clone(),
                    path: path.clone(),
                });
            }
        }
        for branch in &run.branches {
            if let (Some(repo), Some(name)) = (&branch.repo, &branch.branch) {
                if !branch.protections.iter().any(|p| p == "branch-missing") {
                    branches.push(BranchExec {
                        repo: repo.clone(),
                        branch: name.clone(),
                    });
                }
            }
        }
        let status = if run_eligible && protections.is_empty() {
            "candidate"
        } else {
            "protected"
        };
        composite_covers_children = status == "candidate";
        let mut resources = Vec::new();
        resources.extend(run.worktrees.iter().map(|resource| resource.id.clone()));
        resources.extend(run.branches.iter().map(|resource| resource.id.clone()));
        resources.extend(run.caches.iter().map(|resource| resource.id.clone()));
        actions.push(GcAction {
            id: format!("run-dir:{}", run.run_id),
            kind: "run-dir".into(),
            run_id: run.run_id.clone(),
            task_id: None,
            path: Some(run.path.clone()),
            repo: None,
            branch: None,
            bytes: run.bytes,
            reason: format!(
                "terminal {} run inactive for at least {}s; deletes the whole zori run directory after unregistering validated zori worktrees and exact zori branches",
                run.status, options.min_age_secs
            ),
            status: status.into(),
            protections,
            resources,
            error: None,
            exec: Some(ExecPlan::Run {
                path: run.path.clone(),
                worktrees,
                branches,
            }),
        });
    }

    // Granular child actions are suppressed only when the composite whole-run
    // action is itself a candidate. When external Git evidence protects the
    // composite action, independent zori-owned caches remain visible instead
    // of disappearing from the operator's inventory merely to avoid overlap.
    if !composite_covers_children && options.kinds.contains(&GcKind::Worktree) {
        for worktree in &run.worktrees {
            let mut protections = run_protection.clone();
            protections.extend(worktree.protections.clone());
            if object_recent(worktree.newest_at, options.min_age_secs, now) {
                protections.push("recent-object-modification".into());
            }
            let executable = worktree.repo.is_some() && worktree.path.is_some();
            if !executable {
                protections.push("missing-repository-evidence".into());
            }
            let status = if run_eligible && protections.is_empty() {
                "candidate"
            } else {
                "protected"
            };
            actions.push(GcAction {
                id: worktree.id.clone(),
                kind: "worktree".into(),
                run_id: run.run_id.clone(),
                task_id: worktree.task_id.clone(),
                path: worktree.path.clone(),
                repo: worktree.repo.clone(),
                branch: worktree.branch.clone(),
                bytes: worktree.bytes,
                reason: format!(
                    "terminal run worktree inactive for at least {}s; unregisters only this validated zori checkout and removes its files",
                    options.min_age_secs
                ),
                status: status.into(),
                protections,
                resources: Vec::new(),
                error: None,
                exec: match (&worktree.repo, &worktree.path) {
                    (Some(repo), Some(path)) => Some(ExecPlan::Worktree {
                        repo: repo.clone(),
                        path: path.clone(),
                    }),
                    _ => None,
                },
            });
        }
    }

    if !composite_covers_children && options.kinds.contains(&GcKind::Branch) {
        for branch in &run.branches {
            let mut protections = run_protection.clone();
            protections.extend(branch.protections.clone());
            if object_recent(branch.newest_at, options.min_age_secs, now) {
                protections.push("recent-branch-reference".into());
            }
            if let Some(checked_out) = &branch.checked_out_in {
                let attached_to_selected_zori_worktree = options.kinds.contains(&GcKind::Worktree)
                    && run.worktrees.iter().any(|worktree| {
                        worktree
                            .path
                            .as_ref()
                            .is_some_and(|path| artifacts::absolute(path) == *checked_out)
                            && worktree.protections.is_empty()
                            && worktree.repo.is_some()
                            && !object_recent(worktree.newest_at, options.min_age_secs, now)
                    });
                if !attached_to_selected_zori_worktree {
                    protections.push(format!("branch-checked-out:{}", checked_out.display()));
                }
            }
            let executable = branch.repo.is_some() && branch.branch.is_some();
            if !executable {
                protections.push("missing-branch-evidence".into());
            }
            let status = if run_eligible && protections.is_empty() {
                "candidate"
            } else {
                "protected"
            };
            actions.push(GcAction {
                id: branch.id.clone(),
                kind: "branch".into(),
                run_id: run.run_id.clone(),
                task_id: branch.task_id.clone(),
                path: None,
                repo: branch.repo.clone(),
                branch: branch.branch.clone(),
                bytes: None,
                reason: format!(
                    "terminal run branch in exact zori/<run-id>/ namespace inactive for at least {}s; deletes only the ref, never repository objects",
                    options.min_age_secs
                ),
                status: status.into(),
                protections,
                resources: Vec::new(),
                error: None,
                exec: match (&branch.repo, &branch.branch) {
                    (Some(repo), Some(name)) => Some(ExecPlan::Branch {
                        repo: repo.clone(),
                        branch: name.clone(),
                    }),
                    _ => None,
                },
            });
        }
    }

    if options.kinds.contains(&GcKind::Cache) && !composite_covers_children {
        for cache in &run.caches {
            let mut protections = run_protection.clone();
            protections.extend(cache.protections.clone());
            if object_recent(cache.newest_at, options.min_age_secs, now) {
                protections.push("recent-cache-modification".into());
            }
            let status = if run_eligible && protections.is_empty() {
                "candidate"
            } else {
                "protected"
            };
            actions.push(GcAction {
                id: cache.id.clone(),
                kind: "cache".into(),
                run_id: run.run_id.clone(),
                task_id: cache.task_id.clone(),
                path: cache.path.clone(),
                repo: None,
                branch: None,
                bytes: cache.bytes,
                reason: match cache.kind.as_str() {
                    "attempt-tmp" => format!(
                        "schema-1 inventory marks attempt tmp disposable after attempt-terminal; run is terminal and inactive for at least {}s",
                        options.min_age_secs
                    ),
                    _ => format!(
                        "schema-1 inventory marks task build cache disposable after task-inactive; run is terminal and inactive for at least {}s",
                        options.min_age_secs
                    ),
                },
                status: status.into(),
                protections,
                resources: Vec::new(),
                error: None,
                exec: cache.path.clone().map(|path| ExecPlan::Cache { path }),
            });
        }
    }
    actions
}

fn object_recent(newest_at: Option<u64>, min_age_secs: u64, now: u64) -> bool {
    match newest_at {
        Some(newest) if newest <= now => now.saturating_sub(newest) < min_age_secs,
        Some(_) => true,
        None => false,
    }
}

/// Hold the run ownership lock for the actual destructive window where the
/// platform permits deletion while holding it. On Unix the lock is the run
/// directory itself, so this closes the race with a console that starts after
/// the dry-run but before apply. Non-Unix ownership uses a lock file inside
/// the run, which cannot always be held while that file/tree is removed; the
/// pre-delete probe remains the best-effort protection there.
fn hold_run_lock_for_delete(run_path: &Path) -> Result<Option<artifacts::RunDirLock>> {
    #[cfg(unix)]
    {
        artifacts::lock_run_directory(run_path)
            .map(Some)
            .with_context(|| {
                format!(
                    "run {} became owned by another process before deletion",
                    run_path.display()
                )
            })
    }
    #[cfg(not(unix))]
    {
        let _ = run_path;
        Ok(None)
    }
}

fn ensure_tree_quiescent(path: &Path, min_age_secs: u64, label: &str) -> Result<()> {
    if !path_present(path) {
        return Ok(());
    }
    let stats = tree_stats(path);
    anyhow::ensure!(
        stats.errors == 0,
        "{label} rescan is incomplete ({} error(s)); refusing deletion",
        stats.errors
    );
    if let Some(newest) = stats.newest_at {
        let now = now_secs();
        anyhow::ensure!(newest <= now, "{label} has a future timestamp");
        anyhow::ensure!(
            now.saturating_sub(newest) >= min_age_secs,
            "{label} changed more recently than the retention horizon"
        );
    }
    Ok(())
}

fn revalidate_cache_contract(path: &Path, run_path: &Path) -> Result<()> {
    let run_id = run_path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut warnings = Vec::new();
    let mut _discovery_protections = Vec::new();
    let resources = discover_caches(
        run_path,
        &run_id,
        now_secs(),
        &mut warnings,
        &mut _discovery_protections,
    );
    // Discovery protections are composite-run evidence. A malformed unrelated
    // inventory record must not silently authorize anything, but it also must
    // not contradict dry-run granularity by blocking a different cache whose
    // exact record and path can still be revalidated below.
    let absolute_path = artifacts::absolute(path);
    let resource = resources
        .iter()
        .find(|resource| {
            resource
                .path
                .as_ref()
                .is_some_and(|candidate| artifacts::absolute(candidate) == absolute_path)
        })
        .with_context(|| {
            format!(
                "no matching schema-1 zori-owned cache inventory for {}",
                path.display()
            )
        })?;
    anyhow::ensure!(
        resource.protections.is_empty(),
        "cache inventory protections: {}",
        resource.protections.join(", ")
    );
    Ok(())
}

fn apply_cache(path: &Path, options: &GcOptions) -> Result<()> {
    if !path_present(path) {
        return Ok(());
    }
    let run_path = path
        .ancestors()
        .find(|ancestor| ancestor.file_name() == Some(OsStr::new("zori-owned")))
        .and_then(|owned| owned.parent().map(Path::to_path_buf))
        .context("cache path is not below zori-owned")?;
    let _guard = hold_run_lock_for_delete(&run_path)?;
    ensure_run_terminal_inactive_owned(&run_path, options)?;
    revalidate_cache_contract(path, &run_path)?;
    validate_no_symlink_components(&run_path, path)
        .map_err(|problem| anyhow::anyhow!("cache revalidation failed: {problem}"))?;
    ensure_tree_quiescent(path, options.min_age_secs, "cache")?;
    remove_existing_dir(path)
}

fn revalidate_worktree_binding(repo: &Path, path: &Path, run_path: &Path) -> Result<()> {
    let run_id = run_path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut warnings = Vec::new();
    let mut _discovery_protections = Vec::new();
    let worktrees = discover_worktrees(
        run_path,
        &run_id,
        None,
        now_secs(),
        &mut warnings,
        &mut _discovery_protections,
    );
    // As with caches, unrelated provenance corruption protects the composite
    // run but does not make an exactly revalidated sibling worktree unsafe.
    let absolute_path = artifacts::absolute(path);
    let absolute_repo = artifacts::absolute(repo);
    let resource = worktrees
        .iter()
        .find(|resource| {
            resource
                .path
                .as_ref()
                .is_some_and(|candidate| artifacts::absolute(candidate) == absolute_path)
                && resource
                    .repo
                    .as_ref()
                    .is_some_and(|candidate| artifacts::absolute(candidate) == absolute_repo)
        })
        .with_context(|| {
            format!(
                "no matching zori worktree provenance for {}",
                path.display()
            )
        })?;
    anyhow::ensure!(
        resource.protections.is_empty(),
        "worktree binding protections: {}",
        resource.protections.join(", ")
    );
    Ok(())
}

fn apply_worktree_unlocked(
    repo: &Path,
    path: &Path,
    run_path: &Path,
    options: &GcOptions,
) -> Result<()> {
    validate_repo_path(repo)?;
    revalidate_worktree_binding(repo, path, run_path)?;
    if path_present(path) {
        validate_no_symlink_components(run_path, path)
            .map_err(|problem| anyhow::anyhow!("worktree revalidation failed: {problem}"))?;
        ensure_tree_quiescent(path, options.min_age_secs, "worktree")?;
    }
    let absolute_path = artifacts::absolute(path);
    let registered = git_worktree_entries(repo)?
        .iter()
        .any(|entry| entry.path == absolute_path);
    if !registered {
        // A partially/manual-pruned checkout is no longer known to `git
        // worktree remove`, but revalidate_worktree_binding has just proven
        // that it is still the same zori checkout/branch inside this run. In
        // that case directory removal is the only remaining unregistration
        // work and is valid rather than a dry-run/apply mismatch.
        return remove_existing_dir(path);
    }
    let output = git_output(
        repo,
        &[
            OsStr::new("worktree"),
            OsStr::new("remove"),
            OsStr::new("--force"),
            path.as_os_str(),
        ],
    )?;
    if output.status.success() {
        return Ok(());
    }
    // The checkout may already have been removed after the dry-run. That is
    // success for idempotent GC only when it is genuinely absent now.
    if !path_present(path) {
        return Ok(());
    }
    Err(anyhow::anyhow!(
        "git worktree remove failed: {}",
        String::from_utf8_lossy(&output.stderr).trim()
    ))
}

fn apply_worktree(repo: &Path, path: &Path, run_path: &Path, options: &GcOptions) -> Result<()> {
    let _guard = hold_run_lock_for_delete(run_path)?;
    ensure_run_terminal_inactive_owned(run_path, options)?;
    apply_worktree_unlocked(repo, path, run_path, options)
}

fn apply_branch_unlocked(repo: &Path, branch: &str, options: &GcOptions) -> Result<()> {
    validate_repo_path(repo)?;
    anyhow::ensure!(
        branch.starts_with("zori/") && branch.split('/').count() >= 3,
        "refusing branch outside zori namespace: {branch}"
    );
    let reference = format!("refs/heads/{branch}");
    let exists = git_output(
        repo,
        &[
            OsStr::new("show-ref"),
            OsStr::new("--verify"),
            OsStr::new("--quiet"),
            OsStr::new(&reference),
        ],
    )?
    .status
    .success();
    if !exists {
        return Ok(());
    }
    let Some(newest) = branch_reference_newest(repo, branch) else {
        anyhow::bail!("branch {branch} has no trustworthy age evidence");
    };
    let now = now_secs();
    anyhow::ensure!(newest <= now, "branch {branch} has a future timestamp");
    anyhow::ensure!(
        now.saturating_sub(newest) >= options.min_age_secs,
        "branch {branch} changed more recently than the retention horizon"
    );
    if let Some(checked_out) = branch_checkout_path(repo, branch)? {
        anyhow::bail!(
            "branch {branch} is still checked out at {}",
            checked_out.display()
        );
    }
    let output = git_output(
        repo,
        &[OsStr::new("branch"), OsStr::new("-D"), OsStr::new(branch)],
    )?;
    if output.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
    if stderr.contains("not found") || stderr.contains("no such branch") {
        return Ok(());
    }
    Err(anyhow::anyhow!("git branch -D failed: {stderr}"))
}

fn apply_branch(repo: &Path, branch: &str, run_path: &Path, options: &GcOptions) -> Result<()> {
    let _guard = hold_run_lock_for_delete(run_path)?;
    ensure_run_terminal_inactive_owned(run_path, options)?;
    apply_branch_unlocked(repo, branch, options)
}

fn apply_run(
    path: &Path,
    worktrees: &[WorktreeExec],
    branches: &[BranchExec],
    options: &GcOptions,
) -> Result<()> {
    let _ownership = hold_run_lock_for_delete(path)?;
    ensure_run_still_retirable_owned(path, options)?;
    for worktree in worktrees {
        apply_worktree_unlocked(&worktree.repo, &worktree.path, path, options)
            .with_context(|| format!("removing zori worktree {}", worktree.path.display()))?;
    }
    for branch in branches {
        apply_branch_unlocked(&branch.repo, &branch.branch, options)
            .with_context(|| format!("deleting zori branch {}", branch.branch))?;
    }
    let meta = std::fs::symlink_metadata(path)
        .with_context(|| format!("reading run dir {}", path.display()))?;
    anyhow::ensure!(
        meta.is_dir() && !meta.file_type().is_symlink(),
        "run path is not a real directory"
    );
    remove_existing_dir(path)
}

fn ensure_run_terminal_inactive_with_probe(
    run_path: &Path,
    options: &GcOptions,
    probe_lock: bool,
) -> Result<()> {
    let meta = std::fs::symlink_metadata(run_path)
        .with_context(|| format!("reading run dir {}", run_path.display()))?;
    anyhow::ensure!(
        meta.is_dir() && !meta.file_type().is_symlink(),
        "run path is not a real directory"
    );
    let run_id = run_path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let now = now_secs();
    let metadata = inspect_run_metadata(run_path, &run_id, options, now, None, probe_lock);
    anyhow::ensure!(metadata.terminal, "run no longer has terminal evidence");
    anyhow::ensure!(
        metadata.protections.is_empty(),
        "run revalidation protections: {}",
        metadata.protections.join(", ")
    );
    Ok(())
}

fn ensure_run_terminal_inactive(run_path: &Path, options: &GcOptions) -> Result<()> {
    ensure_run_terminal_inactive_with_probe(run_path, options, true)
}

/// Metadata validation after this GC process has acquired the ownership lock.
/// The lock must not be probed here: from this process's point of view it is
/// correctly held, and probing it would manufacture a false protection. Once
/// acquired, no legitimate zori owner can rewrite state concurrently.
fn ensure_run_terminal_inactive_owned(run_path: &Path, options: &GcOptions) -> Result<()> {
    ensure_run_terminal_inactive_with_probe(run_path, options, false)
}

/// Full composite revalidation after acquiring the run ownership lock. Doing
/// the scan before lock acquisition would leave a stale-evidence window; doing
/// it here keeps the expensive scan ordered inside the ownership boundary.
fn ensure_run_still_retirable_owned(run_path: &Path, options: &GcOptions) -> Result<()> {
    let mut warnings = Vec::new();
    let inspection = inspect_run(run_path, options, now_secs(), &mut warnings, false);
    anyhow::ensure!(
        inspection.inventory.terminal,
        "run no longer has terminal evidence"
    );
    let protections =
        composite_run_protections(&inspection.inventory, options.min_age_secs, now_secs());
    anyhow::ensure!(
        protections.is_empty(),
        "run revalidation protections: {}",
        protections.join(", ")
    );
    Ok(())
}

fn validate_repo_path(repo: &Path) -> Result<()> {
    anyhow::ensure!(repo.is_dir(), "repository {} is missing", repo.display());
    Ok(())
}

fn branch_checkout_path(repo: &Path, branch: &str) -> Result<Option<PathBuf>> {
    Ok(git_worktree_entries(repo)?
        .into_iter()
        .find(|entry| entry.branch.as_deref() == Some(branch))
        .map(|entry| entry.path))
}

fn remove_existing_dir(path: &Path) -> Result<()> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => {
            anyhow::bail!("refusing to remove symlink {}", path.display())
        }
        Ok(meta) if meta.is_dir() => {
            std::fs::remove_dir_all(path).with_context(|| format!("removing {}", path.display()))
        }
        Ok(_) => anyhow::bail!("{} is not a directory", path.display()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error).with_context(|| format!("inspecting {}", path.display())),
    }
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

pub fn format_bytes(bytes: u64) -> String {
    const UNITS: &[&str] = &["B", "KiB", "MiB", "GiB", "TiB"];
    let mut value = bytes as f64;
    let mut unit = 0usize;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

fn print_contained_resources(report: &GcReport, action: &GcAction) {
    let Some(run) = report.runs.iter().find(|run| run.run_id == action.run_id) else {
        return;
    };
    for worktree in &run.worktrees {
        println!(
            "      worktree {} — {}{}",
            worktree
                .path
                .as_deref()
                .map(|p| p.display().to_string())
                .unwrap_or_default(),
            worktree
                .bytes
                .map(format_bytes)
                .unwrap_or_else(|| "bytes unknown".into()),
            worktree
                .repo
                .as_deref()
                .map(|repo| format!("; repo {}", repo.display()))
                .unwrap_or_default()
        );
    }
    for branch in &run.branches {
        println!(
            "      branch {} in {}",
            branch.branch.as_deref().unwrap_or("unknown"),
            branch
                .repo
                .as_deref()
                .map(|p| p.display().to_string())
                .unwrap_or_default()
        );
    }
    for cache in &run.caches {
        println!(
            "      {} {} — {}",
            cache.kind,
            cache
                .path
                .as_deref()
                .map(|p| p.display().to_string())
                .unwrap_or_default(),
            cache
                .bytes
                .map(format_bytes)
                .unwrap_or_else(|| "bytes unknown".into())
        );
    }
}

pub fn print_human(report: &GcReport) {
    println!(
        "zori gc {} under {} (minimum age {}s)",
        report.mode,
        report.runs_root.display(),
        report.min_age_secs
    );
    match report.control.state.as_str() {
        "live" => println!(
            "control: live pid {} at {} (run locks revalidated before deletion)",
            report.control.pid.unwrap_or_default(),
            report
                .control
                .endpoint
                .as_deref()
                .unwrap_or("unknown endpoint")
        ),
        state => println!(
            "control: {state}{}",
            report
                .control
                .detail
                .as_deref()
                .map(|detail| format!(" — {detail}"))
                .unwrap_or_default()
        ),
    }
    println!(
        "{}: {} in {} action(s); {} protected action(s); {} run(s), {} ignored non-zori entr{}",
        if report.mode == "apply" {
            "deleted"
        } else {
            "reclaimable estimate"
        },
        format_bytes(if report.mode == "apply" {
            report.totals.deleted_bytes
        } else {
            report.totals.candidate_bytes
        }),
        if report.mode == "apply" {
            report.totals.deleted
        } else {
            report.totals.candidates
        },
        report.totals.protected,
        report.totals.runs,
        report.totals.ignored_entries,
        if report.totals.ignored_entries == 1 {
            "y"
        } else {
            "ies"
        }
    );

    let candidates: Vec<&GcAction> = report
        .actions
        .iter()
        .filter(|action| matches!(action.status.as_str(), "candidate" | "deleted"))
        .collect();
    if !candidates.is_empty() {
        println!(
            "\n{}:",
            if report.mode == "apply" {
                "deleted"
            } else {
                "candidates"
            }
        );
        for action in candidates {
            println!(
                "  [{}] {} — {} — {}",
                action.kind,
                action.id,
                action
                    .bytes
                    .map(format_bytes)
                    .unwrap_or_else(|| "bytes not attributable".into()),
                action.reason
            );
            if let Some(path) = &action.path {
                println!("    path: {}", path.display());
            }
            if let (Some(repo), Some(branch)) = (&action.repo, &action.branch) {
                println!("    ref: {} in {}", branch, repo.display());
            }
            if !action.resources.is_empty() {
                println!(
                    "    includes {} inventoried zori resource(s):",
                    action.resources.len()
                );
                print_contained_resources(report, action);
            }
            if let Some(error) = &action.error {
                println!("    error: {error}");
            }
        }
    }

    let protected: Vec<&GcAction> = report
        .actions
        .iter()
        .filter(|action| action.status == "protected" || action.status == "failed")
        .collect();
    if !protected.is_empty() {
        println!("\nprotected/not applied:");
        for action in protected {
            println!(
                "  [{}] {} — {}{}",
                action.kind,
                action.id,
                action.protections.join(", "),
                action
                    .error
                    .as_deref()
                    .map(|error| format!(" — {error}"))
                    .unwrap_or_default()
            );
        }
    }
    if !report.warnings.is_empty() {
        println!("\nwarnings:");
        for warning in &report.warnings {
            println!("  {}: {}", warning.path.display(), warning.message);
        }
    }
    if report.mode == "dry-run" {
        println!("\nnothing was deleted. Re-run the same reviewed command with --apply --yes to delete these candidates");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixture {
        root: PathBuf,
    }

    impl Fixture {
        fn new(name: &str) -> Self {
            let root = std::env::temp_dir().join(format!(
                "zori-gc-test-{name}-{}-{}",
                std::process::id(),
                now_secs()
            ));
            let _ = std::fs::remove_dir_all(&root);
            std::fs::create_dir_all(&root).unwrap();
            Self { root }
        }

        fn runs(&self) -> PathBuf {
            self.root.join("runs")
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    fn options(root: &Path) -> GcOptions {
        GcOptions {
            runs_root: root.to_path_buf(),
            min_age_secs: 60,
            kinds: GcKind::all(),
            run_ids: Vec::new(),
            now: Some(now_secs() + 120),
        }
    }

    fn write_state(run: &Path, run_id: &str, status: &str, node_status: &str, ts: u64) {
        std::fs::create_dir_all(run).unwrap();
        std::fs::write(
            run.join("state.json"),
            format!(
                r#"{{"run_id":"{run_id}","flow_name":"x","flow_path":"flow.yml","out_dir":null,"status":"{status}","levels":[],"nodes":{{"a":{{"status":"{node_status}","started_at":{ts},"finished_at":{ts}}}}},"created_at":{ts},"updated_at":{ts},"activity_at":{ts}}}"#
            ),
        )
        .unwrap();
    }

    fn make_old(path: &Path, ts: u64) {
        let meta = std::fs::symlink_metadata(path).unwrap();
        if meta.is_dir() {
            for entry in std::fs::read_dir(path).unwrap() {
                make_old(&entry.unwrap().path(), ts);
            }
        }
        let time = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(ts);
        let file = std::fs::File::open(path).unwrap();
        file.set_modified(time).unwrap();
    }

    fn write_inventory(run: &Path, run_id: &str, task: &str, attempt: &str) {
        let task_component = artifacts::sanitize_component(task);
        let attempt_component = artifacts::sanitize_component(attempt);
        let dir = run.join("zori-owned/inventory").join(&task_component);
        std::fs::create_dir_all(&dir).unwrap();
        let tmp = format!("zori-owned/tmp/{task_component}/{attempt_component}");
        let build = format!("zori-owned/build/{task_component}");
        let cargo = format!("{build}/cargo-target");
        std::fs::create_dir_all(run.join(&tmp)).unwrap();
        std::fs::create_dir_all(run.join(&cargo)).unwrap();
        std::fs::write(run.join(&tmp).join("temp.bin"), vec![0; 32]).unwrap();
        std::fs::write(run.join(&cargo).join("build.bin"), vec![0; 64]).unwrap();
        let json = format!(
            r#"{{"schema":1,"run_id":"{run_id}","task_id":"{task}","attempt":"{attempt}","created_at":1,"ownership":"zori","disposable":true,"user_source_allowed":false,"paths":{{"owned":"zori-owned","tmp":"{tmp}","build":"{build}","cargo_target":"{cargo}"}},"absolute_paths_at_creation":{{"owned":"","tmp":"","build":"","cargo_target":""}},"retention":{{"tmp":{{"scope":"attempt","reusable_across_attempts":false,"safe_to_remove_after":"attempt-terminal"}},"build":{{"scope":"task","reusable_across_attempts":true,"safe_to_remove_after":"task-inactive"}},"cargo_target":{{"scope":"task","reusable_across_attempts":true,"safe_to_remove_after":"task-inactive"}}}},"env_defaults":["TMPDIR"]}}"#
        );
        std::fs::write(dir.join(format!("{attempt_component}.json")), json).unwrap();
        make_old(run, 100);
    }

    #[test]
    fn dry_run_reports_terminal_run_and_does_not_delete() {
        let fixture = Fixture::new("dry-run");
        let run_id = "old-run-100000";
        let run = fixture.runs().join(run_id);
        write_state(&run, run_id, "completed", "done", 100);
        write_inventory(&run, run_id, "task", "r0");
        let report = collect(&options(&fixture.runs())).unwrap();
        assert_eq!(report.mode, "dry-run");
        assert_eq!(report.totals.runs, 1);
        assert!(report
            .actions
            .iter()
            .any(|action| { action.kind == "run-dir" && action.status == "candidate" }));
        assert!(run.exists());
        assert!(report
            .runs
            .iter()
            .flat_map(|run| run.caches.iter())
            .any(|cache| cache.kind == "task-build"));
        assert_eq!(report.runs[0].bytes, Some(tree_stats(&run).bytes));
    }

    #[test]
    fn failed_terminal_run_is_eligible_when_old_and_unlocked() {
        let fixture = Fixture::new("failed-terminal");
        let run_id = "failed-run-100000";
        let run = fixture.runs().join(run_id);
        write_state(&run, run_id, "failed", "failed", 100);
        let report = collect(&options(&fixture.runs())).unwrap();
        assert_eq!(
            report
                .actions
                .iter()
                .find(|action| action.kind == "run-dir")
                .unwrap()
                .status,
            "candidate"
        );
    }

    #[test]
    fn copied_or_touched_old_run_is_recent_despite_old_embedded_timestamps() {
        let fixture = Fixture::new("touched-old-run");
        let run_id = "touched-run-100000";
        let run = fixture.runs().join(run_id);
        write_state(&run, run_id, "completed", "done", 100);
        // Deliberately do not backdate the copied tree. Even though every
        // embedded semantic timestamp claims the run ended at t=100, the
        // object's filesystem activity is now and must reset the age horizon.
        let mut opts = options(&fixture.runs());
        opts.now = Some(now_secs());
        let report = collect(&opts).unwrap();
        let action = report
            .actions
            .iter()
            .find(|action| action.kind == "run-dir")
            .unwrap();
        assert_eq!(action.status, "protected");
        assert!(
            action
                .protections
                .iter()
                .any(|protection| protection.starts_with("recent-activity:")),
            "protections: {:?}",
            action.protections
        );
    }

    #[test]
    fn unknown_requested_run_is_a_visible_warning_not_silent_empty_success() {
        let fixture = Fixture::new("unknown-filter");
        std::fs::create_dir_all(fixture.runs()).unwrap();
        let mut opts = options(&fixture.runs());
        opts.run_ids = vec!["does-not-exist".into()];
        let report = collect(&opts).unwrap();
        assert_eq!(report.totals.runs, 0);
        assert!(report
            .warnings
            .iter()
            .any(|warning| warning.message.contains("requested run id was not found")));
    }

    #[test]
    fn running_state_and_open_attempt_are_protected() {
        let fixture = Fixture::new("active");
        let run_id = "active-run-100000";
        let run = fixture.runs().join(run_id);
        write_state(&run, run_id, "running", "running", 100);
        let report = collect(&options(&fixture.runs())).unwrap();
        let action = report
            .actions
            .iter()
            .find(|action| action.kind == "run-dir")
            .unwrap();
        assert_eq!(action.status, "protected");
        assert!(action
            .protections
            .iter()
            .any(|protection| protection.contains("run-status-running")));
    }

    #[test]
    fn held_kernel_lock_is_protected_and_released_lock_is_free() {
        let fixture = Fixture::new("lock");
        let run_id = "locked-run-100000";
        let run = fixture.runs().join(run_id);
        write_state(&run, run_id, "completed", "done", 100);
        let guard = artifacts::lock_run_directory(&run).unwrap();
        let report = collect(&options(&fixture.runs())).unwrap();
        assert!(report.runs[0].lock != "free");
        assert_eq!(
            report
                .actions
                .iter()
                .find(|a| a.kind == "run-dir")
                .unwrap()
                .status,
            "protected"
        );
        drop(guard);
        let report = collect(&options(&fixture.runs())).unwrap();
        assert_eq!(report.runs[0].lock, "free");
    }

    #[test]
    fn stale_control_file_is_reported_not_active() {
        let fixture = Fixture::new("control");
        std::fs::create_dir_all(fixture.runs()).unwrap();
        std::fs::write(
            fixture.runs().join(".zori-control.json"),
            r#"{"endpoint":"http://127.0.0.1:1","pid":0,"runs_root":"x","auth_enabled":false,"started_at":1}"#,
        )
        .unwrap();
        let report = collect(&options(&fixture.runs())).unwrap();
        assert_eq!(report.control.state, "stale");
    }

    #[test]
    fn live_control_file_is_reported_without_replacing_run_locks() {
        let fixture = Fixture::new("live-control");
        std::fs::create_dir_all(fixture.runs()).unwrap();
        std::fs::write(
            fixture.runs().join(".zori-control.json"),
            format!(
                r#"{{"endpoint":"http://127.0.0.1:1","pid":{},"runs_root":"{}","auth_enabled":false,"started_at":1}}"#,
                std::process::id(),
                fixture.runs().display()
            ),
        )
        .unwrap();
        let report = collect(&options(&fixture.runs())).unwrap();
        assert_eq!(report.control.state, "live");
        assert!(report
            .control
            .detail
            .as_deref()
            .is_some_and(|detail| detail.contains("per-run kernel locks")));
    }

    #[test]
    fn malformed_inventory_never_authorises_cache_delete() {
        let fixture = Fixture::new("bad-inventory");
        let run_id = "bad-inv-100000";
        let run = fixture.runs().join(run_id);
        write_state(&run, run_id, "completed", "done", 100);
        let dir = run.join("zori-owned/inventory/task");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("r0.json"), b"{}").unwrap();
        let report = collect(&options(&fixture.runs())).unwrap();
        assert!(report
            .warnings
            .iter()
            .any(|warning| warning.message.contains("env inventory rejected")
                || warning.message.contains("invalid env inventory")));
        assert!(!report
            .actions
            .iter()
            .any(|action| action.kind == "cache" && action.status == "candidate"));
        let run_action = report
            .actions
            .iter()
            .find(|action| action.kind == "run-dir")
            .unwrap();
        assert_eq!(run_action.status, "protected");
        assert!(run_action
            .protections
            .iter()
            .any(|protection| protection.contains("inventory-record")));
    }

    fn git(repo: &Path, args: &[&str]) {
        let output = Command::new("git")
            .arg("-C")
            .arg(repo)
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    fn git_fixture(root: &Path, run_id: &str) -> (PathBuf, PathBuf) {
        let repo = root.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q"]);
        git(&repo, &["config", "user.email", "zori@example.test"]);
        git(&repo, &["config", "user.name", "Zori Test"]);
        std::fs::write(repo.join("file.txt"), "base").unwrap();
        git(&repo, &["add", "file.txt"]);
        let output = Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(["commit", "-qm", "base"])
            .env("GIT_AUTHOR_DATE", "@100 +0000")
            .env("GIT_COMMITTER_DATE", "@100 +0000")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git commit: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let wt = root.join("runs").join(run_id).join("worktrees/task");
        std::fs::create_dir_all(wt.parent().unwrap()).unwrap();
        git(
            &repo,
            &[
                "worktree",
                "add",
                "-q",
                "-B",
                &format!("zori/{run_id}/task"),
                wt.to_str().unwrap(),
                "HEAD",
            ],
        );
        git(&repo, &["branch", "user-keep"]);
        make_old(&wt, 100);
        make_old(&repo.join(".git"), 100);
        (repo, wt)
    }

    #[test]
    fn branch_and_worktree_matching_stays_inside_zori_namespace() {
        let fixture = Fixture::new("git-match");
        let run_id = "git-run-100000";
        let run = fixture.runs().join(run_id);
        write_state(&run, run_id, "completed", "done", 100);
        let (repo, wt) = git_fixture(&fixture.root, run_id);
        let task_dir = run.join("tasks/task");
        std::fs::create_dir_all(&task_dir).unwrap();
        std::fs::write(
            task_dir.join("worktree.json"),
            format!(
                r#"{{"mode":"worktree","repo_root":"{}","base_commit":"x","branch":"zori/{run_id}/task","path":"{}","fallback":null}}"#,
                repo.display(),
                wt.display()
            ),
        )
        .unwrap();
        let report = collect(&options(&fixture.runs())).unwrap();
        assert!(report.runs[0]
            .branches
            .iter()
            .any(|branch| branch.branch.as_deref() == Some(&format!("zori/{run_id}/task"))));
        assert!(!report.runs[0]
            .branches
            .iter()
            .any(|branch| branch.branch.as_deref() == Some("user-keep")));
        let action = report
            .actions
            .iter()
            .find(|action| action.kind == "run-dir")
            .unwrap();
        assert_eq!(action.status, "candidate");
    }

    #[test]
    fn regular_worktrees_readme_is_not_inventoried_as_a_worktree() {
        let fixture = Fixture::new("readme-worktree");
        let run_id = "readme-run-100000";
        let run = fixture.runs().join(run_id);
        write_state(&run, run_id, "completed", "done", 100);
        let (repo, wt) = git_fixture(&fixture.root, run_id);
        // Zori writes this cleanup note into every real worktree run
        // (src/runner/worktree.rs). It is documentation, not a checkout.
        std::fs::write(
            wt.parent().unwrap().join("README.md"),
            "retained zori worktrees\n",
        )
        .unwrap();
        make_old(wt.parent().unwrap(), 100);
        let task_dir = run.join("tasks/task");
        std::fs::create_dir_all(&task_dir).unwrap();
        std::fs::write(
            task_dir.join("worktree.json"),
            format!(
                r#"{{"mode":"worktree","repo_root":"{}","base_commit":"x","branch":"zori/{run_id}/task","path":"{}","fallback":null}}"#,
                repo.display(),
                wt.display()
            ),
        )
        .unwrap();
        let report = collect(&options(&fixture.runs())).unwrap();
        assert!(
            !report.runs[0]
                .worktrees
                .iter()
                .any(|worktree| worktree.task_id.as_deref() == Some("README.md")),
            "README.md must not be a phantom worktree: {:?}",
            report.runs[0].worktrees
        );
        assert!(
            !report.runs[0].branches.iter().any(|branch| branch
                .branch
                .as_deref()
                .is_some_and(|b| b.contains("README"))),
            "README.md must not spawn a phantom branch: {:?}",
            report.runs[0].branches
        );
        let action = report
            .actions
            .iter()
            .find(|action| action.kind == "run-dir")
            .unwrap();
        assert_eq!(
            action.status, "candidate",
            "protections: {:?}",
            action.protections
        );
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_worktrees_readme_fails_closed() {
        let fixture = Fixture::new("readme-symlink");
        let run_id = "readme-link-run-100000";
        let run = fixture.runs().join(run_id);
        write_state(&run, run_id, "completed", "done", 100);
        let (repo, wt) = git_fixture(&fixture.root, run_id);
        let task_dir = run.join("tasks/task");
        std::fs::create_dir_all(&task_dir).unwrap();
        std::fs::write(
            task_dir.join("worktree.json"),
            format!(
                r#"{{"mode":"worktree","repo_root":"{}","base_commit":"x","branch":"zori/{run_id}/task","path":"{}","fallback":null}}"#,
                repo.display(),
                wt.display()
            ),
        )
        .unwrap();
        make_old(&run, 100);
        std::os::unix::fs::symlink(
            fixture.root.join("elsewhere"),
            wt.parent().unwrap().join("README.md"),
        )
        .unwrap();

        let report = collect(&options(&fixture.runs())).unwrap();
        let action = report
            .actions
            .iter()
            .find(|action| action.kind == "run-dir")
            .unwrap();
        assert_eq!(action.status, "protected");
        assert!(
            action
                .protections
                .iter()
                .any(|protection| protection.contains("worktree-entry-symlinked")),
            "protections: {:?}",
            action.protections
        );
    }

    #[test]
    fn apply_requires_candidate_and_removes_run() {
        let fixture = Fixture::new("apply");
        let run_id = "apply-run-100000";
        let run = fixture.runs().join(run_id);
        write_state(&run, run_id, "completed", "done", 100);
        write_inventory(&run, run_id, "task", "r0");
        let mut report = collect(&options(&fixture.runs())).unwrap();
        assert!(report.candidates() > 0);
        apply(&mut report);
        assert!(!run.exists());
        assert!(report
            .actions
            .iter()
            .any(|action| action.kind == "run-dir" && action.status == "deleted"));
    }

    #[test]
    fn missing_runs_root_is_an_error() {
        let fixture = Fixture::new("missing");
        let error = collect(&options(&fixture.root.join("absent"))).unwrap_err();
        assert!(format!("{error:#}").contains("does not exist"));
    }

    #[test]
    fn cache_only_apply_removes_tmp_and_build_but_keeps_run_inventory() {
        let fixture = Fixture::new("cache-apply");
        let run_id = "cache-run-100000";
        let run = fixture.runs().join(run_id);
        write_state(&run, run_id, "completed", "done", 100);
        write_inventory(&run, run_id, "task", "r0");
        let mut opts = options(&fixture.runs());
        opts.kinds = [GcKind::Cache].into_iter().collect();
        let mut report = collect(&opts).unwrap();
        assert_eq!(
            report
                .actions
                .iter()
                .filter(|action| action.status == "candidate")
                .count(),
            2
        );
        apply(&mut report);
        assert!(!run.join("zori-owned/tmp/task/r0").exists());
        assert!(!run.join("zori-owned/build/task").exists());
        assert!(run.join("zori-owned/inventory/task/r0.json").exists());
        assert!(run.join("state.json").exists());
        assert!(report
            .actions
            .iter()
            .all(|action| action.status == "deleted"));
    }

    #[test]
    fn missing_inventory_target_is_visible_but_not_a_candidate() {
        let fixture = Fixture::new("missing-target");
        let run_id = "missing-target-100000";
        let run = fixture.runs().join(run_id);
        write_state(&run, run_id, "completed", "done", 100);
        write_inventory(&run, run_id, "task", "r0");
        std::fs::remove_dir_all(run.join("zori-owned/tmp/task/r0")).unwrap();
        let mut opts = options(&fixture.runs());
        opts.kinds = [GcKind::Cache].into_iter().collect();
        let report = collect(&opts).unwrap();
        let tmp = report
            .actions
            .iter()
            .find(|action| action.id.contains("attempt-tmp"))
            .unwrap();
        assert_eq!(tmp.status, "protected");
        assert!(tmp.protections.iter().any(|p| p == "already-absent"));
    }

    #[test]
    fn composite_apply_removes_only_zori_worktree_and_branch() {
        let fixture = Fixture::new("git-apply");
        let run_id = "git-apply-100000";
        let run = fixture.runs().join(run_id);
        write_state(&run, run_id, "completed", "done", 100);
        let (repo, wt) = git_fixture(&fixture.root, run_id);
        let task_dir = run.join("tasks/task");
        std::fs::create_dir_all(&task_dir).unwrap();
        std::fs::write(
            task_dir.join("worktree.json"),
            format!(
                r#"{{"mode":"worktree","repo_root":"{}","base_commit":"x","branch":"zori/{run_id}/task","path":"{}","fallback":null}}"#,
                repo.display(),
                wt.display()
            ),
        )
        .unwrap();
        make_old(&run, 100);
        let mut report = collect(&options(&fixture.runs())).unwrap();
        let action = report
            .actions
            .iter()
            .find(|action| action.kind == "run-dir")
            .unwrap();
        assert_eq!(
            action.status, "candidate",
            "protections: {:?}",
            action.protections
        );
        apply(&mut report);
        assert!(!run.exists());
        assert!(!wt.exists());
        let branches = Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(["branch", "--format=%(refname:short)"])
            .output()
            .unwrap();
        let branches = String::from_utf8(branches.stdout).unwrap();
        assert!(branches.lines().any(|line| line.trim() == "user-keep"));
        assert!(!branches
            .lines()
            .any(|line| line.trim() == format!("zori/{run_id}/task")));
    }

    #[test]
    fn recently_created_branch_is_protected_even_when_its_commit_is_old() {
        let fixture = Fixture::new("recent-branch-ref");
        let run_id = "recent-branch-run-100000";
        let run = fixture.runs().join(run_id);
        write_state(&run, run_id, "completed", "done", 100);
        let (repo, wt) = git_fixture(&fixture.root, run_id);
        let task_dir = run.join("tasks/task");
        std::fs::create_dir_all(&task_dir).unwrap();
        std::fs::write(
            task_dir.join("worktree.json"),
            format!(
                r#"{{"mode":"worktree","repo_root":"{}","base_commit":"x","branch":"zori/{run_id}/task","path":"{}","fallback":null}}"#,
                repo.display(),
                wt.display()
            ),
        )
        .unwrap();
        // `git_fixture` deliberately creates an ancient commit and backdates
        // old refs. Move only the branch-specific reflog mtime back to now:
        // ref creation/update time, not commit time, must drive recency.
        let reflog = repo
            .join(".git/logs/refs/heads")
            .join(format!("zori/{run_id}/task"));
        std::fs::File::open(&reflog)
            .unwrap()
            .set_modified(std::time::SystemTime::now())
            .unwrap();
        make_old(&run, 100);

        let mut opts = options(&fixture.runs());
        opts.now = Some(now_secs());
        let report = collect(&opts).unwrap();
        let action = report
            .actions
            .iter()
            .find(|action| action.kind == "run-dir")
            .unwrap();
        assert_eq!(action.status, "protected");
        assert!(
            action
                .protections
                .iter()
                .any(|protection| protection.contains("recent-branch-reference")),
            "protections: {:?}",
            action.protections
        );
    }

    #[test]
    fn branch_enumeration_failure_protects_instead_of_silent_partial_cleanup() {
        let fixture = Fixture::new("git-scan-error");
        let run_id = "git-scan-error-100000";
        let run = fixture.runs().join(run_id);
        write_state(&run, run_id, "completed", "done", 100);
        let repo = fixture.root.join("not-a-repo");
        std::fs::create_dir_all(&repo).unwrap();
        let wt = run.join("worktrees/task");
        std::fs::create_dir_all(&wt).unwrap();
        let task_dir = run.join("tasks/task");
        std::fs::create_dir_all(&task_dir).unwrap();
        std::fs::write(
            task_dir.join("worktree.json"),
            format!(
                r#"{{"mode":"worktree","repo_root":"{}","base_commit":"x","branch":"zori/{run_id}/task","path":"{}","fallback":null}}"#,
                repo.display(),
                wt.display()
            ),
        )
        .unwrap();
        let report = collect(&options(&fixture.runs())).unwrap();
        assert!(report.runs[0].branches.iter().any(|branch| branch
            .protections
            .iter()
            .any(|protection| { protection == "branch-enumeration-failed" })));
        assert_eq!(
            report
                .actions
                .iter()
                .find(|action| action.kind == "run-dir")
                .unwrap()
                .status,
            "protected"
        );
    }

    #[test]
    fn mismatched_worktree_provenance_protects_composite_delete() {
        let fixture = Fixture::new("git-mismatch");
        let run_id = "git-mismatch-100000";
        let run = fixture.runs().join(run_id);
        write_state(&run, run_id, "completed", "done", 100);
        let (repo, wt) = git_fixture(&fixture.root, run_id);
        let task_dir = run.join("tasks/task");
        std::fs::create_dir_all(&task_dir).unwrap();
        std::fs::write(
            task_dir.join("worktree.json"),
            format!(
                r#"{{"mode":"worktree","repo_root":"{}","base_commit":"x","branch":"zori/other-run/task","path":"{}","fallback":null}}"#,
                repo.display(),
                wt.display()
            ),
        )
        .unwrap();
        let report = collect(&options(&fixture.runs())).unwrap();
        let action = report
            .actions
            .iter()
            .find(|action| action.kind == "run-dir")
            .unwrap();
        assert_eq!(action.status, "protected");
        assert!(action
            .protections
            .iter()
            .any(|protection| protection.contains("branch-provenance-mismatch")));
    }

    #[cfg(unix)]
    #[test]
    fn unreadable_run_content_protects_instead_of_erroring_out() {
        use std::os::unix::fs::PermissionsExt;
        if unsafe { libc::geteuid() } == 0 {
            // Root can still read through the mode bits this test relies on.
            return;
        }
        let fixture = Fixture::new("permission");
        let run_id = "permission-run-100000";
        let run = fixture.runs().join(run_id);
        write_state(&run, run_id, "completed", "done", 100);
        let closed = run.join("closed");
        std::fs::create_dir_all(&closed).unwrap();
        std::fs::set_permissions(&closed, std::fs::Permissions::from_mode(0o000)).unwrap();
        let report = collect(&options(&fixture.runs())).unwrap();
        std::fs::set_permissions(&closed, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(
            report.runs[0].scan_errors > 0
                || report.runs[0]
                    .protections
                    .iter()
                    .any(|protection| protection.contains("scan-incomplete"))
        );
        assert_eq!(
            report
                .actions
                .iter()
                .find(|action| action.kind == "run-dir")
                .unwrap()
                .status,
            "protected"
        );
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_cache_component_is_never_followed_or_deleted() {
        let fixture = Fixture::new("symlink-cache");
        let run_id = "symlink-cache-100000";
        let run = fixture.runs().join(run_id);
        write_state(&run, run_id, "completed", "done", 100);
        write_inventory(&run, run_id, "task", "r0");
        let tmp = run.join("zori-owned/tmp/task/r0");
        std::fs::remove_dir_all(&tmp).unwrap();
        std::os::unix::fs::symlink(fixture.root.join("outside"), &tmp).unwrap();
        let mut opts = options(&fixture.runs());
        opts.kinds = [GcKind::Cache].into_iter().collect();
        let report = collect(&opts).unwrap();
        let tmp_action = report
            .actions
            .iter()
            .find(|action| action.id.contains("attempt-tmp"))
            .unwrap();
        assert_eq!(tmp_action.status, "protected");
        assert!(tmp_action
            .protections
            .iter()
            .any(|protection| protection.contains("symlink-component")));
    }

    #[test]
    fn non_directory_cache_target_is_not_pruned_from_run_activity_scan() {
        let fixture = Fixture::new("cache-file-boundary");
        let run_id = "cache-file-run-100000";
        let run = fixture.runs().join(run_id);
        write_state(&run, run_id, "completed", "done", 100);
        write_inventory(&run, run_id, "task", "r0");
        let tmp = run.join("zori-owned/tmp/task/r0");
        std::fs::remove_dir_all(&tmp).unwrap();
        std::fs::write(&tmp, "fresh in-place replacement").unwrap();

        let mut opts = options(&fixture.runs());
        opts.now = Some(now_secs());
        let report = collect(&opts).unwrap();
        assert!(
            report.runs[0].activity_at.unwrap_or(0) > 100,
            "fresh replacement file was pruned out of the parent scan: {:?}",
            report.runs[0]
        );
        let action = report
            .actions
            .iter()
            .find(|action| action.kind == "run-dir")
            .unwrap();
        assert_eq!(action.status, "protected");
        assert!(
            action
                .protections
                .iter()
                .any(|protection| protection.contains("not-a-directory")),
            "protections: {:?}",
            action.protections
        );
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_cache_target_also_protects_composite_run_delete() {
        let fixture = Fixture::new("cache-symlink-composite");
        let run_id = "cache-symlink-run-100000";
        let run = fixture.runs().join(run_id);
        write_state(&run, run_id, "completed", "done", 100);
        write_inventory(&run, run_id, "task", "r0");
        let tmp = run.join("zori-owned/tmp/task/r0");
        std::fs::remove_dir_all(&tmp).unwrap();
        std::os::unix::fs::symlink(fixture.root.join("outside"), &tmp).unwrap();

        let report = collect(&options(&fixture.runs())).unwrap();
        let action = report
            .actions
            .iter()
            .find(|action| action.kind == "run-dir")
            .unwrap();
        assert_eq!(action.status, "protected");
        assert!(
            action
                .protections
                .iter()
                .any(|protection| protection.contains("symlink-component")),
            "protections: {:?}",
            action.protections
        );
    }

    #[test]
    fn corrupt_worktree_provenance_fails_closed_for_whole_run_delete() {
        let fixture = Fixture::new("corrupt-provenance");
        let run_id = "corrupt-provenance-run-100000";
        let run = fixture.runs().join(run_id);
        write_state(&run, run_id, "completed", "done", 100);
        let task_dir = run.join("tasks/task");
        std::fs::create_dir_all(&task_dir).unwrap();
        std::fs::write(task_dir.join("worktree.json"), b"{not json").unwrap();
        make_old(&run, 100);

        let report = collect(&options(&fixture.runs())).unwrap();
        let action = report
            .actions
            .iter()
            .find(|action| action.kind == "run-dir")
            .unwrap();
        assert_eq!(action.status, "protected");
        assert!(
            action
                .protections
                .iter()
                .any(|protection| protection.contains("worktree-provenance-invalid")),
            "protections: {:?}",
            action.protections
        );
    }

    #[cfg(unix)]
    #[test]
    fn unreadable_worktree_provenance_fails_closed_for_whole_run_delete() {
        use std::os::unix::fs::PermissionsExt;
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let fixture = Fixture::new("unreadable-provenance");
        let run_id = "unreadable-provenance-run-100000";
        let run = fixture.runs().join(run_id);
        write_state(&run, run_id, "completed", "done", 100);
        let task_dir = run.join("tasks/task");
        std::fs::create_dir_all(&task_dir).unwrap();
        let provenance = task_dir.join("worktree.json");
        std::fs::write(&provenance, b"{}").unwrap();
        make_old(&run, 100);
        std::fs::set_permissions(&provenance, std::fs::Permissions::from_mode(0o000)).unwrap();

        let report = collect(&options(&fixture.runs())).unwrap();
        std::fs::set_permissions(&provenance, std::fs::Permissions::from_mode(0o644)).unwrap();
        let action = report
            .actions
            .iter()
            .find(|action| action.kind == "run-dir")
            .unwrap();
        assert_eq!(action.status, "protected");
        assert!(
            action
                .protections
                .iter()
                .any(|protection| protection.contains("worktree-provenance-unreadable")),
            "protections: {:?}",
            action.protections
        );
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_inventory_root_fails_closed_even_when_target_has_no_inventory() {
        let fixture = Fixture::new("symlink-inventory");
        let run_id = "symlink-inventory-run-100000";
        let run = fixture.runs().join(run_id);
        write_state(&run, run_id, "completed", "done", 100);
        let outside = fixture.root.join("outside-inventory");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::create_dir_all(run.join("zori-owned")).unwrap();
        std::os::unix::fs::symlink(&outside, run.join("zori-owned/inventory")).unwrap();
        make_old(&run, 100);

        let report = collect(&options(&fixture.runs())).unwrap();
        let action = report
            .actions
            .iter()
            .find(|action| action.kind == "run-dir")
            .unwrap();
        assert_eq!(action.status, "protected");
        assert!(
            action
                .protections
                .iter()
                .any(|protection| protection.contains("inventory-root-symlinked")),
            "protections: {:?}",
            action.protections
        );
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_retained_worktree_entry_fails_closed_for_whole_run_delete() {
        let fixture = Fixture::new("symlink-worktree-entry");
        let run_id = "symlink-worktree-run-100000";
        let run = fixture.runs().join(run_id);
        write_state(&run, run_id, "completed", "done", 100);
        let (repo, wt) = git_fixture(&fixture.root, run_id);
        let task_dir = run.join("tasks/task");
        std::fs::create_dir_all(&task_dir).unwrap();
        std::fs::write(
            task_dir.join("worktree.json"),
            format!(
                r#"{{"mode":"worktree","repo_root":"{}","base_commit":"x","branch":"zori/{run_id}/task","path":"{}","fallback":null}}"#,
                repo.display(),
                wt.display()
            ),
        )
        .unwrap();
        make_old(&run, 100);
        std::fs::remove_dir_all(&wt).unwrap();
        std::os::unix::fs::symlink(fixture.root.join("outside-checkout"), &wt).unwrap();

        let report = collect(&options(&fixture.runs())).unwrap();
        let action = report
            .actions
            .iter()
            .find(|action| action.kind == "run-dir")
            .unwrap();
        assert_eq!(action.status, "protected");
        assert!(
            action
                .protections
                .iter()
                .any(|protection| protection.contains("worktree-entry-symlinked")),
            "protections: {:?}",
            action.protections
        );
    }

    #[test]
    fn validated_unregistered_worktree_is_removed_instead_of_failing_apply() {
        let fixture = Fixture::new("unregistered-worktree");
        let run_id = "unregistered-worktree-run-100000";
        let run = fixture.runs().join(run_id);
        write_state(&run, run_id, "completed", "done", 100);
        let (repo, wt) = git_fixture(&fixture.root, run_id);
        let task_dir = run.join("tasks/task");
        std::fs::create_dir_all(&task_dir).unwrap();
        std::fs::write(
            task_dir.join("worktree.json"),
            format!(
                r#"{{"mode":"worktree","repo_root":"{}","base_commit":"x","branch":"zori/{run_id}/task","path":"{}","fallback":null}}"#,
                repo.display(),
                wt.display()
            ),
        )
        .unwrap();

        // Simulate a stale/moved registration: Git still has metadata for the
        // checkout and commands inside it resolve to the right repository and
        // branch, but `worktree list` no longer registers this exact path.
        let git_file = std::fs::read_to_string(wt.join(".git")).unwrap();
        let admin = git_file.trim().strip_prefix("gitdir: ").unwrap();
        std::fs::write(
            Path::new(admin).join("gitdir"),
            format!(
                "{}\n",
                fixture.root.join("moved-elsewhere/task/.git").display()
            ),
        )
        .unwrap();
        make_old(&run, 100);

        let mut opts = options(&fixture.runs());
        opts.kinds = [GcKind::Worktree].into_iter().collect();
        let mut report = collect(&opts).unwrap();
        let action = report
            .actions
            .iter()
            .find(|action| action.kind == "worktree")
            .unwrap();
        assert_eq!(
            action.status, "candidate",
            "protections: {:?}",
            action.protections
        );
        apply(&mut report);
        let action = report
            .actions
            .iter()
            .find(|action| action.kind == "worktree")
            .unwrap();
        assert_eq!(
            action.status, "deleted",
            "error: {:?}; protections: {:?}",
            action.error, action.protections
        );
        assert!(!wt.exists());
    }
}
