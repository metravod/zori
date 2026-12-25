//! Config schema for a zori flow.
//!
//! A flow is a small DAG of tasks. Each task hands one prompt to one CLI agent
//! (a "harness") running one model, and writes its result somewhere so that
//! downstream tasks can consume it. Everything is driven by config, per the
//! owner's brief: `{ in, harness, model, out }` plus `depends_on` to wire the DAG.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// Execution mode of a flow. Defaults to `Pipeline` for full backward
/// compatibility with existing `flow.yml` files.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum FlowMode {
    #[default]
    Pipeline,
    Crew,
}

impl FlowMode {
    pub fn is_pipeline(&self) -> bool {
        *self == Self::Pipeline
    }

    pub fn is_crew(&self) -> bool {
        *self == Self::Crew
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pipeline => "pipeline",
            Self::Crew => "crew",
        }
    }
}

pub const DEFAULT_CREW_MAX_PARALLEL: usize = 2;
pub const DEFAULT_CREW_MAX_AUTONOMOUS_HOPS: u32 = 12;
pub const DEFAULT_CREW_MAX_ASK_DEPTH: u32 = 6;
pub const DEFAULT_CREW_MAX_QUEUE_PER_MEMBER: usize = 32;
pub const DEFAULT_CREW_HISTORY_WINDOW: usize = 5;

/// How Crew members share filesystem state.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum CrewWorkspaceMode {
    /// All members execute in the flow's working directory; Zori only captures
    /// and routes diffs. This is the backwards-compatible Crew MVP behaviour.
    #[default]
    Shared,
    /// Every member executes in its own persistent Git worktree, synchronised
    /// through a Zori-owned integration trunk.
    Worktree,
}

/// Merge/integration settings for `crew.workspace: worktree`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct CrewIntegrationConfig {
    /// Repo-relative paths merged with `union` in the Zori-owned trunk.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub union_paths: Vec<String>,
    /// Maximum automatic `integration-fix` turns per unresolved integration
    /// conflict/error before escalating to the operator. Defaults to 1.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fix_attempts: Option<u32>,
}

/// Landing strategy for a Crew trunk.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum CrewLandMode {
    /// One content commit on top of the target branch.
    #[default]
    Squash,
    /// A merge commit preserving the Crew trunk as a second parent.
    Merge,
}

/// Operator landing defaults for `crew.workspace: worktree`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct CrewLandConfig {
    /// Target branch. If omitted, the branch checked out in the flow cwd at
    /// Crew creation is used.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    /// Landing mode (`squash` by default).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<CrewLandMode>,
    /// Members allowed to initiate participant-side landing. Empty means
    /// only the operator can land. This does not filter which integrated work
    /// lands: the trunk always lands atomically as a whole.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub members: Vec<String>,
}

/// Scheduler and budget configuration for a Crew-mode flow.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct CrewConfig {
    /// Maximum concurrently executing member invocations in this Crew.
    /// Defaults to 2 (Crew never inherits Pipeline's unbounded default).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_parallel: Option<usize>,
    /// Maximum autonomous hops (`ask`, `handoff`, `ask-resume`) per user chain.
    /// Defaults to 12.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_autonomous_hops: Option<u32>,
    /// Maximum depth of nested `ask` consultations. Defaults to 6.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_ask_depth: Option<u32>,
    /// Maximum queued invocations per member. Defaults to 32.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_queue_per_member: Option<usize>,
    /// How many recent own invocations to include on fresh/stateless sessions.
    /// Defaults to 5.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub history_window: Option<usize>,
    /// Automatically attach the built-in `zori-crew` skill (defaults to true;
    /// `Some(false)` disables auto-attachment).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skill: Option<bool>,
    /// Whether autonomous inter-agent execution starts paused.
    #[serde(default, skip_serializing_if = "is_false")]
    pub auto_paused: bool,
    /// Member workspace mode. Defaults to `shared`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<CrewWorkspaceMode>,
    /// Trunk integration settings for worktree mode.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub integration: Option<CrewIntegrationConfig>,
    /// Operator landing defaults for worktree mode.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub land: Option<CrewLandConfig>,
    /// Ignored repo-relative paths symlinked into every member worktree
    /// (for local machine state such as `.omut/local`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub link_ignored: Vec<String>,
}

/// Crew configuration with all defaults resolved.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct ResolvedCrewConfig {
    pub max_parallel: usize,
    pub max_autonomous_hops: u32,
    pub max_ask_depth: u32,
    pub max_queue_per_member: usize,
    pub history_window: usize,
    pub skill: bool,
    #[serde(default)]
    pub workspace: CrewWorkspaceMode,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub union_paths: Vec<String>,
    #[serde(default = "default_crew_fix_attempts")]
    pub fix_attempts: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub land_target: Option<String>,
    #[serde(default)]
    pub land_mode: CrewLandMode,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub land_members: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub link_ignored: Vec<String>,
}

fn default_crew_fix_attempts() -> u32 {
    1
}

impl Default for ResolvedCrewConfig {
    fn default() -> Self {
        Self {
            max_parallel: DEFAULT_CREW_MAX_PARALLEL,
            max_autonomous_hops: DEFAULT_CREW_MAX_AUTONOMOUS_HOPS,
            max_ask_depth: DEFAULT_CREW_MAX_ASK_DEPTH,
            max_queue_per_member: DEFAULT_CREW_MAX_QUEUE_PER_MEMBER,
            history_window: DEFAULT_CREW_HISTORY_WINDOW,
            skill: true,
            workspace: CrewWorkspaceMode::Shared,
            union_paths: Vec::new(),
            fix_attempts: default_crew_fix_attempts(),
            land_target: None,
            land_mode: CrewLandMode::Squash,
            land_members: Vec::new(),
            link_ignored: Vec::new(),
        }
    }
}

impl ResolvedCrewConfig {
    pub fn from_flow(flow: &Flow) -> Self {
        let crew = flow.crew.as_ref();
        Self {
            max_parallel: crew
                .and_then(|c| c.max_parallel)
                .or(flow.max_parallel)
                .unwrap_or(DEFAULT_CREW_MAX_PARALLEL)
                .max(1),
            max_autonomous_hops: crew
                .and_then(|c| c.max_autonomous_hops)
                .unwrap_or(DEFAULT_CREW_MAX_AUTONOMOUS_HOPS)
                .max(1),
            max_ask_depth: crew
                .and_then(|c| c.max_ask_depth)
                .unwrap_or(DEFAULT_CREW_MAX_ASK_DEPTH)
                .max(1),
            max_queue_per_member: crew
                .and_then(|c| c.max_queue_per_member)
                .unwrap_or(DEFAULT_CREW_MAX_QUEUE_PER_MEMBER)
                .max(1),
            history_window: crew
                .and_then(|c| c.history_window)
                .unwrap_or(DEFAULT_CREW_HISTORY_WINDOW),
            skill: crew.and_then(|c| c.skill).unwrap_or(true),
            workspace: crew
                .and_then(|c| c.workspace)
                .unwrap_or(CrewWorkspaceMode::Shared),
            union_paths: crew
                .and_then(|c| c.integration.as_ref())
                .map(|i| i.union_paths.clone())
                .unwrap_or_default(),
            fix_attempts: crew
                .and_then(|c| c.integration.as_ref())
                .and_then(|i| i.fix_attempts)
                .unwrap_or_else(default_crew_fix_attempts),
            land_target: crew
                .and_then(|c| c.land.as_ref())
                .and_then(|l| l.target.clone()),
            land_mode: crew
                .and_then(|c| c.land.as_ref())
                .and_then(|l| l.mode)
                .unwrap_or(CrewLandMode::Squash),
            land_members: crew
                .and_then(|c| c.land.as_ref())
                .map(|l| l.members.clone())
                .unwrap_or_default(),
            link_ignored: crew.map(|c| c.link_ignored.clone()).unwrap_or_default(),
        }
    }
}

