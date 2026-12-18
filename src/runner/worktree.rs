use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::ErrorKind;
use std::process::{Command, Output};

use serde::{Deserialize, Serialize};

use super::{super::*, RunArtifacts};

const CLEANUP: &str = "Zori keeps these worktrees and branches with the run. Save any results you want to keep, then remove the run directory to discard it. From each original repository, run git worktree prune --expire now, list its refs with git branch --list 'zori/<run-id>/*', and delete the listed branches with git branch -D <branch>.\n";

#[derive(Clone, Default)]
pub(super) struct Worktrees {
    git: Git,
    repos: Arc<StdMutex<BTreeMap<PathBuf, Arc<PinnedRepo>>>>,
}

struct PinnedRepo {
    base: std::result::Result<String, String>,
    add_lock: tokio::sync::Mutex<()>,
}

#[derive(Debug)]
pub(super) struct Repo {
    root: PathBuf,
    relative: PathBuf,
}

impl Repo {
    pub(super) fn probe(base: &Path) -> Result<Option<Self>> {
        Self::probe_with(base, Git::default())
    }

    fn probe_with(base: &Path, runner: Git) -> Result<Option<Self>> {
        if !base.is_dir() {
            return Ok(None);
        }
        let out = runner
            .output(git(base).args(["rev-parse", "--show-toplevel"]))
            .context("probing Git repository")?;
        if !out.status.success()
            && String::from_utf8_lossy(&out.stderr).contains("not a git repository")
        {
            return Ok(None);
        }
        let root = artifacts::absolute(&path_from_git(checked(out)?));
        let relative = base.strip_prefix(&root)?.to_path_buf();
        Ok(Some(Self { root, relative }))
    }

    pub(super) fn map_cwd(&self, path: &Path) -> PathBuf {
        if self.relative.as_os_str().is_empty() {
            path.to_path_buf()
        } else {
            path.join(&self.relative)
        }
    }
}

impl Worktrees {
    pub(super) fn probe(&self, base: &Path) -> Result<Option<Repo>> {
        Repo::probe_with(base, self.git)
    }

    pub(super) fn pin_flow(&self, art: &RunArtifacts, flow: &Flow) {
        let bases: std::collections::BTreeSet<_> = flow
            .tasks
            .iter()
            .filter(|task| super::wants_worktree(task))
            .map(|task| super::base_dir(&flow.cwd, task))
            .collect();
        for base in bases {
            if let Ok(Some(repo)) = self.probe(&base) {
                self.pin_repo(&art.manifest, &repo.root);
            }
        }
    }

    fn pin_repo(&self, manifest: &ManifestStore, root: &Path) -> Arc<PinnedRepo> {
        let mut repos = self.repos.lock().expect("worktree repos lock");
        repos
            .entry(root.to_path_buf())
            .or_insert_with(|| {
                let base = manifest.with_base_commits(|pins| {
                    if let Some(base) = pins.get(root) {
                        return Ok(base.clone());
                    }
                    let base = self
                        .git
                        .text(root, &["rev-parse", "--verify", "HEAD^{commit}"])?;
                    pins.insert(root.to_path_buf(), base.clone());
                    Ok(base)
                });
                if let Err(error) = self.git.run(git(root).args(["worktree", "prune"])) {
                    eprintln!(
                        "warning: pruning Git worktrees in {}: {error:#}",
                        root.display()
                    );
                }
                Arc::new(PinnedRepo {
                    base: base.map_err(|error| format!("{error:#}")),
                    add_lock: Default::default(),
                })
            })
            .clone()
    }

