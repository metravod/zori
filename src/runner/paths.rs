use super::*;

#[path = "worktree.rs"]
mod worktree;
pub(super) use worktree::PatchConflict;
use worktree::{Checkout, Repo, Worktrees};

/// Everything the artifact layer needs while a run executes: the run's
/// directory tree, its manifest, and the project dir agents are pointed at.
/// Bundled once per run and cloned into each spawned task.
#[derive(Clone)]
pub struct RunArtifacts {
    pub dirs: RunDirs,
    pub manifest: ManifestStore,
    pub project_dir: Option<PathBuf>,
    worktrees: Worktrees,
}

impl RunArtifacts {
    /// Adopt an existing run directory (the tracked engine, incl. reloads):
    /// the manifest is loaded when present, initialised when the run predates
    /// manifests — old flat artifacts stay untouched on disk.
    pub(super) fn adopt(
        out_dir: &Path,
        flow: &Flow,
        plan: &ExecutionPlan,
        inputs: &HashMap<String, String>,
    ) -> Result<Self> {
        let dirs = RunDirs::open(out_dir.to_path_buf());
        let run_id = dirs.run_id();
        let manifest = Self::init_manifest(&dirs, &run_id, flow, plan, inputs)?;
        let project_dir = project_dir_of(flow);
        let art = RunArtifacts {
            dirs,
            manifest,
            project_dir,
            worktrees: Worktrees::default(),
        };
        art.worktrees.pin_flow(&art, flow);
        Ok(art)
    }

    fn init_manifest(
        dirs: &RunDirs,
        run_id: &str,
        flow: &Flow,
        plan: &ExecutionPlan,
        inputs: &HashMap<String, String>,
    ) -> Result<ManifestStore> {
        let inputs_btree: BTreeMap<String, String> =
            inputs.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
        let m = artifacts::Manifest::new(
            run_id,
            &flow.name,
            flow.cwd.as_deref().map(artifacts::absolute),
            &inputs_btree,
            &plan.levels,
        );
        // Fresh runs rewrite; reloaded runs keep what previous attempts wrote.
        if dirs.manifest_path().is_file() {
            ManifestStore::load_or_init(dirs, m)
        } else {
            ManifestStore::init(dirs, m)
        }
    }
}

pub(crate) fn effective_cwd(
    flow_cwd: &Option<PathBuf>,
    task: &Task,
    work: Option<&Path>,
) -> Result<(PathBuf, Option<PathBuf>)> {
    if let Some(c) = &task.cwd {
        let abs = artifacts::absolute(c);
        return Ok((abs.clone(), Some(abs)));
    }
    if task.workspace == Some(Workspace::Flow) {
        return Ok((base_dir(flow_cwd, task), None));
    }
    let abs = artifacts::absolute(work.context("workspace: task needs the run's work dir")?);
    Ok((abs.clone(), Some(abs)))
}

fn base_dir(flow_cwd: &Option<PathBuf>, task: &Task) -> PathBuf {
    task.cwd.as_deref().or(flow_cwd.as_deref()).map_or_else(
        || std::env::current_dir().unwrap_or_default(),
        artifacts::absolute,
    )
}

pub(super) fn inherits_patches(task: &Task) -> bool {
    // Analysis nodes compare independent results, including competing edits.
    !matches!(task.view.as_deref(), Some("compare" | "derby"))
}

fn wants_worktree(task: &Task) -> bool {
    matches!(task.workspace, None | Some(Workspace::Worktree))
}

pub(super) struct AttemptWorkspace {
    pub cwd: PathBuf,
    pub flag: Option<PathBuf>,
    pub work: PathBuf,
    pub checkout: Option<Checkout>,
    pub fallback: Option<String>,
    pub skipped_patches: Vec<String>,
}

pub(super) struct Captured {
    checkout: Checkout,
    attempt_dir: PathBuf,
}

impl Captured {
    pub(super) async fn publish(self, task_dir: PathBuf) -> Result<()> {
        tokio::task::spawn_blocking(move || self.checkout.publish(&task_dir, &self.attempt_dir))
            .await
            .context("publishing worktree result")?
    }
}

pub(super) async fn capture(
    checkout: Option<Checkout>,
    attempt_dir: &Path,
) -> Result<Option<Captured>> {
    let Some(checkout) = checkout else {
        return Ok(None);
    };
    let attempt_dir = attempt_dir.to_path_buf();
    tokio::task::spawn_blocking(move || {
        checkout.capture(&attempt_dir)?;
        Ok(Some(Captured {
            checkout,
            attempt_dir,
        }))
    })
    .await
    .context("capturing worktree result")?
}

