//! Non-invasive Git diff capture for Crew shared-cwd executions (§6.2).
//!
//! Uses a disposable `GIT_INDEX_FILE` (`pre.index` / `post.index`) inside the
//! attempt directory and spawns `git` directly so the user's real `.git/index`
//! is never touched, external `GIT_*` overrides from the environment cannot
//! spoof the capture, and only changes made during this specific invocation
//! appear in `changes.diff` — even inside a dirty working tree.

use std::collections::BTreeSet;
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
    pub pre_head: Option<String>,
    pub pre_refs: BTreeSet<String>,
}

/// Result of capturing a post-invocation diff.
#[derive(Debug, Clone)]
pub struct CapturedCrewDiff {
    pub diff_path: Option<PathBuf>,
    pub stat_path: PathBuf,
    pub bytes: u64,
    pub stat: CrewDiffStat,
    pub upstream: Option<CrewUpstreamCapture>,
}

/// Upstream commits that became reachable during the invocation. The JSON file
/// intentionally stays small and contains only commit ids; the in-memory copy
/// also carries the attribution outcome used by the scheduler's chat note.
#[derive(Debug, Clone)]
pub struct CrewUpstreamCapture {
    pub path: PathBuf,
    pub imported: Vec<String>,
    pub own_commits: Vec<String>,
    pub newest_tip: Option<String>,
    pub pre_head: Option<String>,
    pub attribution_failed: bool,
}

impl CrewUpstreamCapture {
    /// Short human-readable marker for the automatic Team Chat result.
    pub fn chat_marker(&self) -> String {
        let count = self.imported.len();
        let noun = if count == 1 { "commit" } else { "commits" };
        let tip = self
            .newest_tip
            .as_deref()
            .or(self.imported.first().map(String::as_str));
        let range = match (self.pre_head.as_deref(), tip) {
            (Some(base), Some(tip)) => format!(" {}..{}", short_oid(base), short_oid(tip)),
            (None, Some(tip)) => format!(" ..{}", short_oid(tip)),
            _ => String::new(),
        };
        if self.attribution_failed {
            format!(
                "[pulled {count} upstream {noun}{range}; changes.diff omitted: attribution conflict]"
            )
        } else {
            format!("[pulled {count} upstream {noun}{range}]")
        }
    }
}