    pub(super) fn prepare(
        &self,
        art: &RunArtifacts,
        task: &Task,
        repo: Repo,
        fresh: bool,
        attempt_dir: &Path,
    ) -> Result<Checkout> {
        let pinned = self.pin_repo(&art.manifest, &repo.root);
        let base = pinned.base.clone().map_err(anyhow::Error::msg)?;
        let dirs = RunDirs::open(artifacts::absolute(art.dirs.root()));
        let root = dirs.worktree_dir(&task.id);
        anyhow::ensure!(
            !root.is_symlink(),
            "worktree path is a symlink: {}",
            root.display()
        );
        let branch = format!(
            "zori/{}/{}",
            art.dirs.run_id(),
            artifacts::sanitize_component(&task.id)
        );
        let task_dir = art.dirs.task_dir(&task.id);
        let lock = pinned.add_lock.blocking_lock();
        let existing = root.exists();
        if existing {
            let path = root.join(".git");
            anyhow::ensure!(
                path.is_file(),
                "{} is not a linked worktree",
                root.display()
            );
            anyhow::ensure!(
                self.probe(&root)?.is_some_and(|repo| repo.root == root),
                "{} is not the root of the expected linked checkout",
                root.display(),
            );
            let common = |cwd: &Path| -> Result<PathBuf> {
                let raw = self.git.run(git(cwd).args([
                    "rev-parse",
                    "--path-format=absolute",
                    "--git-common-dir",
                ]))?;
                Ok(artifacts::absolute(&path_from_git(raw)))
            };
            anyhow::ensure!(
                common(&root)? == common(&repo.root)?,
                "{} belongs to a different repository",
                root.display()
            );
        } else {
            anyhow::ensure!(fresh, "saved worktree {} is missing", root.display());
            fs::create_dir_all(root.parent().context("worktree parent")?)?;
            fs::write(root.parent().unwrap().join("README.md"), CLEANUP)?;
            self.git
                .run(git(&repo.root).args(add_args(&branch, &root, &base)))
                .with_context(|| format!("creating worktree {}", root.display()))?;
        }
        drop(lock);

        let cwd = repo.map_cwd(&root);
        let post_deps_tree = if fresh {
            None
        } else {
            fs::read_to_string(task_dir.join("post-deps.tree"))
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        };
        let mut checkout = Checkout {
            git: self.git,
            root,
            cwd,
            repo_root: repo.root.clone(),
            base,
            branch,
            post_deps_tree,
        };
        if fresh && existing {
            checkout.preserve_before_reset(&task_dir, attempt_dir)?;
            // Detach first so a fresh attempt never rewinds the last accepted
            // branch or a different branch the agent checked out.
            self.git.run(git(&checkout.root).args([
                "checkout",
                "--detach",
                "--force",
                &checkout.base,
            ]))?;
            self.git
                .run(git(&checkout.root).args(["reset", "--hard", &checkout.base]))?;
            self.git.run(git(&checkout.root).args(["clean", "-fdx"]))?;
        }
        if fresh {
            // A directory containing only untracked files can be the requested
            // starting cwd. Keep the location without importing its contents.
            anyhow::ensure!(
                checkout
                    .cwd
                    .ancestors()
                    .take_while(|p| *p != checkout.root)
                    .all(|p| !p.is_symlink()),
                "mapped cwd contains a symlink: {}",
                checkout.cwd.display()
            );
            fs::create_dir_all(&checkout.cwd)?;
        }
        checkout.cwd = checkout.cwd.canonicalize()?;
        anyhow::ensure!(
            checkout.cwd.starts_with(&checkout.root),
            "mapped cwd escaped the worktree"
        );
        Ok(checkout)
    }
}

fn add_args<'a>(branch: &'a str, path: &'a Path, base: &'a str) -> [&'a OsStr; 6] {
    // `-B`, not `-b`: when a checkout is lost or corrupted out from under a
    // run (operator cleanup, a crash mid-recovery), its branch survives in
    // the repository. Re-initialization must be able to recreate the
    // worktree instead of dying on "branch already exists" — the branch is
    // recreated at the pinned base either way, and a fresh initialization
    // resets everything underneath it regardless. Git still refuses if the
    // branch is genuinely checked out in another worktree.
    [
        "worktree".as_ref(),
        "add".as_ref(),
        "-B".as_ref(),
        branch.as_ref(),
        path.as_os_str(),
        base.as_ref(),
    ]
}

#[derive(Serialize)]
struct Provenance<'a> {
    mode: &'a str,
    repo_root: Option<&'a Path>,
    base_commit: Option<&'a str>,
    branch: Option<&'a str>,
    path: Option<&'a Path>,
    fallback: Option<&'a str>,
}

