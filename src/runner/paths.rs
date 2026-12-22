use super::*;

#[path = "worktree.rs"]
mod worktree;
pub(crate) use worktree::capture_exclude_pathspecs;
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
        let mut m = artifacts::Manifest::new(
            run_id,
            &flow.name,
            flow.cwd.as_deref().map(artifacts::absolute),
            &inputs_btree,
            &plan.levels,
        );
        if flow.mode == crate::config::FlowMode::Crew {
            m.kind = crate::state::RunKind::Crew;
        }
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
    pub execution_env: artifacts::ExecutionEnv,
}

pub(crate) struct Captured {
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

/// How the latest preparation-relevant attempt in a task's journal ended.
/// Only attempts that either executed or failed preparation count — stops
/// and skips never touched the workspace.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PreparationOrdering {
    /// No preparation-relevant attempts recorded at all.
    NoEvidence,
    /// The latest attempt executed, so its preparation completed.
    LatestExecution,
    /// The latest attempt is a recorded preparation failure.
    LatestFailure,
    /// Legacy records tie within one unorderable second even after the
    /// artifact-mtime tiebreaker — genuinely unordered evidence.
    Ambiguous,
}

/// Stable prefix of the refusal error `prepare` returns for an ambiguous
/// legacy journal. The attempt recording that refusal never started preparing
/// — the whole point is that nothing was allowed to touch the checkout — so
/// it must not count as a preparation failure itself; otherwise the refusal
/// would poison the journal into `LatestFailure` and the next continue would
/// reinitialize the very workspace the operator was told is preserved.
pub(super) const AMBIGUOUS_WORKSPACE_ERROR: &str = "workspace-ambiguous";