pub const RESERVED_CREW_IDS: &[&str] = &["user", "operator", "system", "all", "self"];

/// Check whether `id` is a valid canonical Crew member `@mention` identifier:
/// `^[a-z0-9][a-z0-9_-]{0,39}$` and not in [`RESERVED_CREW_IDS`].
pub fn valid_crew_member_id(id: &str) -> bool {
    let bytes = id.as_bytes();
    (1..=40).contains(&bytes.len())
        && (bytes[0].is_ascii_lowercase() || bytes[0].is_ascii_digit())
        && bytes
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'_' || *b == b'-')
        && !RESERVED_CREW_IDS.contains(&id)
}

/// Validate a single task under Crew rules (does not check harness resolution).
pub fn validate_crew_task(task: &Task) -> Vec<String> {
    let mut errors = Vec::new();
    let id = task.id.as_str();
    if !valid_crew_member_id(id) {
        errors.push(format!(
            "crew member id '{id}' must match ^[a-z0-9][a-z0-9_-]{{0,39}}$ and must not be reserved ({})",
            RESERVED_CREW_IDS.join(", ")
        ));
    }
    if !task.depends_on.is_empty() {
        errors.push(format!(
            "crew member '{id}': depends_on is not allowed in crew mode"
        ));
    }
    if !step_refs(&task.in_field).is_empty()
        || task
            .out
            .as_deref()
            .is_some_and(|out| !step_refs(out).is_empty())
    {
        errors.push(format!(
            "crew member '{id}': ${{steps.*}} references are not allowed in crew mode"
        ));
    }
    if task.reviews.is_some() {
        errors.push(format!(
            "crew member '{id}': reviews is not allowed in crew mode"
        ));
    }
    if task.continues.is_some() {
        errors.push(format!(
            "crew member '{id}': continues is not allowed in crew mode"
        ));
    }
    if task.spawned_by.is_some() {
        errors.push(format!(
            "crew member '{id}': spawned_by is not allowed in crew mode"
        ));
    }
    if matches!(task.view.as_deref(), Some("compare" | "derby")) {
        errors.push(format!(
            "crew member '{id}': view '{}' is not allowed in crew mode",
            task.view.as_deref().unwrap_or_default()
        ));
    }
    if let Some(role) = &task.role {
        if role.chars().count() > 500 {
            errors.push(format!(
                "crew member '{id}': role must be at most 500 characters"
            ));
        }
    }
    errors
}

fn plausible_branch_name(name: &str) -> bool {
    !name.trim().is_empty()
        && !(name.starts_with('-') || name.starts_with('/'))
        && !(name.ends_with('/') || name.ends_with('.'))
        && !name.contains("..")
        && !name.contains("@{")
        && !name.chars().any(|c| {
            c.is_whitespace()
                || c.is_control()
                || matches!(c, '~' | '^' | ':' | '?' | '*' | '[' | '\\')
        })
}

fn valid_repo_relative_path(path: &str) -> bool {
    use std::path::{Component, Path};
    !path.trim().is_empty()
        && !path.contains('\\')
        && !path.chars().any(char::is_control)
        && Path::new(path)
            .components()
            .all(|c| matches!(c, Component::Normal(_)))
}

/// Validate Crew-specific flow settings and every member task.
pub fn validate_crew_flow(flow: &Flow) -> Vec<String> {
    let mut errors = Vec::new();
    if let Some(crew) = &flow.crew {
        if crew.max_parallel == Some(0) {
            errors.push("crew.max_parallel must be >= 1".to_string());
        }
        if crew.max_autonomous_hops == Some(0) {
            errors.push("crew.max_autonomous_hops must be >= 1".to_string());
        }
        if crew.max_ask_depth == Some(0) {
            errors.push("crew.max_ask_depth must be >= 1".to_string());
        }
        if crew.max_queue_per_member == Some(0) {
            errors.push("crew.max_queue_per_member must be >= 1".to_string());
        }
        if crew.integration.as_ref().and_then(|i| i.fix_attempts) == Some(0) {
            errors.push("crew.integration.fix_attempts must be >= 1".to_string());
        }
        for path in crew
            .integration
            .as_ref()
            .map(|i| i.union_paths.iter())
            .into_iter()
            .flatten()
            .chain(crew.link_ignored.iter())
        {
            if !valid_repo_relative_path(path) {
                errors.push(format!(
                    "crew path '{path}' must be a non-empty repo-relative path without '..'"
                ));
            }
        }
        if let Some(land) = &crew.land {
            if land
                .target
                .as_deref()
                .is_some_and(|t| !plausible_branch_name(t))
            {
                errors.push("crew.land.target must be a valid non-empty branch name".to_string());
            }
            for member in &land.members {
                if !valid_crew_member_id(member) {
                    errors.push(format!(
                        "crew.land.members entry '{member}' is not a valid crew member id"
                    ));
                }
            }
        }
    }
    if flow
        .orchestration
        .as_ref()
        .is_some_and(|o| o.mode != OrchestrationMode::Manual)
    {
        errors.push(
            "crew mode cannot enable dynamic DAG orchestration (mode must be manual or unset)"
                .to_string(),
        );
    }
    let mut seen = std::collections::HashSet::new();
    for task in &flow.tasks {
        if !seen.insert(task.id.as_str()) {
            errors.push(format!("duplicate crew member id '{}'", task.id));
        }
        errors.extend(validate_crew_task(task));
    }
    if let Some(crew) = &flow.crew {
        if crew.workspace == Some(CrewWorkspaceMode::Worktree) {
            for task in &flow.tasks {
                // Explicit `cwd` and `workspace: task` are deliberate escape
                // hatches: they execute outside the Crew trunk and skip trunk
                // integration (ADR §3). `workspace: flow` is the only unsafe
                // mixture because it writes the original shared checkout while
                // the rest of the Crew treats trunk as truth.
                if task.id == "crew" {
                    errors.push(
                        "crew member id 'crew' collides with the zori-managed trunk branch in worktree mode"
                            .to_string(),
                    );
                }
                if task.workspace == Some(Workspace::Flow) {
                    errors.push(format!(
                        "crew member '{}' cannot force workspace flow when crew.workspace is worktree",
                        task.id
                    ));
                }
            }
        }
        if let Some(land) = &crew.land {
            for member in &land.members {
                if valid_crew_member_id(member) && !flow.tasks.iter().any(|t| t.id == *member) {
                    errors.push(format!(
                        "crew.land.members entry '{member}' is not a member of this crew"
                    ));
                }
            }
        }
    }
    errors
}

