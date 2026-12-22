//! Non-invasive Git diff capture for Crew shared-cwd executions (§6.2).
//!
//! Uses a disposable `GIT_INDEX_FILE` (`pre.index` / `post.index`) inside the
//! attempt directory and spawns `git` directly so the user's real `.git/index`
//! is never touched, external `GIT_*` overrides from the environment cannot
//! spoof the capture, and only changes made during this specific invocation
//! appear in `changes.diff` — even inside a dirty working tree.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use anyhow::{anyhow, Context, Result};
use serde::{Deserialize, Serialize};

use crate::artifacts;

/// Snapshot taken immediately before a read-write Crew invocation starts.
#[derive(Debug, Clone)]
pub struct PreDiffSnapshot {
    pub repo_root: PathBuf,
    pub pre_tree: String,
}

/// Result of capturing a post-invocation diff.
#[derive(Debug, Clone)]
pub struct CapturedCrewDiff {
    pub diff_path: PathBuf,
    pub stat_path: PathBuf,
    pub bytes: u64,
    pub stat: CrewDiffStat,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CrewDiffStat {
    pub files: usize,
    pub added: u64,
    pub deleted: u64,
    pub bytes: u64,
    pub pre_tree: String,
    pub post_tree: String,
}

/// Upper bound for the `changes.diff` written into the attempt directory.
/// `git diff --binary` embeds changed blobs verbatim, so one regenerated
/// asset could otherwise make the artifact as large as the file itself.
pub const MAX_CHANGES_DIFF_BYTES: usize = 4 * 1024 * 1024;

/// Build a `git` command that strips inherited `GIT_*` override variables
/// (protecting against env spoofing) and optionally binds a disposable
/// `GIT_INDEX_FILE`.
fn git_cmd(cwd: &Path, index_file: Option<&Path>) -> Command {
    let mut cmd = Command::new("git");
    cmd.current_dir(cwd)
        .env_remove("GIT_DIR")
        .env_remove("GIT_COMMON_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_PREFIX")
        .env_remove("GIT_INDEX_FILE")
        .env("GIT_OPTIONAL_LOCKS", "0")
        // `git add` runs the repo's post-index-change hook and may consult its
        // fsmonitor; a snapshot must not execute config from the agent's repo.
        .args([
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "core.fsmonitor=false",
        ]);
    if let Some(idx) = index_file {
        cmd.env("GIT_INDEX_FILE", artifacts::absolute(idx));
    }
    cmd
}

fn run_git(mut cmd: Command, context_msg: &str) -> Result<Output> {
    let out = cmd.output().with_context(|| context_msg.to_string())?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(anyhow!("{context_msg}: {stderr}"));
    }
    Ok(out)
}

/// Probe whether `cwd` sits inside a Git working tree. Returns `Ok(None)` if
/// `cwd` is not a Git repository (or `git` is not installed).
pub fn find_git_root(cwd: &Path) -> Result<Option<PathBuf>> {
    let out = match git_cmd(cwd, None)
        .args(["rev-parse", "--show-toplevel"])
        .output()
    {
        Ok(o) => o,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e).context("probing git repository root"),
    };
    if !out.status.success() {
        return Ok(None);
    }
    let root = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if root.is_empty() {
        return Ok(None);
    }
    Ok(Some(PathBuf::from(root)))
}

fn has_head(repo_root: &Path) -> bool {
    git_cmd(repo_root, None)
        .args(["rev-parse", "--verify", "--quiet", "HEAD"])
        .output()
        .is_ok_and(|o| o.status.success())
}

/// Snapshot the entire working tree of `repo_root` into a temporary index file
/// and return the resulting Git tree OID, deleting the temp index afterwards.
fn snapshot_tree(repo_root: &Path, index_path: &Path) -> Result<String> {
    let _ = fs::remove_file(index_path);
    let result = (|| -> Result<String> {
        if has_head(repo_root) {
            run_git(
                {
                    let mut cmd = git_cmd(repo_root, Some(index_path));
                    cmd.args(["read-tree", "HEAD"]);
                    cmd
                },
                "git read-tree HEAD into crew temp index",
            )?;
        }
        let excludes = crate::runner::capture_exclude_pathspecs();
        run_git(
            {
                let mut cmd = git_cmd(repo_root, Some(index_path));
                cmd.args(["add", "-A", "--", "."]).args(&excludes);
                cmd
            },
            "git add -A into crew temp index",
        )?;
        let out = run_git(
            {
                let mut cmd = git_cmd(repo_root, Some(index_path));
                cmd.arg("write-tree");
                cmd
            },
            "git write-tree from crew temp index",
        )?;
        let tree = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if tree.is_empty() {
            return Err(anyhow!("git write-tree returned empty tree OID"));
        }
        Ok(tree)
    })();
    let _ = fs::remove_file(index_path);
    result
}