impl RunArtifacts {
    pub(super) async fn prepare_workspace(
        &self,
        flow_cwd: Option<PathBuf>,
        task: Task,
        deps: Vec<(String, bool)>,
        fresh: bool,
        attempt_dir: PathBuf,
    ) -> Result<AttemptWorkspace> {
        let art = self.clone();
        tokio::task::spawn_blocking(move || {
            art.prepare(&flow_cwd, &task, deps, fresh, &attempt_dir)
        })
        .await
        .context("workspace worker")?
    }

    fn prepare(
        &self,
        flow_cwd: &Option<PathBuf>,
        task: &Task,
        deps: Vec<(String, bool)>,
        fresh: bool,
        attempt_dir: &Path,
    ) -> Result<AttemptWorkspace> {
        let task_dir = self.dirs.task_dir(&task.id);
        let work = self.dirs.work_dir(&task.id);
        let saved = if fresh {
            None
        } else {
            worktree::saved_mode(&task_dir)?
        };
        // Handoff/continue normally reuses the workspace recorded by the
        // previous attempt. A node can also reach those modes without ever
        // having prepared one (stopped in the queue, or failed before the
        // workspace layer ran): treating that as a legacy resume would send a
        // worktree/auto task straight back into the operator's cwd and skip
        // dependency patches. When there is no prior workspace evidence, this
        // is therefore the first workspace initialization even though the
        // execution itself is a Handoff.
        // A fully prepared workspace is the strongest evidence. Historical
        // manifest attempts only stand in for legacy pre-provenance runs —
        // and only when the *latest* preparation did not fail: a failed
        // re-initialization resets the worktree before dying, so any older
        // success it destroyed must not count as a resumable workspace. The
        // "incomplete" stamp the rollback leaves behind is what keeps a
        // continue from falling back into the operator's original cwd here.
        // A saved `worktree` record is only proof of completed preparation
        // when the post-dependency tree corroborates it: v0.7.4 wrote
        // `worktree.json` at allocation time, before the patches were
        // applied, so a run whose preparation died to a patch conflict back
        // then carries the record without the evidence. `post-deps.tree` is
        // written only after every dependency patch applied cleanly, in
        // every version that has the record at all — a missing tree means
        // the preparation never completed and the workspace content (partial
        // patches at best) must not be trusted. Rebuilding is safe by the
        // same argument as the conflict rollback: the agent never ran in a
        // correctly prepared workspace, and whatever partial state exists is
        // archived by the reset's preserve-before-reset backup.
        let uncorroborated = saved.as_ref().is_some_and(|mode| mode.mode == "worktree")
            && !task_dir.join("post-deps.tree").exists();
        // File corroboration only proves some preparation completed *once*.
        // What matters is the latest one: a v0.7.4 restart that died to a
        // patch conflict reset the checkout and then left both stale records
        // (written at allocation time, plus the earlier success's tree) — yet
        // it did record the failed attempt itself. Preparation failures are
        // exactly the failed attempts that never started executing; stops and
        // skips never touched the workspace, so they do not count as
        // preparation events at all. When the latest preparation-relevant
        // attempt is such a failure, the workspace content is whatever the
        // partial preparation left behind, no matter what the files claim.
        let execution_evidence = |attempt: &artifacts::AttemptRecord| {
            attempt.started_at.is_some() || attempt.cwd.is_some() || attempt.out.is_some()
        };
        let failed_preparation = |attempt: &artifacts::AttemptRecord| {
            attempt.status == "failed" && attempt.error.is_some() && !execution_evidence(attempt)
        };
        // Ordering: sequenced attempts (everything this version writes) are
        // exactly ordered by insertion, and always newer than sequence-less
        // ones, which belong to older versions. Among sequence-less attempts
        // only second-granular `ended_at` exists; a same-second tie there is
        // genuinely unordered, so it prefers the execution — wrongly trusting
        // a workspace wastes a run on missing patches, which a repair can
        // fix, while wrongly distrusting one resets and cleans files no
        // backup carries (the before-reset archive does not include ignored
        // files). A tie can no longer occur once the attempts are written by
        // this version.
        let ordering_key = |attempt: &artifacts::AttemptRecord| match attempt.details.seq {
            Some(seq) => (1u8, seq, 0u8),
            None => (
                0u8,
                attempt.ended_at.unwrap_or_default(),
                u8::from(execution_evidence(attempt)),
            ),
        };
        let latest_preparation_failed =
            self.manifest
                .snapshot()
                .tasks
                .get(&task.id)
                .is_some_and(|entry| {
                    entry
                        .attempts
                        .values()
                        .filter(|attempt| attempt.ended_at.is_some())
                        .filter(|attempt| {
                            execution_evidence(attempt) || failed_preparation(attempt)
                        })
                        .max_by_key(|attempt| ordering_key(attempt))
                        .is_some_and(failed_preparation)
                });
        let preparation_incomplete = uncorroborated
            || latest_preparation_failed
            || saved.as_ref().is_some_and(|mode| mode.mode == "incomplete");
        let had_prior_workspace = !preparation_incomplete
            && (saved.is_some()
                || (!fresh
                    && self
                        .manifest
                        .snapshot()
                        .tasks
                        .get(&task.id)
                        .is_some_and(|entry| {
                            entry.attempts.values().any(|attempt| {
                                attempt.cwd.is_some()
                                    || attempt.started_at.is_some()
                                    || attempt.out.is_some()
                            })
                        })));
        let initialize_workspace = fresh || !had_prior_workspace;
        // Steer pre-worktree runs and fallback attempts in their original cwd.
        let use_worktree = if initialize_workspace {
            wants_worktree(task)
        } else {
            saved.as_ref().is_some_and(|mode| mode.mode == "worktree")
        };
        let legacy_resume = !initialize_workspace && saved.is_none();
        let mut fallback = saved.and_then(|mode| mode.fallback);
        if use_worktree {
            let base = base_dir(flow_cwd, task);
            if initialize_workspace {
                // Write-ahead stamping: initialization is about to reset the
                // checkout and re-apply the patches, and until the final
                // provenance write completes the workspace is by definition
                // not prepared. Stamping first — before touching the
                // checkout — means a crash or kill anywhere in that window
                // leaves positive evidence instead of the stale record of a
                // preparation whose content the reset already destroyed. The
                // stale post-dependency tree goes with it: until the patches
                // are re-applied there is no tree they were applied into.
                // Every non-worktree outcome below overwrites the stamp
                // through `record_legacy`.
                std::fs::create_dir_all(&task_dir)?;
                worktree::record_incomplete(&task_dir).context("stamping workspace preparation")?;
                match std::fs::remove_file(task_dir.join("post-deps.tree")) {
                    Ok(()) => {}
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(e) => return Err(e.into()),
                }
            }
            let checkout = match self.worktrees.probe(&base) {
                Ok(Some(repo)) => self
                    .worktrees
                    .prepare(self, task, repo, initialize_workspace, attempt_dir)
                    .map(Some),
                Ok(None) if initialize_workspace && task.workspace.is_none() => Ok(None),
                Ok(None) => Err(anyhow!("{} is not inside a Git repository", base.display())),
                Err(error) => Err(error),
            };
            match checkout {
                Ok(Some(mut checkout)) => {
                    let skipped_patches = if initialize_workspace {
                        match checkout.apply_dependencies(&self.dirs, &task_dir, deps) {
                            Ok(skipped) => skipped,
                            Err(error) => {
                                // A conflict midway leaves the earlier patches
                                // applied. Roll the worktree back to base and
                                // drop every preparation record — including a
                                // stale one a previous fully prepared attempt
                                // may have left behind — so a later continue
                                // can never mistake this partial state for a
                                // prepared workspace and skip the patches.
                                if let Err(e) = checkout.rollback_to_base() {
                                    eprintln!(
                                        "warning: rolling back incomplete workspace for '{}': {e:#}",
                                        task.id
                                    );
                                }
                                for name in ["branch", "base", "post-deps.tree"] {
                                    let _ = std::fs::remove_file(task_dir.join(name));
                                }
                                // Not a delete but a negative record: without
                                // it the historical attempts of earlier
                                // successful runs would read as a legacy
                                // workspace and send the next continue into
                                // the operator's original cwd.
                                if let Err(e) = worktree::record_incomplete(&task_dir) {
                                    eprintln!(
                                        "warning: stamping incomplete workspace for '{}': {e:#}",
                                        task.id
                                    );
                                }
                                return Err(error);
                            }
                        }
                    } else {
                        Vec::new()
                    };
                    // The workspace counts as prepared only once the patches
                    // are in: a patch-conflict failure must not leave behind
                    // the provenance record that tells later continuations
                    // the worktree already carries its inherited edits.
                    checkout.record_provenance(&task_dir)?;
                    return Ok(AttemptWorkspace {
                        cwd: checkout.cwd.clone(),
                        flag: Some(checkout.cwd.clone()),
                        work: checkout.root.clone(),
                        checkout: Some(checkout),
                        fallback: None,
                        skipped_patches,
                    });
                }
                Ok(None) => {}
                Err(error) if initialize_workspace && task.workspace.is_none() => {
                    fallback = Some(format!("{error:#}"))
                }
                Err(error) => return Err(error),
            }
        }
        let mode = if task.workspace == Some(Workspace::Flow) {
            "flow"
        } else {
            "task"
        };
        let (cwd, flag) = if fallback.is_some() || (task.workspace.is_none() && !legacy_resume) {
            // Under auto mode cwd selects a repo to isolate from. If there is
            // no worktree, fall back to isolated scratch even with task.cwd.
            let abs = artifacts::absolute(&work);
            (abs.clone(), Some(abs))
        } else {
            effective_cwd(flow_cwd, task, Some(&work))?
        };
        if initialize_workspace {
            worktree::record_legacy(&task_dir, mode, fallback.as_deref())?;
            // The previous result still exists under its attempt directory.
            for name in [
                "result.patch",
                "result.json",
                "delta.patch",
                "post-deps.tree",
            ] {
                match std::fs::remove_file(task_dir.join(name)) {
                    Ok(()) => {}
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(e) => return Err(e.into()),
                }
            }
        }
        Ok(AttemptWorkspace {
            cwd,
            flag,
            work,
            checkout: None,
            fallback,
            skipped_patches: vec![],
        })
    }
}