/// A whole flow: a named set of tasks wired into a DAG (or a standing Crew).
///
/// `Serialize` exists so the `zori ui` flow builder can round-trip a flow:
/// the browser edits a JSON spec, the server parses it as `Flow` (validation),
/// then re-serialises it to the YAML written to disk. The `skip_serializing_if`
/// attributes keep that YAML free of empty/`null` fields so a saved file reads
/// like a hand-written one.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Flow {
    pub name: String,
    /// Execution mode (`pipeline` by default, or `crew`).
    #[serde(default, skip_serializing_if = "FlowMode::is_pipeline")]
    pub mode: FlowMode,
    /// Crew-mode scheduler and budget settings.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub crew: Option<CrewConfig>,
    /// Default working directory for tasks that do not set their own `cwd`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cwd: Option<PathBuf>,
    /// Default permission mode for tasks that do not set their own
    /// `permission_mode`. `None` defaults to `Bypass` (D15).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_mode: Option<PermissionMode>,
    /// Default per-task timeout in seconds. Default 1800 (agents can be slow).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_timeout_secs: Option<u64>,
    /// How many tasks may run at once within a level. Default = level width.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_parallel: Option<usize>,
    /// Named values usable as `${inputs.<name>}` inside task `in`/`out`.
    /// Filled by `--input k=v` at the command line, merged over this block.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub inputs: BTreeMap<String, String>,
    /// Optional harness overrides / additions, keyed by harness id.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub harnesses: BTreeMap<String, HarnessOverride>,
    /// Supervision defaults for every task (see [`Watchdog`]). A task-level
    /// `watchdog:` overrides the fields it sets; absent everywhere the
    /// defaults apply — see [`crate::watchdog::Settings::defaults`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub watchdog: Option<Watchdog>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failover: Option<Failover>,
    /// Skills attached to EVERY task by default (see [`crate::skills`]): named
    /// markdown fragments mixed into each task's starting prompt as a
    /// `# Skill:` section. A task's own `skills:` are appended to these
    /// (de-duplicated). Resolved at run time from `skills_dirs`, `zori-skills/`
    /// and the global `~/.zori/skills`; an unresolvable name is a plan error.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skills: Vec<String>,
    /// Extra directories to search for skill files, in priority order
    /// (earlier wins), searched before the per-project `zori-skills/` and the
    /// global `~/.zori/skills`. Tilde and relative paths are expanded relative
    /// to zori's cwd. Empty just means "only the project and global stores".
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skills_dirs: Vec<PathBuf>,
    /// Inject a live `# Zori team context` situational-awareness section into
    /// each task's starting prompt. When `None`, enabled automatically for any
    /// task that attaches the `zori-team` skill.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub team_context: Option<bool>,
    /// Dynamic agent orchestration guardrails. `None` behaves exactly like
    /// `mode: manual` for backward compatibility with pre-orchestration runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub orchestration: Option<Orchestration>,
    pub tasks: Vec<Task>,
}

/// How much graph mutation authority running agents receive.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum OrchestrationMode {
    /// The graph is operator-controlled; agent tokens stay read-only.
    #[default]
    Manual,
    /// Agents propose spawn / feedback iterations; the operator approves.
    Assisted,
    /// Agents may spawn / iterate automatically within the configured limits.
    Autonomous,
}

impl OrchestrationMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Manual => "manual",
            Self::Assisted => "assisted",
            Self::Autonomous => "autonomous",
        }
    }
}

/// Declarative guardrails for dynamic agent orchestration.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct Orchestration {
    #[serde(default)]
    pub mode: OrchestrationMode,
    /// Maximum live nodes in the run, including boot nodes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_nodes: Option<usize>,
    /// Maximum spawn depth (boot nodes are depth 0).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_depth: Option<u32>,
    /// Maximum automatic review-fix rounds after the first review.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_review_rounds: Option<u32>,
    /// Optional allow-list of husky names agents may spawn.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allowed_huskies: Vec<String>,
    /// Optional orchestration parallelism cap (min'ed with `Flow::max_parallel`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_parallel: Option<usize>,
    /// Optional wall-clock budget for new dynamic work, in minutes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_minutes: Option<u64>,
}

pub const DEFAULT_MAX_NODES: usize = 12;
pub const DEFAULT_MAX_DEPTH: u32 = 3;
pub const DEFAULT_MAX_REVIEW_ROUNDS: u32 = 2;

/// Orchestration settings with all defaults resolved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedOrchestration {
    pub mode: OrchestrationMode,
    pub max_nodes: usize,
    pub max_depth: u32,
    pub max_review_rounds: u32,
    pub allowed_huskies: Vec<String>,
    pub max_parallel: Option<usize>,
    pub timeout_minutes: Option<u64>,
}

impl ResolvedOrchestration {
    pub fn from_flow(flow: &Flow) -> Self {
        let orch = flow.orchestration.clone().unwrap_or_default();
        Self {
            mode: orch.mode,
            max_nodes: orch.max_nodes.unwrap_or(DEFAULT_MAX_NODES),
            max_depth: orch.max_depth.unwrap_or(DEFAULT_MAX_DEPTH),
            max_review_rounds: orch.max_review_rounds.unwrap_or(DEFAULT_MAX_REVIEW_ROUNDS),
            allowed_huskies: orch.allowed_huskies,
            max_parallel: orch.max_parallel,
            timeout_minutes: orch.timeout_minutes,
        }
    }
}

fn valid_husky_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    (1..=40).contains(&bytes.len())
        && (bytes[0].is_ascii_lowercase() || bytes[0].is_ascii_digit())
        && bytes
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-')
}

/// Validate orchestration boundary values, collecting every problem.
pub fn validate_orchestration(flow: &Flow) -> Vec<String> {
    let Some(orch) = &flow.orchestration else {
        return Vec::new();
    };
    let mut errors = Vec::new();
    if orch.max_nodes == Some(0) {
        errors.push("orchestration.max_nodes must be >= 1".to_string());
    }
    if orch.max_parallel == Some(0) {
        errors.push("orchestration.max_parallel must be >= 1".to_string());
    }
    if orch.timeout_minutes == Some(0) {
        errors.push("orchestration.timeout_minutes must be >= 1".to_string());
    }
    let mut seen = std::collections::HashSet::new();
    for name in &orch.allowed_huskies {
        if !valid_husky_name(name) {
            errors.push(format!(
                "orchestration.allowed_huskies entry '{name}' must match ^[a-z0-9][a-z0-9-]{{0,39}}$"
            ));
        }
        if !seen.insert(name) {
            errors.push(format!(
                "orchestration.allowed_huskies contains duplicate '{name}'"
            ));
        }
    }
    errors
}

/// Extract `${steps.<id>...}` data references from text. The runner resolves
/// `<id>.output`, `<id>.dir`, and the legacy bare `<id>` form, so all three
/// names refer to the same upstream node for validation and prompt feeding.
pub(crate) fn step_refs(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(i) = rest.find("${steps.") {
        rest = &rest[i + "${steps.".len()..];
        let Some(j) = rest.find('}') else { break };
        let key = &rest[..j];
        let id = key
            .strip_suffix(".output")
            .or_else(|| key.strip_suffix(".dir"))
            .unwrap_or(key);
        if !id.is_empty() && !out.iter().any(|x| x == id) {
            out.push(id.to_string());
        }
        rest = &rest[j + 1..];
    }
    out
}