/// Capture the pre-invocation Git working-tree snapshot under `cwd`.
/// Returns `Ok(None)` if `cwd` is not inside a Git repository.
pub fn capture_pre_snapshot(cwd: &Path, attempt_dir: &Path) -> Result<Option<PreDiffSnapshot>> {
    let Some(repo_root) = find_git_root(cwd)? else {
        return Ok(None);
    };
    fs::create_dir_all(attempt_dir)
        .with_context(|| format!("creating attempt dir {}", attempt_dir.display()))?;
    let pre_index = attempt_dir.join("pre.index");
    let pre_tree = snapshot_tree(&repo_root, &pre_index)?;
    Ok(Some(PreDiffSnapshot {
        repo_root,
        pre_tree,
    }))
}

/// Capture the post-invocation Git working-tree snapshot and, if anything
/// changed relative to `pre`, write `<attempt_dir>/changes.diff` and
/// `<attempt_dir>/diffstat.json`. Returns `Ok(None)` when no changes occurred.
pub fn capture_post_diff(
    pre: &PreDiffSnapshot,
    attempt_dir: &Path,
) -> Result<Option<CapturedCrewDiff>> {
    let post_index = attempt_dir.join("post.index");
    let post_tree = snapshot_tree(&pre.repo_root, &post_index)?;
    if post_tree == pre.pre_tree {
        return Ok(None);
    }

    let diff_out = run_git(
        {
            let mut cmd = git_cmd(&pre.repo_root, None);
            cmd.args([
                "diff",
                "--no-ext-diff",
                "--no-textconv",
                "--no-renames",
                "--submodule=short",
                "--src-prefix=a/",
                "--dst-prefix=b/",
                "--no-color",
                "--binary",
                &pre.pre_tree,
                &post_tree,
                "--",
            ]);
            cmd
        },
        "git diff between pre_tree and post_tree",
    )?;
    if diff_out.stdout.is_empty() {
        return Ok(None);
    }

    let numstat_out = run_git(
        {
            let mut cmd = git_cmd(&pre.repo_root, None);
            cmd.args([
                "diff",
                "--no-ext-diff",
                "--no-textconv",
                "--no-renames",
                "--numstat",
                "-z",
                &pre.pre_tree,
                &post_tree,
                "--",
            ]);
            cmd
        },
        "git diff --numstat between pre_tree and post_tree",
    )?;
    let (files, added, deleted) = parse_numstat_z(&numstat_out.stdout);
    let bytes = diff_out.stdout.len() as u64;
    let stat = CrewDiffStat {
        files,
        added,
        deleted,
        bytes,
        pre_tree: pre.pre_tree.clone(),
        post_tree,
    };

    let diff_path = attempt_dir.join("changes.diff");
    let stat_path = attempt_dir.join("diffstat.json");
    fs::write(&diff_path, capped_changes_diff(&diff_out.stdout))
        .with_context(|| format!("writing {}", diff_path.display()))?;
    let stat_bytes = serde_json::to_vec_pretty(&stat).context("serializing diffstat.json")?;
    fs::write(&stat_path, stat_bytes)
        .with_context(|| format!("writing {}", stat_path.display()))?;

    Ok(Some(CapturedCrewDiff {
        diff_path,
        stat_path,
        bytes,
        stat,
    }))
}

/// Keep the first `MAX_CHANGES_DIFF_BYTES` of a diff (cut at a line boundary)
/// and say so; `diffstat.json` still records the true size.
pub fn capped_changes_diff(raw: &[u8]) -> Vec<u8> {
    if raw.len() <= MAX_CHANGES_DIFF_BYTES {
        return raw.to_vec();
    }
    let mut head = &raw[..MAX_CHANGES_DIFF_BYTES];
    if let Some(pos) = head.iter().rposition(|&b| b == b'\n') {
        head = &head[..=pos];
    }
    let mut out = head.to_vec();
    out.extend_from_slice(
        format!(
            "\n[truncated by Zori: the diff is {} bytes; showing the first {}]\n",
            raw.len(),
            head.len()
        )
        .as_bytes(),
    );
    out
}

fn parse_numstat_z(raw: &[u8]) -> (usize, u64, u64) {
    let mut files = 0usize;
    let mut added = 0u64;
    let mut deleted = 0u64;
    for chunk in raw.split(|&b| b == 0) {
        if chunk.is_empty() {
            continue;
        }
        let text = String::from_utf8_lossy(chunk);
        let mut parts = text.split('\t');
        let Some(a) = parts.next() else { continue };
        let Some(d) = parts.next() else { continue };
        if parts.next().is_none() {
            continue;
        }
        files += 1;
        if let Ok(n) = a.parse::<u64>() {
            added = added.saturating_add(n);
        }
        if let Ok(n) = d.parse::<u64>() {
            deleted = deleted.saturating_add(n);
        }
    }
    (files, added, deleted)
}