/// The project dir agents are pointed at: the flow's `cwd`, else zori's own
/// working directory — what the README promises for `${project.dir}` ("the
/// flow `cwd`, or zori's own"). Review M10: the real driver left this empty
/// whenever `flow.cwd` was unset, so the documented fallback never happened
/// and `${project.dir}`/`ZORI_PROJECT_DIR` silently disappeared.
pub(super) fn project_dir_of(flow: &Flow) -> Option<PathBuf> {
    match flow.cwd.as_deref() {
        Some(c) => Some(artifacts::absolute(c)),
        None => std::env::current_dir()
            .ok()
            .as_deref()
            .map(artifacts::absolute),
    }
}

/// Resolve the same workspace shape without creating a checkout or pinning HEAD.
pub(super) fn preview_paths(flow: &Flow, task: &Task) -> Result<(PromptCtx, Option<PathBuf>)> {
    let run_dir = artifacts::runs_root().join("<run-id>");
    let dirs = RunDirs::open(run_dir.clone());
    let base = base_dir(&flow.cwd, task);
    let repo = if wants_worktree(task) {
        match Repo::probe(&base) {
            Err(error) if task.workspace.is_none() => {
                eprintln!(
                    "warning: {}",
                    workspace_stderr(String::new(), Some(&format!("{error:#}")))
                );
                None
            }
            result => result?,
        }
    } else {
        None
    };
    let (work_dir, flag_cwd) = if let Some(repo) = repo {
        let root = artifacts::absolute(&dirs.worktree_dir(&task.id));
        let cwd = repo.map_cwd(&root);
        (root, Some(cwd))
    } else {
        anyhow::ensure!(
            task.workspace != Some(Workspace::Worktree),
            "{} is not inside a Git repository",
            base.display()
        );
        let work = dirs.work_dir(&task.id);
        let flag = if task.workspace.is_none() {
            Some(artifacts::absolute(&work))
        } else {
            effective_cwd(&flow.cwd, task, Some(&work))?.1
        };
        (work, flag)
    };
    Ok((
        PromptCtx {
            run_dir: Some(run_dir),
            task_dir: Some(dirs.task_dir(&task.id)),
            work_dir: Some(work_dir),
            project_dir: project_dir_of(flow),
        },
        flag_cwd,
    ))
}

#[cfg(test)]
pub(super) fn dry_preview(flow: &Flow, task: &Task) -> (PromptCtx, Option<PathBuf>) {
    preview_paths(flow, task).expect("preview paths")
}

pub(super) fn workspace_stderr(stderr: String, fallback: Option<&str>) -> String {
    if let Some(reason) = fallback {
        if stderr.is_empty() {
            format!("Git worktree unavailable, using scratch: {reason}")
        } else {
            format!("{stderr}\nGit worktree unavailable, using scratch: {reason}")
        }
    } else {
        stderr
    }
}