/// One node in the DAG: one prompt to one harness+model.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
pub struct Task {
    /// Unique id; referenced as `${steps.<id>.output}` and in `depends_on`
    /// (and canonical `@<id>` mention in Crew mode).
    pub id: String,
    /// Short description of this participant's role and competencies (Crew).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    /// Explicit read-only marker for Crew cwd locking and diff capture.
    #[serde(default, skip_serializing_if = "is_false")]
    pub read_only: bool,
    /// Which CLI agent runs this task: a harness id (built-in or user-defined).
    #[serde(default)]
    pub harness: String,
    /// Named Fleet preset. Kept as provenance after its fields are expanded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub husky: Option<String>,
    /// Console rendering mode. Can also be set without a husky.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub view: Option<String>,
    /// Model id passed to the harness. Meaning is harness-specific; some
    /// harnesses cannot set it per run (see `Connector::supports_model_flag`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// The prompt. Either literal text, or a reference to another task's
    /// output (`${steps.<id>.output}`) or an input (`${inputs.<name>}`).
    /// The owner's brief calls this "in": the user prompt or a task's output.
    /// Rust forbids `in` as a field name, so it is renamed for serde.
    #[serde(rename = "in", default)]
    pub in_field: String,
    /// Plain-language description of what the agent should produce. Appended
    /// to the prompt as an "# Output" section — "out, in plain words, part of
    /// the starting prompt" per the brief.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub out: Option<String>,
    /// Ids of tasks this one waits for.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub depends_on: Vec<String>,
    /// Dependencies this consumer may run without after they reached a
    /// terminal non-`Done` state. The edge stays visible for provenance, but
    /// prompt references resolve to an explicit missing-output placeholder
    /// and the missing producer's patch is not inherited.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allow_missing: Vec<String>,
    /// Provenance: which node initiated this node's creation. Unlike
    /// `depends_on`, this never participates in topological scheduling.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spawned_by: Option<String>,
    /// Formal-review relation: this node reviews the referenced node's result.
    /// Kept separate from the execution edge (`depends_on`) so the UI and the
    /// review gate can distinguish review semantics from ordinary data flow.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reviews: Option<String>,
    /// Iteration-chain relation: this node continues the work/session of the
    /// referenced earlier iteration. Never a scheduling edge by itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub continues: Option<String>,
    /// If true, a downstream task is NOT skipped when this one fails: it runs
    /// and this task's `${steps.<id>.output}` resolves to an explicit
    /// "did not complete" placeholder instead of aborting the join. Use it for
    /// best-effort fan-out branches (e.g. a reviewer on a harness that may be
    /// unavailable) where the other branches must still be merged. Strict
    /// cascade (skip the join) stays the default. See D3.
    #[serde(default, skip_serializing_if = "is_false")]
    pub optional: bool,
    /// Per-task working directory; overrides the flow `cwd`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cwd: Option<PathBuf>,
    /// Worktree by default inside Git, with the legacy scratch fallback.
    /// Explicit task/flow modes preserve their previous cwd rules.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workspace: Option<Workspace>,
    /// Permission / execution mode for the CLI agent (D15).
    /// `None` inherits the flow's `permission_mode` (or defaults to `Bypass`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_mode: Option<PermissionMode>,
    /// Objective check command used by a Derby node.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check: Option<String>,
    /// Derby experiment label shared by repeat trials of one condition.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub condition: Option<String>,
    /// Derby pipeline label: tasks sharing it and wired into one judge
    /// dependency form one multi-node arm (ADR derby-pipeline).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arm: Option<String>,
    /// Run-derby arms: ids of whole runs this derby judge compares
    /// (ADR run-derby). Mutually exclusive with `depends_on` arms; each entry
    /// may carry `=condition` to label the run for trial grouping.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub runs: Vec<String>,
    /// Optional per-run condition overrides for `runs` entries, keyed by run
    /// id. Entries may also embed `run_id=condition` directly.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub run_conditions: BTreeMap<String, String>,
    /// How many times a Derby node repeats its objective check per arm.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check_repeats: Option<u32>,
    /// Per-task timeout in seconds; overrides `default_timeout_secs`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timeout_secs: Option<u64>,
    /// Extra CLI args appended to the harness invocation — the escape hatch
    /// for flags zori does not model natively (e.g. `["--mode", "edit"]`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    /// Environment variables set for this task's process only.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
    /// Where this task's block sits on the builder's canvas. Purely a UI
    /// convenience — the runner never reads it — stored so a flow clicked
    /// together in `zori ui` (Build) reopens with its layout intact.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pos: Option<TaskPos>,
    /// Id of the supermodel chat run bound to this block — the dialogue the
    /// operator started from this node (`POST /api/chats`). Purely a UI
    /// convenience like `pos` (the runner never reads it), stored so the chat
    /// stays *with the block*: navigate anywhere in zori, come back, and the
    /// same dialogue reopens. `None` = no chat started from this block yet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat: Option<String>,
    /// Per-task supervision overrides (see [`Watchdog`]); fields left unset
    /// inherit the flow-level block (or the defaults).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub watchdog: Option<Watchdog>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failover: Option<Failover>,
    /// Skills for THIS task, appended after the flow's `skills` (de-duplicated;
    /// see [`crate::skills`]). Each resolves to a markdown fragment mixed into
    /// the starting prompt as a `# Skill:` section — the operator's way to hand
    /// any node reusable context from the shared store without editing its
    /// `in` by hand. An unresolvable name fails the run at plan time.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skills: Vec<String>,
    /// Per-task override for injecting `# Zori team context` at start.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub team_context: Option<bool>,
}

/// Canvas coordinates of a task's block in the visual builder.
#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq)]
pub struct TaskPos {
    pub x: f64,
    pub y: f64,
}

/// Supervision settings for running and completed attempts (the
/// "watchdog"). Partial by design: every field is optional, an unset field
/// inherits the flow-level block (or the built-in default), so a task can
/// tighten one knob (`watchdog: {nudges: 3}`) without restating the rest.
///
/// What the knobs mean once resolved (see `watchdog::Settings`):
///   * `unattended` — the prompt gets a "nobody will answer" preamble instead
///     of the ask-protocol one, and an `ASK:` question is auto-answered with
///     a canned "act at your discretion" follow-up (the overnight mode).
///   * `ask` — teach the agent the `ASK:` convention so it can park a
///     question for the operator (answered from the chat, the session
///     resumes). Default on.
///   * `nudges` — how many times a suspiciously unfinished reply (clipped,
///     empty) is auto-continued in the same session. Default 1.
///   * `retry` — how many times a failed attempt (timeout, non-zero exit) is
///     re-run from scratch. Default 1.
///   * `ask_timeout_secs` — how long a parked question waits for the
///     operator before the node fails (0 = forever). Default 0.
#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq)]
pub struct Watchdog {
    /// Give an active console agent another ten minutes at its deadline.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extend_on_progress: Option<bool>,
    /// Overnight mode: the prompt says "don't ask", and a question that
    /// slips through anyway is auto-answered, not parked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unattended: Option<bool>,
    /// Mix the `ASK:` protocol into agent prompts. Default true.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ask: Option<bool>,
    /// Auto-continue budget for unfinished replies. Default 1.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nudges: Option<u32>,
    /// From-scratch retry budget for failed attempts. Default 1.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry: Option<u32>,
    /// Parked-question timeout in seconds; 0 waits forever. Default 0.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ask_timeout_secs: Option<u64>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum FailoverMode {
    Off,
    #[default]
    Ask,
    Auto,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FailoverTarget {
    pub harness: String,
    pub model: Option<String>,
}

impl FailoverTarget {
    pub fn new(harness: impl Into<String>, model: Option<String>) -> Self {
        Self {
            harness: harness.into(),
            model,
        }
    }

    pub fn label(&self) -> String {
        match &self.model {
            Some(model) => format!("{}/{}", self.harness, model),
            None => self.harness.clone(),
        }
    }

    /// Parse `harness` or `harness/model`. Model ids may themselves contain
    /// slashes (`opencode/zai-coding-plan/glm`), so only the first separator
    /// is structural.
    pub fn parse(raw: &str) -> Result<Self, String> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err("failover target is empty".into());
        }
        let (harness, model) = match trimmed.split_once('/') {
            Some((harness, model)) => (harness.trim(), Some(model.trim().to_string())),
            None => (trimmed, None),
        };
        if harness.is_empty() || model.as_deref().is_some_and(str::is_empty) {
            return Err(format!(
                "invalid failover target '{raw}' (expected harness or harness/model)"
            ));
        }
        Ok(Self::new(harness, model))
    }
}

impl Serialize for FailoverTarget {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        serializer.serialize_str(&self.label())
    }
}