/// Order the preparation-relevant attempts of one task and report how the
/// latest one ended. Sequenced records (written since the sequence was
/// introduced) order exactly by insertion and always after sequence-less
/// legacy ones. Legacy records order by second-granular `ended_at`; inside
/// one second the artifact timeline — the attempt directories' modification
/// times, written as each attempt's own artifacts land — breaks the tie, but
/// only when EVERY attempt in the tie carries that evidence: a missing
/// directory says nothing about its attempt's position, so a mixed-kinds tie
/// with incomplete evidence is as unorderable as one without any.
pub(super) fn preparation_ordering(
    manifest: &artifacts::Manifest,
    task_id: &str,
    dirs: &RunDirs,
    current_attempt_dir: &Path,
) -> PreparationOrdering {
    let execution_evidence = |attempt: &artifacts::AttemptRecord| {
        attempt.started_at.is_some() || attempt.cwd.is_some() || attempt.out.is_some()
    };
    let failed_preparation = |attempt: &artifacts::AttemptRecord| {
        attempt.status == "failed"
            && attempt
                .error
                .as_deref()
                .is_some_and(|error| !error.starts_with(AMBIGUOUS_WORKSPACE_ERROR))
            && !execution_evidence(attempt)
    };
    let Some(entry) = manifest.tasks.get(task_id) else {
        return PreparationOrdering::NoEvidence;
    };
    // The attempt directory's modification time is evidence only when it
    // predates this execution: the current attempt's own directory was
    // claimed moments ago and can never prove anything about a journal
    // record.
    let artifact_mtime = |nonce: &str| -> Option<std::time::SystemTime> {
        let dir = dirs.attempt_dir(task_id, nonce);
        if dir == current_attempt_dir {
            return None;
        }
        std::fs::metadata(&dir)
            .and_then(|meta| meta.modified())
            .ok()
    };
    let relevant: Vec<(&String, &artifacts::AttemptRecord)> = entry
        .attempts
        .iter()
        .filter(|(_, attempt)| attempt.ended_at.is_some())
        .filter(|(_, attempt)| execution_evidence(attempt) || failed_preparation(attempt))
        .collect();
    if relevant.is_empty() {
        return PreparationOrdering::NoEvidence;
    }
    let kind = |attempt: &artifacts::AttemptRecord| {
        if failed_preparation(attempt) {
            PreparationOrdering::LatestFailure
        } else {
            PreparationOrdering::LatestExecution
        }
    };
    // Sequenced records order exactly by insertion, and every one of them is
    // written after the whole sequence-less legacy journal (they only exist
    // since the upgrade).
    if let Some((_, attempt)) = relevant
        .iter()
        .filter(|(_, attempt)| attempt.details.seq.is_some())
        .max_by_key(|(_, attempt)| attempt.details.seq.unwrap_or_default())
    {
        return kind(attempt);
    }
    // Legacy records: only the attempts tied at the newest second can be the
    // latest one.
    let max_ended = relevant
        .iter()
        .map(|(_, attempt)| attempt.ended_at.unwrap_or_default())
        .max()
        .unwrap_or_default();
    let group: Vec<(&String, &artifacts::AttemptRecord)> = relevant
        .iter()
        .filter(|(_, attempt)| attempt.ended_at.unwrap_or_default() == max_ended)
        .copied()
        .collect();
    let failures = group
        .iter()
        .filter(|(_, attempt)| failed_preparation(attempt))
        .count();
    if failures == group.len() {
        return PreparationOrdering::LatestFailure;
    }
    if failures == 0 {
        return PreparationOrdering::LatestExecution;
    }
    // Mixed kinds inside one second: the artifact timeline is the only
    // remaining ordering evidence, and a missing directory is no evidence at
    // all — its attempt may well be the latest one, so the order stays
    // ambiguous unless every member of the tie carries a modification time.
    let evidence: Vec<Option<std::time::SystemTime>> = group
        .iter()
        .map(|(nonce, _)| artifact_mtime(nonce))
        .collect();
    if evidence.iter().any(|mtime| mtime.is_none()) {
        return PreparationOrdering::Ambiguous;
    }
    let max_mtime = evidence.iter().flatten().max().copied();
    let winners = group
        .iter()
        .zip(evidence.iter())
        .filter(|(_, mtime)| **mtime == max_mtime)
        .map(|(item, _)| item)
        .collect::<Vec<_>>();
    let winner_failures = winners
        .iter()
        .filter(|(_, attempt)| failed_preparation(attempt))
        .count();
    if winner_failures == winners.len() {
        PreparationOrdering::LatestFailure
    } else if winner_failures == 0 {
        PreparationOrdering::LatestExecution
    } else {
        PreparationOrdering::Ambiguous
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
        let attempt_nonce = attempt_dir
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .context("attempt directory has no nonce component")?;
        // Allocate the controlled execution environment before touching the
        // workspace. If zori cannot even create its own temp/build root, the
        // child must not fall back to ambient `/tmp` or an in-repo `target/`.
        let execution_env = self
            .dirs
            .prepare_execution_env(&task.id, &attempt_nonce)
            .context("preparing zori-owned execution environment")?;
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
        let preparation_ordering =
            preparation_ordering(&self.manifest.snapshot(), &task.id, &self.dirs, attempt_dir);
        // Ordering: sequenced attempts (everything this version writes) are
        // exactly ordered by insertion, and always newer than sequence-less
        // ones, which belong to older versions. Among sequence-less attempts
        // `ended_at` is second-granular, so ties are resolved by the attempt
        // artifacts' modification time — real nanosecond-precision evidence,
        // the same tiebreaker `latest_attempt_dir` already relies on. When
        // even that cannot separate a successful execution from a failed
        // preparation the order is genuinely unknowable: trusting could run
        // on a subset of the mandatory patches, distrusting could wipe a
        // healthy workspace — so the continuation is refused instead, before
        // anything touches the checkout, and the operator decides (a rerun
        // reinitializes deliberately).
        let latest_preparation_failed = preparation_ordering == PreparationOrdering::LatestFailure;
        if !fresh
            && preparation_ordering == PreparationOrdering::Ambiguous
            && !uncorroborated
            && !saved.as_ref().is_some_and(|mode| mode.mode == "incomplete")
        {
            return Err(anyhow!(
                "{AMBIGUOUS_WORKSPACE_ERROR}: the latest attempts of '{}' include both \
                 a successful execution and a failed preparation inside one unorderable \
                 second of a legacy journal. Neither trusting nor rebuilding the checkout \
                 is safe without an operator decision — the checkout is untouched; rerun \
                 the node to deliberately reinitialize it, or inspect {} and repair the \
                 run directory",
                task.id,
                self.dirs.task_dir(&task.id).display()
            ));
        }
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
                        execution_env,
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
            execution_env,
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

#[cfg(test)]
mod ordering_tests {
    use super::*;

    fn record(
        seq: Option<u64>,
        status: &str,
        executed: bool,
        ended: u64,
    ) -> artifacts::AttemptRecord {
        artifacts::AttemptRecord {
            status: status.into(),
            error: (!executed).then(|| "patch-conflict applying 'x'".to_string()),
            exit_code: None,
            started_at: executed.then_some(ended),
            ended_at: Some(ended),
            cwd: executed.then(|| PathBuf::from("/tmp/nowhere")),
            session: None,
            out: None,
            details: artifacts::AttemptDetails {
                seq,
                ..Default::default()
            },
        }
    }

    fn journal(entries: Vec<(&str, artifacts::AttemptRecord)>) -> artifacts::Manifest {
        let mut manifest = artifacts::Manifest::new(
            "ordering-test",
            "flow",
            None,
            &Default::default(),
            &[vec!["consumer".to_string()]],
        );
        let entry = manifest.tasks.entry("consumer".into()).or_default();
        for (nonce, record) in entries {
            entry.attempts.insert(nonce.to_string(), record);
        }
        manifest
    }

    fn dirs_at(root: &Path) -> RunDirs {
        RunDirs::open(root.to_path_buf())
    }

    #[test]
    fn legacy_same_second_tie_breaks_by_artifact_mtime() {
        let dir = std::env::temp_dir().join(crate::artifacts::new_run_id("ordering-mtime"));
        // The execution's artifacts land first, the failed preparation's
        // after — exactly the v0.7.4 journal the reviewer reproduced: both
        // records share one `ended_at` second, but the failure is really
        // later.
        let exec_dir = dirs_at(&dir).attempt_dir("consumer", "r0");
        std::fs::create_dir_all(&exec_dir).unwrap();
        std::fs::write(exec_dir.join("out.txt"), "done").unwrap();
        std::thread::sleep(std::time::Duration::from_millis(12));
        let fail_dir = dirs_at(&dir).attempt_dir("consumer", "r0-2");
        std::fs::create_dir_all(&fail_dir).unwrap();
        std::fs::write(fail_dir.join("err.txt"), "conflict").unwrap();

        let manifest = journal(vec![
            ("r0", record(None, "done", true, 1000)),
            ("r0-2", record(None, "failed", false, 1000)),
        ]);
        assert_eq!(
            preparation_ordering(
                &manifest,
                "consumer",
                &dirs_at(&dir),
                Path::new("/nonexistent-current")
            ),
            PreparationOrdering::LatestFailure,
            "the artifact timeline proves the failure is later despite the shared second"
        );

        // Reverse the artifact timeline and the same journal reads as a
        // successful recovery instead.
        let dir2 = std::env::temp_dir().join(crate::artifacts::new_run_id("ordering-mtime-rev"));
        let fail_dir = dirs_at(&dir2).attempt_dir("consumer", "r0-2");
        std::fs::create_dir_all(&fail_dir).unwrap();
        std::fs::write(fail_dir.join("err.txt"), "conflict").unwrap();
        std::thread::sleep(std::time::Duration::from_millis(12));
        let exec_dir = dirs_at(&dir2).attempt_dir("consumer", "r0");
        std::fs::create_dir_all(&exec_dir).unwrap();
        std::fs::write(exec_dir.join("out.txt"), "done").unwrap();
        assert_eq!(
            preparation_ordering(
                &manifest,
                "consumer",
                &dirs_at(&dir2),
                Path::new("/nonexistent-current")
            ),
            PreparationOrdering::LatestExecution,
            "a genuinely later recovery wins the same tie"
        );
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&dir2);
    }

    #[test]
    fn legacy_tie_without_any_artifact_evidence_is_ambiguous() {
        let dir = std::env::temp_dir().join(crate::artifacts::new_run_id("ordering-ambiguous"));
        let manifest = journal(vec![
            ("r0", record(None, "done", true, 1000)),
            ("r0-2", record(None, "failed", false, 1000)),
        ]);
        assert_eq!(
            preparation_ordering(
                &manifest,
                "consumer",
                &dirs_at(&dir),
                Path::new("/nonexistent-current")
            ),
            PreparationOrdering::Ambiguous,
            "with neither artifact directory present nothing orders the tie"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sequenced_records_order_exactly_and_after_legacy_ones() {
        let dir = std::env::temp_dir().join(crate::artifacts::new_run_id("ordering-seq"));
        // Same second, failure written before the successful recovery: exact
        // ordering, no filesystem evidence needed.
        let manifest = journal(vec![
            ("r0-2", record(Some(2), "failed", false, 1000)),
            ("r0-3", record(Some(3), "done", true, 1000)),
        ]);
        assert_eq!(
            preparation_ordering(
                &manifest,
                "consumer",
                &dirs_at(&dir),
                Path::new("/nonexistent-current")
            ),
            PreparationOrdering::LatestExecution
        );
        // A sequenced record is newer than every sequence-less one, even a
        // legacy record whose ended_at reads later.
        let manifest = journal(vec![
            ("r0", record(None, "failed", false, 1001)),
            ("r1", record(Some(1), "done", true, 1000)),
        ]);
        assert_eq!(
            preparation_ordering(
                &manifest,
                "consumer",
                &dirs_at(&dir),
                Path::new("/nonexistent-current")
            ),
            PreparationOrdering::LatestExecution,
            "migration invariant: post-upgrade records follow the whole legacy journal"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_ambiguity_refusal_record_is_not_a_preparation_event() {
        let dir = std::env::temp_dir().join(crate::artifacts::new_run_id("ordering-refusal"));
        // The refused continuation records a failed attempt of its own. If
        // that record counted as a preparation failure it would dominate the
        // journal as the newest sequenced entry, and the very next continue
        // would reinitialize the checkout the refusal explicitly preserved —
        // the operator could never inspect first. Excluded, the journal stays
        // ambiguous and every later continue is refused again until the
        // operator deliberately reruns or repairs the run directory.
        let mut refused = record(Some(3), "failed", false, 1002);
        refused.error = Some(format!(
            "{AMBIGUOUS_WORKSPACE_ERROR}: the latest attempts of 'consumer' include both"
        ));
        let manifest = journal(vec![
            ("r0", record(None, "done", true, 1000)),
            ("r0-2", record(None, "failed", false, 1000)),
            ("r0-3", refused),
        ]);
        assert_eq!(
            preparation_ordering(
                &manifest,
                "consumer",
                &dirs_at(&dir),
                Path::new("/nonexistent-current")
            ),
            PreparationOrdering::Ambiguous,
            "the refusal itself must not resolve the ambiguity either way"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn incomplete_artifact_evidence_keeps_a_mixed_tie_ambiguous() {
        let dir = std::env::temp_dir().join(crate::artifacts::new_run_id("ordering-partial"));
        let dirs = dirs_at(&dir);
        // Only the success's artifact directory survives: its modification
        // time says when the SUCCESS ended, but nothing about the failure —
        // which may well be the later attempt. The missing evidence must not
        // sort below the present one.
        let exec_dir = dirs.attempt_dir("consumer", "r0");
        std::fs::create_dir_all(&exec_dir).unwrap();
        std::fs::write(exec_dir.join("out.txt"), "done").unwrap();
        let manifest = journal(vec![
            ("r0", record(None, "done", true, 1000)),
            ("r0-2", record(None, "failed", false, 1000)),
        ]);
        assert_eq!(
            preparation_ordering(
                &manifest,
                "consumer",
                &dirs,
                Path::new("/nonexistent-current")
            ),
            PreparationOrdering::Ambiguous,
            "the unevidenced failure may be the latest attempt — the tie is unorderable"
        );
        // Same shape with the kinds swapped: the unevidenced execution may
        // be the latest recovery.
        let manifest = journal(vec![
            ("r0", record(None, "failed", false, 1000)),
            ("r0-2", record(None, "done", true, 1000)),
        ]);
        assert_eq!(
            preparation_ordering(
                &manifest,
                "consumer",
                &dirs,
                Path::new("/nonexistent-current")
            ),
            PreparationOrdering::Ambiguous
        );
        // A single-kind tie needs no ordering evidence at all: whichever of
        // them is latest, the outcome is the same.
        let manifest = journal(vec![
            ("r0", record(None, "failed", false, 1000)),
            ("r0-2", record(None, "failed", false, 999)),
        ]);
        assert_eq!(
            preparation_ordering(
                &manifest,
                "consumer",
                &dirs,
                Path::new("/nonexistent-current")
            ),
            PreparationOrdering::LatestFailure
        );
        let manifest = journal(vec![
            ("r0", record(None, "failed", false, 1000)),
            ("r0-2", record(None, "failed", false, 1000)),
        ]);
        assert_eq!(
            preparation_ordering(
                &manifest,
                "consumer",
                &dirs,
                Path::new("/nonexistent-current")
            ),
            PreparationOrdering::LatestFailure,
            "even tied in one second, two failures need no tiebreak"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn ordering_matrix_basics() {
        let dir = std::env::temp_dir().join(crate::artifacts::new_run_id("ordering-basics"));
        let dirs = dirs_at(&dir);
        // No attempts at all.
        let manifest = journal(vec![]);
        assert_eq!(
            preparation_ordering(
                &manifest,
                "consumer",
                &dirs,
                Path::new("/nonexistent-current")
            ),
            PreparationOrdering::NoEvidence
        );
        // A failure genuinely later in seconds needs no tiebreaker.
        let manifest = journal(vec![
            ("r0", record(None, "done", true, 1000)),
            ("r0-2", record(None, "failed", false, 1001)),
        ]);
        assert_eq!(
            preparation_ordering(
                &manifest,
                "consumer",
                &dirs,
                Path::new("/nonexistent-current")
            ),
            PreparationOrdering::LatestFailure
        );
        // Stopped/skipped records never count as preparation events.
        let mut stopped = record(None, "stopped", false, 1002);
        stopped.error = Some("stopped by operator".into());
        let manifest = journal(vec![
            ("r0", record(None, "done", true, 1000)),
            ("r1", stopped),
        ]);
        assert_eq!(
            preparation_ordering(
                &manifest,
                "consumer",
                &dirs,
                Path::new("/nonexistent-current")
            ),
            PreparationOrdering::LatestExecution,
            "a later stop does not reorder the last real preparation"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