impl Provenance<'_> {
    fn write(&self, dir: &Path) -> Result<()> {
        artifacts::write_atomic(
            &dir.join("worktree.json"),
            &serde_json::to_vec_pretty(self)?,
        )
    }
}

pub(super) fn record_legacy(dir: &Path, mode: &str, fallback: Option<&str>) -> Result<()> {
    Provenance {
        mode,
        repo_root: None,
        base_commit: None,
        branch: None,
        path: None,
        fallback,
    }
    .write(dir)
}

/// Stamp the workspace as never-fully-prepared. Unlike a missing record —
/// which legacy pre-workspace runs also produce — this is positive evidence
/// that the latest preparation attempt failed, so historical successful
/// attempts must not reactivate the original-cwd legacy resume.
pub(super) fn record_incomplete(dir: &Path) -> Result<()> {
    Provenance {
        mode: "incomplete",
        repo_root: None,
        base_commit: None,
        branch: None,
        path: None,
        fallback: None,
    }
    .write(dir)
}

#[derive(Deserialize)]
pub(super) struct SavedMode {
    pub mode: String,
    pub fallback: Option<String>,
}

pub(super) fn saved_mode(dir: &Path) -> Result<Option<SavedMode>> {
    match fs::read(dir.join("worktree.json")) {
        Ok(raw) => Ok(Some(serde_json::from_slice(&raw)?)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

#[derive(Clone)]
pub(in crate::runner) struct Checkout {
    git: Git,
    pub(super) root: PathBuf,
    pub(super) cwd: PathBuf,
    repo_root: PathBuf,
    base: String,
    branch: String,
    /// Git tree OID recorded right after applying upstream dependency patches
    /// (so `delta.patch` captures only this node's own edits).
    post_deps_tree: Option<String>,
}

#[derive(Debug)]
pub(in crate::runner) struct PatchConflict {
    upstream: String,
    cause: anyhow::Error,
}

impl std::fmt::Display for PatchConflict {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "patch-conflict applying '{}': {:#}",
            self.upstream, self.cause
        )
    }
}

impl std::error::Error for PatchConflict {}

impl Checkout {
    /// Undo an incomplete preparation: dependency patches that applied before
    /// a conflict are rolled back to the pinned base, so the worktree no
    /// longer carries a partial upstream state nobody recorded. The agent
    /// never ran here — the workspace content is purely inherited patches —
    /// so nothing of value is lost.
    pub(super) fn rollback_to_base(&self) -> Result<()> {
        self.git
            .run(git(&self.root).args(["checkout", "--detach", "--force", &self.base]))?;
        self.git
            .run(git(&self.root).args(["reset", "--hard", &self.base]))?;
        self.git.run(git(&self.root).args(["clean", "-fdx"]))?;
        Ok(())
    }

    /// Record the workspace as fully prepared. This must only run after the
    /// dependency patches applied cleanly: the mere existence of
    /// `worktree.json` is what later continuations take as proof that the
    /// worktree already carries its inherited upstream edits. Writing it at
    /// allocation time let a patch-conflict failure masquerade as a prepared
    /// workspace, so the next continue skipped `apply_dependencies` and ran
    /// with only the patches that happened to apply before the conflict.
    pub(super) fn record_provenance(&self, task_dir: &Path) -> Result<()> {
        let provenance = Provenance {
            mode: "worktree",
            repo_root: Some(&self.repo_root),
            base_commit: Some(&self.base),
            branch: Some(&self.branch),
            path: Some(&self.cwd),
            fallback: None,
        };
        provenance.write(task_dir)?;
        fs::write(task_dir.join("branch"), format!("{}\n", self.branch))?;
        fs::write(task_dir.join("base"), format!("{}\n", self.base))?;
        Ok(())
    }

    /// A failed Git apply is atomic (we deliberately omit --reject).
    /// Applies each ancestor's incremental `delta.patch` when present (falling
    /// back to cumulative `result.patch` for legacy runs) and records the
    /// resulting post-dependency Git tree so this node's own `delta.patch`
    /// never re-exports inherited upstream edits.
    pub(super) fn apply_dependencies(
        &mut self,
        dirs: &RunDirs,
        task_dir: &Path,
        deps: Vec<(String, bool)>,
    ) -> Result<Vec<String>> {
        let mut skipped = Vec::new();
        for (upstream, optional) in deps {
            let up_dir = dirs.task_dir(&upstream);
            let delta = artifacts::absolute(&up_dir.join("delta.patch"));
            let (patch, is_fallback) = match fs::metadata(&delta) {
                Ok(meta) if meta.len() == 0 => continue,
                Ok(_) => (delta, false),
                Err(e) if e.kind() == ErrorKind::NotFound => {
                    let legacy = artifacts::absolute(&up_dir.join("result.patch"));
                    match fs::metadata(&legacy) {
                        Ok(meta) if meta.len() == 0 => continue,
                        Err(e) if e.kind() == ErrorKind::NotFound => continue,
                        Err(e) => {
                            return Err(e).with_context(|| format!("reading {}", legacy.display()))
                        }
                        Ok(_) => (legacy, true),
                    }
                }
                Err(e) => return Err(e).with_context(|| format!("reading {}", delta.display())),
            };
            if let Err(cause) = self
                .git
                .run(git(&self.root).args(["apply", "--index", "--"]).arg(&patch))
            {
                // Defense-in-depth for legacy cumulative patches: if the exact
                // patch is already reflected in the worktree, skip it cleanly
                // rather than failing with a false diamond conflict.
                if is_fallback
                    && self
                        .git
                        .run(
                            git(&self.root)
                                .args(["apply", "--reverse", "--check", "--"])
                                .arg(&patch),
                        )
                        .is_ok()
                {
                    continue;
                }
                if !optional {
                    return Err(PatchConflict { upstream, cause }.into());
                }
                skipped.push(upstream);
            }
        }
        let tree = text_git(self.git.run(git(&self.root).arg("write-tree"))?)?;
        self.post_deps_tree = Some(tree.clone());
        fs::create_dir_all(task_dir)?;
        artifacts::write_atomic(&task_dir.join("post-deps.tree"), tree.as_bytes())?;
        Ok(skipped)
    }

    pub(super) fn capture(&self, attempt_dir: &Path) -> Result<()> {
        let (patch, stat) = self.capture_contents()?;
        let delta = self.capture_delta()?;
        write_capture(attempt_dir, &patch, &delta, &stat)
    }

    fn preserve_before_reset(&self, task_dir: &Path, attempt_dir: &Path) -> Result<()> {
        let (patch, stat) = self.capture_contents()?;
        if patch.is_empty() || already_captured(task_dir, &patch)? {
            return Ok(());
        }
        // A killed server may have left edits without an attempt artifact.
        // Archive any such work before a fresh attempt discards the tree.
        let backup = attempt_dir.join("before-reset");
        fs::create_dir_all(&backup)?;
        write_capture(&backup, &patch, &patch, &stat)
    }

    /// Capture only this node's own changes relative to the post-dependency
    /// tree recorded right before the agent ran. Read-only nodes (e.g. review
    /// tasks) produce an empty delta so diamond joins never conflict.
    fn capture_delta(&self) -> Result<Vec<u8>> {
        let baseline = self.post_deps_tree.as_deref().unwrap_or(&self.base);
        self.git.run(git(&self.root).args([
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--no-renames",
            "--submodule=short",
            "--src-prefix=a/",
            "--dst-prefix=b/",
            "--no-color",
            "--binary",
            baseline,
            "--",
        ]))
    }

    fn capture_contents(&self) -> Result<(Vec<u8>, DiffStat)> {
        let mut untracked = paths(&self.git.run(git(&self.root).args([
            "ls-files",
            "--others",
            "--exclude-standard",
            "-z",
        ]))?);
        // Intent-to-add entries from a prior turn still belong to the untracked
        // list. Git reports them as index-to-worktree additions.
        untracked.extend(paths(&self.git.run(git(&self.root).args([
            "diff",
            "--name-only",
            "-z",
            "--diff-filter=A",
            "--ita-invisible-in-index",
        ]))?));
        untracked.sort();
        untracked.dedup();
        self.git.run(git(&self.root).args(["add", "-AN"]))?;
        let mut diff = git(&self.root);
        diff.args([
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--no-renames",
            "--submodule=short",
            "--src-prefix=a/",
            "--dst-prefix=b/",
            "--no-color",
        ]);
        let patch = self.git.run(diff.args(["--binary", &self.base, "--"]))?;
        let numstat = self.git.run(git(&self.root).args([
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--no-renames",
            "--numstat",
            "-z",
            &self.base,
            "--",
        ]))?;
        let stat = DiffStat::from_git(&numstat, &patch, untracked);
        Ok((patch, stat))
    }

    /// Preserve the exact accepted patch on the named branch, including edits
    /// the agent never staged. A disposable index leaves the live index alone
    /// until the accepted ref exists.
    pub(super) fn publish(&self, task_dir: &Path, attempt_dir: &Path) -> Result<()> {
        let patch_path = artifacts::absolute(&attempt_dir.join("changes.patch"));
        let patch = fs::read(&patch_path)?;
        let stat = fs::read(attempt_dir.join("diffstat.json"))?;
        let index = artifacts::absolute(&attempt_dir.join("publish.index"));
        let tree = (|| {
            let mut cmd = git(&self.root);
            self.git.run(
                cmd.env("GIT_INDEX_FILE", &index)
                    .args(["read-tree", &self.base]),
            )?;
            if !patch.is_empty() {
                self.git.run(
                    git(&self.root)
                        .env("GIT_INDEX_FILE", &index)
                        .args(["apply", "--cached", "--whitespace=nowarn", "--"])
                        .arg(&patch_path),
                )?;
            }
            text_git(
                self.git.run(
                    git(&self.root)
                        .env("GIT_INDEX_FILE", &index)
                        .arg("write-tree"),
                )?,
            )
        })();
        let _ = fs::remove_file(index);
        let tree = tree?;
        let branch = format!("refs/heads/{}", self.branch);
        let old = self
            .git
            .text(&self.root, &["rev-parse", "--verify", &branch])?;
        let attached = self
            .git
            .text(&self.root, &["symbolic-ref", "-q", "HEAD"])
            .ok();
        let head = self
            .git
            .text(&self.root, &["rev-parse", "--verify", "HEAD"])?;
        let parent = if attached.as_deref().is_none_or(|r| r == branch) {
            &head
        } else {
            &self.base
        };
        let parent_tree = self
            .git
            .text(&self.root, &["rev-parse", &format!("{parent}^{{tree}}")])?;
        let commit = if tree == parent_tree {
            parent.clone()
        } else {
            text_git(
                self.git.run(
                    git(&self.root)
                        .env("GIT_AUTHOR_NAME", "Zori")
                        .env("GIT_AUTHOR_EMAIL", "zori@localhost")
                        .env("GIT_COMMITTER_NAME", "Zori")
                        .env("GIT_COMMITTER_EMAIL", "zori@localhost")
                        .args([
                            "commit-tree",
                            &tree,
                            "--no-gpg-sign",
                            "-p",
                            parent,
                            "-m",
                            "Record Zori task result",
                        ]),
                )?,
            )?
        };
        self.git
            .run(git(&self.root).args(["update-ref", &branch, &commit, &old]))?;
        if attached.as_deref().is_none_or(|r| r == branch) {
            self.git.run(git(&self.root).args(["read-tree", &commit]))?;
            if attached.is_none() {
                self.git
                    .run(git(&self.root).args(["symbolic-ref", "HEAD", &branch]))?;
            }
        }
        artifacts::write_task_result(task_dir, &patch, &stat)?;
        let delta_path = attempt_dir.join("delta.patch");
        let delta = match fs::read(&delta_path) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == ErrorKind::NotFound => patch,
            Err(e) => return Err(e.into()),
        };
        artifacts::write_atomic(&task_dir.join("delta.patch"), &delta)
    }
}