impl<'de> Deserialize<'de> for FailoverTarget {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Repr {
            Pair(String),
            Structured {
                harness: String,
                #[serde(default)]
                model: Option<String>,
            },
        }
        match Repr::deserialize(deserializer)? {
            Repr::Pair(pair) => Self::parse(&pair).map_err(serde::de::Error::custom),
            Repr::Structured { harness, model } => Ok(Self::new(harness, model)),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize, Serialize)]
pub struct Failover {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<FailoverMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to: Option<Vec<FailoverTarget>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_handoffs: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on: Option<Vec<crate::watchdog::FailureClass>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedFailover {
    pub mode: FailoverMode,
    pub to: Option<Vec<FailoverTarget>>,
    pub max_handoffs: u32,
    pub on: Vec<crate::watchdog::FailureClass>,
}

impl ResolvedFailover {
    pub fn default_on() -> Vec<crate::watchdog::FailureClass> {
        use crate::watchdog::FailureClass as F;
        vec![
            F::ProviderQuota,
            F::ProviderAccount,
            F::ContentPolicy,
            F::Incomplete,
            F::Transient,
            F::Timeout,
            F::Crash,
        ]
    }

    pub fn resolve(flow: Option<&Failover>, task: Option<&Failover>) -> Self {
        let mut resolved = Self {
            mode: FailoverMode::Ask,
            to: None,
            max_handoffs: 2,
            on: Self::default_on(),
        };
        for layer in [flow, task].into_iter().flatten() {
            if let Some(mode) = layer.mode {
                resolved.mode = mode;
            }
            if let Some(to) = &layer.to {
                resolved.to = Some(to.clone());
            }
            if let Some(max_handoffs) = layer.max_handoffs {
                resolved.max_handoffs = max_handoffs;
            }
            if let Some(on) = &layer.on {
                resolved.on = on.clone();
            }
        }
        resolved
    }

    pub fn for_task(flow: &Flow, task: &Task) -> Self {
        Self::resolve(flow.failover.as_ref(), task.failover.as_ref())
    }
}

/// Where a task's file side-effects land. See `Task::workspace`.
#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum Workspace {
    /// An isolated per-task work dir under the run (`<run>/tasks/<id>/work`).
    /// The default: agents write their scratch files there, never into the
    /// repo, and `${task.work}` / `ZORI_TASK_WORK` point at it.
    Task,
    /// The flow's cwd (or zori's own cwd) — the pre-isolation behaviour,
    /// for tasks that must edit the project in place.
    Flow,
    /// A dedicated Git worktree at this run's pinned base.
    Worktree,
}

/// Semantic CLI agent permission / execution mode (D15).
///
/// Each harness maps these to its own CLI flags (see `Connector::permission_modes`).
/// `Bypass` is the default when unset so headless runs do not hang on prompts;
/// operators can switch any node off bypass from the Brief tab or YAML.
#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "kebab-case")]
pub enum PermissionMode {
    /// Full-access / bypass mode (zori default, D15).
    Bypass,
    /// Auto-approve workspace edits without unrestricted bypass.
    AcceptEdits,
    /// Read-only / plan mode — analyze without modifying files.
    Plan,
    /// Standard non-bypass mode (CLI's default / safe approval policy).
    Default,
}

impl PermissionMode {
    /// True when this mode disables bypass.
    pub fn is_non_bypass(self) -> bool {
        self != Self::Bypass
    }

    /// Short kebab-case identifier matching serde serialization.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Bypass => "bypass",
            Self::AcceptEdits => "accept-edits",
            Self::Plan => "plan",
            Self::Default => "default",
        }
    }

    /// Privilege rank used by orchestration non-escalation checks:
    /// plan (0) < default (1) < accept-edits (2) < bypass (3).
    pub fn privilege_rank(self) -> u8 {
        match self {
            Self::Plan => 0,
            Self::Default => 1,
            Self::AcceptEdits => 2,
            Self::Bypass => 3,
        }
    }
}

/// serde helper: omit a bool that is just the default `false`.
fn is_false(b: &bool) -> bool {
    !*b
}

/// serde helper: omit zero-valued numeric provenance/counter fields.
pub fn is_zero_u32(v: &u32) -> bool {
    *v == 0
}

/// Validate non-scheduling graph relations (`spawned_by` provenance,
/// `reviews`, `continues`) for a static flow or a proposed graph.
pub fn validate_relations(tasks: &[Task]) -> Vec<String> {
    let ids: std::collections::HashSet<&str> = tasks.iter().map(|t| t.id.as_str()).collect();
    let mut errors = Vec::new();
    for task in tasks {
        for (field, value) in [
            ("spawned_by", task.spawned_by.as_deref()),
            ("reviews", task.reviews.as_deref()),
            ("continues", task.continues.as_deref()),
        ] {
            if value == Some(task.id.as_str()) {
                errors.push(format!(
                    "task '{}': {field} cannot reference itself",
                    task.id
                ));
            }
        }
        for (field, value) in [
            ("reviews", task.reviews.as_deref()),
            ("continues", task.continues.as_deref()),
        ] {
            if let Some(target) = value {
                if !ids.contains(target) {
                    errors.push(format!(
                        "task '{}': {field} references unknown node '{target}'",
                        task.id
                    ));
                }
            }
        }
        if let Some(target) = task.reviews.as_deref() {
            if ids.contains(target) && !task.depends_on.iter().any(|d| d == target) {
                errors.push(format!(
                    "task '{}': reviews target '{target}' must also be in depends_on",
                    task.id
                ));
            }
        }
        let mut seen_missing = std::collections::HashSet::new();
        for missing in &task.allow_missing {
            if !seen_missing.insert(missing.as_str()) {
                errors.push(format!(
                    "task '{}': allow_missing contains duplicate '{missing}'",
                    task.id
                ));
            }
            if !task.depends_on.iter().any(|d| d == missing) {
                errors.push(format!(
                    "task '{}': allow_missing entry '{missing}' must also be in depends_on",
                    task.id
                ));
            }
        }
    }

    // `continues` is a chain, never a scheduling edge; reject cycles here so
    // provenance stays a finite version history even though the DAG checker
    // deliberately ignores it.
    let by_id: std::collections::HashMap<&str, &Task> =
        tasks.iter().map(|t| (t.id.as_str(), t)).collect();
    for task in tasks {
        let mut seen = std::collections::HashSet::new();
        let mut cur = task.continues.as_deref();
        while let Some(id) = cur {
            if !seen.insert(id) || id == task.id {
                errors.push(format!(
                    "task '{}': continues chain contains a cycle",
                    task.id
                ));
                break;
            }
            cur = by_id.get(id).and_then(|t| t.continues.as_deref());
        }
    }
    errors
}

pub fn validate_failover(flow: &Flow) -> Vec<String> {
    fn target_errors(owner: &str, failover: &Failover, errors: &mut Vec<String>) {
        if failover.mode == Some(FailoverMode::Off) {
            return;
        }
        if failover.max_handoffs == Some(0) {
            errors.push(format!("{owner}: failover.max_handoffs must be at least 1"));
        }
        if let Some(targets) = &failover.to {
            let mut seen = std::collections::HashSet::new();
            for target in targets {
                if target.harness.trim().is_empty() {
                    errors.push(format!("{owner}: failover.to contains an empty harness"));
                }
                if target.model.as_deref().is_some_and(|m| m.trim().is_empty()) {
                    errors.push(format!(
                        "{owner}: failover target '{}' has an empty model",
                        target.harness
                    ));
                }
                if !seen.insert(target.label()) {
                    errors.push(format!(
                        "{owner}: failover.to contains duplicate '{}'",
                        target.label()
                    ));
                }
            }
        }
    }

    let mut errors = Vec::new();
    if let Some(failover) = &flow.failover {
        target_errors("flow", failover, &mut errors);
    }
    for task in &flow.tasks {
        if let Some(failover) = &task.failover {
            target_errors(&format!("task '{}'", task.id), failover, &mut errors);
        }
    }
    errors
}

