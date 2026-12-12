//! Config schema for a zori flow.
//!
//! A flow is a small DAG of tasks. Each task hands one prompt to one CLI agent
//! (a "harness") running one model, and writes its result somewhere so that
//! downstream tasks can consume it. Everything is driven by config, per the
//! owner's brief: `{ in, harness, model, out }` plus `depends_on` to wire the DAG.

use std::collections::BTreeMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// A whole flow: a named set of tasks wired into a DAG.
///
/// `Serialize` exists so the `zori ui` flow builder can round-trip a flow:
/// the browser edits a JSON spec, the server parses it as `Flow` (validation),
/// then re-serialises it to the YAML written to disk. The `skip_serializing_if`
/// attributes keep that YAML free of empty/`null` fields so a saved file reads
/// like a hand-written one.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Flow {
    pub name: String,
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
    pub tasks: Vec<Task>,
}

/// One node in the DAG: one prompt to one harness+model.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Task {
    /// Unique id; referenced as `${steps.<id>.output}` and in `depends_on`.
    pub id: String,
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
    #[serde(rename = "in")]
    pub in_field: String,
    /// Plain-language description of what the agent should produce. Appended
    /// to the prompt as an "# Output" section — "out, in plain words, part of
    /// the starting prompt" per the brief.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub out: Option<String>,
    /// Ids of tasks this one waits for.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub depends_on: Vec<String>,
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
}

/// serde helper: omit a bool that is just the default `false`.
fn is_false(b: &bool) -> bool {
    !*b
}

pub(crate) fn validate_check(task: &Task) -> anyhow::Result<()> {
    if let Some(check) = &task.check {
        anyhow::ensure!(
            !check.trim().is_empty() && check.chars().count() <= 2000,
            "task '{}': check must contain 1–2000 characters and cannot be blank",
            task.id
        );
    }
    Ok(())
}

impl Task {
    /// The `in` field, named to avoid the Rust keyword.
    pub fn in_text(&self) -> &str {
        &self.in_field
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
}