fn write_capture(dir: &Path, patch: &[u8], delta: &[u8], stat: &DiffStat) -> Result<()> {
    artifacts::write_atomic(&dir.join("changes.patch"), patch)?;
    artifacts::write_atomic(&dir.join("delta.patch"), delta)?;
    artifacts::write_atomic(
        &dir.join("diffstat.json"),
        &serde_json::to_vec_pretty(stat)?,
    )
}

fn already_captured(task_dir: &Path, patch: &[u8]) -> Result<bool> {
    for entry in fs::read_dir(task_dir)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            let candidate = entry.path().join("changes.patch");
            match fs::read(candidate) {
                Ok(raw) if raw == patch => return Ok(true),
                Ok(_) => {}
                Err(error) if error.kind() == ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
        }
    }
    Ok(false)
}

#[derive(Serialize, Debug)]
struct DiffStat {
    paths: Vec<String>,
    files: usize,
    additions: u64,
    deletions: u64,
    untracked: Vec<String>,
    hunks: Vec<Hunk>,
}

#[derive(Serialize, Debug, PartialEq, Eq)]
struct Hunk {
    base_lines: [u64; 2],
    file: String,
    lines: [u64; 2],
}

impl DiffStat {
    fn from_git(numstat: &[u8], patch: &[u8], untracked: Vec<String>) -> Self {
        let mut paths = Vec::new();
        let (mut additions, mut deletions) = (0, 0);
        for line in numstat.split(|&b| b == 0).filter(|line| !line.is_empty()) {
            let mut fields = line.splitn(3, |&b| b == b'\t');
            let mut count = || {
                fields
                    .next()
                    .and_then(|n| std::str::from_utf8(n).ok())
                    .and_then(|n| n.parse::<u64>().ok())
                    .unwrap_or(0)
            };
            additions += count();
            deletions += count();
            if let Some(path) = fields.next() {
                paths.push(String::from_utf8_lossy(path).into_owned());
            }
        }
        Self {
            files: paths.len(),
            paths,
            additions,
            deletions,
            untracked,
            hunks: patch_hunks(patch),
        }
    }
}

