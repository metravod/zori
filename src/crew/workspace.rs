//! Persistent per-member Git worktrees and the Zori-owned Crew trunk.
//!
//! Everything in this module is synchronous Git plumbing. Member preparation is
//! deliberately independent per worktree; only trunk mutation (integration,
//! landing, status mutation) is serialized through the scheduler's Crew-wide
//! integration mutex after the execution cwd lock has been released.

use std::collections::BTreeSet;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};

use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};

use crate::artifacts;
use crate::config::CrewLandMode;
use crate::crew::diff::find_git_root;
use crate::crew::model::IntegrationStatus;

static WORKTREE_ADD_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
static GIT_EXCLUDE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
static ATOMIC_WRITE_SEQ: AtomicUsize = AtomicUsize::new(0);

fn worktree_add_guard() -> std::sync::MutexGuard<'static, ()> {
    WORKTREE_ADD_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn git_exclude_guard() -> std::sync::MutexGuard<'static, ()> {
    GIT_EXCLUDE_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

pub const TURN_COMMIT_AUTHOR_NAME: &str = "zori";
pub const TURN_COMMIT_AUTHOR_EMAIL: &str = "zori@localhost";

fn git_cmd(cwd: &Path) -> Command {
    let mut cmd = Command::new("git");
    cmd.current_dir(cwd)
        .env_remove("GIT_DIR")
        .env_remove("GIT_COMMON_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_PREFIX")
        .env_remove("GIT_INDEX_FILE")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .args([
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "commit.gpgSign=false",
        ]);
    crate::auth::scrub_std_command(&mut cmd);
    cmd
}

fn run_git(cwd: &Path, args: &[&str], context_msg: &str) -> Result<Output> {
    let out = git_cmd(cwd)
        .args(args)
        .output()
        .with_context(|| context_msg.to_string())?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(anyhow!("{context_msg}: {stderr}"));
    }
    Ok(out)
}

fn git_status(cwd: &Path, args: &[&str]) -> Result<Output> {
    git_cmd(cwd)
        .args(args)
        .output()
        .with_context(|| format!("running git {}", args.first().copied().unwrap_or("command")))
}

fn stdout_text(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn stdout_lines(out: &Output) -> Vec<String> {
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_string)
        .collect()
}

fn rev_parse(cwd: &Path, rev: &str) -> Result<String> {
    let out = run_git(
        cwd,
        &["rev-parse", "--verify", rev],
        "git rev-parse in crew workspace",
    )?;
    let oid = stdout_text(&out);
    if oid.is_empty() {
        bail!("git rev-parse returned an empty object id for {rev}");
    }
    Ok(oid)
}

fn current_branch(cwd: &Path) -> Result<Option<String>> {
    let out = git_status(cwd, &["symbolic-ref", "--quiet", "--short", "HEAD"])?;
    if !out.status.success() {
        return Ok(None);
    }
    let branch = stdout_text(&out);
    Ok((!branch.is_empty()).then_some(branch))
}

fn branch_exists(cwd: &Path, branch: &str) -> Result<bool> {
    let reference = format!("refs/heads/{branch}");
    let out = git_status(cwd, &["show-ref", "--verify", "--quiet", &reference])?;
    Ok(out.status.success())
}

fn validate_branch_name(repo_root: &Path, branch: &str) -> Result<()> {
    let out = git_status(repo_root, &["check-ref-format", "--branch", branch])?;
    if !out.status.success() {
        bail!("invalid git branch name '{branch}'");
    }
    Ok(())
}

fn git_common_dir(cwd: &Path) -> Result<PathBuf> {
    let out = run_git(
        cwd,
        &["rev-parse", "--git-common-dir"],
        "git rev-parse --git-common-dir",
    )?;
    let raw = stdout_text(&out);
    let path = PathBuf::from(&raw);
    let path = if path.is_absolute() {
        path
    } else {
        cwd.join(path)
    };
    fs::canonicalize(&path).with_context(|| format!("canonicalizing {}", path.display()))
}

fn ensure_not_symlink(path: &Path) -> Result<()> {
    if let Ok(meta) = fs::symlink_metadata(path) {
        if meta.file_type().is_symlink() {
            bail!("refusing symlinked crew worktree path {}", path.display());
        }
    }
    Ok(())
}

fn verify_worktree_repo(path: &Path, expected_common: &Path) -> Result<()> {
    if !path.join(".git").exists() {
        bail!("crew worktree {} has no .git entry", path.display());
    }
    let actual = git_common_dir(path)?;
    if actual != expected_common {
        bail!(
            "crew worktree {} belongs to a different git repository",
            path.display()
        );
    }
    Ok(())
}

fn unmerged_files(cwd: &Path) -> Result<Vec<String>> {
    let out = run_git(cwd, &["ls-files", "-u"], "listing unmerged index entries")?;
    let mut files = BTreeSet::new();
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        if let Some((_, path)) = line.rsplit_once('\t') {
            files.insert(path.to_string());
        }
    }
    Ok(files.into_iter().collect())
}

fn has_unmerged_entries(cwd: &Path) -> Result<bool> {
    Ok(!unmerged_files(cwd)?.is_empty())
}

