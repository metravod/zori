//! The shared CLI and console driver. It executes each task once its DAG
//! dependencies settle and supplies their output to the task's prompt.
//! Required failures skip dependent branches. All execution turns share
//! the run's parallelism limit.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::sync::Mutex as StdMutex;
use std::time::{Duration, Instant};

use anyhow::{anyhow, Context, Result};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::sync::Semaphore;

use crate::artifacts::{self, AttemptMeta, AttemptRecord, ManifestStore, OutFile, RunDirs};
use crate::config::{Flow, PromptVia, Task, Workspace};
use crate::connectors::{self, Connector};
use crate::dag::{build_plan, ExecutionPlan};
use crate::state::{
    AttemptStart, Emitter, FlowProposal, ProposalStatus, Role, RunEvent, SessionRef, TaskStatus,
};
use crate::watchdog::activity::{Activity, ObservedOutput, SessionLive, EXTENSION};
use crate::watchdog::{Attempt, Settings, Verdict};

pub mod acp;
mod acp_exec;
mod capture;
pub(crate) mod core;
mod derby_check;
pub(crate) use derby_check::run_check_command;
mod env;
mod exec;
mod failover;
mod graph;
mod orchestration;
pub use orchestration::OrchestrationCaller;
pub(crate) use orchestration::OrchestrationError;
mod groups;
mod paths;
mod planning;
mod prompt;
mod questions;
mod run;
mod util;

use capture::{first_line, spawn_captured};
pub(crate) use env::connector_for;
pub(crate) use env::effective_permission_mode;
pub(crate) use env::env_pairs;
use env::{env_keys, resolved_inputs};
pub(crate) use exec::resumable;
use exec::{attempt_verdict, mode_nonce, verdict_failure, verdict_label, ExecMode, TrackedOutcome};
pub use graph::GraphPatch;
pub(crate) use graph::UnblockErrorKind;
pub use groups::shutdown_signal;
use groups::{install_death_handlers, GroupRegistration};
pub(crate) use paths::capture_exclude_pathspecs;
#[cfg(test)]
use paths::dry_preview;
#[cfg(test)]
pub(crate) use paths::effective_cwd;
#[cfg(test)]
use paths::project_dir_of;
use paths::{preview_paths, RunArtifacts};
pub(crate) use planning::supervision_settings;
pub(crate) use planning::validate_failover_connectors;
#[cfg(test)]
use planning::DEFAULT_TIMEOUT_SECS;
pub use planning::{dry_run, plan};
use planning::{flow_default_timeout, render_argv, timeout_for, HEARTBEAT_SECS, LIVE_SECS};
pub(crate) use prompt::canvas_prompt;
#[cfg(test)]
use prompt::interpolate;
use prompt::{missing_output, render_prompt, skill_block, PromptCtx};
use questions::{publish_questions, question_verdict};
#[cfg(test)]
pub(crate) use run::claim_node;
pub use run::TrackedRun;
pub(crate) use run::{rerunnable, NodeAction};
pub(crate) use util::StopFlag;
pub(crate) use util::StopSet;
use util::{new_coddy_session_id, now_secs};

#[cfg(all(test, unix))]
mod tests;
#[cfg(test)]
mod tracked_tests;