fn patch_hunks(patch: &[u8]) -> Vec<Hunk> {
    let mut hunks = Vec::new();
    let mut file = None;
    let mut headers = false;
    for line in patch.split(|&b| b == b'\n') {
        if line.starts_with(b"diff --git ") {
            file = None;
            headers = true;
        } else if headers {
            if let Some(path) = line.strip_prefix(b"--- ") {
                file = patch_path(path);
            } else if let Some(path) = line.strip_prefix(b"+++ ") {
                file = patch_path(path).or(file);
                headers = false;
            }
        } else if line.starts_with(b"@@ ") {
            if let (Some(file), Some(base_lines), Some(lines)) =
                (&file, hunk_lines(line, 1, '-'), hunk_lines(line, 2, '+'))
            {
                hunks.push(Hunk {
                    file: file.clone(),
                    base_lines,
                    lines,
                });
            }
        }
    }
    hunks
}

fn hunk_lines(line: &[u8], field: usize, prefix: char) -> Option<[u64; 2]> {
    let range = line.split(|byte| *byte == b' ').nth(field)?;
    let mut range = std::str::from_utf8(range)
        .ok()?
        .strip_prefix(prefix)?
        .split(',');
    let start = range.next()?.parse::<u64>().ok()?;
    let count = range.next().map_or(Some(1), |n| n.parse::<u64>().ok())?;
    Some([start, start + count.saturating_sub(1)])
}