fn short_oid(oid: &str) -> &str {
    oid.get(..7).unwrap_or(oid)
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CrewDiffStat {
    pub files: usize,
    pub added: u64,
    pub deleted: u64,
    pub bytes: u64,
    pub pre_tree: String,
    pub post_tree: String,
    #[serde(default)]
    pub includes_upstream: bool,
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

fn stdout_lines(out: &[u8]) -> Vec<String> {
    String::from_utf8_lossy(out)
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_string)
        .collect()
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

fn head_oid(repo_root: &Path) -> Result<Option<String>> {
    let out = git_cmd(repo_root, None)
        .args(["rev-parse", "--verify", "--quiet", "HEAD"])
        .output()
        .context("reading HEAD for crew diff capture")?;
    if !out.status.success() {
        return Ok(None);
    }
    Ok(String::from_utf8_lossy(&out.stdout)
        .lines()
        .next()
        .map(str::trim)
        .filter(|oid| !oid.is_empty())
        .map(str::to_string))
}

fn ref_object_ids(repo_root: &Path, patterns: &[&str]) -> Result<BTreeSet<String>> {
    let out = run_git(
        {
            let mut cmd = git_cmd(repo_root, None);
            cmd.args(["for-each-ref", "--format=%(objectname)"])
                .args(patterns);
            cmd
        },
        "git for-each-ref for crew diff capture",
    )?;
    Ok(stdout_lines(&out.stdout).into_iter().collect())
}

fn rev_list_excluding(
    repo_root: &Path,
    tip: &str,
    negative_tips: &BTreeSet<String>,
) -> Result<Vec<String>> {
    let out = run_git(
        {
            let mut cmd = git_cmd(repo_root, None);
            cmd.args(["rev-list", "--topo-order", tip]);
            if !negative_tips.is_empty() {
                cmd.arg("--not").args(negative_tips.iter());
            }
            cmd
        },
        "git rev-list for crew upstream attribution",
    )?;
    Ok(stdout_lines(&out.stdout))
}

/// Snapshot the entire working tree of `repo_root` into a temporary index file
/// and return the resulting Git tree OID, deleting the temp index afterwards.
fn snapshot_tree(repo_root: &Path, index_path: &Path) -> Result<String> {
    let _ = fs::remove_file(index_path);
    let result = (|| -> Result<String> {
        if head_oid(repo_root)?.is_some() {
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
    let pre_head = head_oid(&repo_root)?;
    let pre_refs = ref_object_ids(&repo_root, &[])?;
    Ok(Some(PreDiffSnapshot {
        repo_root,
        pre_tree,
        pre_head,
        pre_refs,
    }))
}

struct DetectedUpstreamCommits {
    imported: Vec<String>,
    own_commits: Vec<String>,
    newest_tip: Option<String>,
}

fn detect_upstream_commits(
    pre: &PreDiffSnapshot,
    post_head: Option<&str>,
) -> Result<Option<DetectedUpstreamCommits>> {
    let Some(post_head) = post_head else {
        return Ok(None);
    };

    let mut pre_negative = BTreeSet::new();
    if let Some(pre_head) = &pre.pre_head {
        pre_negative.insert(pre_head.clone());
    }
    let new_reachable = rev_list_excluding(&pre.repo_root, post_head, &pre_negative)?;
    if new_reachable.is_empty() {
        return Ok(None);
    }

    let post_foreign_refs = ref_object_ids(&pre.repo_root, &["refs/remotes", "refs/tags"])?;
    let mut foreign_tips = pre.pre_refs.clone();
    foreign_tips.extend(post_foreign_refs);
    let mut own_negative = pre_negative;
    own_negative.extend(foreign_tips);
    let own_commits = rev_list_excluding(&pre.repo_root, post_head, &own_negative)?;
    let own: BTreeSet<&str> = own_commits.iter().map(String::as_str).collect();
    let imported: Vec<String> = new_reachable
        .into_iter()
        .filter(|oid| !own.contains(oid.as_str()))
        .collect();
    if imported.is_empty() {
        return Ok(None);
    }

    // `rev-list --topo-order` emits descendants before their parents, so after
    // removing own commits the first imported entry is an imported tip. With
    // several independent upstream lines this is the newest-looking tip git
    // chose; the one-tip attribution rule is deliberate in ADR §6.
    let newest_tip = imported.first().cloned();
    Ok(Some(DetectedUpstreamCommits {
        imported,
        own_commits,
        newest_tip,
    }))
}

/// Build the synthetic baseline described in ADR §6: the pre-invocation dirty
/// tree with the imported upstream tip three-way-applied on top of `pre_head`.
/// `git read-tree -m` can exit successfully while leaving unmerged entries, so
/// success is defined by whether `write-tree` can materialize the result.
fn upstream_attribution_base(
    repo_root: &Path,
    index_path: &Path,
    pre_head: &str,
    pre_tree: &str,
    imported_tip: &str,
) -> Option<String> {
    let _ = fs::remove_file(index_path);
    let result = (|| {
        let read = git_cmd(repo_root, Some(index_path))
            .args(["read-tree", "-m", "-i", pre_head, pre_tree, imported_tip])
            .output()
            .ok()?;
        if !read.status.success() {
            return None;
        }
        let write = git_cmd(repo_root, Some(index_path))
            .arg("write-tree")
            .output()
            .ok()?;
        if !write.status.success() {
            return None;
        }
        let tree = String::from_utf8_lossy(&write.stdout).trim().to_string();
        (!tree.is_empty()).then_some(tree)
    })();
    let _ = fs::remove_file(index_path);
    result
}

fn diff_bytes(
    repo_root: &Path,
    base_tree: &str,
    post_tree: &str,
    numstat: bool,
) -> Result<Vec<u8>> {
    let mut cmd = git_cmd(repo_root, None);
    cmd.args(["diff", "--no-ext-diff", "--no-textconv", "--no-renames"]);
    if numstat {
        cmd.args(["--numstat", "-z"]);
    } else {
        cmd.args([
            "--submodule=short",
            "--src-prefix=a/",
            "--dst-prefix=b/",
            "--no-color",
            "--binary",
        ]);
    }
    cmd.args([base_tree, post_tree, "--"]);
    let context = if numstat {
        "git diff --numstat between attribution base and post_tree"
    } else {
        "git diff between attribution base and post_tree"
    };
    Ok(run_git(cmd, context)?.stdout)
}

/// Capture the post-invocation Git working-tree snapshot and, if anything
/// changed relative to `pre`, write `<attempt_dir>/changes.diff` and
/// `<attempt_dir>/diffstat.json`. Returns `Ok(None)` when neither own nor
/// upstream changes occurred. If upstream commits were imported, writes
/// `<attempt_dir>/upstream.json` even when the own-change diff is empty.
pub fn capture_post_diff(
    pre: &PreDiffSnapshot,
    attempt_dir: &Path,
) -> Result<Option<CapturedCrewDiff>> {
    let post_index = attempt_dir.join("post.index");
    let post_tree = snapshot_tree(&pre.repo_root, &post_index)?;
    let post_head = head_oid(&pre.repo_root)?;
    let detected = detect_upstream_commits(pre, post_head.as_deref())?;

    if detected.is_none() && post_tree == pre.pre_tree {
        return Ok(None);
    }

    let mut attribution_base = pre.pre_tree.clone();
    let mut attribution_failed = false;
    if let Some(ref detected_upstream) = detected {
        let merged = match (&pre.pre_head, &detected_upstream.newest_tip) {
            (Some(pre_head), Some(tip)) => upstream_attribution_base(
                &pre.repo_root,
                &attempt_dir.join("attribution.index"),
                pre_head,
                &pre.pre_tree,
                tip,
            ),
            _ => None,
        };
        if let Some(base) = merged {
            attribution_base = base;
        } else {
            attribution_failed = true;
        }
    }

    let (raw_diff, files, added, deleted) = if !attribution_failed && post_tree != attribution_base
    {
        let raw_diff = diff_bytes(&pre.repo_root, &attribution_base, &post_tree, false)?;
        let numstat = diff_bytes(&pre.repo_root, &attribution_base, &post_tree, true)?;
        let (files, added, deleted) = parse_numstat_z(&numstat);
        (raw_diff, files, added, deleted)
    } else {
        (Vec::new(), 0, 0, 0)
    };

    if detected.is_none() && raw_diff.is_empty() {
        return Ok(None);
    }

    let diff_path = attempt_dir.join("changes.diff");
    let write_diff = detected.is_some() || !raw_diff.is_empty();
    let diff_path = if !attribution_failed && write_diff {
        fs::write(&diff_path, capped_changes_diff(&raw_diff))
            .with_context(|| format!("writing {}", diff_path.display()))?;
        Some(diff_path)
    } else {
        None
    };

    let (upstream, includes_upstream) = if let Some(detected_upstream) = detected {
        let DetectedUpstreamCommits {
            imported,
            own_commits,
            newest_tip,
        } = detected_upstream;
        let upstream_path = attempt_dir.join("upstream.json");
        let upstream_json = serde_json::json!({
            "imported": imported,
            "own_commits": own_commits,
        });
        let upstream_bytes =
            serde_json::to_vec_pretty(&upstream_json).context("serializing upstream.json")?;
        fs::write(&upstream_path, upstream_bytes)
            .with_context(|| format!("writing {}", upstream_path.display()))?;
        (
            Some(CrewUpstreamCapture {
                path: upstream_path,
                imported,
                own_commits,
                newest_tip,
                pre_head: pre.pre_head.clone(),
                attribution_failed,
            }),
            attribution_failed,
        )
    } else {
        (None, false)
    };

    let bytes = raw_diff.len() as u64;
    let stat = CrewDiffStat {
        files,
        added,
        deleted,
        bytes,
        pre_tree: pre.pre_tree.clone(),
        post_tree,
        includes_upstream,
    };
    let stat_path = attempt_dir.join("diffstat.json");
    let stat_bytes = serde_json::to_vec_pretty(&stat).context("serializing diffstat.json")?;
    fs::write(&stat_path, stat_bytes)
        .with_context(|| format!("writing {}", stat_path.display()))?;

    Ok(Some(CapturedCrewDiff {
        diff_path,
        stat_path,
        bytes,
        stat,
        upstream,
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