pub(crate) fn validate_check(task: &Task) -> anyhow::Result<()> {
    if let Some(check) = &task.check {
        anyhow::ensure!(
            !check.trim().is_empty() && check.chars().count() <= 2000,
            "task '{}': check must contain 1–2000 characters and cannot be blank",
            task.id
        );
    }
    if let Some(condition) = &task.condition {
        let len = condition.chars().count();
        anyhow::ensure!(
            !condition.trim().is_empty() && (1..=200).contains(&len),
            "task '{}': condition must contain 1–200 characters and cannot be blank",
            task.id
        );
    }
    if let Some(arm) = &task.arm {
        let len = arm.chars().count();
        anyhow::ensure!(
            !arm.trim().is_empty() && (1..=100).contains(&len),
            "task '{}': arm must contain 1–100 characters and cannot be blank",
            task.id
        );
    }
    if let Some(repeats) = task.check_repeats {
        anyhow::ensure!(
            (1..=10).contains(&repeats),
            "task '{}': check_repeats must be between 1 and 10",
            task.id
        );
    }
    if task.view.as_deref() == Some("derby") && !task.runs.is_empty() {
        anyhow::ensure!(
            task.depends_on.is_empty(),
            "task '{}': runs cannot be combined with depends_on arms — a run derby judges whole runs, not graph nodes",
            task.id
        );
        anyhow::ensure!(
            (2..=8).contains(&task.runs.len()),
            "task '{}': runs must list 2–8 run ids",
            task.id
        );
        let mut seen = std::collections::BTreeSet::new();
        for entry in &task.runs {
            let run_id = entry.split_once('=').map(|(id, _)| id).unwrap_or(entry);
            let len = run_id.trim().chars().count();
            anyhow::ensure!(
                !run_id.trim().is_empty()
                    && (1..=200).contains(&len)
                    && !run_id.contains('/')
                    && run_id != "."
                    && run_id != "..",
                "task '{}': invalid run id '{run_id}' in runs",
                task.id
            );
            anyhow::ensure!(
                seen.insert(run_id.to_string()),
                "task '{}': duplicate run id '{run_id}' in runs",
                task.id
            );
        }
        for (run_id, condition) in &task.run_conditions {
            let len = condition.chars().count();
            anyhow::ensure!(
                !condition.trim().is_empty() && (1..=200).contains(&len),
                "task '{}': run_conditions.{run_id} must contain 1–200 characters",
                task.id
            );
            anyhow::ensure!(
                task.runs.iter().any(|entry| {
                    entry.split_once('=').map(|(id, _)| id).unwrap_or(entry) == run_id
                }),
                "task '{}': run_conditions key '{run_id}' is not one of runs",
                task.id
            );
        }
    } else {
        anyhow::ensure!(
            task.runs.is_empty() && task.run_conditions.is_empty(),
            "task '{}': runs/run_conditions are only valid on a view: derby judge",
            task.id
        );
    }
    Ok(())
}

/// Warn when the same `arm:` label would feed two different arm sinks: a
/// stage shared by two pipelines makes each sink's member cone ambiguous.
/// The dossier still takes each sink's own cone; this keeps the smell visible
/// at validation time (ADR derby-pipeline §1.1).
pub fn arm_overlap_warnings(flow: &Flow) -> Vec<String> {
    let by_id: std::collections::HashMap<&str, &Task> =
        flow.tasks.iter().map(|t| (t.id.as_str(), t)).collect();
    let sinks: BTreeSet<&str> = flow
        .tasks
        .iter()
        .filter(|t| t.view.as_deref() == Some("derby"))
        .flat_map(|t| t.depends_on.iter().map(String::as_str))
        .collect();
    if sinks.is_empty() {
        return Vec::new();
    }
    // member node id -> the arm sinks whose same-label cone contains it.
    let mut feeders: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for sink in &sinks {
        let Some(sink_task) = by_id.get(sink) else {
            continue;
        };
        let Some(label) = sink_task.arm.as_deref() else {
            continue;
        };
        let mut seen = std::collections::HashSet::new();
        let mut stack: Vec<&str> = sink_task.depends_on.iter().map(String::as_str).collect();
        while let Some(id) = stack.pop() {
            if !seen.insert(id) {
                continue;
            }
            let Some(task) = by_id.get(id) else {
                continue;
            };
            if task.arm.as_deref() == Some(label) {
                feeders.entry(id).or_default().push(sink);
            }
            stack.extend(task.depends_on.iter().map(String::as_str));
        }
    }
    let mut warnings = Vec::new();
    for (member, sink_list) in &feeders {
        let label = by_id
            .get(member)
            .and_then(|t| t.arm.as_deref())
            .unwrap_or_default();
        let mut sink_list = sink_list.clone();
        sink_list.sort_unstable();
        sink_list.dedup();
        if sink_list.len() > 1 {
            warnings.push(format!(
                "arm '{}': stage '{}' is shared by arm sinks {} — each sink's pipeline cone claims it",
                label,
                member,
                sink_list.join(", ")
            ));
        }
        if sinks.contains(member) {
            warnings.push(format!(
                "arm '{}': '{}' is both an arm sink and a stage inside another arm's cone",
                label, member
            ));
        }
    }
    warnings
}

impl Task {
    /// The `in` field, named to avoid the Rust keyword.
    pub fn in_text(&self) -> &str {
        &self.in_field
    }

    /// Bare run ids of a run-derby judge (`runs` entries may embed `=cond`).
    pub fn run_arm_ids(&self) -> Vec<String> {
        self.runs
            .iter()
            .map(|entry| {
                entry
                    .split_once('=')
                    .map(|(id, _)| id)
                    .unwrap_or(entry)
                    .trim()
                    .to_string()
            })
            .collect()
    }

    /// The operator condition label for one run-derby arm, if any: an
    /// embedded `run_id=cond` entry wins over `run_conditions`.
    pub fn run_arm_condition(&self, run_id: &str) -> Option<String> {
        for entry in &self.runs {
            if let Some((id, cond)) = entry.split_once('=') {
                if id.trim() == run_id {
                    let cond = cond.trim();
                    if !cond.is_empty() {
                        return Some(cond.to_string());
                    }
                }
            }
        }
        self.run_conditions
            .get(run_id)
            .map(|c| c.trim().to_string())
            .filter(|c| !c.is_empty())
    }
}