fn patch_path(raw: &[u8]) -> Option<String> {
    let raw = raw.strip_suffix(b"\t").unwrap_or(raw);
    let unquoted;
    let path = if let Some(quoted) = raw.strip_prefix(b"\"").and_then(|p| p.strip_suffix(b"\"")) {
        unquoted = unquote_git(quoted)?;
        &unquoted
    } else {
        raw
    };
    let path = path
        .strip_prefix(b"a/")
        .or_else(|| path.strip_prefix(b"b/"))?;
    Some(String::from_utf8_lossy(path).into_owned())
}

fn unquote_git(quoted: &[u8]) -> Option<Vec<u8>> {
    let mut bytes = quoted.iter().copied();
    let mut result = Vec::new();
    while let Some(byte) = bytes.next() {
        result.push(if byte == b'\\' {
            match bytes.next()? {
                b'a' => 7,
                b'b' => 8,
                b't' => b'\t',
                b'n' => b'\n',
                b'v' => 11,
                b'f' => 12,
                b'r' => b'\r',
                b'\\' => b'\\',
                b'"' => b'"',
                first @ b'0'..=b'3' => {
                    let digit = |b: u8| (b'0'..=b'7').contains(&b).then(|| b - b'0');
                    (first - b'0') * 64 + digit(bytes.next()?)? * 8 + digit(bytes.next()?)?
                }
                _ => return None,
            }
        } else {
            byte
        });
    }
    Some(result)
}