fn has_staged_changes(cwd: &Path) -> Result<bool> {
    let out = git_status(
        cwd,
        &["diff", "--cached", "--quiet", "--exit-code", "HEAD", "--"],
    )?;
    match out.status.code() {
        Some(0) => Ok(false),
        Some(1) => Ok(true),
        _ => Err(anyhow!(
            "checking staged crew-turn changes: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )),
    }
}

fn merge_head_exists(cwd: &Path) -> bool {
    cwd.join(".git").is_file() && git_dir_path(cwd).join("MERGE_HEAD").is_file()
}

fn git_dir_path(cwd: &Path) -> PathBuf {
    // Worktree `.git` is a small `gitdir: ...` file. This helper is only used
    // for merge-state probes; failure to parse it degrades to a path that does
    // not exist, in which case the normal Git commands report the real error.
    let marker = cwd.join(".git");
    if let Ok(text) = fs::read_to_string(&marker) {
        if let Some(rest) = text.trim().strip_prefix("gitdir:") {
            let path = PathBuf::from(rest.trim());
            return if path.is_absolute() {
                path
            } else {
                cwd.join(path)
            };
        }
    }
    marker
}

fn close_operator_resolved_merge(cwd: &Path, member: &str) -> Result<()> {
    if !merge_head_exists(cwd) {
        return Ok(());
    }
    if has_unmerged_entries(cwd)? {
        bail!(
            "member worktree still has unresolved merge entries; resolve them or discard the merge before the next turn"
        );
    }
    let mut cmd = git_cmd(cwd);
    let author = format!("zori/{member}");
    commit_env(&mut cmd, &author);
    let out = cmd
        .args(["commit", "--no-edit"])
        .output()
        .context("closing operator-resolved crew merge")?;
    if !out.status.success() {
        bail!(
            "closing operator-resolved crew merge failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(())
}

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let seq = ATOMIC_WRITE_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = path.with_extension(format!("tmp-{}-{seq}", std::process::id()));
    fs::write(&tmp, bytes)?;
    fs::rename(&tmp, path)?;
    Ok(())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TrunkIntegration {
    pub invocation: String,
    pub member: String,
    pub status: IntegrationStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub conflict_files: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default)]
    pub landed: bool,
    pub at: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LandRecord {
    pub commit: String,
    pub target: String,
    pub mode: CrewLandMode,
    pub at: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CrewTrunkState {
    pub repo_root: PathBuf,
    pub target: String,
    pub base_commit: String,
    pub trunk_head: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upstream_synced_at: Option<u64>,
    #[serde(default)]
    pub integrations: Vec<TrunkIntegration>,
    #[serde(default)]
    pub lands: Vec<LandRecord>,
}

/// Paths and persistent metadata for the Crew's integration trunk.
#[derive(Debug, Clone)]
pub struct CrewTrunk {
    pub run_id: String,
    pub repo_root: PathBuf,
    pub target: String,
    pub branch: String,
    pub path: PathBuf,
    pub worktrees_root: PathBuf,
    pub state_path: PathBuf,
    pub attrs_path: PathBuf,
    pub state: CrewTrunkState,
}

impl CrewTrunk {
    /// Create or reattach the Zori-owned trunk worktree.
    pub fn ensure(
        run_dir: &Path,
        project_cwd: &Path,
        run_id: &str,
        configured_target: Option<&str>,
    ) -> Result<Self> {
        let repo_root = find_git_root(project_cwd)?.ok_or_else(|| {
            anyhow!(
                "crew workspace mode 'worktree' requires the flow cwd {} to be inside a git repository",
                project_cwd.display()
            )
        })?;
        let repo_root = fs::canonicalize(&repo_root).unwrap_or(repo_root);
        let run_dir = artifacts::absolute(run_dir);
        let worktrees_root = run_dir.join("worktrees");
        fs::create_dir_all(&worktrees_root)?;
        let trunk_path = worktrees_root.join(".trunk");
        ensure_not_symlink(&trunk_path)?;
        let state_path = run_dir.join("crew-trunk.json");
        let attrs_path = run_dir.join("zori-owned/crew.gitattributes");

        // Once initialized, the persisted trunk is authoritative for an
        // implicit target. Otherwise merely switching the operator's original
        // checkout to another branch would make every reload look like a
        // forbidden target change. An explicit `crew.land.target` is still
        // validated and compared with the persisted target below.
        let persisted_target = if state_path.is_file() {
            let raw = fs::read_to_string(&state_path)
                .with_context(|| format!("reading {}", state_path.display()))?;
            let state: CrewTrunkState = serde_json::from_str(&raw)
                .with_context(|| format!("parsing {}", state_path.display()))?;
            Some(state.target)
        } else {
            None
        };
        let target = if let Some(target) = configured_target {
            validate_branch_name(&repo_root, target)?;
            if !branch_exists(&repo_root, target)? {
                bail!("crew land target branch '{target}' does not exist");
            }
            target.to_string()
        } else if let Some(target) = persisted_target {
            target
        } else {
            current_branch(&repo_root)?.ok_or_else(|| {
                anyhow!(
                    "crew workspace mode 'worktree' requires a branch checkout in {}; detached HEAD needs crew.land.target",
                    repo_root.display()
                )
            })?
        };
        validate_branch_name(&repo_root, &target)?;
        let target_ref = format!("refs/heads/{target}");
        let target_head = rev_parse(&repo_root, &target_ref)?;
        let trunk_branch = format!("zori/{run_id}/crew");
        validate_branch_name(&repo_root, &trunk_branch)?;

        let expected_common = git_common_dir(&repo_root)?;
        let branch_already_exists = branch_exists(&repo_root, &trunk_branch)?;
        // Git serializes most ref updates itself, but not check-then-add or
        // first-state initialization for the same trunk. Keep that small critical
        // section independent of the integration mutex so prepare never inverts
        // the ADR lock order. The guard is released when `ensure` returns, before
        // the caller takes the member-add or integration locks.
        let _trunk_init_guard = worktree_add_guard();
        {
            if !trunk_path.exists() {
                let mut args = vec!["worktree", "add"];
                if branch_already_exists {
                    args.push(trunk_path.to_str().context("non-utf8 trunk path")?);
                    args.push(&trunk_branch);
                } else {
                    args.extend([
                        "-b",
                        &trunk_branch,
                        trunk_path.to_str().context("non-utf8 trunk path")?,
                        &target_head,
                    ]);
                }
                run_git(
                    &repo_root,
                    &args,
                    "creating crew integration trunk worktree",
                )?;
            }
        }
        verify_worktree_repo(&trunk_path, &expected_common)?;
        let actual_trunk_branch = current_branch(&trunk_path)?;
        if actual_trunk_branch.as_deref() != Some(trunk_branch.as_str()) {
            bail!(
                "crew trunk worktree is on {:?}, expected zori branch '{}'; refusing to mutate a non-zori branch",
                actual_trunk_branch,
                trunk_branch
            );
        }

        // A crash between `merge` and integration bookkeeping must not make the
        // next integration believe the previous one completed.
        if merge_head_exists(&trunk_path) {
            let _ = git_status(&trunk_path, &["merge", "--abort"])?;
        }

        let actual_head = rev_parse(&trunk_path, "HEAD")?;
        let trunk_state_existed = state_path.is_file();
        let mut state = if trunk_state_existed {
            let raw = fs::read_to_string(&state_path)
                .with_context(|| format!("reading {}", state_path.display()))?;
            let mut state: CrewTrunkState = serde_json::from_str(&raw)
                .with_context(|| format!("parsing {}", state_path.display()))?;
            if state.repo_root != repo_root {
                bail!(
                    "crew trunk state in {} belongs to a different repository",
                    state_path.display()
                );
            }
            state.trunk_head = actual_head.clone();
            state
        } else {
            CrewTrunkState {
                repo_root: repo_root.clone(),
                target: target.clone(),
                base_commit: target_head.clone(),
                trunk_head: actual_head.clone(),
                upstream_synced_at: None,
                integrations: Vec::new(),
                lands: Vec::new(),
            }
        };
        if state.target != target {
            // An explicit config change is not a silent rewrite: keeping the old
            // target would surprise the operator, changing it mid-run is unsafe.
            bail!(
                "crew trunk target is '{}' but configuration now names '{}'",
                state.target,
                target
            );
        }
        let state_existed = trunk_state_existed;
        let trunk = Self {
            run_id: run_id.to_string(),
            repo_root,
            target,
            branch: trunk_branch,
            path: trunk_path,
            worktrees_root,
            state_path,
            attrs_path,
            state: state.clone(),
        };
        state.trunk_head = actual_head;
        // Reloads are read-only with respect to bookkeeping. Concurrent member
        // preparation must never be able to overwrite an integration record that
        // another worker has just appended; semantic mutations save explicitly.
        if !state_existed {
            trunk.save_state(&state)?;
        }
        Ok(trunk)
    }

    pub fn save_state(&self, state: &CrewTrunkState) -> Result<()> {
        let bytes = serde_json::to_vec_pretty(state)?;
        write_atomic(&self.state_path, &bytes)
            .with_context(|| format!("writing {}", self.state_path.display()))
    }

    pub fn refresh_head(&mut self) -> Result<String> {
        let head = rev_parse(&self.path, "HEAD")?;
        self.state.trunk_head = head.clone();
        Ok(head)
    }

    fn write_union_attributes(&self, union_paths: &[String]) -> Result<()> {
        let mut text = String::new();
        for path in union_paths {
            text.push_str(path);
            text.push_str(" merge=union\n");
        }
        write_atomic(&self.attrs_path, text.as_bytes())
    }

    pub fn member_branch(&self, member: &str) -> String {
        format!("zori/{}/{member}", self.run_id)
    }

    pub fn member_path(&self, member: &str) -> PathBuf {
        self.worktrees_root
            .join(artifacts::sanitize_component(member))
    }

    pub fn diffstat_since_base(&self) -> Result<Vec<String>> {
        let base = self.state.base_commit.clone();
        let out = run_git(
            &self.path,
            &["diff", "--numstat", &base, "HEAD"],
            "computing crew trunk diffstat",
        )?;
        Ok(stdout_lines(&out))
    }

    /// `(ahead, behind)` of the member branch relative to the current trunk:
    /// ahead means committed member work not yet present in trunk; behind
    /// means trunk commits the member has not picked up yet. `None` means the
    /// member branch has not been created.
    pub fn member_divergence(&self, member: &str) -> Result<Option<(u32, u32)>> {
        let branch = self.member_branch(member);
        if !branch_exists(&self.repo_root, &branch)? {
            return Ok(None);
        }
        let reference = format!("refs/heads/{branch}");
        let range = format!("{}...{}", self.state.trunk_head, reference);
        let out = run_git(
            &self.repo_root,
            &["rev-list", "--left-right", "--count", &range],
            "computing crew member branch divergence",
        )?;
        let text = stdout_text(&out);
        let mut parts = text.split_whitespace();
        let behind = parts
            .next()
            .and_then(|v| v.parse::<u32>().ok())
            .ok_or_else(|| anyhow!("git rev-list returned malformed divergence '{text}'"))?;
        let ahead = parts
            .next()
            .and_then(|v| v.parse::<u32>().ok())
            .ok_or_else(|| anyhow!("git rev-list returned malformed divergence '{text}'"))?;
        Ok(Some((ahead, behind)))
    }
}

/// Porcelain status lines of a git checkout, used only for operator-facing
/// migration warnings (never for capture attribution).
pub fn status_porcelain_lines(cwd: &Path) -> Result<Vec<String>> {
    let out = run_git(
        cwd,
        &["status", "--porcelain"],
        "reading checkout status for crew workspace migration",
    )?;
    Ok(String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(str::to_string)
        .collect())
}

/// A prepared member checkout plus the cwd the harness must execute in.
#[derive(Debug, Clone)]
pub struct MemberCheckout {
    pub member: String,
    pub branch: String,
    pub path: PathBuf,
    pub cwd: PathBuf,
    pub trunk_branch: String,
    pub trunk_head_at_prepare: String,
    pub trunk_contributors: Vec<String>,
    /// Files that were unmerged when an integration-fix turn started. They are
    /// checked for leftover textual conflict markers before the turn commit.
    pub integration_conflict_files: Vec<String>,
}

fn ensure_exact_common_ignore(repo_root: &Path, rel: &str) -> Result<()> {
    // A symlink is a file as far as trailing-slash ignore rules are concerned:
    // `node_modules/` ignores the real directory in the operator checkout, but
    // not the symlinked path in a member worktree. Add a root-anchored exact
    // rule to the repository's exclude metadata (not its index or worktree) so
    // capture and integration never see that symlink. For the original path the
    // rule is redundant because `link_ignored` is already validated as ignored.
    let _guard = git_exclude_guard();
    let common = git_common_dir(repo_root)?;
    let exclude = common.join("info").join("exclude");
    if let Some(parent) = exclude.parent() {
        fs::create_dir_all(parent)?;
    }
    let escaped = rel
        .chars()
        .flat_map(|ch| {
            if ch.is_alphanumeric() || matches!(ch, '/' | '.' | '_' | '-') {
                vec![ch]
            } else {
                vec!['\\', ch]
            }
        })
        .collect::<String>();
    let line = format!("/{escaped}");
    let existing = fs::read_to_string(&exclude).unwrap_or_default();
    if existing.lines().any(|l| l.trim() == line) {
        return Ok(());
    }
    let needs_newline = !existing.is_empty() && !existing.ends_with('\n');
    let mut file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&exclude)
        .with_context(|| format!("opening {}", exclude.display()))?;
    if needs_newline {
        writeln!(file)?;
    }
    writeln!(file, "{line}").with_context(|| format!("updating {}", exclude.display()))
}

fn link_one_ignored(member_root: &Path, repo_root: &Path, rel: &str) -> Result<()> {
    let source = repo_root.join(rel);
    if !source.exists() {
        bail!(
            "crew.link_ignored source '{}' does not exist in the original checkout",
            source.display()
        );
    }
    // Validate in the original checkout, where the source already exists with
    // its real file/directory type. Querying the still-absent member path can
    // falsely accept a trailing-slash directory rule for a file source.
    let ignored = git_status(repo_root, &["check-ignore", "-q", "--", rel])?;
    let dir_probe = format!("{rel}/");
    let ignored_dir = if ignored.status.success() {
        true
    } else {
        git_status(repo_root, &["check-ignore", "-q", "--", &dir_probe])?
            .status
            .success()
    };
    if !ignored_dir {
        bail!("crew.link_ignored path '{rel}' is not ignored by git");
    }
    ensure_exact_common_ignore(repo_root, rel)?;
    let dest = member_root.join(rel);
    if let Ok(meta) = fs::symlink_metadata(&dest) {
        if meta.file_type().is_symlink() {
            let existing = fs::read_link(&dest).unwrap_or_default();
            if existing == source {
                return Ok(());
            }
            bail!(
                "crew.link_ignored destination '{}' is already a symlink to {}",
                dest.display(),
                existing.display()
            );
        }
        bail!(
            "crew.link_ignored destination '{}' already exists and is not the shared symlink",
            dest.display()
        );
    }
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)?;
    }
    #[cfg(unix)]
    std::os::unix::fs::symlink(&source, &dest)
        .with_context(|| format!("linking {} into member worktree", rel))?;
    #[cfg(not(unix))]
    bail!("crew.link_ignored symlinks are currently supported only on unix");
    Ok(())
}

/// Prepare a member worktree at the start of a normal turn: create it on first
/// use, verify its branch/cleanliness, and sync the current integration trunk.
pub fn prepare_member(
    trunk: &mut CrewTrunk,
    project_cwd: &Path,
    member: &str,
    link_ignored: &[String],
    union_paths: &[String],
) -> Result<MemberCheckout> {
    prepare_member_impl(
        trunk,
        project_cwd,
        member,
        link_ignored,
        union_paths,
        false,
        Vec::new(),
    )
}

/// Prepare for a system-generated integration-fix turn. Unlike a normal turn,
/// this deliberately preserves the open merge/conflict (and any partial edit
/// left by a failed fix attempt) so the same member can continue resolving it.
pub fn prepare_member_for_integration_fix(
    trunk: &mut CrewTrunk,
    project_cwd: &Path,
    member: &str,
    link_ignored: &[String],
    union_paths: &[String],
    integration_conflict_files: Vec<String>,
) -> Result<MemberCheckout> {
    prepare_member_impl(
        trunk,
        project_cwd,
        member,
        link_ignored,
        union_paths,
        true,
        integration_conflict_files,
    )
}

fn prepare_member_impl(
    trunk: &mut CrewTrunk,
    project_cwd: &Path,
    member: &str,
    link_ignored: &[String],
    union_paths: &[String],
    integration_fix: bool,
    integration_conflict_files: Vec<String>,
) -> Result<MemberCheckout> {
    trunk.write_union_attributes(union_paths)?;
    let trunk_head = trunk.refresh_head()?;
    let branch = trunk.member_branch(member);
    validate_branch_name(&trunk.repo_root, &branch)?;
    let path = trunk.member_path(member);
    ensure_not_symlink(&path)?;
    let expected_common = git_common_dir(&trunk.repo_root)?;
    {
        let _add_guard = worktree_add_guard();
        if !path.exists() {
            let exists = branch_exists(&trunk.repo_root, &branch)?;
            let mut args = vec!["worktree", "add"];
            if exists {
                args.push(path.to_str().context("non-utf8 member path")?);
                args.push(&branch);
            } else {
                args.extend([
                    "-b",
                    &branch,
                    path.to_str().context("non-utf8 member path")?,
                    &trunk_head,
                ]);
            }
            run_git(&trunk.repo_root, &args, "creating crew member worktree")?;
        }
    }
    verify_worktree_repo(&path, &expected_common)?;

    let merge_was_open = merge_head_exists(&path);
    let unresolved_before = has_unmerged_entries(&path)?;
    if merge_was_open && !unresolved_before && !integration_fix {
        close_operator_resolved_merge(&path, member)?;
    }
    let actual_branch = current_branch(&path)?;
    if actual_branch.as_deref() != Some(branch.as_str()) {
        bail!(
            "member worktree '{}' is on {:?}, expected its zori branch '{}'; refusing to overwrite operator/agent state",
            member,
            actual_branch,
            branch
        );
    }
    if has_unmerged_entries(&path)? && !integration_fix {
        bail!(
            "member worktree '{}' has unresolved merge entries; resolve them before the next turn",
            member
        );
    }
    let status = run_git(
        &path,
        &["status", "--porcelain"],
        "checking member worktree cleanliness",
    )?;
    let dirty_before_turn = !stdout_text(&status).is_empty();
    if dirty_before_turn && !integration_fix {
        bail!(
            "member worktree '{}' is dirty before turn start; refusing to mix operator/agent state",
            member
        );
    }
    // Never re-sync over the very merge state the fix turn is supposed to
    // resolve. Likewise, a dirty fix workspace may contain a partial manual or
    // prior-agent resolution; preserving it is safer than mixing in new trunk
    // changes mid-conflict.
    let preserve_fix_state = integration_fix && (merge_head_exists(&path) || dirty_before_turn);

    if !preserve_fix_state {
        let contains_trunk =
            git_status(&path, &["merge-base", "--is-ancestor", &trunk_head, "HEAD"])?;
        if !contains_trunk.status.success() {
            let ff = git_status(&path, &["merge", "--ff-only", &trunk_head])?;
            if !ff.status.success() {
                let attrs = trunk.attrs_path.to_string_lossy().to_string();
                let out = git_cmd(&path)
                    .args(["-c", &format!("core.attributesFile={attrs}")])
                    .args(["merge", "--no-edit", &trunk_head])
                    .output()
                    .context("syncing crew trunk into member worktree")?;
                if !out.status.success() {
                    return Err(anyhow!(
                        "syncing crew trunk into member worktree '{}' failed: {}",
                        member,
                        String::from_utf8_lossy(&out.stderr).trim()
                    ));
                }
            }
        }
    }

    for rel in link_ignored {
        link_one_ignored(&path, &trunk.repo_root, rel)?;
    }

    let project_cwd = fs::canonicalize(project_cwd).unwrap_or_else(|_| project_cwd.to_path_buf());
    let rel_cwd = project_cwd
        .strip_prefix(&trunk.repo_root)
        .unwrap_or_else(|_| Path::new(""));
    let cwd = path.join(rel_cwd);
    fs::create_dir_all(&cwd)?;

    let refs_prefix = format!("refs/heads/zori/{}", trunk.run_id);
    let merged = run_git(
        &trunk.repo_root,
        &[
            "for-each-ref",
            "--format=%(refname)",
            "--merged",
            &trunk_head,
            &refs_prefix,
        ],
        "listing crew member branches integrated into trunk",
    )?;
    let ref_prefix = format!("{refs_prefix}/");
    let trunk_contributors = stdout_lines(&merged)
        .into_iter()
        .filter_map(|reference| reference.strip_prefix(&ref_prefix).map(str::to_string))
        .filter(|name| name != member && name != "crew")
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();

    let integration_conflict_files = if integration_fix {
        integration_conflict_files
    } else {
        Vec::new()
    };
    Ok(MemberCheckout {
        member: member.to_string(),
        branch,
        path,
        cwd,
        trunk_branch: trunk.branch.clone(),
        trunk_head_at_prepare: trunk_head,
        trunk_contributors,
        integration_conflict_files,
    })
}

/// Reattach to an existing member checkout without cleaning or syncing it.
/// Participant-side landing uses this for a mid-turn checkpoint: the harness is
/// intentionally still inside that mutable checkout.
pub fn existing_member_checkout(
    trunk: &CrewTrunk,
    project_cwd: &Path,
    member: &str,
) -> Result<MemberCheckout> {
    let branch = trunk.member_branch(member);
    let path = trunk.member_path(member);
    ensure_not_symlink(&path)?;
    if !path.exists() {
        bail!("member worktree '{}' does not exist", member);
    }
    let expected_common = git_common_dir(&trunk.repo_root)?;
    verify_worktree_repo(&path, &expected_common)?;
    let actual_branch = current_branch(&path)?;
    if actual_branch.as_deref() != Some(branch.as_str()) {
        bail!(
            "member worktree '{}' is on {:?}, expected its zori branch '{}'",
            member,
            actual_branch,
            branch
        );
    }
    let project_cwd = fs::canonicalize(project_cwd).unwrap_or_else(|_| project_cwd.to_path_buf());
    let rel_cwd = project_cwd
        .strip_prefix(&trunk.repo_root)
        .unwrap_or_else(|_| Path::new(""));
    Ok(MemberCheckout {
        member: member.to_string(),
        branch,
        cwd: path.join(rel_cwd),
        path,
        trunk_branch: trunk.branch.clone(),
        trunk_head_at_prepare: trunk.state.trunk_head.clone(),
        trunk_contributors: Vec::new(),
        integration_conflict_files: Vec::new(),
    })
}

/// Remove a deleted member's checkout while keeping its `zori/<run>/<member>`
/// branch as the archive/history of everything already committed.
pub fn remove_member_checkout(run_dir: &Path, project_cwd: &Path, member: &str) -> Result<bool> {
    let Some(repo_root) = find_git_root(project_cwd)? else {
        return Ok(false);
    };
    let run_dir = artifacts::absolute(run_dir);
    let path = run_dir
        .join("worktrees")
        .join(artifacts::sanitize_component(member));
    ensure_not_symlink(&path)?;
    if !path.exists() {
        return Ok(false);
    }
    let raw = path.to_string_lossy().to_string();
    run_git(
        &repo_root,
        &["worktree", "remove", "--force", &raw],
        "removing deleted crew member worktree",
    )?;
    Ok(true)
}

pub struct TurnCommit {
    pub head_before: String,
    pub head_after: String,
    pub commit: Option<String>,
    pub recovered_branch_switch: bool,
}

fn commit_env(cmd: &mut Command, author_name: &str) {
    cmd.env("GIT_AUTHOR_NAME", author_name)
        .env("GIT_AUTHOR_EMAIL", TURN_COMMIT_AUTHOR_EMAIL)
        .env("GIT_COMMITTER_NAME", author_name)
        .env("GIT_COMMITTER_EMAIL", TURN_COMMIT_COMMITTER_EMAIL);
}

// Kept as a separate constant so a typo in commit_env is caught by tests/grep;
// author and committer intentionally share the zori identity.
const TURN_COMMIT_COMMITTER_EMAIL: &str = TURN_COMMIT_AUTHOR_EMAIL;

fn stage_turn_changes(cwd: &Path) -> Result<()> {
    let mut args = vec![
        "add".to_string(),
        "-A".to_string(),
        "--".to_string(),
        ".".to_string(),
    ];
    for excluded in [
        "zori-owned",
        "crew-trunk.json",
        "zori-union.gitattributes",
        "crew-conflict-pack.json",
    ] {
        args.push(format!(":(exclude){excluded}"));
    }
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    run_git(cwd, &refs, "staging crew member turn changes")?;
    Ok(())
}

fn leftover_conflict_markers(checkout: &MemberCheckout) -> Vec<String> {
    let mut bad = Vec::new();
    for rel in &checkout.integration_conflict_files {
        let path = checkout.path.join(rel);
        let Ok(text) = fs::read_to_string(&path) else {
            continue;
        };
        let has_markers = text
            .lines()
            .any(|line| line.starts_with("<<<<<<<") || line.starts_with(">>>>>>>"));
        if has_markers {
            bad.push(rel.clone());
        }
    }
    bad
}

/// Commit all end-of-turn changes on the member branch. If the agent switched
/// branches or detached HEAD, preserve the final tree as one squash commit on
/// the member's zori branch instead of losing or wrongly attributing it.
pub fn turn_commit(
    checkout: &MemberCheckout,
    run_id: &str,
    invocation: &str,
) -> Result<TurnCommit> {
    turn_commit_with_summary(checkout, run_id, invocation, None)
}

pub fn turn_commit_with_summary(
    checkout: &MemberCheckout,
    _run_id: &str,
    invocation: &str,
    summary: Option<&str>,
) -> Result<TurnCommit> {
    let marker_files = leftover_conflict_markers(checkout);
    if !marker_files.is_empty() {
        bail!(
            "member '{}' left textual conflict markers in {}; cannot commit turn {}",
            checkout.member,
            marker_files.join(", "),
            invocation
        );
    }
    close_operator_resolved_merge(&checkout.path, &checkout.member)?;
    if has_unmerged_entries(&checkout.path)? {
        bail!(
            "member '{}' left unresolved merge entries; cannot commit turn {}",
            checkout.member,
            invocation
        );
    }
    let head_before = rev_parse(&checkout.path, "HEAD")?;
    stage_turn_changes(&checkout.path)?;
    let first_summary_line = summary
        .and_then(|text| text.lines().map(str::trim).find(|line| !line.is_empty()))
        .map(|line| line.chars().take(100).collect::<String>());
    let message = if let Some(summary) = first_summary_line {
        format!("crew({}): {summary} [{invocation}]", checkout.member)
    } else {
        format!("crew({}): turn [{invocation}]", checkout.member)
    };
    let actual_branch = current_branch(&checkout.path)?;

    if actual_branch.as_deref() == Some(checkout.branch.as_str()) {
        let commit = if has_staged_changes(&checkout.path)? {
            let mut cmd = git_cmd(&checkout.path);
            let author = format!("zori/{}", checkout.member);
            commit_env(&mut cmd, &author);
            let out = cmd
                .args(["commit", "--no-verify", "-m", &message])
                .output()
                .context("committing crew member turn")?;
            if !out.status.success() {
                bail!(
                    "committing crew member turn failed: {}",
                    String::from_utf8_lossy(&out.stderr).trim()
                );
            }
            Some(rev_parse(&checkout.path, "HEAD")?)
        } else {
            None
        };
        let head_after = rev_parse(&checkout.path, "HEAD")?;
        return Ok(TurnCommit {
            head_before,
            head_after,
            commit,
            recovered_branch_switch: false,
        });
    }

    // Wrong branch / detached HEAD recovery. The index is already staged, so
    // `write-tree` captures exactly what the turn left behind (minus zori-owned
    // excluded paths) without trusting whatever branch the agent selected.
    let tree_out = run_git(
        &checkout.path,
        &["write-tree"],
        "writing recovery tree for crew member turn",
    )?;
    let tree = stdout_text(&tree_out);
    if tree.is_empty() {
        bail!("git write-tree returned an empty tree object id");
    }
    let old_tip = rev_parse(&checkout.path, &format!("refs/heads/{}", checkout.branch))?;
    let old_tree = rev_parse(&checkout.path, &format!("{old_tip}^{{tree}}"))?;
    let mut new_tip = None;
    if tree != old_tree {
        let mut cmd = git_cmd(&checkout.path);
        let author = format!("zori/{}", checkout.member);
        commit_env(&mut cmd, &author);
        let out = cmd
            .args(["commit-tree", &tree, "-p", &old_tip, "-m", &message])
            .output()
            .context("creating recovery squash commit for crew member turn")?;
        if !out.status.success() {
            bail!(
                "creating recovery squash commit failed: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
        let oid = stdout_text(&out);
        if oid.is_empty() {
            bail!("git commit-tree returned an empty object id");
        }
        let reference = format!("refs/heads/{}", checkout.branch);
        run_git(
            &checkout.path,
            &["update-ref", &reference, &oid, &old_tip],
            "updating member branch after wrong-branch recovery",
        )?;
        new_tip = Some(oid);
    }
    run_git(
        &checkout.path,
        &["checkout", "-f", &checkout.branch],
        "restoring member worktree to its zori branch",
    )?;
    let head_after = rev_parse(&checkout.path, "HEAD")?;
    Ok(TurnCommit {
        head_before,
        head_after,
        commit: new_tip,
        recovered_branch_switch: true,
    })
}

fn append_integration(
    trunk: &mut CrewTrunk,
    checkout: &MemberCheckout,
    invocation: &str,
    record: &crate::crew::model::IntegrationRecord,
) -> Result<()> {
    trunk.state.integrations.push(TrunkIntegration {
        invocation: invocation.to_string(),
        member: checkout.member.clone(),
        status: record.status,
        from: record.from.clone(),
        to: record.to.clone(),
        conflict_files: record.conflict_files.clone(),
        error: record.error.clone(),
        landed: false,
        at: unix_now(),
    });
    trunk.save_state(&trunk.state.clone())
}

fn open_member_conflict(checkout: &MemberCheckout, trunk_head: &str) -> Result<()> {
    let out = git_status(&checkout.path, &["merge", "--no-edit", trunk_head])?;
    if out.status.success() {
        // This means the member already contained the trunk and there was no
        // actual conflict state to hand over. That is not an error for the
        // caller, but it is suspicious enough to surface in the record.
        return Ok(());
    }
    if has_unmerged_entries(&checkout.path)? {
        return Ok(());
    }
    Err(anyhow!(
        "opening conflict in member worktree failed: {}",
        String::from_utf8_lossy(&out.stderr).trim()
    ))
}

/// Fold one committed member branch into the Crew trunk.
pub fn integrate_member(
    trunk: &mut CrewTrunk,
    checkout: &MemberCheckout,
    invocation: &str,
    union_paths: &[String],
) -> Result<crate::crew::model::IntegrationRecord> {
    trunk.write_union_attributes(union_paths)?;
    let from = trunk.refresh_head()?;
    let attrs = trunk.attrs_path.to_string_lossy().to_string();
    let out = git_cmd(&trunk.path)
        .args(["-c", &format!("core.attributesFile={attrs}")])
        .args(["merge", "--no-ff", "--no-edit", checkout.branch.as_str()])
        .output()
        .context("integrating member branch into crew trunk")?;

    if out.status.success() {
        let to = trunk.refresh_head()?;
        let record = crate::crew::model::IntegrationRecord {
            status: IntegrationStatus::Integrated,
            from: Some(from),
            to: Some(to),
            conflict_files: Vec::new(),
            error: None,
        };
        append_integration(trunk, checkout, invocation, &record)?;
        return Ok(record);
    }

    let conflict_files = unmerged_files(&trunk.path)?;
    if conflict_files.is_empty() {
        let record = crate::crew::model::IntegrationRecord {
            status: IntegrationStatus::Error,
            from: Some(from),
            to: None,
            conflict_files: Vec::new(),
            error: Some(format!(
                "trunk merge failed before conflict detection: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            )),
        };
        append_integration(trunk, checkout, invocation, &record)?;
        return Ok(record);
    }

    let _ = git_status(&trunk.path, &["merge", "--abort"])?;
    trunk.state.trunk_head = from.clone();
    let mut record = crate::crew::model::IntegrationRecord {
        status: IntegrationStatus::Conflict,
        from: Some(from.clone()),
        to: None,
        conflict_files,
        error: None,
    };
    if let Err(e) = open_member_conflict(checkout, &from) {
        record.status = IntegrationStatus::Error;
        record.error = Some(format!("{e:#}"));
    }
    append_integration(trunk, checkout, invocation, &record)?;
    trunk.save_state(&trunk.state.clone())?;
    Ok(record)
}

/// Deliberately discard all unintegrated committed state on a member branch.
/// The old tip is first copied to a sibling archive branch, then the member
/// branch/worktree is reset to the current Crew trunk. Any uncommitted partial
/// conflict resolution is intentionally abandoned by this operator action.
pub fn discard_member_integration(
    trunk: &mut CrewTrunk,
    checkout: &MemberCheckout,
    invocation: &str,
    conflict_files: Vec<String>,
) -> Result<(crate::crew::model::IntegrationRecord, String)> {
    let trunk_head = trunk.refresh_head()?;
    let old_tip = rev_parse(&checkout.path, "HEAD")?;
    let mut archive = format!("{}-discard-{}", checkout.branch, unix_now());
    for suffix in 1..100 {
        if !branch_exists(&trunk.repo_root, &archive)? {
            break;
        }
        archive = format!("{}-discard-{}-{suffix}", checkout.branch, unix_now());
    }
    validate_branch_name(&trunk.repo_root, &archive)?;
    run_git(
        &trunk.repo_root,
        &["branch", &archive, &old_tip],
        "archiving discarded crew member branch",
    )?;

    if merge_head_exists(&checkout.path) {
        let out = git_status(&checkout.path, &["merge", "--abort"])?;
        if !out.status.success() {
            bail!(
                "aborting open member merge before discard failed: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
    }
    run_git(
        &checkout.path,
        &["reset", "--hard", &trunk_head],
        "resetting discarded crew member branch to trunk",
    )?;
    if has_unmerged_entries(&checkout.path)? {
        bail!("member worktree still has unmerged entries after discard reset");
    }

    let record = crate::crew::model::IntegrationRecord {
        status: IntegrationStatus::Discarded,
        from: Some(trunk_head.clone()),
        to: Some(trunk_head),
        conflict_files,
        error: None,
    };
    append_integration(trunk, checkout, invocation, &record)?;
    Ok((record, archive))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpstreamSyncOutcome {
    /// Target did not advance beyond `base_commit`, or its tip was already
    /// contained in the Crew trunk.
    Current { target_head: String },
    /// Target was merged into the Zori-owned trunk.
    Merged {
        target_head: String,
        from: String,
        to: String,
    },
    /// The upstream merge conflicts. The trunk merge is aborted and the Crew
    /// continues on the previous trunk state, as required by the ADR.
    Conflict {
        target_head: String,
        conflict_files: Vec<String>,
    },
}

/// Merge an advanced land target into the Crew trunk before a new user chain.
/// This is deliberately trunk-only: member worktrees pick the result up during
/// their normal pre-turn sync.
pub fn sync_upstream(trunk: &mut CrewTrunk, union_paths: &[String]) -> Result<UpstreamSyncOutcome> {
    if merge_head_exists(&trunk.path) || has_unmerged_entries(&trunk.path)? {
        bail!("crew trunk has an open merge/conflict; cannot sync upstream target");
    }
    trunk.write_union_attributes(union_paths)?;
    let target_ref = format!("refs/heads/{}", trunk.target);
    let target_head = rev_parse(&trunk.repo_root, &target_ref)?;
    if target_head == trunk.state.base_commit {
        return Ok(UpstreamSyncOutcome::Current { target_head });
    }

    let from = trunk.refresh_head()?;
    let already_contained = git_status(
        &trunk.path,
        &["merge-base", "--is-ancestor", &target_head, "HEAD"],
    )?
    .status
    .success();
    if !already_contained {
        let attrs = trunk.attrs_path.to_string_lossy().to_string();
        let out = git_cmd(&trunk.path)
            .args(["-c", &format!("core.attributesFile={attrs}")])
            .args(["merge", "--no-edit", &target_ref])
            .output()
            .context("merging advanced upstream target into crew trunk")?;
        if !out.status.success() {
            let conflict_files = unmerged_files(&trunk.path)?;
            if conflict_files.is_empty() {
                return Err(anyhow!(
                    "merging upstream target '{}' into crew trunk failed: {}",
                    trunk.target,
                    String::from_utf8_lossy(&out.stderr).trim()
                ));
            }
            let _ = git_status(&trunk.path, &["merge", "--abort"])?;
            trunk.state.trunk_head = from;
            return Ok(UpstreamSyncOutcome::Conflict {
                target_head,
                conflict_files,
            });
        }
    }

    let to = trunk.refresh_head()?;
    trunk.state.base_commit = target_head.clone();
    trunk.state.trunk_head = to.clone();
    trunk.state.upstream_synced_at = Some(unix_now());
    trunk.save_state(&trunk.state.clone())?;
    if to == from {
        Ok(UpstreamSyncOutcome::Current { target_head })
    } else {
        Ok(UpstreamSyncOutcome::Merged {
            target_head,
            from,
            to,
        })
    }
}

#[derive(Debug)]
pub struct LandOutcome {
    pub target: String,
    pub mode: CrewLandMode,
    pub target_before: String,
    pub commit: Option<String>,
    pub trunk_head: String,
    pub already_up_to_date: bool,
}

fn target_checked_out_in_repo(repo_root: &Path, target: &str) -> Result<bool> {
    let target_ref = format!("refs/heads/{target}");
    let out = git_status(repo_root, &["worktree", "list", "--porcelain"])?;
    if !out.status.success() {
        bail!(
            "inspecting git worktrees before crew land failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let mut worktree_path: Option<PathBuf> = None;
    for line in text.lines().chain(std::iter::once("")) {
        if let Some(path) = line.strip_prefix("worktree ") {
            worktree_path = Some(PathBuf::from(path));
        } else if line == format!("branch {target_ref}") {
            let Some(path) = worktree_path.clone() else {
                continue;
            };
            let canonical = fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
            if canonical == repo_root {
                return Ok(true);
            }
            bail!(
                "target branch '{target}' is checked out in another worktree '{}'; refusing to move it behind that checkout",
                path.display()
            );
        } else if line.is_empty() {
            worktree_path = None;
        }
    }
    Ok(false)
}

/// Land the current trunk on its target branch. The target must either be
/// unchanged or already folded into trunk by `sync_upstream`; otherwise the
/// land would silently omit independent upstream work.
pub fn land_trunk(
    trunk: &mut CrewTrunk,
    mode: CrewLandMode,
    message: Option<&str>,
) -> Result<LandOutcome> {
    if merge_head_exists(&trunk.path) || has_unmerged_entries(&trunk.path)? {
        bail!("crew trunk has an open merge/conflict; resolve it before landing");
    }
    // A conflicted/error integration means part of a member's finished turn is
    // not in trunk. Landing anyway would silently omit that work. A later
    // successful integration by the same member supersedes it because member
    // branches are cumulative.
    let mut unresolved: Vec<(String, String)> = Vec::new();
    for item in &trunk.state.integrations {
        match item.status {
            IntegrationStatus::Integrated | IntegrationStatus::Discarded => {
                unresolved.retain(|(member, _)| member != &item.member);
            }
            IntegrationStatus::Conflict | IntegrationStatus::Error => {
                if !unresolved.iter().any(|(_, inv)| inv == &item.invocation) {
                    unresolved.push((item.member.clone(), item.invocation.clone()));
                }
            }
        }
    }
    if !unresolved.is_empty() {
        let details = unresolved
            .iter()
            .map(|(member, inv)| format!("@{member} turn {inv}"))
            .collect::<Vec<_>>()
            .join(", ");
        bail!(
            "unresolved crew integration conflict/error must be resolved before landing: {details}"
        );
    }
    let target_ref = format!("refs/heads/{}", trunk.target);
    let target_before = rev_parse(&trunk.repo_root, &target_ref)?;
    if target_before != trunk.state.base_commit {
        bail!(
            "target branch '{}' moved since the last crew landing; start a new Crew chain so upstream sync folds the target into trunk first",
            trunk.target
        );
    }
    let trunk_head = trunk.refresh_head()?;
    let clean = git_status(
        &trunk.path,
        &["diff", "--quiet", &target_before, &trunk_head, "--"],
    )?;
    if clean.status.success() {
        return Ok(LandOutcome {
            target: trunk.target.clone(),
            mode,
            target_before,
            commit: None,
            trunk_head,
            already_up_to_date: true,
        });
    }

    let mut coauthors = Vec::new();
    for item in &trunk.state.integrations {
        if item.status != IntegrationStatus::Integrated || item.landed || item.from == item.to {
            continue;
        }
        if !coauthors.contains(&item.member) {
            coauthors.push(item.member.clone());
        }
    }
    let mut full_message = message
        .filter(|m| !m.trim().is_empty())
        .unwrap_or("crew land")
        .trim()
        .to_string();
    if !coauthors.is_empty() {
        full_message.push_str("\n\n");
        for member in coauthors {
            full_message.push_str(&format!(
                "Co-authored-by: zori/{member} <{TURN_COMMIT_AUTHOR_EMAIL}>\n"
            ));
        }
        while full_message.ends_with('\n') {
            full_message.pop();
        }
    }

    let tree = rev_parse(&trunk.path, &format!("{trunk_head}^{{tree}}"))?;
    let mut args = vec!["commit-tree", &tree, "-p", &target_before];
    if mode == CrewLandMode::Merge {
        args.extend(["-p", &trunk_head]);
    }
    args.extend(["-m", &full_message]);
    let mut cmd = git_cmd(&trunk.path);
    commit_env(&mut cmd, TURN_COMMIT_AUTHOR_NAME);
    let out = cmd
        .args(&args)
        .output()
        .context("creating crew land commit")?;
    if !out.status.success() {
        bail!(
            "creating crew land commit failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    let commit = stdout_text(&out);
    if commit.is_empty() {
        bail!("git commit-tree returned an empty object id for crew land");
    }

    if target_checked_out_in_repo(&trunk.repo_root, &trunk.target)? {
        let out = git_status(&trunk.repo_root, &["merge", "--ff-only", &commit])?;
        if !out.status.success() {
            bail!(
                "updating checked-out target branch failed: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
    } else {
        run_git(
            &trunk.repo_root,
            &["update-ref", &target_ref, &commit, &target_before],
            "updating crew land target branch atomically",
        )?;
    }

    // For merge mode the land commit already descends from the trunk. Squash
    // mode intentionally has only the target as parent (otherwise it would not
    // squash history), so the Zori-owned trunk is reset to the identical tree
    // of the new target commit. No user content is discarded: the pre-land
    // trunk remains reachable from member branches and integration merges.
    if mode == CrewLandMode::Merge {
        run_git(
            &trunk.path,
            &["merge", "--ff-only", &commit],
            "fast-forwarding crew trunk after merge land",
        )?;
    } else {
        run_git(
            &trunk.path,
            &["reset", "--hard", &commit],
            "resetting crew trunk to squash-landed tree",
        )?;
    }

    for item in &mut trunk.state.integrations {
        if item.status == IntegrationStatus::Integrated {
            item.landed = true;
        }
    }
    trunk.state.base_commit = commit.clone();
    trunk.state.trunk_head = commit.clone();
    trunk.state.lands.push(LandRecord {
        commit: commit.clone(),
        target: trunk.target.clone(),
        mode,
        at: unix_now(),
    });
    trunk.save_state(&trunk.state.clone())?;

    Ok(LandOutcome {
        target: trunk.target.clone(),
        mode,
        target_before,
        commit: Some(commit.clone()),
        trunk_head: commit,
        already_up_to_date: false,
    })
}