/// User overrides merged on top of a built-in harness definition. A field set
/// to `Some(..)` replaces the built-in; `extra_args` is appended, not replaced.
#[derive(Debug, Clone, Deserialize, Serialize, Default)]
pub struct HarnessOverride {
    /// Continue a text-only CLI using the node's saved prompt and replies.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transcript_chat: Option<bool>,
    /// Short routing advice for the flow planner.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Operator notes, keyed by the exact ID in this harness's model list.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub model_notes: BTreeMap<String, String>,
    /// Replace the base command (argv[0..]). Use this to point a custom CLI at
    /// its real entrypoint, or to wrap coddy/codex in a sandbox/`stdbuf`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub command: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model_flag: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cwd_flag: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prompt_via: Option<PromptVia>,
    /// When `prompt_via == arg`: the flag that precedes the prompt
    /// (`-p`, `--prompt`…). `None` on a *user-defined* harness keeps the
    /// historical `-p` default; a built-in keeps its own unless overridden.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_arg: Option<String>,
    /// Args appended after the harness's own flags, before the task's `args`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extra_args: Vec<String>,
    /// When `prompt_via: file`: the flag that takes the prompt-file path.
    /// Without it, a custom harness declaring `prompt_via: file` cannot
    /// receive the prompt and is rejected at plan time (review F02).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_file_flag: Option<String>,
    /// When `prompt_via: file`: args emitted just before `prompt_file_flag`,
    /// e.g. Devin's `-p`. There the print-mode flag doubles as `prompt_arg`, so
    /// file mode would drop it and Devin would start an interactive session.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub prompt_file_args: Vec<String>,
    /// An argv whose stdout is one model id per line — how the console lists
    /// selectable models for a *custom* harness (built-ins have their own
    /// sources; see `crate::models`). Empty means "no listing available".
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub models_cmd: Vec<String>,
    /// Flags a task's `args` may replace (rather than sit next to). See
    /// [`Connector::replaceable_flags`]; use this to make a custom harness's
    /// single-value flags overridable the way codex's `-s` is.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub replaceable_flags: Vec<String>,
    /// Optional mapping from semantic permission modes (`bypass`, `accept-edits`,
    /// `plan`, `default`) to CLI args for this harness.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub permission_modes: BTreeMap<PermissionMode, Vec<String>>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
}