fn paths(raw: &[u8]) -> Vec<String> {
    raw.split(|&b| b == 0)
        .filter(|p| !p.is_empty())
        .map(|p| String::from_utf8_lossy(p).into_owned())
        .collect()
}

fn git(cwd: &Path) -> Command {
    let mut cmd = Command::new("git");
    // The server may itself have been launched by Git (e.g. from a hook).
    // These inherited variables otherwise redirect operations to that tree.
    for key in [
        "GIT_DIR",
        "GIT_COMMON_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_PREFIX",
    ] {
        cmd.env_remove(key);
    }
    crate::auth::scrub_std_command(&mut cmd);
    cmd.arg("-C").arg(cwd).env("LC_ALL", "C");
    cmd
}

fn path_from_git(mut raw: Vec<u8>) -> PathBuf {
    if raw.last() == Some(&b'\n') {
        raw.pop();
    }
    #[cfg(unix)]
    let path = {
        use std::os::unix::ffi::OsStringExt;
        OsString::from_vec(raw)
    };
    #[cfg(not(unix))]
    let path = OsString::from(String::from_utf8_lossy(&raw).as_ref());
    PathBuf::from(path)
}

fn checked(out: Output) -> Result<Vec<u8>> {
    anyhow::ensure!(
        out.status.success(),
        "git {}: {}",
        out.status,
        String::from_utf8_lossy(&out.stderr).trim()
    );
    Ok(out.stdout)
}

#[derive(Clone, Copy)]
struct Git {
    execute: fn(&mut Command) -> std::io::Result<Output>,
}

impl Default for Git {
    fn default() -> Self {
        Self {
            execute: Command::output,
        }
    }
}

impl Git {
    fn output(self, cmd: &mut Command) -> std::io::Result<Output> {
        (self.execute)(cmd)
    }

    fn run(self, cmd: &mut Command) -> Result<Vec<u8>> {
        checked(
            self.output(cmd)
                .with_context(|| format!("starting Git in {:?}", cmd.get_args().nth(1)))?,
        )
    }

    fn text(self, cwd: &Path, args: &[&str]) -> Result<String> {
        text_git(self.run(git(cwd).args(args))?)
    }
}

fn text_git(raw: Vec<u8>) -> Result<String> {
    Ok(String::from_utf8(raw)?.trim().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probe_reports_when_git_cannot_start() {
        let runner = Git {
            execute: |_| Err(std::io::Error::from(ErrorKind::NotFound)),
        };
        let error = Repo::probe_with(Path::new("."), runner).unwrap_err();
        assert!(error.to_string().contains("probing Git repository"));
    }

    #[test]
    fn hunk_index_uses_post_image_ranges_and_keeps_deleted_paths() {
        let patch = b"diff --git \"a/a\\tb\" \"b/a\\tb\"\n\
--- \"a/a\\tb\"\n\
+++ \"b/a\\tb\"\n\
@@ -2,2 +2,4 @@\n\
diff --git a/deleted b/deleted\n\
--- a/deleted\n\
+++ /dev/null\n\
@@ -1,2 +0,0 @@\n";
        assert_eq!(
            patch_hunks(patch),
            [
                Hunk {
                    file: "a\tb".into(),
                    lines: [2, 5],
                    base_lines: [2, 3],
                },
                Hunk {
                    file: "deleted".into(),
                    lines: [0, 0],
                    base_lines: [1, 2],
                },
            ]
        );
    }
}