/// How the prompt reaches the CLI: as a positional/flag argument, on stdin,
/// or via a prompt file (the `--prompt-file` style some CLIs offer).
#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum PromptVia {
    /// Passed as its own argv token (`-p <prompt>`).
    Arg,
    /// Written to the child's stdin.
    Stdin,
    /// Written to a temp file, passed through `prompt_file_flag`.
    File,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The builder stores canvas coordinates on each task; the runner ignores
    /// them, but they must survive the JSON↔Flow↔YAML round-trip so a flow
    /// clicked together in `zori ui` reopens with its layout intact — and a
    /// task without a position must not gain an empty `pos:` line on disk.
    #[test]
    fn task_pos_round_trips_and_omits_when_absent() {
        let yaml = "name: f\ntasks:\n\
                    - id: a\n  harness: echo\n  in: hi\n  pos: {x: 120, y: 40}\n\
                    - id: b\n  harness: echo\n  in: yo\n";
        let flow: Flow = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(flow.tasks[0].pos, Some(TaskPos { x: 120.0, y: 40.0 }));
        assert_eq!(flow.tasks[1].pos, None);

        let out = serde_yaml::to_string(&flow).unwrap();
        let reparsed: Flow = serde_yaml::from_str(&out).unwrap();
        assert_eq!(reparsed.tasks[0].pos, Some(TaskPos { x: 120.0, y: 40.0 }));
        assert_eq!(reparsed.tasks[1].pos, None);
        assert_eq!(out.matches("pos:").count(), 1, "pos omitted for b: {out}");
    }

    /// The skill fields must round-trip through YAML (a flow clicked together
    /// in `zori ui` reopens with its skills intact) yet stay absent from the
    /// serialised file when empty, so a saved flow still reads hand-written.
    #[test]
    fn skills_round_trip_and_omit_when_empty() {
        let yaml = "name: f\nskills: [zori-config]\nskills_dirs: [~/x]\ntasks:\n\
                    - id: a\n  harness: echo\n  in: hi\n  skills: [extra]\n\
                    - id: b\n  harness: echo\n  in: yo\n";
        let flow: Flow = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(flow.skills, vec!["zori-config"]);
        assert_eq!(flow.skills_dirs, vec![PathBuf::from("~/x")]);
        assert_eq!(flow.tasks[0].skills, vec!["extra"]);
        assert_eq!(flow.tasks[1].skills, Vec::<String>::new());

        let out = serde_yaml::to_string(&flow).unwrap();
        let reparsed: Flow = serde_yaml::from_str(&out).unwrap();
        assert_eq!(reparsed.skills, vec!["zori-config"]);
        assert_eq!(reparsed.tasks[0].skills, vec!["extra"]);

        // A flow with no skills writes no `skills:`/`skills_dirs:` line at all.
        let bare = Flow {
            mode: crate::config::FlowMode::Pipeline,
            crew: None,
            orchestration: None,
            name: "g".into(),
            cwd: None,
            permission_mode: None,
            default_timeout_secs: None,
            max_parallel: None,
            inputs: BTreeMap::new(),
            harnesses: BTreeMap::new(),
            watchdog: None,
            skills: vec![],
            skills_dirs: vec![],
            team_context: None,
            tasks: vec![flow.tasks[1].clone()],
            failover: None,
        };
        let out = serde_yaml::to_string(&bare).unwrap();
        assert!(!out.contains("skills"), "empty skills omitted: {out}");
    }

    #[test]
    fn harness_permission_modes_parse_from_yaml_keys() {
        let yaml = r#"
command: ["my-agent", "run"]
permission_modes:
  bypass: ["--approve-all"]
  accept-edits: ["--approve", "edits"]
  plan: ["--approve", "none"]
  default: []
"#;
        let o: HarnessOverride = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(
            o.permission_modes[&PermissionMode::Bypass],
            vec!["--approve-all".to_string()]
        );
        assert_eq!(
            o.permission_modes[&PermissionMode::AcceptEdits],
            vec!["--approve".to_string(), "edits".to_string()]
        );
        assert!(o.permission_modes[&PermissionMode::Default].is_empty());
    }

    #[test]
    fn permission_mode_round_trips_and_omits_when_absent() {
        let yaml = "name: f\npermission_mode: plan\ntasks:\n\
                    - id: a\n  harness: agy\n  in: hi\n  permission_mode: accept-edits\n\
                    - id: b\n  harness: agy\n  in: yo\n";
        let flow: Flow = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(flow.permission_mode, Some(PermissionMode::Plan));
        assert_eq!(
            flow.tasks[0].permission_mode,
            Some(PermissionMode::AcceptEdits)
        );
        assert_eq!(flow.tasks[1].permission_mode, None);

        let out = serde_yaml::to_string(&flow).unwrap();
        let reparsed: Flow = serde_yaml::from_str(&out).unwrap();
        assert_eq!(reparsed.permission_mode, Some(PermissionMode::Plan));
        assert_eq!(
            reparsed.tasks[0].permission_mode,
            Some(PermissionMode::AcceptEdits)
        );
        assert_eq!(reparsed.tasks[1].permission_mode, None);
        assert_eq!(
            out.matches("permission_mode:").count(),
            2,
            "unset task permission_mode omitted: {out}"
        );
    }

    #[test]
    fn orchestration_round_trip_defaults_and_validation() {
        let yaml = r#"name: f
orchestration:
  mode: autonomous
  max_nodes: 7
  max_depth: 2
  max_review_rounds: 1
  max_parallel: 3
  timeout_minutes: 20
  allowed_huskies: [reviewer]
tasks:
  - id: a
    harness: echo
    in: hi
"#;
        let flow: Flow = serde_yaml::from_str(yaml).unwrap();
        let orch = flow.orchestration.as_ref().unwrap();
        assert_eq!(orch.mode, OrchestrationMode::Autonomous);
        assert_eq!(orch.max_nodes, Some(7));
        assert_eq!(orch.allowed_huskies, vec!["reviewer"]);
        let resolved = ResolvedOrchestration::from_flow(&flow);
        assert_eq!(resolved.max_nodes, 7);
        assert_eq!(resolved.max_depth, 2);
        assert_eq!(resolved.max_review_rounds, 1);

        let out = serde_yaml::to_string(&flow).unwrap();
        assert!(out.contains("orchestration:"), "{out}");
        let back: Flow = serde_yaml::from_str(&out).unwrap();
        assert_eq!(back.orchestration, flow.orchestration);

        let mut bare = flow.clone();
        bare.orchestration = None;
        let bare_yaml = serde_yaml::to_string(&bare).unwrap();
        assert!(!bare_yaml.contains("orchestration"), "{bare_yaml}");
        let manual = ResolvedOrchestration::from_flow(&bare);
        assert_eq!(manual.mode, OrchestrationMode::Manual);
        assert_eq!(manual.max_nodes, DEFAULT_MAX_NODES);
        assert_eq!(manual.max_depth, DEFAULT_MAX_DEPTH);
        assert_eq!(manual.max_review_rounds, DEFAULT_MAX_REVIEW_ROUNDS);

        for bad in [
            "max_nodes: 0",
            "max_parallel: 0",
            "timeout_minutes: 0",
            "allowed_huskies: [Bad_Name]",
            "allowed_huskies: [reviewer, reviewer]",
        ] {
            let bad_yaml = format!(
                "name: f\norchestration:\n  mode: autonomous\n  {bad}\ntasks:\n  - id: a\n    harness: echo\n    in: hi\n"
            );
            let bad_flow: Flow = serde_yaml::from_str(&bad_yaml).unwrap();
            assert!(
                !validate_orchestration(&bad_flow).is_empty(),
                "{bad} must be rejected"
            );
        }
    }

    #[test]
    fn failover_config_parses_resolves_roundtrips_and_validates() {
        let yaml = r#"name: f
failover:
  mode: ask
  to: [claude/sonnet, opencode/zai-coding-plan/glm-5.1]
  max_handoffs: 3
  on: [provider_quota, transient]
tasks:
  - id: a
    harness: codex
    model: gpt
    in: hi
    failover:
      mode: auto
      to: [agy/gemini]
"#;
        let flow: Flow = serde_yaml::from_str(yaml).unwrap();
        let resolved = ResolvedFailover::for_task(&flow, &flow.tasks[0]);
        assert_eq!(resolved.mode, FailoverMode::Auto);
        assert_eq!(resolved.to.as_ref().unwrap()[0].label(), "agy/gemini");
        assert_eq!(resolved.max_handoffs, 3);
        assert_eq!(
            resolved.on,
            vec![
                crate::watchdog::FailureClass::ProviderQuota,
                crate::watchdog::FailureClass::Transient
            ]
        );
        assert_eq!(
            flow.failover.as_ref().unwrap().to.as_ref().unwrap()[1].label(),
            "opencode/zai-coding-plan/glm-5.1",
            "only the first slash separates harness from model"
        );
        let out = serde_yaml::to_string(&flow).unwrap();
        assert!(out.contains("mode: auto"), "{out}");
        let back: Flow = serde_yaml::from_str(&out).unwrap();
        assert_eq!(back.failover, flow.failover);
        assert_eq!(back.tasks[0].failover, flow.tasks[0].failover);

        let mut duplicate = flow.clone();
        duplicate.failover.as_mut().unwrap().to = Some(vec![
            FailoverTarget::new("claude", Some("sonnet".into())),
            FailoverTarget::new("claude", Some("sonnet".into())),
        ]);
        assert!(validate_failover(&duplicate)
            .iter()
            .any(|e| e.contains("duplicate 'claude/sonnet'")));
        let mut zero = flow.clone();
        zero.failover.as_mut().unwrap().max_handoffs = Some(0);
        assert!(validate_failover(&zero)
            .iter()
            .any(|e| e.contains("max_handoffs must be at least 1")));
        assert!(FailoverTarget::parse("claude").unwrap().model.is_none());
        assert!(
            FailoverTarget::parse("opencode/zai/glm")
                .unwrap()
                .model
                .as_deref()
                == Some("zai/glm")
        );
        assert!(FailoverTarget::parse("/model").is_err());
        assert!(FailoverTarget::parse("claude/").is_err());
    }

    #[test]
    fn derby_condition_and_check_repeats_round_trip_and_validate() {
        let yaml = r#"name: f
tasks:
  - id: arm-a
    harness: echo
    in: hi
    condition: codex+skill
  - id: judge
    harness: echo
    in: judge
    depends_on: [arm-a]
    view: derby
    check: cargo test
    check_repeats: 3
"#;
        let flow: Flow = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(flow.tasks[0].condition.as_deref(), Some("codex+skill"));
        assert_eq!(flow.tasks[1].check_repeats, Some(3));
        for task in &flow.tasks {
            assert!(validate_check(task).is_ok(), "{}", task.id);
        }
        let out = serde_yaml::to_string(&flow).unwrap();
        assert!(out.contains("condition: codex+skill"), "{out}");
        assert!(out.contains("check_repeats: 3"), "{out}");

        let mut bad = flow.tasks[0].clone();
        bad.condition = Some("   ".into());
        assert!(validate_check(&bad).is_err());
        bad.condition = Some("x".repeat(201));
        assert!(validate_check(&bad).is_err());
        bad.condition = None;
        bad.check_repeats = Some(0);
        assert!(validate_check(&bad).is_err());
        bad.check_repeats = Some(11);
        assert!(validate_check(&bad).is_err());
        bad.check_repeats = Some(10);
        assert!(validate_check(&bad).is_ok());
    }

    #[test]
    fn relation_validation_separates_provenance_from_the_dag() {
        let yaml = r#"name: f
tasks:
  - id: executor
    harness: echo
    in: implement
  - id: reviewer
    harness: echo
    depends_on: [executor]
    reviews: executor
    spawned_by: executor
    in: review
  - id: executor-v2
    harness: echo
    depends_on: [reviewer]
    continues: executor
    in: fix
"#;
        let flow: Flow = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(validate_relations(&flow.tasks), Vec::<String>::new());
        let out = serde_yaml::to_string(&flow).unwrap();
        assert!(out.contains("spawned_by: executor"), "{out}");
        assert!(out.contains("reviews: executor"), "{out}");
        assert!(out.contains("continues: executor"), "{out}");

        let mut missing = flow.clone();
        missing.tasks[2].continues = Some("ghost".into());
        assert!(validate_relations(&missing.tasks)
            .iter()
            .any(|e| e.contains("unknown node")));
        let mut not_dep = flow.clone();
        not_dep.tasks[1].depends_on.clear();
        assert!(validate_relations(&not_dep.tasks)
            .iter()
            .any(|e| e.contains("must also be in depends_on")));
        let mut missing_edge = flow.clone();
        missing_edge.tasks[1].allow_missing = vec!["executor".into()];
        assert_eq!(
            validate_relations(&missing_edge.tasks),
            Vec::<String>::new(),
            "allow_missing is a consumer-side exception on an existing edge"
        );
        missing_edge.tasks[1].depends_on.clear();
        assert!(validate_relations(&missing_edge.tasks)
            .iter()
            .any(|e| e.contains("allow_missing entry 'executor' must also be in depends_on")));
        let mut duplicate_missing = flow.clone();
        duplicate_missing.tasks[1].allow_missing = vec!["executor".into(), "executor".into()];
        assert!(validate_relations(&duplicate_missing.tasks)
            .iter()
            .any(|e| e.contains("allow_missing contains duplicate 'executor'")));
        let mut cyclic = flow.clone();
        cyclic.tasks[0].continues = Some("executor-v2".into());
        assert!(validate_relations(&cyclic.tasks)
            .iter()
            .any(|e| e.contains("cycle")));
        let mut self_review = flow.clone();
        self_review.tasks[1].reviews = Some("reviewer".into());
        assert!(validate_relations(&self_review.tasks)
            .iter()
            .any(|e| e.contains("cannot reference itself")));
    }
}
