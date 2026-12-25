//! Harness connectors: how a task becomes an argv + stdin for a CLI agent.
//!
//! Built-ins cover the CLIs the owner drives — coddy, codex, opencode, claude, pi, qwen, agy —
//! plus an `echo` harness used by smoke tests and `zori run --dry-run` so the
//! DAG can be exercised without spending any model tokens. Every connector is
//! overridable from config (see `HarnessOverride`) and via env vars, because
//! entrypoints in particular live inside .app bundles and may move.
//!
//! The agent connectors map `model:` to each CLI's flags. Prompt and echo
//! have no per-run model selection. `supports_model` records that capability.

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{bail, Result};

use crate::config::{HarnessOverride, PermissionMode, PromptVia, Task};

/// One selectable permission/execution mode advertised by a harness.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PermissionModeSpec {
    pub id: PermissionMode,
    pub label: String,
    pub args: Vec<String>,
}

/// A fully-resolved connector: built-in merged with any user override.
#[derive(Debug, Clone)]
pub struct Connector {
    pub transcript_chat: bool,
    pub id: String,
    /// Base argv before per-task flags (e.g. `["coddy"]`).
    pub command: Vec<String>,
    /// Flag carrying the model, or `None` when the harness cannot pick per run.
    pub model_flag: Option<String>,
    /// Flag carrying the working directory.
    pub cwd_flag: Option<String>,
    /// How the prompt is delivered.
    pub prompt_via: PromptVia,
    /// When `prompt_via == Arg`: the flag that precedes the prompt
    /// (e.g. `-p`). `None` means the prompt is a bare positional argument.
    pub prompt_arg: Option<String>,
    /// When `prompt_via == File`: the flag that takes the temp-file path.
    pub prompt_file_flag: Option<String>,
    /// When `prompt_via == File`: args emitted just before `prompt_file_flag`
    /// (Devin's print-mode `-p`, which arg mode sends as `prompt_arg`).
    pub prompt_file_args: Vec<String>,
    /// Whether the harness honours a per-run model at all.
    pub supports_model: bool,
    /// Built-in trailing args (e.g. codex's `-s danger-full-access`), before the
    /// task's own `args`.
    pub extra_args: Vec<String>,
    /// Flags in `extra_args` that a task's own `args` may *replace* rather than
    /// sit next to. When a task supplies any of these flags, the connector
    /// drops its built-in occurrence (flag plus its value) so the CLI sees a
    /// single value — matching single-value flag semantics (e.g. codex's
    /// `-s <mode>`, where emitting `-s danger-full-access -s read-only` is wrong
    /// and only works by clap last-wins luck). Aliases of the same flag (e.g.
    /// `-s` and `--sandbox`) belong to one group: supplying any one replaces
    /// the built-in occurrences of all of them. Only flags whose value never
    /// begins with `-` may be listed, so value-stripping stays safe.
    pub replaceable_flags: Vec<String>,
    /// Selectable permission/execution modes for this harness (D15).
    /// Empty for harnesses without permission modes (`pi`, `echo`, `prompt`).
    pub permission_modes: Vec<PermissionModeSpec>,
    /// Flag group stripped from `extra_args` when a task's `permission_mode`
    /// overrides the default bypass flag (and checked in `task.args` so
    /// explicit task `args` always win).
    pub permission_flags: Vec<String>,
    /// Built-in env for the child process.
    pub env: BTreeMap<String, String>,
    /// Whether this harness is a real agent (false for `echo`). Drives warnings.
    pub is_agent: bool,
    /// Whether this harness speaks the Agent Client Protocol (ACP) over stdio JSON-RPC.
    pub acp: bool,
}

impl Connector {
    /// Resolve CLI args for a semantic `PermissionMode` on this connector.
    /// Returns `None` when the connector has no permission modes (`pi`, `echo`).
    /// For a non-bypass mode not explicitly listed on this harness (e.g. `plan`
    /// on `opencode`), falls back to `Default` or the last non-bypass mode so
    /// disabling bypass always takes effect.
    pub fn permission_mode_args(&self, mode: PermissionMode) -> Option<&[String]> {
        if let Some(spec) = self.permission_modes.iter().find(|m| m.id == mode) {
            return Some(&spec.args);
        }
        if mode.is_non_bypass() {
            if let Some(spec) = self
                .permission_modes
                .iter()
                .find(|m| m.id == PermissionMode::Default)
            {
                return Some(&spec.args);
            }
            if let Some(spec) = self
                .permission_modes
                .iter()
                .rev()
                .find(|m| m.id.is_non_bypass())
            {
                return Some(&spec.args);
            }
        }
        None
    }
}

fn mode_spec(id: PermissionMode, label: &str, args: &[&str]) -> PermissionModeSpec {
    PermissionModeSpec {
        id,
        label: label.into(),
        args: args.iter().map(|s| (*s).into()).collect(),
    }
}

fn default_mode_label(mode: PermissionMode) -> &'static str {
    match mode {
        PermissionMode::Bypass => "Bypass (default)",
        PermissionMode::AcceptEdits => "Accept edits",
        PermissionMode::Plan => "Plan (read-only)",
        PermissionMode::Default => "Default (no bypass)",
    }
}

fn collect_mode_flags(modes: &[PermissionModeSpec]) -> Vec<String> {
    let mut flags = Vec::new();
    for spec in modes {
        for tok in &spec.args {
            if tok.starts_with('-') {
                let flag = tok.split_once('=').map_or(tok.as_str(), |(f, _)| f);
                if !flags.iter().any(|existing| existing == flag) {
                    flags.push(flag.to_string());
                }
            }
        }
    }
    flags
}

fn specs_from_map(map: &BTreeMap<PermissionMode, Vec<String>>) -> Vec<PermissionModeSpec> {
    let order = [
        PermissionMode::Bypass,
        PermissionMode::AcceptEdits,
        PermissionMode::Plan,
        PermissionMode::Default,
    ];
    order
        .into_iter()
        .filter_map(|id| {
            map.get(&id).map(|args| PermissionModeSpec {
                id,
                label: default_mode_label(id).into(),
                args: args.clone(),
            })
        })
        .collect()
}

/// Environment var that overrides each built-in command's argv[0]/entrypoint.
const ENV_BIN: &[(&str, &str)] = &[
    ("coddy", "ZORI_CODDY_BIN"),
    ("codex", "ZORI_CODEX_BIN"),
    ("opencode", "ZORI_OPENCODE_BIN"),
    ("claude", "ZORI_CLAUDE_BIN"),
    ("pi", "ZORI_PI_BIN"),
    ("qwen", "ZORI_QWEN_BIN"),
    ("agy", "ZORI_AGY_BIN"),
    ("devin", "ZORI_DEVIN_BIN"),
];
const CODDY_PERMISSION_FLAGS: &[&str] = &["--permission-mode", "-permission-mode"];
const CODDY_EXECUTION_MODE_FLAGS: &[&str] = &["--mode", "-mode"];
const CODEX_SANDBOX_FLAGS: &[&str] = &["-s", "--sandbox"];
const CODEX_APPROVAL_NEVER_CONFIG: &str = "approval_policy=\"never\"";

const QWEN_APPROVAL_FLAGS: &[&str] = &["--approval-mode", "--yolo", "-y"];
const QWEN_OUTPUT_FLAGS: &[&str] = &["--output-format", "-o"];
const QWEN_SESSION_FLAGS: &[&str] = &[
    "--resume",
    "-r",
    "--continue",
    "-c",
    "--session-id",
    "--fork-session",
];
const AGY_PERMISSION_FLAGS: &[&str] = &["--dangerously-skip-permissions", "--mode"];
const AGY_OUTPUT_FLAGS: &[&str] = &["--output-format"];
const AGY_SESSION_FLAGS: &[&str] = &["--resume", "-r", "--conversation", "--continue", "-c"];
const OPENCODE_LEGACY_AUTO_FLAG: &str = "--auto";
const OPENCODE_ONESHOT_ONLY_FLAGS: &[&str] =
    &["--format", "-s", "--session", "--session-id", "--model"];

/// Built-in connector ids in stable display order. `zori harnesses` and the
/// console's `/api/harnesses` iterate this instead of re-listing ids (the UI
/// briefly shipped a second, already-stale copy — the opencode connector was
/// missing from `/api/harnesses` while present everywhere else).
pub fn builtin_ids() -> &'static [&'static str] {
    &[
        "prompt", "coddy", "codex", "opencode", "claude", "pi", "qwen", "agy", "devin", "echo",
    ]
}

/// The operator's personal harness store: `~/.zori/harnesses.yml`, a map of
/// the same shape as a flow's `harnesses:` block (D11 — machine-personal
/// state that follows the operator, not any project). A personal entry on a
/// built-in id overrides that built-in everywhere (flows may still refine it
/// per flow); a new id becomes a first-class harness visible to the console
/// picker, the Fleet dialog, the planner brief and `zori harnesses`. The
/// next CLI "just slots in": drop a block in this file, no code change.
pub fn personal_harnesses() -> BTreeMap<String, HarnessOverride> {
    personal_harnesses_from(&crate::skills::personal_dir().join("harnesses.yml"))
}

/// The pure half of [`personal_harnesses`], on an explicit path (test seam —
/// a unit test must not read the operator's real `~/.zori`). Absent file →
/// empty; malformed file → empty with a loud warning, the same non-fatal
/// contract as the fleet and skills stores. The `prompt`/`echo` ids are
/// refused: they are zori's data plumbing, not agents, and a personal file
/// must not redefine them out from under every flow.
pub fn personal_harnesses_from(path: &Path) -> BTreeMap<String, HarnessOverride> {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(_) => return BTreeMap::new(),
    };
    let map: BTreeMap<String, HarnessOverride> = match serde_yaml::from_str(&text) {
        Ok(m) => m,
        Err(e) => {
            eprintln!(
                "  [warning] personal harness file {} unparseable ({e}); ignoring it",
                path.display()
            );
            return BTreeMap::new();
        }
    };
    let mut out = BTreeMap::new();
    for (id, ov) in map {
        if matches!(id.as_str(), "prompt" | "echo") {
            eprintln!(
                "  [warning] personal harness file {} tries to redefine '{id}' — skipped (zori's plumbing ids)",
                path.display()
            );
            continue;
        }
        out.insert(id, ov);
    }
    out
}

/// Every harness id resolvable on this machine without a flow: the built-ins
/// plus the personal store's ids. What `/api/harnesses`, the console picker,
/// the planner brief, `zori harnesses` and `zori models` enumerate — one
/// list, so a personally-added CLI shows up everywhere at once.
pub fn all_ids() -> Vec<String> {
    let mut v: Vec<String> = builtin_ids().iter().map(|s| s.to_string()).collect();
    for id in personal_harnesses().keys() {
        if !v.contains(id) {
            v.push(id.clone());
        }
    }
    v
}

/// The built-in connector table. User overrides are merged on top in
/// [`resolve`].
fn builtin(id: &str) -> Option<Connector> {
    let c = match id {
        // The flow's starting block: no CLI, no process — its rendered `in`
        // text becomes the node's output, so tasks that depend on it receive
        // the brief as a `# <id>` section (dependency edges carry data, see
        // `render_prompt`). Gives the canvas a first block to draw edges from.
        "prompt" => Connector {
            transcript_chat: false,
            id: id.into(),
            command: vec![],
            model_flag: None,
            cwd_flag: None,
            prompt_via: PromptVia::Arg,
            prompt_arg: None,
            prompt_file_flag: None,
            prompt_file_args: vec![],
            supports_model: false,
            extra_args: vec![],
            replaceable_flags: vec![],
            permission_modes: vec![],
            permission_flags: vec![],
            env: BTreeMap::new(),
            is_agent: false,
            acp: false,
        },
        "coddy" => Connector {
            transcript_chat: false,
            id: id.into(),
            command: vec!["coddy".into()],
            model_flag: Some("--model".into()),
            cwd_flag: Some("--cwd".into()),
            prompt_via: PromptVia::Arg,
            prompt_arg: Some("-p".into()),
            prompt_file_flag: Some("-prompt-file".into()),
            prompt_file_args: vec![],
            supports_model: true,
            // Zori supplies the prompt and runs without an operator to approve tools.
            extra_args: vec![
                "-no-stdin".into(),
                "--permission-mode".into(),
                "bypass".into(),
            ],
            replaceable_flags: CODDY_PERMISSION_FLAGS
                .iter()
                .chain(CODDY_EXECUTION_MODE_FLAGS)
                .map(|flag| (*flag).into())
                .collect(),
            permission_modes: vec![
                mode_spec(
                    PermissionMode::Bypass,
                    "Bypass (default)",
                    &["--permission-mode", "bypass"],
                ),
                mode_spec(
                    PermissionMode::AcceptEdits,
                    "Accept edits",
                    &["--permission-mode", "accept_edits"],
                ),
                mode_spec(
                    PermissionMode::Plan,
                    "Plan (read-only)",
                    &["--mode", "plan", "--permission-mode", "ask"],
                ),
                mode_spec(
                    PermissionMode::Default,
                    "Ask (no bypass)",
                    &["--permission-mode", "ask"],
                ),
            ],
            permission_flags: CODDY_PERMISSION_FLAGS
                .iter()
                .chain(CODDY_EXECUTION_MODE_FLAGS)
                .map(|flag| (*flag).into())
                .collect(),
            env: BTreeMap::new(),
            is_agent: true,
            acp: false,
        },
        "codex" => Connector {
            transcript_chat: false,
            id: id.into(),
            command: vec!["codex".into(), "exec".into()],
            model_flag: Some("-m".into()),
            cwd_flag: Some("-C".into()),
            prompt_via: PromptVia::Arg,
            // `codex exec [PROMPT]` takes the prompt as a positional argument.
            prompt_arg: None,
            prompt_file_flag: Some("-".into()),
            prompt_file_args: vec![],
            supports_model: true,
            // Non-interactive exec can never answer an approval prompt. Pin
            // `approval_policy="never"` so tool execution is governed by the
            // sandbox alone instead of being auto-rejected (or printing the
            // resume warning) when the thread inherited Codex's default
            // interactive approval policy. `workspace-write` keeps `.git`
            // read-only and the network off, so a headless agent could neither
            // fetch nor commit and fell back to a /tmp clone that a later task
            // deleted. Full access, like Devin's `--permission-mode dangerous`;
            // a reviewer narrows it with args: ["-s", "read-only"].
            extra_args: vec![
                "--config".into(),
                CODEX_APPROVAL_NEVER_CONFIG.into(),
                "-s".into(),
                "danger-full-access".into(),
            ],
            // A task that passes its own sandbox policy replaces the built-in
            // `-s danger-full-access` rather than emitting a second `-s`.
            replaceable_flags: vec!["-s".into(), "--sandbox".into()],
            permission_modes: vec![
                mode_spec(
                    PermissionMode::Bypass,
                    "Bypass (full access)",
                    &["-s", "danger-full-access"],
                ),
                mode_spec(
                    PermissionMode::AcceptEdits,
                    "Workspace write",
                    &["-s", "workspace-write"],
                ),
                mode_spec(PermissionMode::Plan, "Read-only", &["-s", "read-only"]),
            ],
            permission_flags: vec!["-s".into(), "--sandbox".into()],
            env: BTreeMap::new(),
            is_agent: true,
            acp: false,
        },
        // OpenCode over ACP (`opencode acp`): a bidirectional JSON-RPC server
        // in the task's cwd. Prompts travel through `session/prompt`, resume
        // through `session/load`, and model/mode selection through the session
        // config options advertised by `session/new` (`model`, `mode`, and
        // optionally `effort`) because `opencode acp` has no `--model` flag.
        // `opencode models` remains the catalog source. OpenCode 1.19.x
        // advertises the agent modes `build` and `plan`; Bypass is zori's
        // client-side auto-approval policy for permission requests, while
        // Default asks the operator (or rejects unattended).
        "opencode" => Connector {
            transcript_chat: false,
            id: id.into(),
            command: vec!["opencode".into(), "acp".into()],
            model_flag: None,
            cwd_flag: None,
            prompt_via: PromptVia::Stdin,
            prompt_arg: None,
            prompt_file_flag: None,
            prompt_file_args: vec![],
            supports_model: true,
            extra_args: vec![],
            replaceable_flags: vec![],
            permission_modes: vec![
                mode_spec(PermissionMode::Bypass, "Bypass (auto-approve)", &[]),
                mode_spec(PermissionMode::Plan, "Plan (read-only)", &[]),
                mode_spec(PermissionMode::Default, "Default (approval)", &[]),
            ],
            permission_flags: vec![],
            env: BTreeMap::new(),
            is_agent: true,
            acp: true,
        },
        "claude" => Connector {
            transcript_chat: false,
            id: id.into(),
            command: vec!["claude".into()],
            model_flag: Some("--model".into()),
            cwd_flag: None,
            // Print mode also reads the prompt from stdin. This keeps prompts
            // out of argv and avoids conflicts with variadic tool flags.
            prompt_via: PromptVia::Stdin,
            prompt_arg: None,
            prompt_file_flag: None,
            prompt_file_args: vec![],
            supports_model: true,
            extra_args: vec![
                "-p".into(),
                "--permission-mode".into(),
                "bypassPermissions".into(),
            ],
            replaceable_flags: vec!["--permission-mode".into()],
            permission_modes: vec![
                mode_spec(
                    PermissionMode::Bypass,
                    "Bypass (default)",
                    &["--permission-mode", "bypassPermissions"],
                ),
                mode_spec(
                    PermissionMode::AcceptEdits,
                    "Accept edits",
                    &["--permission-mode", "acceptEdits"],
                ),
                mode_spec(
                    PermissionMode::Plan,
                    "Plan (read-only)",
                    &["--permission-mode", "plan"],
                ),
                mode_spec(
                    PermissionMode::Default,
                    "Manual (no bypass)",
                    &["--permission-mode", "manual"],
                ),
            ],
            permission_flags: vec!["--permission-mode".into()],
            env: BTreeMap::new(),
            is_agent: true,
            acp: false,
        },
        // pi (earendil-works/pi, `@earendil-works/pi-coding-agent`): `-p`
        // runs the prompt once and exits. The prompt goes on stdin, which pi
        // turns into the first message: a positional prompt would hit pi's
        // `@path` file-argument parsing (even after `--`) and the per-arg
        // argv limit. `model: provider/model` becomes `--provider <p>
        // --model <m>` (see `pi_model_args`); a bare id goes to `--model`
        // alone and pi resolves it. pi has no tool-permission prompts, so
        // there is no bypass flag to set (D15); project-local resources stay
        // untrusted in print/JSON mode unless a task passes `-a`. No cwd
        // flag — the child's working directory is the project.
        "pi" => Connector {
            transcript_chat: false,
            id: id.into(),
            command: vec!["pi".into(), "-p".into()],
            model_flag: Some("--model".into()),
            cwd_flag: None,
            prompt_via: PromptVia::Stdin,
            prompt_arg: None,
            prompt_file_flag: None,
            prompt_file_args: vec![],
            supports_model: true,
            extra_args: vec![],
            replaceable_flags: vec![],
            permission_modes: vec![],
            permission_flags: vec![],
            env: BTreeMap::new(),
            is_agent: true,
            acp: false,
        },
        "qwen" => Connector {
            transcript_chat: false,
            id: id.into(),
            command: vec!["qwen".into()],
            model_flag: Some("--model".into()),
            cwd_flag: None,
            // Qwen reads headless prompts from stdin, including prompts starting with '-'.
            prompt_via: PromptVia::Stdin,
            prompt_arg: None,
            prompt_file_flag: None,
            prompt_file_args: vec![],
            supports_model: true,
            extra_args: vec!["--approval-mode=yolo".into()],
            replaceable_flags: QWEN_APPROVAL_FLAGS
                .iter()
                .map(|flag| (*flag).into())
                .collect(),
            permission_modes: vec![
                mode_spec(
                    PermissionMode::Bypass,
                    "Bypass (yolo)",
                    &["--approval-mode=yolo"],
                ),
                mode_spec(
                    PermissionMode::AcceptEdits,
                    "Auto-edit",
                    &["--approval-mode=auto-edit"],
                ),
                mode_spec(
                    PermissionMode::Plan,
                    "Plan (read-only)",
                    &["--approval-mode=plan"],
                ),
                mode_spec(
                    PermissionMode::Default,
                    "Default (no bypass)",
                    &["--approval-mode=default"],
                ),
            ],
            permission_flags: QWEN_APPROVAL_FLAGS
                .iter()
                .map(|flag| (*flag).into())
                .collect(),
            env: BTreeMap::new(),
            is_agent: true,
            acp: false,
        },
        // Antigravity CLI (`agy`): `--input-format text` reads the prompt from
        // stdin (keeping large and dash-leading prompts out of argv) and runs
        // non-interactively without needing `-p <prompt>`. `--dangerously-skip-permissions`
        // stays last so `strip_flag_group` can safely replace it when a task
        // picks `--mode <mode>` or `--dangerously-skip-permissions=false`.
        "agy" => Connector {
            transcript_chat: false,
            id: id.into(),
            command: vec!["agy".into()],
            model_flag: Some("--model".into()),
            cwd_flag: None,
            prompt_via: PromptVia::Stdin,
            prompt_arg: None,
            prompt_file_flag: None,
            prompt_file_args: vec![],
            supports_model: true,
            extra_args: vec![
                "--input-format".into(),
                "text".into(),
                "--dangerously-skip-permissions".into(),
            ],
            replaceable_flags: AGY_PERMISSION_FLAGS
                .iter()
                .map(|flag| (*flag).into())
                .collect(),
            permission_modes: vec![
                mode_spec(
                    PermissionMode::Bypass,
                    "Bypass (default)",
                    &["--dangerously-skip-permissions"],
                ),
                mode_spec(
                    PermissionMode::AcceptEdits,
                    "Accept edits",
                    &["--mode", "accept-edits"],
                ),
                mode_spec(
                    PermissionMode::Plan,
                    "Plan (read-only)",
                    &["--mode", "plan"],
                ),
                mode_spec(
                    PermissionMode::Default,
                    "Auto (no bypass)",
                    &["--mode", "auto"],
                ),
            ],
            permission_flags: AGY_PERMISSION_FLAGS
                .iter()
                .map(|flag| (*flag).into())
                .collect(),
            env: BTreeMap::new(),
            is_agent: true,
            acp: false,
        },
        // Devin CLI over ACP (`devin acp [--model M] --process-model in-process`):
        // runs in-process in the task's cwd, speaking bidirectional JSON-RPC 2.0
        // on stdio (streaming chunks, thoughts, tool calls, permission requests,
        // token usage, and native `session/load` resume).
        "devin" => Connector {
            transcript_chat: false,
            id: id.into(),
            command: vec!["devin".into(), "acp".into()],
            model_flag: Some("--model".into()),
            cwd_flag: None,
            prompt_via: PromptVia::Stdin,
            prompt_arg: None,
            prompt_file_flag: None,
            prompt_file_args: vec![],
            supports_model: true,
            extra_args: vec!["--process-model".into(), "in-process".into()],
            replaceable_flags: vec!["--process-model".into()],
            permission_modes: vec![
                mode_spec(PermissionMode::Bypass, "Bypass (ACP)", &[]),
                mode_spec(PermissionMode::AcceptEdits, "Accept edits (ACP)", &[]),
                mode_spec(PermissionMode::Plan, "Plan (ACP)", &[]),
                mode_spec(PermissionMode::Default, "Default (ACP)", &[]),
            ],
            permission_flags: vec![],
            env: BTreeMap::new(),
            is_agent: true,
            acp: true,
        },
        "echo" => Connector {
            transcript_chat: false,
            id: id.into(),
            command: vec!["echo".into()],
            model_flag: None,
            cwd_flag: None,
            prompt_via: PromptVia::Arg,
            // echo takes the whole prompt as one positional string.
            prompt_arg: None,
            prompt_file_flag: None,
            prompt_file_args: vec![],
            supports_model: false,
            extra_args: vec![],
            replaceable_flags: vec![],
            permission_modes: vec![],
            permission_flags: vec![],
            env: BTreeMap::new(),
            is_agent: false,
            acp: false,
        },
        _ => return None,
    };
    Some(c)
}

/// Replace a built-in's executable while keeping the CLI contract baked into
/// its base argv: codex needs `exec`, opencode needs `run` (review F02 —
/// the old code collapsed the whole command to `[bin]` and silently broke
/// both).
fn apply_env_bin(conn: &mut Connector, bin: String) {
    let tail: Vec<String> = conn.command.iter().skip(1).cloned().collect();
    let mut cmd = vec![bin];
    cmd.extend(tail);
    conn.command = cmd;
}

/// Trim and validate an env-provided binary path. An empty value used to
/// launch nothing (or the wrong thing) with a confusing OS error; refuse
/// early with the variable name in the message.
fn normalize_env_bin(key: &str, id: &str, raw: &str) -> Result<String> {
    let bin = raw.trim();
    if bin.is_empty() {
        bail!(
            "{key} is set but empty — refusing to launch harness '{id}' with an empty executable"
        );
    }
    Ok(bin.to_string())
}

/// Resolve a harness id to a connector. Three layers, tightest last:
/// built-in → the personal store (`~/.zori/harnesses.yml`) → this flow's
/// `harnesses:` block. A personal entry on a built-in id refines it; a new
/// id is defined by the personal store outright (the flow may still refine
/// it). Unknown ids with neither are an error.
pub fn resolve(id: &str, flow: Option<&HarnessOverride>) -> Result<Connector> {
    resolve_with(id, flow, &personal_harnesses())
}

/// The pure half of [`resolve`], on an explicit personal store (test seam —
/// a unit test must not depend on the machine's real `~/.zori/harnesses.yml`).
pub fn resolve_with(
    id: &str,
    flow: Option<&HarnessOverride>,
    personal: &BTreeMap<String, HarnessOverride>,
) -> Result<Connector> {
    let personal = personal.get(id).cloned();
    let mut c = builtin(id);

    // Allow env override of the binary for the known agent harnesses even
    // when a built-in exists (e.g. point coddy at a local build). The
    // override must not destroy the CLI contract baked into the built-in
    // command (review F02): codex needs `exec`, opencode needs `run`.
    if let Some(conn) = c.as_mut() {
        if let Some((_, key)) = ENV_BIN.iter().find(|(name, _)| *name == id) {
            if let Ok(raw) = std::env::var(key) {
                let bin = normalize_env_bin(key, id, &raw)?;
                apply_env_bin(conn, bin);
            }
        }
    }

    match c {
        Some(mut c) => {
            if let Some(p) = &personal {
                if c.id == "devin" && c.acp && is_legacy_devin_override(p) {
                    apply_legacy_devin_personal(&mut c, p);
                } else {
                    apply_override(&mut c, p);
                }
            }
            if let Some(o) = flow {
                if c.acp
                    && o.transcript_chat == Some(true)
                    && o.command.as_ref().is_none_or(Vec::is_empty)
                {
                    bail!(
                        "harness '{}' uses ACP; setting transcript_chat: true requires \
                         overriding `command` as well (otherwise raw prompts would be \
                         written to the ACP JSON-RPC server)",
                        c.id
                    );
                }
                apply_override(&mut c, o);
            }
            Ok(c)
        }
        None => {
            // A user-defined harness must declare at least a command.
            let o = match (&personal, flow) {
                (Some(p), Some(f)) => compose_over(f, p),
                (Some(p), None) => p.clone(),
                (None, Some(f)) => f.clone(),
                (None, None) => bail!(
                    "unknown harness '{id}' (no built-in, nothing in ~/.zori/harnesses.yml, no command override)"
                ),
            };
            user_defined(id, &o)
        }
    }
}

/// Construct a connector for an id with no built-in behind it: the personal
/// store or the flow owns the whole CLI contract.
fn user_defined(id: &str, o: &HarnessOverride) -> Result<Connector> {
    let command = match o.command.as_ref().filter(|v| !v.is_empty()) {
        Some(cmd) => cmd.clone(),
        None => bail!("harness '{id}' needs a command (no built-in and no command override)"),
    };
    let permission_modes = if !o.permission_modes.is_empty() {
        specs_from_map(&o.permission_modes)
    } else {
        vec![]
    };
    let permission_flags = collect_mode_flags(&permission_modes);
    Ok(Connector {
        transcript_chat: o.transcript_chat.unwrap_or(false),
        id: id.into(),
        command,
        model_flag: o.model_flag.clone(),
        cwd_flag: o.cwd_flag.clone(),
        prompt_via: o.prompt_via.unwrap_or(PromptVia::Arg),
        // `-p` is the historical custom-harness default; an explicit
        // `prompt_arg:` wins (e.g. a CLI whose print flag is `--prompt`).
        prompt_arg: o.prompt_arg.clone().or_else(|| Some("-p".into())),
        prompt_file_flag: o.prompt_file_flag.clone(),
        prompt_file_args: o.prompt_file_args.clone(),
        supports_model: o.model_flag.is_some(),
        extra_args: o.extra_args.clone(),
        replaceable_flags: o.replaceable_flags.clone(),
        permission_modes,
        permission_flags,
        env: o.env.clone(),
        is_agent: true,
        acp: false,
    })
}

/// Detect a pre-ACP personal `~/.zori/harnesses.yml` entry for `devin`
/// (print-mode `-p` / `transcript_chat: true` / `--prompt-file`).
fn is_legacy_devin_override(o: &HarnessOverride) -> bool {
    o.transcript_chat == Some(true)
        || o.prompt_arg.is_some()
        || o.prompt_file_flag.is_some()
        || matches!(o.prompt_via, Some(PromptVia::Arg | PromptVia::File))
}

/// Migrate a legacy personal `devin` entry onto the built-in ACP connector:
/// preserve a custom binary path (keeping the `acp` subcommand) and env vars,
/// while dropping print-mode flags that `devin acp` does not accept.
fn apply_legacy_devin_personal(c: &mut Connector, o: &HarnessOverride) {
    if let Some(cmd) = &o.command {
        if let Some(bin) = cmd.first().filter(|b| !b.trim().is_empty()) {
            apply_env_bin(c, bin.clone());
            if cmd.len() > 1 {
                eprintln!(
                    "warning: migrating legacy personal 'devin' entry to ACP: kept binary '{}', dropped extra command tokens {:?}",
                    bin,
                    &cmd[1..]
                );
            }
        }
    }
    for (k, v) in &o.env {
        c.env.insert(k.clone(), v.clone());
    }
}

/// Apply an override on top of any connector (built-in or user-defined):
/// a `Some(..)` field replaces, `extra_args` append, `env` merges per key.
fn apply_override(c: &mut Connector, o: &HarnessOverride) {
    if let Some(tc) = o.transcript_chat {
        c.transcript_chat = tc;
        if tc && c.acp {
            c.acp = false;
            if !c.replaceable_flags.is_empty() {
                c.extra_args = strip_flag_group(&c.extra_args, &c.replaceable_flags);
            }
        }
    }
    if let Some(cmd) = &o.command {
        if !cmd.is_empty() {
            c.command = cmd.clone();
        }
    }
    if o.model_flag.is_some() {
        c.model_flag = o.model_flag.clone();
        c.supports_model = c.model_flag.is_some();
    }
    if o.cwd_flag.is_some() {
        c.cwd_flag = o.cwd_flag.clone();
    }
    if let Some(pv) = o.prompt_via {
        c.prompt_via = pv;
    }
    if o.prompt_arg.is_some() {
        c.prompt_arg = o.prompt_arg.clone();
    }
    if o.prompt_file_flag.is_some() {
        c.prompt_file_flag = o.prompt_file_flag.clone();
    }
    if !o.prompt_file_args.is_empty() {
        c.prompt_file_args = o.prompt_file_args.clone();
    }
    if c.id == "qwen"
        && o.extra_args
            .iter()
            .any(|arg| flag_in_group(arg, QWEN_APPROVAL_FLAGS))
    {
        c.extra_args = strip_flag_group(&c.extra_args, QWEN_APPROVAL_FLAGS);
    }
    if c.id == "agy"
        && o.extra_args
            .iter()
            .any(|arg| flag_in_group(arg, AGY_PERMISSION_FLAGS))
    {
        c.extra_args = strip_flag_group(&c.extra_args, AGY_PERMISSION_FLAGS);
    }
    c.extra_args.extend(o.extra_args.iter().cloned());
    if !o.replaceable_flags.is_empty() {
        c.replaceable_flags = o.replaceable_flags.clone();
    }
    if !o.permission_modes.is_empty() {
        // Permission modes are a map, so an override refines per key rather
        // than wiping the built-in modes it does not mention.
        for (id, args) in &o.permission_modes {
            if let Some(spec) = c.permission_modes.iter_mut().find(|spec| spec.id == *id) {
                spec.args = args.clone();
            } else {
                c.permission_modes.push(PermissionModeSpec {
                    id: *id,
                    label: default_mode_label(*id).into(),
                    args: args.clone(),
                });
            }
        }
        c.permission_modes.sort_by_key(|spec| spec.id);
        for flag in collect_mode_flags(&c.permission_modes) {
            if !c.permission_flags.contains(&flag) {
                c.permission_flags.push(flag);
            }
        }
    }
    for (k, v) in &o.env {
        c.env.insert(k.clone(), v.clone());
    }
}

/// Flow refinement over a personal definition, for an id with no built-in
/// behind it: the flow wins per field, `extra_args` concatenate
/// personal-then-flow, `env` merges with the flow winning per key.
fn compose_over(flow: &HarnessOverride, personal: &HarnessOverride) -> HarnessOverride {
    let mut env = personal.env.clone();
    env.extend(flow.env.iter().map(|(k, v)| (k.clone(), v.clone())));
    let mut permission_modes = personal.permission_modes.clone();
    permission_modes.extend(flow.permission_modes.iter().map(|(k, v)| (*k, v.clone())));
    HarnessOverride {
        transcript_chat: flow.transcript_chat.or(personal.transcript_chat),
        description: flow
            .description
            .clone()
            .or_else(|| personal.description.clone()),
        model_notes: if flow.model_notes.is_empty() {
            personal.model_notes.clone()
        } else {
            flow.model_notes.clone()
        },
        command: flow.command.clone().or_else(|| personal.command.clone()),
        model_flag: flow
            .model_flag
            .clone()
            .or_else(|| personal.model_flag.clone()),
        cwd_flag: flow.cwd_flag.clone().or_else(|| personal.cwd_flag.clone()),
        prompt_via: flow.prompt_via.or(personal.prompt_via),
        prompt_arg: flow
            .prompt_arg
            .clone()
            .or_else(|| personal.prompt_arg.clone()),
        extra_args: personal
            .extra_args
            .iter()
            .cloned()
            .chain(flow.extra_args.iter().cloned())
            .collect(),
        prompt_file_flag: flow
            .prompt_file_flag
            .clone()
            .or_else(|| personal.prompt_file_flag.clone()),
        prompt_file_args: if flow.prompt_file_args.is_empty() {
            personal.prompt_file_args.clone()
        } else {
            flow.prompt_file_args.clone()
        },
        models_cmd: if flow.models_cmd.is_empty() {
            personal.models_cmd.clone()
        } else {
            flow.models_cmd.clone()
        },
        replaceable_flags: if flow.replaceable_flags.is_empty() {
            personal.replaceable_flags.clone()
        } else {
            flow.replaceable_flags.clone()
        },
        permission_modes,
        env,
    }
}

/// The command we would run for a task, split so the runner can decide how to
/// feed stdin / write a temp prompt file.
#[derive(Debug)]
pub struct SpawnPlan {
    pub program: String,
    pub argv: Vec<String>,
    /// Prompt text to write to the child's stdin (when `prompt_via == Stdin`).
    pub stdin_prompt: Option<String>,
    /// Prompt text to write to a temp file passed via `prompt_file_flag`.
    pub file_prompt: Option<String>,
}

/// Assemble the argv for a task under a connector. `prompt` is the final
/// rendered prompt (after `${...}` interpolation and `out` append).
/// `cwd_flag` is the working directory to hand the harness via its cwd flag
/// (the caller decides it — see the runner's workspace matrix); `None` omits
/// the flag entirely.
///
/// Returns Err if the task sets `model:` on a harness that cannot honour it —
/// surfacing the mismatch loudly beats silently ignoring the user's intent.
pub fn plan(
    conn: &Connector,
    task: &Task,
    prompt: &str,
    cwd_flag: Option<&Path>,
) -> Result<SpawnPlan> {
    plan_with_mode(conn, task, prompt, cwd_flag, task.permission_mode)
}

/// Like [`plan`], with an explicit effective `permission_mode` (e.g.
/// `task.permission_mode.or(flow.permission_mode)`).
pub fn plan_with_mode(
    conn: &Connector,
    task: &Task,
    prompt: &str,
    cwd_flag: Option<&Path>,
    permission_mode: Option<PermissionMode>,
) -> Result<SpawnPlan> {
    plan_with_model(
        conn,
        &task.id,
        task.model.as_deref(),
        &task.args,
        prompt,
        cwd_flag,
        permission_mode,
    )
}

fn plan_with_model(
    conn: &Connector,
    task_id: &str,
    model: Option<&str>,
    task_args: &[String],
    prompt: &str,
    cwd_flag: Option<&Path>,
    permission_mode: Option<PermissionMode>,
) -> Result<SpawnPlan> {
    if model.is_some() && !conn.supports_model {
        bail!(
            "task '{task_id}': harness '{}' does not support per-run model selection \
             (got model: {:?}). Set the model out-of-band, add a model_flag \
             via a harness override, or drop `model:`.",
            conn.id,
            model.unwrap_or("")
        );
    }
    validate_opencode_acp_args(conn, task_args)?;
    let opencode_acp = conn.id == "opencode" && conn.acp;
    if opencode_acp && permission_mode == Some(PermissionMode::AcceptEdits) {
        bail!(
            "harness 'opencode' ACP exposes only 'build' and 'plan' modes; \
             permission_mode: accept-edits has no OpenCode equivalent (use bypass, default, or plan)"
        );
    }

    let mut argv = Vec::new();
    if let (Some(flag), Some(model)) = (&conn.model_flag, model) {
        if conn.id == "pi" && flag == "--model" {
            argv.extend(pi_model_args(task_id, model)?);
        } else {
            argv.push(flag.clone());
            argv.push(model.to_owned());
        }
    }
    if let (Some(flag), Some(cwd)) = (&conn.cwd_flag, cwd_flag) {
        argv.push(flag.clone());
        argv.push(cwd.display().to_string());
    }

    // Prompt delivery (ACP harnesses receive prompts over JSON-RPC `session/prompt`).
    let mut stdin_prompt = None;
    let mut file_prompt = None;
    // A positional prompt that would parse as a flag gets sent last, after a
    // `--` terminator — with task args *before* the terminator so they stay
    // flags rather than becoming part of the prompt text (review F02).
    let mut trailing_prompt: Option<String> = None;
    if !conn.acp {
        match conn.prompt_via {
            PromptVia::Arg => {
                if let Some(flag) = &conn.prompt_arg {
                    argv.push(flag.clone());
                    argv.push(prompt.to_string());
                } else if prompt.starts_with('-') {
                    trailing_prompt = Some(prompt.to_string());
                } else {
                    argv.push(prompt.to_string());
                }
            }
            PromptVia::Stdin => stdin_prompt = Some(prompt.to_string()),
            PromptVia::File => {
                // Without a flag there is no way to tell the CLI where the prompt
                // file is; silently writing one and never passing it produced
                // exit-0 runs that never saw the prompt (review F02).
                let Some(flag) = &conn.prompt_file_flag else {
                    bail!(
                        "task '{}': harness '{}' declares prompt_via: file but has no \
                         prompt_file_flag — the prompt could never reach the CLI. Set \
                         prompt_file_flag in the harness override, or use prompt_via: arg/stdin.",
                        task_id,
                        conn.id
                    );
                };
                file_prompt = Some(prompt.to_string());
                argv.extend(conn.prompt_file_args.iter().cloned());
                argv.push(flag.clone());
                argv.push("__ZORI_PROMPT_FILE__".into());
            }
        }
    }

    // Built-in trailing args, unless the task re-specifies one of the
    // connector's single-value flags — then the built-in occurrence (flag plus
    // its value) is dropped so the CLI sees a single value (e.g. codex `-s`),
    // not two. Without this, a read-only reviewer got both `-s danger-full-access`
    // and `-s read-only`, working only by clap last-wins luck.
    let task_overrides_replaceable = !conn.replaceable_flags.is_empty()
        && task_args
            .iter()
            .any(|a| flag_in_group(a, &conn.replaceable_flags));
    let task_overrides_permission = !conn.permission_flags.is_empty()
        && task_args
            .iter()
            .any(|a| flag_in_group(a, &conn.permission_flags));
    let mode_args = permission_mode
        .filter(|_| !task_overrides_permission)
        .and_then(|m| conn.permission_mode_args(m));
    let mut extra: Vec<String> = if task_overrides_replaceable {
        strip_flag_group(&conn.extra_args, &conn.replaceable_flags)
    } else {
        conn.extra_args.clone()
    };
    if let Some(margs) = mode_args {
        if !conn.permission_flags.is_empty() {
            extra = strip_flag_group(&extra, &conn.permission_flags);
        }
        extra.extend(margs.iter().cloned());
    }
    if opencode_acp {
        extra = without_opencode_legacy_auto(&extra);
        argv.extend(extra);
        argv.extend(without_opencode_legacy_auto(task_args));
    } else {
        argv.extend(extra);
        argv.extend(task_args.iter().cloned());
    }

    // A prompt that starts with '-' went out of the normal position above;
    // send it last after `--` so no CLI parses it as a flag. Task args are
    // already in argv, so they cannot be swallowed into the prompt text.
    if let Some(p) = trailing_prompt {
        argv.push("--".into());
        argv.push(p);
    }

    if conn.id == "agy" {
        // Leave --output-format to track_args so task or profile args cannot
        // suppress the stream-json envelope, while leaving conn.command intact.
        argv = strip_flag_group(&argv, AGY_OUTPUT_FLAGS);
    }

    let program = conn
        .command
        .first()
        .cloned()
        .unwrap_or_else(|| conn.id.clone());
    let mut full = conn.command.clone();
    full.extend(argv);
    if conn.id == "qwen" {
        // Qwen uses the first repeated output-format option. Leave this flag
        // to track_args so task or profile arguments cannot hide the stream.
        full = strip_flag_group(&full, QWEN_OUTPUT_FLAGS);
    }

    Ok(SpawnPlan {
        program,
        argv: full,
        stdin_prompt,
        file_prompt,
    })
}

/// pi's model selection for `model: <value>`. `provider/model` splits at the
/// first `/` into `--provider <provider> --model <model>`, so the pair zori
/// lists (`pi --list-models` rows) is selected exactly: a bare `--model
/// provider/model` is only a hint to pi, which may resolve the whole text as
/// a model id on another provider. The model half keeps any further `/`
/// (`openrouter/anthropic/x` → provider `openrouter`, model `anthropic/x`)
/// and pi's `:<thinking>` suffix. A value without `/` goes to `--model`
/// alone and pi resolves it (exact or fuzzy, provider by credentials).
fn pi_model_args(task_id: &str, model: &str) -> Result<Vec<String>> {
    if model.trim().is_empty() {
        bail!("task '{task_id}': pi model must be a provider/model pair or a bare model id");
    }
    let Some((provider, id)) = model.split_once('/') else {
        return Ok(vec!["--model".into(), model.into()]);
    };
    if provider.trim().is_empty() || id.trim().is_empty() {
        bail!("task '{task_id}': pi model '{model}' must be `provider/model` or a bare model id");
    }
    Ok(vec![
        "--provider".into(),
        provider.into(),
        "--model".into(),
        id.into(),
    ])
}

/// True when `tok` is a group flag: it equals a member (e.g. `-s`) or is its
/// `=`-form (e.g. `--sandbox=read-only`). Members are aliases of one
/// single-value flag, so matching any one treats it as that flag.
fn flag_in_group(tok: &str, group: &[impl AsRef<str>]) -> bool {
    let flag = tok.split_once('=').map_or(tok, |(flag, _)| flag);
    group.iter().any(|member| member.as_ref() == flag)
}

/// Translate the legacy one-shot OpenCode `--auto` boolean into zori's
/// semantic approval policy. The last occurrence wins, matching normal CLI
/// flag semantics. `--auto`/`--auto=true` means Bypass; `--auto=false` means
/// Default. These tokens are removed from ACP argv by planning and never reach
/// `opencode acp` (whose permission requests are answered by the client).
pub(crate) fn opencode_legacy_auto_mode(args: &[String]) -> Option<PermissionMode> {
    let mut mode = None;
    for tok in args.iter().take_while(|arg| arg.as_str() != "--") {
        if tok == OPENCODE_LEGACY_AUTO_FLAG || tok == "--auto=true" {
            mode = Some(PermissionMode::Bypass);
        } else if tok == "--auto=false" {
            mode = Some(PermissionMode::Default);
        }
    }
    mode
}

fn without_opencode_legacy_auto(args: &[String]) -> Vec<String> {
    args.iter()
        .filter(|tok| !flag_in_group(tok, &[OPENCODE_LEGACY_AUTO_FLAG]))
        .cloned()
        .collect()
}

/// Reject flags that belonged to the removed one-shot `opencode run` transport.
/// Model, session and output-format selection are all ACP operations now;
/// passing them through to `opencode acp` would either fail with an opaque CLI
/// parse error or silently change the transport contract.
fn validate_opencode_acp_args(conn: &Connector, task_args: &[String]) -> Result<()> {
    if conn.id != "opencode" || !conn.acp {
        return Ok(());
    }
    for (origin, args) in [("harness", conn.extra_args.as_slice()), ("task", task_args)] {
        if let Some(tok) = args
            .iter()
            .take_while(|arg| arg.as_str() != "--")
            .find(|arg| flag_in_group(arg, OPENCODE_ONESHOT_ONLY_FLAGS))
        {
            bail!(
                "harness 'opencode' uses ACP (`opencode acp`); {origin} arg '{tok}' belongs to \
                 the removed one-shot `opencode run` transport. Use `model:` for model selection \
                 and zori session steering for resume."
            );
        }
    }
    Ok(())
}

/// Drop every occurrence of a single-value flag group from `base`, along with
/// the value that follows it, so a task's own occurrence is the only one the
/// CLI sees. A bare match (`-s`) consumes the next token if it is a value; an
/// `=`-form (`--sandbox=read-only`) carries its own value.
fn strip_flag_group(base: &[String], group: &[impl AsRef<str>]) -> Vec<String> {
    let mut out = Vec::with_capacity(base.len());
    let mut it = base.iter().peekable();
    while let Some(tok) = it.next() {
        if tok == "--" {
            out.push(tok.clone());
            out.extend(it.cloned());
            break;
        }
        if flag_in_group(tok, group) {
            if !tok.contains('=') && it.peek().is_some_and(|value| !value.starts_with('-')) {
                it.next(); // skip the value token that follows the bare flag
            }
            continue;
        }
        out.push(tok.clone());
    }
    out
}

/// Return the last occurrence of a single-value flag, including its value.
fn last_value_flag<'a>(args: &'a [String], group: &[&str]) -> Option<&'a [String]> {
    let args = args.split(|arg| arg == "--").next()?;
    let index = args.iter().rposition(|arg| flag_in_group(arg, group))?;
    let len = if args[index].contains('=') { 1 } else { 2 };
    Some(&args[index..(index + len).min(args.len())])
}

/// Return the value of the last occurrence of a single-value flag as an owned
/// string, accepting both `--flag value` and `--flag=value` spellings.
fn last_flag_value_string(args: &[String], group: &[&str]) -> Option<String> {
    let occurrence = last_value_flag(args, group)?;
    if occurrence.len() == 1 {
        occurrence[0]
            .split_once('=')
            .map(|(_, value)| value.to_string())
    } else {
        Some(occurrence[1].clone())
    }
}

fn codex_config_assignment(key: &str, value: &str) -> String {
    let escaped = value.replace('\\', "\\\\").replace('"', "\\\"");
    format!("{key}=\"{escaped}\"")
}

/// Config overrides that keep a resumed Codex thread non-interactive while
/// preserving the turn's sandbox contract. `codex exec resume` intentionally
/// rejects `-s`, but accepts repeatable `--config key=value` overrides and
/// persists them on the thread. Passing both values on every resume also
/// repairs sessions created before zori pinned `approval_policy="never"`.
fn codex_resume_policy_args(
    conn: &Connector,
    task_args: &[String],
    permission_mode: Option<PermissionMode>,
) -> Vec<String> {
    let explicit_dangerous_bypass = task_args
        .iter()
        .take_while(|arg| arg.as_str() != "--")
        .any(|arg| arg == "--dangerously-bypass-approvals-and-sandbox");
    let explicit_sandbox = if explicit_dangerous_bypass {
        None
    } else {
        last_flag_value_string(task_args, CODEX_SANDBOX_FLAGS)
    };
    let mode_sandbox = permission_mode
        .and_then(|mode| conn.permission_mode_args(mode))
        .and_then(|args| last_flag_value_string(args, CODEX_SANDBOX_FLAGS));
    let default_sandbox = last_flag_value_string(&conn.extra_args, CODEX_SANDBOX_FLAGS);
    let sandbox = explicit_sandbox.or(mode_sandbox).or(default_sandbox);

    let mut out = vec!["--config".into(), CODEX_APPROVAL_NEVER_CONFIG.into()];
    if explicit_dangerous_bypass {
        out.push("--dangerously-bypass-approvals-and-sandbox".into());
    } else if let Some(sandbox) = sandbox.filter(|value| !value.trim().is_empty()) {
        out.push("--config".into());
        out.push(codex_config_assignment("sandbox_mode", &sandbox));
    }
    out
}

// ---------------------------------------------------------------------------
// Tracked / resumable planning (the `zori ui` steering path).
//
// The classic `plan()` above is print-and-forget and stays untouched — every
// runner test depends on it. For the interactive console we additionally need
// to (a) turn a *first* run into a resumable session, and (b) resume that
// session with a fresh human turn. These helpers do that without disturbing
// `plan()`; the tracked executor calls `plan()` then appends `track_args()`.
//
// Proven live on this box (see the web-ui thread): coddy reopens a print-run by
// `-session-id` under an isolated `-sessions-dir` (deterministic id, no `-c`
// race, zero cross-talk between two tasks sharing a cwd); codex `exec --json`
// emits `thread.started` and `codex exec resume --json <id>` continues it with
// context (resume rejects the `-s` sandbox flag, so zori carries the same
// policy through repeatable `--config` overrides instead).
// ---------------------------------------------------------------------------

/// Extra argv that makes a tracked *first* run resumable, per harness family.
/// Appended after the normal `plan()` argv. The fixed `session_id` and isolated
/// `sessions_dir` are supplied by the caller (the run manager) so each node's
/// session is unambiguously reopenable.
pub fn track_args(
    conn: &Connector,
    session_id: &str,
    sessions_dir: &std::path::Path,
) -> Vec<String> {
    if conn.acp {
        return vec![];
    }
    match conn.id.as_str() {
        // Coddy stores the run as a print-run we can reopen by id; isolate it so
        // a sibling task in the same cwd can never be the "most recent".
        "coddy" => vec![
            "-session-id".into(),
            session_id.to_string(),
            "-sessions-dir".into(),
            sessions_dir.display().to_string(),
        ],
        // Codex: `--json` so the runner can read `thread.started` (the resume
        // key) and `item.completed{agent_message}` (the reply) from a stream;
        // run outside a git repo is allowed so an arbitrary flow cwd works.
        "codex" => vec!["--json".into(), "--skip-git-repo-check".into()],
        // OpenCode: `--format json` streams JSONL whose every line carries
        // `sessionID` (the `-s` resume key) and whose `type:"text"` parts carry
        // the reply. The default human format would put the session id nowhere
        // and decorate stdout with spinner lines.
        "opencode" => vec!["--format".into(), "json".into()],
        "claude" => vec![
            "--output-format".into(),
            "stream-json".into(),
            "--verbose".into(),
        ],
        // Create a session with a known id so even an interrupted run can be steered.
        "pi" => pi_session_args("--session-id", session_id, sessions_dir),
        "qwen" => vec!["--output-format".into(), "stream-json".into()],
        "agy" => vec!["--output-format".into(), "stream-json".into()],
        // Echo needs nothing (the exec layer scripts it); other harnesses are
        // tracked opaquely and not steerable.
        _ => vec![],
    }
}

fn pi_session_args(flag: &str, session_id: &str, sessions_dir: &Path) -> Vec<String> {
    vec![
        "--mode".into(),
        "json".into(),
        "--session-dir".into(),
        sessions_dir.display().to_string(),
        flag.into(),
        session_id.to_string(),
    ]
}

/// Merge [`track_args`] into a planned argv *on the flags side* of the `--`
/// terminator. Review M5: when the prompt starts with `-`, `plan()` sends it
/// last behind a `--` terminator (so the CLI cannot read the prompt as a
/// flag — F02). A blind `argv.extend(track_args)` then lands `--json` /
/// `--format json` behind that terminator too, where the CLI sees them as
/// positional text: codex stops emitting `thread.started`, opencode stops
/// emitting `sessionID`, and tracked capture silently dies on a dash-first
/// prompt. Inserting at the terminator keeps the flags real for any prompt.
pub fn insert_track_args(argv: &mut Vec<String>, track: Vec<String>) {
    if track.is_empty() {
        return;
    }
    match argv.iter().position(|t| t == "--") {
        Some(pos) => {
            argv.splice(pos..pos, track);
        }
        None => argv.extend(track),
    }
}

/// Build the argv that resumes a node's agent session with a new human prompt.
/// An unsupported session is an error so a follow-up cannot silently start fresh.
pub fn resume_plan(
    conn: &Connector,
    session: &crate::state::SessionRef,
    prompt: &str,
    cwd: Option<&std::path::Path>,
    task_args: &[String],
) -> Result<SpawnPlan> {
    resume_plan_with_model(conn, session, prompt, cwd, task_args, None)
}

pub(crate) fn resume_plan_with_model(
    conn: &Connector,
    session: &crate::state::SessionRef,
    prompt: &str,
    cwd: Option<&Path>,
    task_args: &[String],
    task_model: Option<&str>,
) -> Result<SpawnPlan> {
    resume_plan_with_options(conn, session, prompt, cwd, task_args, task_model, None)
}

pub(crate) fn resume_plan_with_options(
    conn: &Connector,
    session: &crate::state::SessionRef,
    prompt: &str,
    cwd: Option<&Path>,
    task_args: &[String],
    task_model: Option<&str>,
    permission_mode: Option<PermissionMode>,
) -> Result<SpawnPlan> {
    match session {
        crate::state::SessionRef::Coddy {
            sessions_dir,
            session_id,
        } => {
            // Reopen-or-create by the fixed id under the isolated dir. `-p`
            // carries the new turn; `-no-stdin` so stray stdin never attaches.
            let mut full = conn.command.clone(); // ["coddy"] or env override
            if let Some(cwd) = cwd {
                if let Some(f) = &conn.cwd_flag {
                    full.push(f.clone());
                    full.push(cwd.display().to_string());
                }
            }
            if let Some(f) = &conn.prompt_arg {
                full.push(f.clone()); // -p
            }
            full.push(prompt.to_string());
            full.push("-session-id".into());
            full.push(session_id.clone());
            full.push("-sessions-dir".into());
            full.push(sessions_dir.display().to_string());
            full.push("-no-stdin".into());
            // Set the mode for this invocation even if the stored session
            // predates the default. The task can narrow the mode on both paths.
            if task_args
                .iter()
                .any(|arg| flag_in_group(arg, &conn.permission_flags))
            {
                // Explicit task args win as a set: carry the operator's mode
                // and permission flags rather than mixing them with zori's.
                if let Some(mode_args) = last_value_flag(task_args, CODDY_EXECUTION_MODE_FLAGS) {
                    full.extend_from_slice(mode_args);
                }
                if let Some(permission_args) = last_value_flag(task_args, CODDY_PERMISSION_FLAGS) {
                    full.extend_from_slice(permission_args);
                }
            } else if let Some(margs) = permission_mode.and_then(|m| conn.permission_mode_args(m)) {
                full.extend(margs.iter().cloned());
            } else if let Some(permission_args) =
                last_value_flag(&conn.extra_args, CODDY_PERMISSION_FLAGS)
            {
                full.extend_from_slice(permission_args);
            }
            Ok(SpawnPlan {
                program: conn
                    .command
                    .first()
                    .cloned()
                    .unwrap_or_else(|| "coddy".into()),
                argv: full,
                stdin_prompt: None,
                file_prompt: None,
            })
        }
        crate::state::SessionRef::Codex { thread_id } => {
            // Review (minor): a blank resume key is never a real thread id.
            // The parser now filters `"thread_id":""` out, but a session stored
            // before that fix (or a hand-built SessionRef) must not spawn
            // `codex exec resume ""` — which silently starts a FRESH session and
            // reads like steering while forgetting everything. Fail loudly so
            // the caller records a refusal rather than a false resume.
            if thread_id.trim().is_empty() {
                bail!("codex thread id is blank; this session cannot be resumed");
            }
            // `codex exec resume --json [--skip-git-repo-check] <id> <prompt>`.
            // Resume rejects `-s`, so the sandbox half of the permission mode
            // is carried as `sandbox_mode` config; `approval_policy="never"`
            // keeps the non-interactive thread from emitting/rejecting human
            // approval prompts. The session already has its model, so no `-m`.
            // Derive from conn.command = ["codex","exec"].
            let mut full = conn.command.clone();
            // conn.command may already be ["codex","exec"]; ensure "resume".
            if !full.iter().any(|a| a == "resume") {
                full.push("resume".into());
            }
            full.push("--json".into());
            full.push("--skip-git-repo-check".into());
            full.extend(codex_resume_policy_args(conn, task_args, permission_mode));
            full.push(thread_id.clone());
            // Resume takes the prompt as a trailing positional argument.
            full.push(prompt.to_string());
            Ok(SpawnPlan {
                program: conn
                    .command
                    .first()
                    .cloned()
                    .unwrap_or_else(|| "codex".into()),
                argv: full,
                stdin_prompt: None,
                file_prompt: None,
            })
        }
        crate::state::SessionRef::Claude { session_id } => {
            if session_id.trim().is_empty() {
                bail!("claude session id is blank; this session cannot be resumed");
            }
            // Keep per-invocation settings such as permissions and tool lists.
            // Claude Code restores the saved model when no override is supplied.
            let mut sp = plan_with_model(
                conn,
                &conn.id,
                None,
                task_args,
                prompt,
                cwd,
                permission_mode,
            )?;
            let mut track = track_args(conn, session_id, Path::new(""));
            track.extend(["--resume".into(), session_id.clone()]);
            insert_track_args(&mut sp.argv, track);
            Ok(sp)
        }
        crate::state::SessionRef::Pi {
            sessions_dir,
            session_id,
        } => {
            if session_id.trim().is_empty() {
                bail!("pi session id is blank; this session cannot be resumed");
            }
            // --session opens existing history and exits before running the prompt
            // if the id is missing. --session-id would create a new conversation.
            // Usually pi restores the model from the session. Both options below
            // require a model on the command line even when reopening a session.
            let needs_model = conn
                .command
                .iter()
                .chain(&conn.extra_args)
                .chain(task_args)
                .take_while(|arg| arg.as_str() != "--")
                .any(|arg| matches!(arg.as_str(), "--api-key" | "--provider"));
            let model = task_model.filter(|_| needs_model);
            let mut plan = plan_with_model(
                conn,
                "pi resume",
                model,
                task_args,
                prompt,
                cwd,
                permission_mode,
            )?;
            insert_track_args(
                &mut plan.argv,
                pi_session_args("--session", session_id, sessions_dir),
            );
            Ok(plan)
        }
        crate::state::SessionRef::Qwen { session_id } => {
            if session_id.trim().is_empty() {
                bail!("qwen session id is blank; this session cannot be resumed");
            }
            // Qwen restores the conversation, but can revert to the configured
            // default model without the first run's --model. Reuse task options
            // for model, auth and permissions on the follow-up.
            let mut sp = plan_with_model(
                conn,
                &conn.id,
                task_model,
                task_args,
                prompt,
                cwd,
                permission_mode,
            )?;
            sp.argv = strip_flag_group(&sp.argv, QWEN_SESSION_FLAGS);
            let mut track = track_args(conn, "", Path::new(""));
            track.extend(["--resume".into(), session_id.clone()]);
            insert_track_args(&mut sp.argv, track);
            Ok(sp)
        }
        crate::state::SessionRef::Agy { conversation_id } => {
            if conversation_id.trim().is_empty() {
                bail!("agy conversation id is blank; this session cannot be resumed");
            }
            // Antigravity restores the conversation, and repeating --model keeps
            // the task's chosen model instead of reverting to the CLI default.
            let mut sp = plan_with_model(
                conn,
                &conn.id,
                task_model,
                task_args,
                prompt,
                cwd,
                permission_mode,
            )?;
            let prefix = conn.command.len().min(sp.argv.len());
            let mut argv = sp.argv[..prefix].to_vec();
            argv.extend(strip_flag_group(&sp.argv[prefix..], AGY_SESSION_FLAGS));
            sp.argv = argv;
            let mut track = track_args(conn, "", Path::new(""));
            track.extend(["--resume".into(), conversation_id.clone()]);
            insert_track_args(&mut sp.argv, track);
            Ok(sp)
        }
        crate::state::SessionRef::Acp { harness, id } => {
            if harness != &conn.id {
                bail!(
                    "ACP session belongs to harness '{harness}', not '{}'; refusing to resume it with the wrong connector",
                    conn.id
                );
            }
            if !conn.acp {
                bail!(
                    "harness '{}' is not configured for ACP; refusing to resume ACP session '{id}'",
                    conn.id
                );
            }
            if harness.trim().is_empty() || id.trim().is_empty() {
                bail!("ACP session harness or id is blank; this session cannot be resumed");
            }
            // ACP resume spawns a fresh server process; the runner issues
            // `session/load` with `id` before `session/prompt`. The prompt
            // itself never appears in argv on this transport.
            plan_with_model(
                conn,
                &conn.id,
                task_model,
                task_args,
                prompt,
                cwd,
                permission_mode,
            )
        }
        crate::state::SessionRef::Echo => {
            // Handled by the exec layer (a canned reply, no process). Reaching
            // here means a caller forgot to special-case echo.
            bail!("echo sessions are steered without spawning; not a connector error")
        }
        crate::state::SessionRef::Transcript { .. } => {
            bail!("transcript follow-ups require the saved task prompt")
        }
        crate::state::SessionRef::Opaque { detail } => {
            bail!("this session cannot be steered ({detail})")
        }
    }
}

/// Usage from trusted CLI event fields only. Text and tool payloads are never
/// searched for usage, and absence differs from an explicitly reported zero.
#[derive(Debug, Default, Clone)]
pub(crate) struct CliUsage {
    pub tokens: Option<crate::state::TokenUsage>,
    pub cost_usd: Option<f64>,
}

impl CliUsage {
    fn add(&mut self, tokens: Option<crate::state::TokenUsage>, cost: Option<f64>) {
        if let Some(tokens) = tokens {
            self.tokens.get_or_insert_with(Default::default).add(tokens);
        }
        crate::state::add_reported(&mut self.cost_usd, cost, |a, b| a + b);
    }
}

fn event_tokens(
    input: &serde_json::Value,
    output: &serde_json::Value,
    cached: &serde_json::Value,
    reasoning: &serde_json::Value,
) -> Option<crate::state::TokenUsage> {
    Some(crate::state::TokenUsage {
        input: input.as_u64()?,
        output: output.as_u64()?,
        cached: cached.as_u64(),
        reasoning: reasoning.as_u64(),
    })
}

fn model_usage(usage: &serde_json::Value) -> Option<crate::state::TokenUsage> {
    event_tokens(
        &usage["input_tokens"],
        &usage["output_tokens"],
        &usage["cache_read_input_tokens"],
        &usage["reasoning_output_tokens"],
    )
}

fn usd(value: &serde_json::Value) -> Option<f64> {
    value.as_f64().filter(|n| n.is_finite() && *n >= 0.0)
}

/// A parsed view of `codex exec --json` output: the resume key plus every agent
/// message, in order. Lines we don't understand are ignored (forward-compat).
#[derive(Debug, Default, Clone)]
pub struct CodexEvent {
    pub(crate) usage: CliUsage,
    pub thread_id: Option<String>,
    pub agent_messages: Vec<String>,
    pub turn_completed: bool,
    pub error: Option<String>,
}

/// Parse the JSONL that `codex exec --json` prints on stdout. Robust to
/// interleaved non-JSON lines (codex also prints a human summary on stderr and
/// occasionally on stdout) by skipping any line that is not an object.
pub fn parse_codex_jsonl(stdout: &str) -> CodexEvent {
    let mut ev = CodexEvent::default();
    for line in stdout.lines() {
        let line = line.trim();
        if !line.starts_with('{') {
            continue;
        }
        let Ok(val) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        match val.get("type").and_then(|t| t.as_str()) {
            Some("turn.failed") | Some("error") => {
                let message = val.pointer("/error/message").or_else(|| val.get("message"));
                ev.error = Some(
                    message
                        .and_then(|v| v.as_str())
                        .unwrap_or("Codex stream error")
                        .to_owned(),
                );
            }
            // Codex may report a disconnect and then reconnect successfully.
            Some("turn.started") => {
                ev.turn_completed = false;
                ev.error = None;
            }
            Some("turn.completed") => {
                ev.turn_completed = true;
                ev.error = None;
                let usage = &val["usage"];
                ev.usage.add(
                    event_tokens(
                        &usage["input_tokens"],
                        &usage["output_tokens"],
                        &usage["cached_input_tokens"],
                        &usage["reasoning_output_tokens"],
                    ),
                    usd(&usage["cost_usd"]),
                );
            }
            Some("thread.started") => {
                // Review (minor): a blank `thread_id` is not a resume key. A
                // codex `thread.started` carrying `""` used to record Some(""),
                // which resume_plan then handed to `codex exec resume ""`. Only
                // a non-blank id counts; otherwise keep looking.
                if let Some(id) = val
                    .get("thread_id")
                    .and_then(|t| t.as_str())
                    .filter(|s| !s.trim().is_empty())
                {
                    ev.thread_id = Some(id.to_string());
                }
            }
            Some("item.completed") => {
                let item = val.get("item");
                if item.and_then(|i| i.get("type")).and_then(|t| t.as_str())
                    == Some("agent_message")
                {
                    if let Some(text) = item.and_then(|i| i.get("text")).and_then(|t| t.as_str()) {
                        ev.agent_messages.push(text.to_string());
                    }
                }
            }
            _ => {}
        }
    }
    ev
}

/// True when a harness family can be steered through the console. Drives the
/// UI (input box enabled) and gates `resume_plan`.
pub fn steerable(conn: &Connector) -> bool {
    conn.acp
        || conn.transcript_chat
        || matches!(
            conn.id.as_str(),
            "coddy" | "codex" | "opencode" | "claude" | "pi" | "qwen" | "agy" | "devin" | "echo"
        )
}

/// A parsed view of `opencode run --format json` output: the resume key plus
/// every agent text part, in order. Unknown lines are ignored (forward-compat).
#[derive(Debug, Default, Clone)]
pub struct OpencodeEvent {
    pub(crate) usage: CliUsage,
    pub session_id: Option<String>,
    pub agent_texts: Vec<String>,
    /// Offset of the final model step within the full transcript.
    pub final_step_start: usize,
    pub step_open: bool,
    /// Final step closed normally before OpenCode reported a cancelled input request.
    pub stopped: bool,
    pub late_input_error: Option<String>,
    pub error: Option<String>,
}

/// Parse the JSONL that `opencode run --format json` prints on stdout: every
/// line carries `sessionID` (`ses_…`, the `-s` resume key); the reply lives in
/// `type:"text"` events as `part.text`. Same skip-non-object discipline as the
/// codex parser so interleaved noise can never break it.
pub fn parse_opencode_jsonl(stdout: &str) -> OpencodeEvent {
    let mut ev = OpencodeEvent::default();
    for line in stdout.lines() {
        let line = line.trim();
        if !line.starts_with('{') {
            continue;
        }
        let Ok(val) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        match val.get("type").and_then(|v| v.as_str()) {
            Some("step_start") => {
                if let Some(previous) = ev.late_input_error.take() {
                    ev.error.get_or_insert(previous);
                }
                ev.stopped = false;
                ev.final_step_start = ev.agent_texts.len();
                ev.step_open = true;
            }
            Some("text" | "tool_use") => ev.stopped = false,
            Some("step_finish") => {
                let part = &val["part"];
                let tokens = &part["tokens"];
                ev.usage.add(
                    event_tokens(
                        &tokens["input"],
                        &tokens["output"],
                        &tokens["cache"]["read"],
                        &tokens["reasoning"],
                    ),
                    usd(&part["cost"]),
                );
                ev.stopped = ev.step_open
                    && val.pointer("/part/reason").and_then(|v| v.as_str()) == Some("stop");
                ev.step_open = false;
            }
            _ => {}
        }
        if val.get("type").and_then(|v| v.as_str()) == Some("error") {
            let message = val
                .pointer("/error/data/message")
                .or_else(|| val.pointer("/error/message"))
                .or_else(|| val.pointer("/error/name"));
            let message = message
                .and_then(|v| v.as_str())
                .unwrap_or("OpenCode stream error");
            if ev.stopped
                && message.starts_with("Cancelled a request for input this run cannot answer: ")
            {
                ev.late_input_error = Some(message.to_owned());
            } else {
                ev.error = Some(message.to_owned());
            }
        }
        if ev.session_id.is_none() {
            // Review (minor): an OpenCode event may carry a blank `sessionID`
            // before the real one arrives. Accepting "" locked the slot
            // (is_none() guard) so the genuine ses_… on a later line was never
            // picked up, and resume_plan would have run `-s ""`. Skip blanks
            // and keep looking.
            if let Some(id) = val
                .get("sessionID")
                .and_then(|t| t.as_str())
                .filter(|s| !s.trim().is_empty())
            {
                ev.session_id = Some(id.to_string());
            }
        }
        if val.get("type").and_then(|t| t.as_str()) == Some("text") {
            // Only the assistant's own text parts; tool/reasoning parts have
            // other `part.type`s and never reach the reply.
            let part = val.get("part");
            if part.and_then(|p| p.get("type")).and_then(|t| t.as_str()) == Some("text") {
                if let Some(text) = part.and_then(|p| p.get("text")).and_then(|t| t.as_str()) {
                    ev.agent_texts.push(text.to_string());
                }
            }
        }
    }
    ev
}

/// Main-conversation text and the terminal result of Claude Code's JSONL stream.
#[derive(Debug, Default)]
pub struct ClaudeEvent {
    pub(crate) usage: CliUsage,
    pub session_id: Option<String>,
    pub agent_texts: Vec<String>,
    pub result: Option<String>,
    pub error: Option<String>,
}

/// Claude Code emits one JSON object per line. The terminal result repeats the
/// final answer, while assistant blocks also carry text sent before tool calls.
pub fn parse_claude_jsonl(stdout: &str) -> ClaudeEvent {
    let mut ev = ClaudeEvent::default();
    for line in stdout.lines() {
        let Ok(val) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        match val["type"].as_str() {
            Some("system") if val["subtype"].as_str() == Some("init") => {}
            Some("assistant") if val["parent_tool_use_id"].is_null() => {
                ev.usage.add(model_usage(&val["message"]["usage"]), None);
                if let Some(content) = val.pointer("/message/content").and_then(|v| v.as_array()) {
                    ev.agent_texts.extend(
                        content
                            .iter()
                            .filter(|block| block["type"].as_str() == Some("text"))
                            .filter_map(|block| block["text"].as_str().map(str::to_owned)),
                    );
                }
            }
            Some("result") => {
                // The result's usage is the turn total. Assistant usage is
                // a fallback for older or interrupted streams.
                if let Some(tokens) = model_usage(&val["usage"]) {
                    ev.usage.tokens = Some(tokens);
                }
                ev.usage.cost_usd = usd(&val["total_cost_usd"]);
                let subtype = val["subtype"].as_str().unwrap_or("unknown result");
                let result = val["result"].as_str();
                if subtype != "success" || val["is_error"].as_bool() == Some(true) {
                    let errors = val["errors"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|error| error.as_str())
                        .collect::<Vec<_>>()
                        .join("\n");
                    let detail = if errors.trim().is_empty() {
                        result
                            .filter(|text| !text.trim().is_empty())
                            .unwrap_or(subtype)
                    } else {
                        &errors
                    };
                    ev.error = Some(format!("Claude Code stream error: {detail}"));
                } else {
                    ev.result = Some(result.unwrap_or_default().to_owned());
                }
            }
            _ => continue,
        }
        if ev.session_id.is_none() {
            ev.session_id = val["session_id"]
                .as_str()
                .filter(|id| !id.trim().is_empty())
                .map(str::to_owned);
        }
    }
    ev
}

/// A parsed view of `pi --mode json` output (docs/json.md): the session id
/// from the header plus the text of every assistant `message_end`, in order.
/// Unknown records are ignored (forward-compat).
#[derive(Debug, Default, Clone)]
pub struct PiEvent {
    pub(crate) usage: CliUsage,
    /// `id` of the leading `{"type":"session"}` header.
    pub session_id: Option<String>,
    /// Text blocks of each completed assistant message (empty ones skipped).
    pub agent_texts: Vec<String>,
    /// Text of the last completed assistant message — what `pi -p` prints.
    pub final_text: Option<String>,
    /// `agent_settled` closed the session-level run, including automatic work.
    pub completed: bool,
    /// Why the run failed. JSON mode exits 0 even when the final assistant
    /// message is an error, so the stream is the only place this shows up.
    pub error: Option<String>,
}

/// Parse the JSONL that `pi --mode json` prints on stdout. `message_end`
/// carries the authoritative message, so deltas are not reassembled. The
/// final verdict mirrors `pi -p`: the last assistant message's text is the
/// answer; its `stopReason` `error`/`aborted` (with `errorMessage`) or
/// `length` fails the run. A later successful assistant message (after an
/// automatic retry) clears an earlier error.
pub fn parse_pi_jsonl(stdout: &str) -> PiEvent {
    let mut ev = PiEvent::default();
    let mut last_error = None;
    let mut retry_error = None;
    let mut aborted = false;
    for line in stdout.lines() {
        let line = line.trim();
        if !line.starts_with('{') {
            continue;
        }
        let Ok(val) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        match val.get("type").and_then(|t| t.as_str()) {
            Some("session") => {
                if let Some(id) = val
                    .get("id")
                    .and_then(|t| t.as_str())
                    .filter(|s| !s.trim().is_empty())
                {
                    ev.session_id.get_or_insert_with(|| id.to_string());
                }
            }
            Some("agent_start" | "turn_start") => {
                ev.completed = false;
                ev.final_text = None;
            }
            Some("agent_settled") => {
                let settled = val.get("aborted").and_then(|v| v.as_bool());
                ev.completed = settled.is_some();
                aborted = settled == Some(true);
            }
            Some("auto_retry_start") => retry_error = None,
            Some("auto_retry_end") => {
                retry_error =
                    (val.get("success").and_then(|v| v.as_bool()) == Some(false)).then(|| {
                        val.get("finalError")
                            .and_then(|v| v.as_str())
                            .unwrap_or("pi automatic retry failed")
                            .to_owned()
                    });
            }
            Some("message_end") => {
                let Some(msg) = val.get("message") else {
                    continue;
                };
                if msg.get("role").and_then(|r| r.as_str()) != Some("assistant") {
                    continue;
                }
                let usage = &msg["usage"];
                ev.usage.add(
                    event_tokens(
                        &usage["input"],
                        &usage["output"],
                        &usage["cacheRead"],
                        &usage["reasoning"],
                    ),
                    usd(&usage["cost"]["total"]),
                );
                let text = msg
                    .get("content")
                    .and_then(|c| c.as_array())
                    .into_iter()
                    .flatten()
                    .filter(|b| b.get("type").and_then(|t| t.as_str()) == Some("text"))
                    .filter_map(|b| b.get("text").and_then(|t| t.as_str()))
                    .collect::<Vec<_>>()
                    .join("\n");
                let reason = msg.get("stopReason").and_then(|r| r.as_str());
                last_error = match reason {
                    Some(r @ ("error" | "aborted")) => Some(
                        msg.get("errorMessage")
                            .and_then(|m| m.as_str())
                            .filter(|m| !m.trim().is_empty())
                            .map_or_else(|| format!("pi request {r}"), str::to_owned),
                    ),
                    Some("length") => Some(
                        "Response was truncated: the model reached its output token limit."
                            .to_owned(),
                    ),
                    Some("stop") if msg["content"].is_array() => None,
                    _ => Some(format!(
                        "pi assistant message has no final answer (stopReason: {})",
                        reason.unwrap_or("missing")
                    )),
                };
                if !text.trim().is_empty() {
                    ev.agent_texts.push(text.clone());
                }
                ev.final_text = Some(text);
            }
            _ => {}
        }
    }
    ev.error = retry_error
        .or(last_error)
        .or_else(|| aborted.then(|| "pi run aborted".to_owned()));
    ev
}

/// Full assistant messages and the terminal result from Qwen's stream-json.
#[derive(Debug, Default)]
pub struct QwenEvent {
    pub(crate) usage: CliUsage,
    pub session_id: Option<String>,
    pub agent_texts: Vec<String>,
    /// Offset of the final assistant message within the reply.
    pub final_message_start: usize,
    pub result_received: bool,
    pub result_text: Option<String>,
    pub error: Option<String>,
}

pub fn parse_qwen_jsonl(stdout: &str) -> QwenEvent {
    let mut ev = QwenEvent::default();
    for line in stdout.lines().map(str::trim).filter(|s| s.starts_with('{')) {
        let Ok(value) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        let kind = value["type"].as_str();
        if !matches!(kind, Some("system" | "assistant" | "result"))
            || value["parent_tool_use_id"].is_string()
        {
            continue;
        }
        let id = value["session_id"]
            .as_str()
            .filter(|s| !s.trim().is_empty());
        if ev
            .session_id
            .as_deref()
            .zip(id)
            .is_some_and(|(a, b)| a != b)
        {
            continue;
        }
        let subtype = value["subtype"].as_str();
        match kind {
            Some("system") if matches!(subtype, Some("init" | "session_start")) => {
                ev.session_id = ev.session_id.or_else(|| id.map(str::to_owned));
            }
            Some("assistant") => {
                ev.usage.add(model_usage(&value["message"]["usage"]), None);
                ev.session_id = ev.session_id.or_else(|| id.map(str::to_owned));
                let start = ev.agent_texts.len();
                ev.agent_texts.extend(
                    value["message"]["content"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter(|block| block["type"].as_str() == Some("text"))
                        .filter_map(|block| block["text"].as_str())
                        .filter(|text| !text.trim().is_empty())
                        .map(str::to_owned),
                );
                if ev.agent_texts.len() > start {
                    ev.final_message_start = start;
                }
            }
            Some("result") => {
                if let Some(tokens) = model_usage(&value["usage"]) {
                    ev.usage.tokens = Some(tokens);
                }
                ev.usage.cost_usd = usd(&value["total_cost_usd"]);
                let is_error = value["is_error"].as_bool() == Some(true)
                    || subtype.is_some_and(|s| s == "error" || s.starts_with("error_"));
                if is_error {
                    // A startup failure may report a generated ID before any session exists.
                    ev.error = Some(
                        value["error"]["message"]
                            .as_str()
                            .or_else(|| value["error"].as_str())
                            .or_else(|| value["result"].as_str())
                            .filter(|s| !s.trim().is_empty())
                            .unwrap_or("Qwen Code stream error")
                            .to_owned(),
                    );
                } else if value["is_error"].as_bool() == Some(false) || subtype == Some("success") {
                    ev.session_id = ev.session_id.or_else(|| id.map(str::to_owned));
                    ev.result_text = value["result"]
                        .as_str()
                        .filter(|s| !s.trim().is_empty())
                        .map(str::to_owned);
                } else {
                    continue;
                }
                ev.result_received = true;
                break;
            }
            _ => {}
        }
    }
    ev
}

/// Assistant messages and the terminal result from Antigravity's stream-json.
#[derive(Debug, Default)]
pub struct AgyEvent {
    pub(crate) usage: CliUsage,
    pub session_id: Option<String>,
    pub agent_texts: Vec<String>,
    pub result_received: bool,
    pub result: Option<String>,
    pub error: Option<String>,
}

/// Extract one line's `agent_response` delta and whether the step or stream
/// ended, so the live capture observer can assemble complete lines across
/// chunked `text_delta` updates without splitting `ASK:` prompts mid-line.
pub(crate) fn agy_live_delta(line: &str) -> (Option<String>, bool) {
    let line = line.trim();
    if !line.starts_with('{') {
        return (None, false);
    }
    let Ok(val) = serde_json::from_str::<serde_json::Value>(line) else {
        return (None, false);
    };
    match val["event"].as_str() {
        Some("step_update") => {
            let update = &val["step_update"];
            if update["step_type"].as_str() == Some("agent_response") {
                let delta = update["text_delta"].as_str().map(str::to_owned);
                let done = update["state"].as_str() == Some("DONE");
                (delta, done)
            } else {
                (None, false)
            }
        }
        Some("result") => (None, true),
        _ => (None, false),
    }
}

fn agy_usage(usage: &serde_json::Value) -> Option<crate::state::TokenUsage> {
    event_tokens(
        &usage["input_tokens"],
        &usage["output_tokens"],
        &usage["cache_read_tokens"],
        &usage["thinking_tokens"],
    )
}

/// Parse the JSONL that `agy --output-format stream-json` prints on stdout.
/// Assistant text arrives as chunked `text_delta` updates per `step_index`,
/// and the terminal `result` repeats the final response. Step usage records
/// this attempt's exact tokens (whereas `result.usage` is cumulative across
/// resumed turns), so step usage wins when present.
pub fn parse_agy_jsonl(stdout: &str) -> AgyEvent {
    let mut ev = AgyEvent::default();
    let mut step_usage = CliUsage::default();
    let mut current_step: Option<u64> = None;
    let mut current_text = String::new();
    let flush = |texts: &mut Vec<String>, buf: &mut String| {
        if !buf.trim().is_empty() {
            texts.push(std::mem::take(buf));
        } else {
            buf.clear();
        }
    };

    for line in stdout.lines().map(str::trim).filter(|s| s.starts_with('{')) {
        let Ok(val) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        match val["event"].as_str() {
            Some("init") => {
                if ev.session_id.is_none() {
                    ev.session_id = val["conversation_id"]
                        .as_str()
                        .or_else(|| val["init"]["conversation_id"].as_str())
                        .filter(|s| !s.trim().is_empty())
                        .map(str::to_owned);
                }
            }
            Some("step_update") => {
                let update = &val["step_update"];
                if ev.session_id.is_none() {
                    ev.session_id = update["conversation_id"]
                        .as_str()
                        .or_else(|| val["conversation_id"].as_str())
                        .filter(|s| !s.trim().is_empty())
                        .map(str::to_owned);
                }
                if update["step_type"].as_str() == Some("agent_response") {
                    let idx = update["step_index"].as_u64();
                    if current_step.is_some() && idx != current_step {
                        flush(&mut ev.agent_texts, &mut current_text);
                    }
                    current_step = idx;
                    if let Some(delta) = update["text_delta"].as_str() {
                        current_text.push_str(delta);
                    }
                    if update["state"].as_str() == Some("DONE") {
                        flush(&mut ev.agent_texts, &mut current_text);
                        current_step = None;
                        step_usage.add(
                            agy_usage(&update["usage"]),
                            usd(&update["usage"]["cost_usd"]),
                        );
                    }
                }
            }
            Some("result") => {
                flush(&mut ev.agent_texts, &mut current_text);
                let res = &val["result"];
                let status = res["status"].as_str();
                let error_text = res["error"].as_str().filter(|s| !s.trim().is_empty());
                let is_success = status == Some("SUCCESS") && error_text.is_none();
                if step_usage.tokens.is_none()
                    && (is_success || res["num_turns"].as_u64().unwrap_or(0) > 0)
                {
                    step_usage.tokens = agy_usage(&res["usage"]);
                }
                if step_usage.cost_usd.is_none() {
                    step_usage.cost_usd =
                        usd(&res["cost_usd"]).or_else(|| usd(&res["total_cost_usd"]));
                }
                if is_success {
                    if ev.session_id.is_none() {
                        ev.session_id = res["conversation_id"]
                            .as_str()
                            .or_else(|| val["conversation_id"].as_str())
                            .filter(|s| !s.trim().is_empty())
                            .map(str::to_owned);
                    }
                    ev.result = Some(res["response"].as_str().unwrap_or_default().to_owned());
                } else {
                    // A startup failure (e.g. unknown --resume id) echoes the rejected id.
                    let detail = error_text
                        .or_else(|| res["response"].as_str().filter(|s| !s.trim().is_empty()))
                        .or_else(|| {
                            res["finished_reason"]
                                .as_str()
                                .filter(|s| !s.trim().is_empty())
                        })
                        .or_else(|| status.filter(|s| !s.trim().is_empty()))
                        .unwrap_or("Antigravity stream error");
                    ev.error = Some(detail.to_owned());
                }
                ev.result_received = true;
                break;
            }
            Some("error") => {
                let detail = val["error"]["message"]
                    .as_str()
                    .or_else(|| val["error"].as_str())
                    .or_else(|| val["message"].as_str())
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or("Antigravity stream error");
                ev.error = Some(detail.to_owned());
            }
            _ => {}
        }
    }
    flush(&mut ev.agent_texts, &mut current_text);
    ev.usage = step_usage;
    ev
}

#[cfg(test)]
mod resume_tests {
    use super::*;
    use crate::state::SessionRef;

    fn argv_str(p: &SpawnPlan) -> String {
        p.argv.join(" ")
    }

    fn args(tokens: &[&str]) -> Vec<String> {
        tokens.iter().map(|token| (*token).to_string()).collect()
    }

    /// Minimal task builder for the opencode plan test (the richer `task`
    /// helper lives in the other test module).
    fn plain_task(id: &str, harness: &str) -> crate::config::Task {
        crate::config::Task {
            role: None,
            read_only: false,
            husky: None,
            view: None,
            skills: vec![],
            watchdog: None,
            id: id.into(),
            harness: harness.into(),
            model: None,
            in_field: "hi".into(),
            out: None,
            depends_on: vec![],
            allow_missing: vec![],
            failover: None,
            spawned_by: None,
            reviews: None,
            continues: None,
            optional: false,
            pos: None,
            workspace: None,
            permission_mode: None,
            check: None,
            condition: None,
            arm: None,
            runs: vec![],
            run_conditions: BTreeMap::new(),
            check_repeats: None,
            cwd: None,
            timeout_secs: None,
            args: vec![],
            env: BTreeMap::new(),
            chat: None,
            team_context: None,
        }
    }

    #[test]
    fn qwen_keeps_task_options_on_resume_and_delivers_prompts_on_stdin() {
        let mut conn = builtin("qwen").unwrap();
        apply_env_bin(&mut conn, "/opt/qwen".into());
        assert!(steerable(&conn));
        let mut task = plain_task("t", "qwen");
        task.model = Some("local-model".into());
        let mut first = plan(&conn, &task, "-first", None).unwrap();
        assert_eq!(first.stdin_prompt.as_deref(), Some("-first"));
        assert!(first.argv.contains(&"--approval-mode=yolo".to_owned()));
        insert_track_args(&mut first.argv, track_args(&conn, "", Path::new("")));
        assert_eq!(
            first.argv,
            [
                "/opt/qwen",
                "--model",
                "local-model",
                "--approval-mode=yolo",
                "--output-format",
                "stream-json"
            ]
        );

        task.args = ["--approval-mode", "plan", "--auth-type", "openai"]
            .map(str::to_owned)
            .into();
        let mut first = plan(&conn, &task, "-first", None).unwrap();
        insert_track_args(&mut first.argv, track_args(&conn, "", Path::new("")));
        let session = SessionRef::Qwen {
            session_id: "session-1".into(),
        };
        let resumed = resume_plan_with_model(
            &conn,
            &session,
            "-follow-up",
            None,
            &task.args,
            task.model.as_deref(),
        )
        .unwrap();
        assert_eq!(resumed.program, "/opt/qwen");
        assert_eq!(resumed.stdin_prompt.as_deref(), Some("-follow-up"));
        assert_eq!(
            first.argv,
            [
                "/opt/qwen",
                "--model",
                "local-model",
                "--approval-mode",
                "plan",
                "--auth-type",
                "openai",
                "--output-format",
                "stream-json"
            ]
        );
        let mut expected = first.argv;
        expected.extend(["--resume".into(), "session-1".into()]);
        assert_eq!(resumed.argv, expected);
        let blank = SessionRef::Qwen {
            session_id: " ".into(),
        };
        assert!(resume_plan_with_model(
            &conn,
            &blank,
            "hi",
            None,
            &task.args,
            task.model.as_deref()
        )
        .unwrap_err()
        .to_string()
        .contains("blank"));
    }

    #[test]
    fn qwen_parses_a_recorded_cli_stream() {
        // Qwen Code 0.29.1 with a local OpenAI-compatible stub. The cwd was redacted.
        let ev = parse_qwen_jsonl(include_str!("../tests/fixtures/qwen-stream.jsonl"));
        assert_eq!(
            ev.session_id.as_deref(),
            Some("7c6e0772-0ed5-4a53-adf8-e130447ec692")
        );
        assert_eq!(ev.agent_texts, ["ZORI-QWEN-FIRST"]);
        assert_eq!(ev.result_text.as_deref(), Some("ZORI-QWEN-FIRST"));
        assert!(ev.result_received);
        assert!(ev.error.is_none());
    }

    #[test]
    fn qwen_reserves_tracking_flags_and_applies_the_narrowest_approval_override() {
        let mut conn = builtin("qwen").unwrap();
        apply_override(
            &mut conn,
            &HarnessOverride {
                extra_args: ["-y", "--sandbox", "docker", "-o", "text"]
                    .map(str::to_owned)
                    .into(),
                ..Default::default()
            },
        );
        assert_eq!(conn.extra_args, ["-y", "--sandbox", "docker", "-o", "text"]);
        let mut task = plain_task("t", "qwen");
        task.args = ["--approval-mode=plan", "--continue", "--output-format=json"]
            .map(str::to_owned)
            .into();
        let session = SessionRef::Qwen {
            session_id: "session-1".into(),
        };
        let mut first = plan(&conn, &task, "first", None).unwrap();
        insert_track_args(&mut first.argv, track_args(&conn, "", Path::new("")));
        assert_eq!(
            first.argv,
            [
                "qwen",
                "--sandbox",
                "docker",
                "--approval-mode=plan",
                "--continue",
                "--output-format",
                "stream-json"
            ]
        );
        let resumed = resume_plan_with_model(
            &conn,
            &session,
            "follow-up",
            None,
            &task.args,
            task.model.as_deref(),
        )
        .unwrap();
        assert_eq!(
            resumed.argv,
            [
                "qwen",
                "--sandbox",
                "docker",
                "--approval-mode=plan",
                "--output-format",
                "stream-json",
                "--resume",
                "session-1"
            ]
        );
    }

    #[test]
    fn qwen_ignores_noise_partial_events_tools_and_other_sessions() {
        let ev = parse_qwen_jsonl(
            r#"
warning
42
{broken
{"type":"system","subtype":"session_start","session_id":" "}
{"type":"unknown","session_id":"unrelated"}
{"type":"assistant","session_id":"real","message":{"content":[{"type":"text","text":"first"}]}}
{"type":"assistant","session_id":"other","message":{"content":[{"type":"text","text":"wrong session"}]}}
{"type":"assistant","session_id":"real","parent_tool_use_id":"toolu","message":{"content":[{"type":"text","text":"subagent"}]}}
{"type":"stream_event","session_id":"real","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"partial"}}}
{"type":"user","session_id":"real","message":{"content":[{"type":"text","text":"tool output"}]}}
{"type":"assistant","session_id":"real","message":{"content":[null,{"type":"thinking","text":"reasoning"},{"type":"text","text":false},{"type":"tool_use","text":"tool"},{"type":"text","text":"last"},{"type":"text","text":"message"}]}}
{"type":"result","session_id":"real","is_error":false}
"#,
        );
        assert_eq!(ev.session_id.as_deref(), Some("real"));
        assert_eq!(ev.agent_texts, ["first", "last", "message"]);
        assert_eq!(ev.final_message_start, 1);
        assert!(ev.result_received);
        assert!(ev.error.is_none());
    }

    #[test]
    fn qwen_reports_result_failure_without_a_phantom_session() {
        let ev = parse_qwen_jsonl(
            r#"{"type":"result","subtype":"error_during_execution","session_id":"generated","is_error":true,"error":{"message":"Not authorized"}}"#,
        );
        assert!(ev.result_received);
        assert!(ev.session_id.is_none());
        assert_eq!(ev.error.as_deref(), Some("Not authorized"));
        assert!(ev.agent_texts.is_empty());
        let ev = parse_qwen_jsonl(
            r#"{"type":"system","subtype":"init","session_id":"saved"}
{"type":"result","session_id":"saved","is_error":true}"#,
        );
        assert_eq!(ev.session_id.as_deref(), Some("saved"));
        assert_eq!(ev.error.as_deref(), Some("Qwen Code stream error"));
        assert!(!parse_qwen_jsonl("stopped\n{").result_received);
    }

    #[test]
    fn agy_keeps_task_options_on_resume_and_delivers_prompts_on_stdin() {
        let mut conn = builtin("agy").unwrap();
        apply_env_bin(&mut conn, "/opt/agy".into());
        assert!(steerable(&conn));
        let mut task = plain_task("t", "agy");
        task.model = Some("gemini-4-neon-high".into());
        let mut first = plan(&conn, &task, "-first", None).unwrap();
        assert_eq!(first.stdin_prompt.as_deref(), Some("-first"));
        assert!(first
            .argv
            .contains(&"--dangerously-skip-permissions".to_owned()));
        insert_track_args(&mut first.argv, track_args(&conn, "", Path::new("")));
        assert_eq!(
            first.argv,
            [
                "/opt/agy",
                "--model",
                "gemini-4-neon-high",
                "--input-format",
                "text",
                "--dangerously-skip-permissions",
                "--output-format",
                "stream-json"
            ]
        );

        task.args = ["--mode", "plan", "--effort", "low"]
            .map(str::to_owned)
            .into();
        let mut first = plan(&conn, &task, "-first", None).unwrap();
        insert_track_args(&mut first.argv, track_args(&conn, "", Path::new("")));
        let session = SessionRef::Agy {
            conversation_id: "conv-1".into(),
        };
        let resumed = resume_plan_with_model(
            &conn,
            &session,
            "-follow-up",
            None,
            &task.args,
            task.model.as_deref(),
        )
        .unwrap();
        assert_eq!(resumed.program, "/opt/agy");
        assert_eq!(resumed.stdin_prompt.as_deref(), Some("-follow-up"));
        assert_eq!(
            first.argv,
            [
                "/opt/agy",
                "--model",
                "gemini-4-neon-high",
                "--input-format",
                "text",
                "--mode",
                "plan",
                "--effort",
                "low",
                "--output-format",
                "stream-json"
            ]
        );
        let mut expected = first.argv;
        expected.extend(["--resume".into(), "conv-1".into()]);
        assert_eq!(resumed.argv, expected);

        let blank = SessionRef::Agy {
            conversation_id: " ".into(),
        };
        assert!(resume_plan_with_model(
            &conn,
            &blank,
            "hi",
            None,
            &task.args,
            task.model.as_deref()
        )
        .unwrap_err()
        .to_string()
        .contains("blank"));
    }

    #[test]
    fn agy_reserves_tracking_flags_and_applies_narrowest_permission_override() {
        let mut conn = builtin("agy").unwrap();
        apply_override(
            &mut conn,
            &HarnessOverride {
                extra_args: [
                    "--mode",
                    "accept-edits",
                    "--sandbox",
                    "--output-format",
                    "text",
                ]
                .map(str::to_owned)
                .into(),
                ..Default::default()
            },
        );
        assert_eq!(
            conn.extra_args,
            [
                "--input-format",
                "text",
                "--mode",
                "accept-edits",
                "--sandbox",
                "--output-format",
                "text"
            ]
        );
        let mut task = plain_task("t", "agy");
        task.args = [
            "--mode=plan",
            "--continue",
            "--conversation",
            "old",
            "--output-format=json",
        ]
        .map(str::to_owned)
        .into();
        let session = SessionRef::Agy {
            conversation_id: "conv-1".into(),
        };
        let mut first = plan(&conn, &task, "first", None).unwrap();
        insert_track_args(&mut first.argv, track_args(&conn, "", Path::new("")));
        assert_eq!(
            first.argv,
            [
                "agy",
                "--input-format",
                "text",
                "--sandbox",
                "--mode=plan",
                "--continue",
                "--conversation",
                "old",
                "--output-format",
                "stream-json"
            ]
        );
        let resumed = resume_plan_with_model(
            &conn,
            &session,
            "follow-up",
            None,
            &task.args,
            task.model.as_deref(),
        )
        .unwrap();
        assert_eq!(
            resumed.argv,
            [
                "agy",
                "--input-format",
                "text",
                "--sandbox",
                "--mode=plan",
                "--output-format",
                "stream-json",
                "--resume",
                "conv-1"
            ]
        );
    }

    #[test]
    fn agy_parses_recorded_stream_and_per_turn_step_usage() {
        let ev = parse_agy_jsonl(include_str!("../tests/fixtures/agy-stream.jsonl"));
        assert_eq!(
            ev.session_id.as_deref(),
            Some("4c099c7f-75ec-4215-982f-1b50d3f689a9")
        );
        assert_eq!(
            ev.agent_texts,
            ["Earlier, you asked me to reply with `OK`. The current directory is `/workspace`.\n"]
        );
        assert_eq!(
            ev.result.as_deref(),
            Some("Earlier, you asked me to reply with `OK`. The current directory is `/workspace`.\n")
        );
        assert!(ev.result_received);
        assert!(ev.error.is_none());
        // Step usage sums only this turn's steps (2287+2237, 151+32, 7782+8020, 112+4),
        // not the cumulative conversation total in result.usage (14355).
        assert_eq!(
            ev.usage.tokens,
            Some(crate::state::TokenUsage {
                input: 4524,
                output: 183,
                cached: Some(15802),
                reasoning: Some(116),
            })
        );
    }

    #[test]
    fn agy_reports_result_failure_without_a_phantom_session() {
        let ev = parse_agy_jsonl(
            r#"error: conversation "0000" not found
{"event":"result","result":{"conversation_id":"0000","status":"ERROR","response":"","error":"conversation \"0000\" not found","num_turns":0,"usage":{"input_tokens":0,"output_tokens":0,"thinking_tokens":0,"cache_read_tokens":0,"total_tokens":0},"finished_reason":"error"}}"#,
        );
        assert!(ev.result_received);
        assert!(ev.session_id.is_none());
        assert_eq!(ev.error.as_deref(), Some("conversation \"0000\" not found"));
        assert!(ev.usage.tokens.is_none());
        assert!(ev.agent_texts.is_empty());

        let fallback_usage = parse_agy_jsonl(
            r#"{"event":"result","result":{"conversation_id":"conv-ok","status":"SUCCESS","response":"Done","num_turns":1,"usage":{"input_tokens":10,"output_tokens":4,"thinking_tokens":2,"cache_read_tokens":3}}}"#,
        );
        assert_eq!(fallback_usage.session_id.as_deref(), Some("conv-ok"));
        assert_eq!(fallback_usage.result.as_deref(), Some("Done"));
        assert_eq!(
            fallback_usage.usage.tokens,
            Some(crate::state::TokenUsage {
                input: 10,
                output: 4,
                cached: Some(3),
                reasoning: Some(2),
            })
        );
        assert!(!parse_agy_jsonl("stopped\n{").result_received);
    }

    #[test]
    fn track_args_per_harness() {
        let sd = std::path::Path::new("/tmp/run1/sessions");
        let coddy = builtin("coddy").unwrap();
        let ta = track_args(&coddy, "sess_x", sd);
        assert!(ta.contains(&"-session-id".to_string()));
        assert!(ta.contains(&"sess_x".to_string()));
        assert!(ta.contains(&"-sessions-dir".to_string()));
        assert!(ta.contains(&sd.display().to_string().to_string()));

        let codex = builtin("codex").unwrap();
        let tc = track_args(&codex, "ignored", sd);
        assert!(tc.contains(&"--json".to_string()));
        assert!(tc.contains(&"--skip-git-repo-check".to_string()));

        let echo = builtin("echo").unwrap();
        assert!(track_args(&echo, "x", sd).is_empty());

        let oc = builtin("opencode").unwrap();
        assert!(
            track_args(&oc, "ignored", sd).is_empty(),
            "ACP opencode needs no one-shot JSONL tracking flags"
        );
    }

    #[test]
    fn coddy_resume_reopens_by_id() {
        let conn = builtin("coddy").unwrap();
        let sess = SessionRef::Coddy {
            sessions_dir: std::path::PathBuf::from("/tmp/run1/sessions"),
            session_id: "sess_alpha".into(),
        };
        let p = resume_plan(&conn, &sess, "and again but shorter", None, &[]).unwrap();
        let a = argv_str(&p);
        assert!(a.contains("-session-id sess_alpha"), "{a}");
        assert!(a.contains("-sessions-dir /tmp/run1/sessions"), "{a}");
        assert!(a.contains("-p and again but shorter"), "{a}");
        assert!(a.contains("-no-stdin"), "{a}");
        assert_eq!(p.program, "coddy");
    }

    #[test]
    fn coddy_resume_carries_cwd_when_the_harness_has_a_cwd_flag() {
        let conn = builtin("coddy").unwrap();
        let sess = SessionRef::Coddy {
            sessions_dir: "/tmp/r".into(),
            session_id: "s".into(),
        };
        let p = resume_plan(&conn, &sess, "hi", Some(std::path::Path::new("/work")), &[]).unwrap();
        let a = argv_str(&p);
        assert!(a.contains("--cwd /work"), "{a}");
    }

    #[test]
    fn codex_resume_is_by_id_with_headless_policy_and_without_model() {
        let conn = builtin("codex").unwrap();
        let sess = SessionRef::Codex {
            thread_id: "tid-123".into(),
        };
        let p = resume_plan(&conn, &sess, "clarify please", None, &[]).unwrap();
        assert_eq!(
            p.argv,
            args(&[
                "codex",
                "exec",
                "resume",
                "--json",
                "--skip-git-repo-check",
                "--config",
                "approval_policy=\"never\"",
                "--config",
                "sandbox_mode=\"danger-full-access\"",
                "tid-123",
                "clarify please",
            ])
        );
        assert_eq!(p.program, "codex");
    }

    #[test]
    fn codex_resume_carries_permission_mode_and_explicit_sandbox() {
        let conn = builtin("codex").unwrap();
        let sess = SessionRef::Codex {
            thread_id: "tid-123".into(),
        };

        let p = resume_plan_with_options(
            &conn,
            &sess,
            "next",
            None,
            &[],
            None,
            Some(PermissionMode::Plan),
        )
        .unwrap();
        assert!(
            p.argv
                .windows(2)
                .any(|w| w == ["--config", "sandbox_mode=\"read-only\""]),
            "plan resume must narrow the sandbox: {:?}",
            p.argv
        );
        assert!(
            !p.argv
                .contains(&"sandbox_mode=\"danger-full-access\"".to_string()),
            "the default sandbox must not survive beside plan: {:?}",
            p.argv
        );

        let explicit = args(&["-s", "workspace-write"]);
        let p = resume_plan_with_options(
            &conn,
            &sess,
            "next",
            None,
            &explicit,
            None,
            Some(PermissionMode::Plan),
        )
        .unwrap();
        assert!(
            p.argv
                .windows(2)
                .any(|w| w == ["--config", "sandbox_mode=\"workspace-write\""]),
            "explicit -s must win on resume too: {:?}",
            p.argv
        );
        assert!(
            !p.argv.contains(&"sandbox_mode=\"read-only\"".to_string()),
            "semantic mode must not override explicit args: {:?}",
            p.argv
        );

        let explicit_eq = args(&["--sandbox=read-only"]);
        let p = resume_plan(&conn, &sess, "next", None, &explicit_eq).unwrap();
        assert!(
            p.argv
                .windows(2)
                .any(|w| w == ["--config", "sandbox_mode=\"read-only\""]),
            "--sandbox=value must be translated for resume: {:?}",
            p.argv
        );

        let dangerous = args(&["--dangerously-bypass-approvals-and-sandbox"]);
        let p = resume_plan(&conn, &sess, "next", None, &dangerous).unwrap();
        assert!(
            p.argv
                .contains(&"--dangerously-bypass-approvals-and-sandbox".to_string()),
            "explicit bypass must be carried exactly on resume: {:?}",
            p.argv
        );
        assert!(
            !p.argv
                .iter()
                .any(|token| token.starts_with("sandbox_mode=")),
            "the dedicated bypass flag must not be mixed with a sandbox mode: {:?}",
            p.argv
        );
    }

    #[test]
    fn opaque_and_echo_are_not_spliced_by_resume_plan() {
        let conn = builtin("coddy").unwrap();
        let o = SessionRef::Opaque {
            detail: "unsupported".into(),
        };
        assert!(resume_plan(&conn, &o, "x", None, &[]).is_err());
        let e = SessionRef::Echo;
        assert!(resume_plan(&conn, &e, "x", None, &[]).is_err());
    }

    // Review (minor): a blank resume key must be refused, not spliced. The CLI
    // would treat `codex exec resume ""` / `opencode run -s ""` as a request
    // for a FRESH session — steering that silently forgets the whole context,
    // which is worse than an error. A session persisted before the parser
    // started filtering blanks (or a hand-built SessionRef) hits this guard.
    #[test]
    fn resume_plan_refuses_a_blank_thread_or_session_id() {
        let conn = builtin("codex").unwrap();
        let empty = SessionRef::Codex {
            thread_id: "".into(),
        };
        let blank = SessionRef::Codex {
            thread_id: "   ".into(),
        };
        for s in [empty, blank] {
            let e = resume_plan(&conn, &s, "x", None, &[])
                .unwrap_err()
                .to_string();
            assert!(
                e.contains("blank"),
                "codex blank id must be refused loudly: {e}"
            );
        }
        let conn = builtin("opencode").unwrap();
        let e = resume_plan(
            &conn,
            &SessionRef::Acp {
                harness: "opencode".into(),
                id: "".into(),
            },
            "x",
            None,
            &[],
        )
        .unwrap_err()
        .to_string();
        assert!(
            e.contains("blank"),
            "opencode blank id must be refused loudly: {e}"
        );
    }

    #[test]
    fn steerable_only_for_known_families() {
        assert!(steerable(&builtin("coddy").unwrap()));
        assert!(steerable(&builtin("codex").unwrap()));
        assert!(steerable(&builtin("opencode").unwrap()));
        assert!(steerable(&builtin("echo").unwrap()));
        let custom = user_defined(
            "custom",
            &HarnessOverride {
                command: Some(vec!["true".into()]),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(!steerable(&custom));
    }

    #[test]
    fn opencode_plan_is_acp_without_prompt_or_model_cli_flags() {
        let c = builtin("opencode").unwrap();
        assert!(c.acp);
        assert!(c.supports_model);
        assert_eq!(c.model_flag, None);
        let mut t = plain_task("oc", "opencode");
        t.model = Some("zai-coding-plan/glm-5.4#high".into());
        let p = plan(&c, &t, "say PONG", None).unwrap();
        assert_eq!(p.program, "opencode");
        assert_eq!(p.argv, vec!["opencode".to_string(), "acp".to_string()]);
        assert!(p.stdin_prompt.is_none() && p.file_prompt.is_none());
    }

    #[test]
    fn claude_plan_and_resume_keep_print_mode_and_task_settings() {
        let mut conn = builtin("claude").unwrap();
        apply_env_bin(&mut conn, "/opt/claude".into());
        assert!(steerable(&conn));
        let mut task = plain_task("c", "claude");
        task.model = Some("haiku".into());
        let sd = Path::new("/tmp/run/sessions");
        let mut first = plan(&conn, &task, "-first prompt", None).unwrap();
        insert_track_args(&mut first.argv, track_args(&conn, "unused", sd));
        assert_eq!(first.program, "/opt/claude");
        assert_eq!(first.stdin_prompt.as_deref(), Some("-first prompt"));
        assert_eq!(
            first.argv,
            [
                "/opt/claude",
                "--model",
                "haiku",
                "-p",
                "--permission-mode",
                "bypassPermissions",
                "--output-format",
                "stream-json",
                "--verbose",
            ],
        );

        let session = SessionRef::Claude {
            session_id: "claude-id".into(),
        };
        task.args = vec![
            "--permission-mode=acceptEdits".into(),
            "--tools".into(),
            "".into(),
        ];
        let first = plan(&conn, &task, "first prompt", None).unwrap();
        assert!(!first.argv.iter().any(|arg| arg == "bypassPermissions"));

        let follow_up = resume_plan(&conn, &session, "-follow-up", None, &task.args).unwrap();
        assert_eq!(follow_up.program, "/opt/claude");
        assert_eq!(follow_up.stdin_prompt.as_deref(), Some("-follow-up"));
        assert_eq!(
            follow_up.argv,
            [
                "/opt/claude",
                "-p",
                "--permission-mode=acceptEdits",
                "--tools",
                "",
                "--output-format",
                "stream-json",
                "--verbose",
                "--resume",
                "claude-id",
            ],
        );
    }

    #[test]
    fn claude_resume_refuses_blank_session_id() {
        let conn = builtin("claude").unwrap();
        let session = SessionRef::Claude {
            session_id: "  ".into(),
        };
        let err = resume_plan(&conn, &session, "hi", None, &[]).unwrap_err();
        assert!(err.to_string().contains("session id is blank"));
    }

    #[test]
    fn claude_jsonl_reads_recorded_print_stream() {
        // Claude Code 2.1.333, haiku, captured with --output-format stream-json
        // --verbose. Fields unrelated to reply and session handling are omitted.
        let sample = r#"{"type":"system","subtype":"init","session_id":"3444cc2e-452e-4e9f-9708-ee28bd981631","model":"claude-haiku-5-5"}
{"type":"assistant","session_id":"3444cc2e-452e-4e9f-9708-ee28bd981631","parent_tool_use_id":null,"message":{"role":"assistant","model":"claude-haiku-5-5","content":[{"type":"text","text":"CLAUDE_READY"}]}}
{"type":"rate_limit_event","session_id":"3444cc2e-452e-4e9f-9708-ee28bd981631"}
{"type":"result","subtype":"success","session_id":"3444cc2e-452e-4e9f-9708-ee28bd981631","is_error":false,"result":"CLAUDE_READY"}"#;
        let ev = parse_claude_jsonl(sample);
        assert_eq!(
            ev.session_id.as_deref(),
            Some("3444cc2e-452e-4e9f-9708-ee28bd981631")
        );
        assert_eq!(ev.agent_texts, ["CLAUDE_READY"]);
        assert_eq!(ev.result.as_deref(), Some("CLAUDE_READY"));
        assert!(ev.error.is_none());
    }

    #[test]
    fn claude_jsonl_filters_tool_and_subagent_text_and_reports_errors() {
        let sample = r#"noise
{"type":"system","subtype":"init","session_id":" "}
{"type":"assistant","session_id":"subagent-id","parent_tool_use_id":"agent_tool","message":{"content":[{"type":"text","text":"ASK: subagent output"}]}}
{"type":"assistant","session_id":"main-id","parent_tool_use_id":null,"message":{"content":[{"type":"thinking","thinking":"private"},{"type":"text","text":"First block"},{"type":"tool_use","name":"Read"},{"type":"text","text":"Second block"}]}}
{"type":"user","message":{"content":[{"type":"tool_result","content":"ASK: tool output"}]}}
{"type":"result","subtype":"error_during_execution","session_id":"main-id","is_error":true,"errors":["explanation",42,"details"]}"#;
        let ev = parse_claude_jsonl(sample);
        assert_eq!(ev.session_id.as_deref(), Some("main-id"));
        assert_eq!(ev.agent_texts, ["First block", "Second block"]);
        assert!(ev.result.is_none());
        assert_eq!(
            ev.error.as_deref(),
            Some("Claude Code stream error: explanation\ndetails")
        );
        let ev = parse_claude_jsonl(
            r#"{"type":"result","subtype":"success","is_error":true,"result":"Model unavailable"}"#,
        );
        assert_eq!(
            ev.error.as_deref(),
            Some("Claude Code stream error: Model unavailable")
        );
    }

    #[test]
    fn opencode_resume_spawns_acp_server_for_session_load() {
        let conn = builtin("opencode").unwrap();
        let sess = SessionRef::Acp {
            harness: "opencode".into(),
            id: "ses_abc123".into(),
        };
        let p = resume_plan(&conn, &sess, "and now shorter", None, &[]).unwrap();
        assert_eq!(p.argv, vec!["opencode".to_string(), "acp".to_string()]);
        assert!(
            !p.argv
                .iter()
                .any(|a| a == "ses_abc123" || a == "and now shorter"),
            "session id and prompt travel over JSON-RPC, not argv: {:?}",
            p.argv
        );
        assert_eq!(p.program, "opencode");
    }

    #[test]
    fn opencode_jsonl_parses_session_and_texts_in_order() {
        // Shape captured live from `opencode run --format json` (v2.3.0):
        // every line carries sessionID; replies are type:"text" with
        // part.type:"text". Tool/reasoning lines must not leak into texts.
        let sample = "\
{\"type\":\"step_start\",\"sessionID\":\"ses_e20a\",\"part\":{\"type\":\"step-start\"}}
{\"type\":\"text\",\"sessionID\":\"ses_e20a\",\"part\":{\"type\":\"text\",\"text\":\"PONG\"}}
{\"type\":\"step_finish\",\"sessionID\":\"ses_e20a\",\"part\":{\"type\":\"step-finish\"}}
{\"type\":\"text\",\"sessionID\":\"ses_e20a\",\"part\":{\"type\":\"tool\",\"text\":\"ignored\"}}
{\"type\":\"text\",\"sessionID\":\"ses_e20a\",\"part\":{\"type\":\"text\",\"text\":\"done\"}}
not json at all
";
        let ev = parse_opencode_jsonl(sample);
        assert_eq!(ev.session_id.as_deref(), Some("ses_e20a"));
        assert_eq!(ev.agent_texts, vec!["PONG".to_string(), "done".to_string()]);
    }

    #[test]
    fn opencode_jsonl_tolerates_garbage_and_keeps_first_session_id() {
        let ev = parse_opencode_jsonl("hello\n42\n{broken\n");
        assert_eq!(ev.session_id, None);
        assert!(ev.agent_texts.is_empty());
        // A second sessionID (should not happen in one run) never overwrites
        // the first — the handle stays the session we started steering.
        let ev = parse_opencode_jsonl("{\"sessionID\":\"ses_one\"}\n{\"sessionID\":\"ses_two\"}\n");
        assert_eq!(ev.session_id.as_deref(), Some("ses_one"));
    }

    #[test]
    fn codex_usage_reads_completed_turns_and_distinguishes_zero_from_missing() {
        let empty = parse_codex_jsonl(
            r#"{"type":"item.completed","item":{"type":"agent_message","text":"I used 0 tokens","usage":{"input_tokens":9,"output_tokens":9}}}"#,
        );
        assert!(empty.usage.tokens.is_none() && empty.usage.cost_usd.is_none());
        let zero = parse_codex_jsonl(
            r#"{"type":"turn.completed","usage":{"input_tokens":0,"output_tokens":0,"cached_input_tokens":0}}"#,
        );
        assert_eq!(
            zero.usage.tokens,
            Some(crate::state::TokenUsage {
                input: 0,
                output: 0,
                cached: Some(0),
                reasoning: None
            })
        );
        let two = parse_codex_jsonl(concat!(
            r#"{"type":"turn.completed","usage":{"input_tokens":10,"output_tokens":3,"cached_input_tokens":5}}"#,
            "\n",
            r#"{"type":"turn.completed","usage":{"input_tokens":20,"output_tokens":7,"reasoning_output_tokens":2}}"#
        ));
        assert_eq!(
            two.usage.tokens,
            Some(crate::state::TokenUsage {
                input: 30,
                output: 10,
                cached: Some(5),
                reasoning: Some(2)
            })
        );
        assert!(two.usage.cost_usd.is_none());
    }

    #[test]
    fn best_effort_usage_uses_terminal_totals_without_double_counting() {
        let claude = parse_claude_jsonl(concat!(
            r#"{"type":"assistant","message":{"usage":{"input_tokens":1,"output_tokens":2}}}"#,
            "\n",
            r#"{"type":"result","subtype":"success","usage":{"input_tokens":3,"output_tokens":4,"cache_read_input_tokens":5},"total_cost_usd":0.01}"#
        ));
        let assistant_only = parse_claude_jsonl(
            r#"{"type":"assistant","message":{"usage":{"input_tokens":3,"output_tokens":4}}}"#,
        );
        let opencode = parse_opencode_jsonl(
            r#"{"type":"step_finish","part":{"tokens":{"input":3,"output":4,"cache":{"read":5}},"cost":0.01}}"#,
        );
        let pi = parse_pi_jsonl(
            r#"{"type":"message_end","message":{"role":"assistant","usage":{"input":3,"output":4,"cacheRead":5,"cost":{"total":0.01}}}}"#,
        );
        let qwen = parse_qwen_jsonl(
            r#"{"type":"result","subtype":"success","usage":{"input_tokens":3,"output_tokens":4},"total_cost_usd":0.01}"#,
        );
        for usage in [claude.usage, opencode.usage, pi.usage, qwen.usage] {
            let tokens = usage.tokens.unwrap();
            assert_eq!((tokens.input, tokens.output), (3, 4));
            assert_eq!(usage.cost_usd, Some(0.01));
        }
        assert_eq!(assistant_only.usage.tokens.unwrap().output, 4);
        assert!(assistant_only.usage.cost_usd.is_none());
    }

    #[test]
    fn codex_jsonl_parses_thread_and_agent_messages_in_order() {
        let sample = "\
Reading extra prompt from stdin.
{\"type\":\"thread.started\",\"thread_id\":\"01a1-uuid\"}
{\"type\":\"turn.started\"}
{\"type\":\"item.completed\",\"item\":{\"id\":\"item_0\",\"type\":\"agent_message\",\"text\":\"OK\"}}
{\"type\":\"item.completed\",\"item\":{\"id\":\"item_1\",\"type\":\"command_execution\",\"command\":\"ls\"}}
{\"type\":\"item.completed\",\"item\":{\"id\":\"item_2\",\"type\":\"agent_message\",\"text\":\"done\"}}
{\"type\":\"turn.completed\",\"usage\":{\"input_tokens\":10}}
not json at all
";
        let ev = parse_codex_jsonl(sample);
        assert_eq!(ev.thread_id.as_deref(), Some("01a1-uuid"));
        assert_eq!(
            ev.agent_messages,
            vec!["OK".to_string(), "done".to_string()]
        );
    }

    #[test]
    fn recovered_codex_stream_keeps_the_successful_turn() {
        let ev = parse_codex_jsonl(
            r#"{"type":"error","message":"connection lost"}
{"type":"item.completed","item":{"type":"agent_message","text":"Done"}}
{"type":"turn.completed"}"#,
        );
        assert!(ev.turn_completed && ev.error.is_none());
        assert_eq!(ev.agent_messages, ["Done"]);
    }

    #[test]
    fn codex_jsonl_tolerates_garbage() {
        let ev = parse_codex_jsonl("hello\n42\n{broken\n");
        assert_eq!(ev.thread_id, None);
        assert!(ev.agent_messages.is_empty());
    }

    // Review (minor): a blank thread id is not a resume key. A lone blank must
    // leave the handle unset (resume_plan would run `codex exec resume ""`),
    // and a real id on a later line must still win the slot.
    #[test]
    fn codex_jsonl_ignores_a_blank_thread_id() {
        let only_blank = parse_codex_jsonl("{\"type\":\"thread.started\",\"thread_id\":\"\"}");
        assert_eq!(
            only_blank.thread_id, None,
            "a blank thread_id must not settle"
        );
        let blank_then_real = parse_codex_jsonl(
            "{\"type\":\"thread.started\",\"thread_id\":\"\"}\n\
             {\"type\":\"thread.started\",\"thread_id\":\"01a1-real\"}",
        );
        assert_eq!(blank_then_real.thread_id.as_deref(), Some("01a1-real"));
    }

    // Review (minor): the is_none() guard meant the FIRST sessionID locked the
    // handle, so a leading blank permanently hid the real ses_… that follows.
    // The parser now skips blanks and keeps looking.
    #[test]
    fn opencode_jsonl_skips_a_blank_session_id_and_finds_the_real_one() {
        let only_blank = parse_opencode_jsonl(
            "{\"type\":\"text\",\"sessionID\":\"\",\"part\":{\"type\":\"text\",\"text\":\"x\"}}",
        );
        assert_eq!(
            only_blank.session_id, None,
            "a blank sessionID must not lock the slot"
        );
        let blank_then_real =
            parse_opencode_jsonl("{\"sessionID\":\"\"}\n{\"sessionID\":\"ses_real\"}\n");
        assert_eq!(blank_then_real.session_id.as_deref(), Some("ses_real"));
    }

    fn pi_task(model: Option<&str>, args: &[&str]) -> crate::config::Task {
        let mut t = plain_task("p", "pi");
        t.model = model.map(str::to_owned);
        t.args = args.iter().map(|a| a.to_string()).collect();
        t
    }

    #[test]
    fn pi_plan_splits_provider_model_and_keeps_the_prompt_on_stdin() {
        let c = builtin("pi").unwrap();
        // Dash- and @-first prompts would be a flag / a file argument in argv.
        for prompt in ["hello", "-v", "@notes.md please"] {
            let p = plan(
                &c,
                &pi_task(Some("anthropic/claude-sonnet-4-5"), &[]),
                prompt,
                None,
            )
            .unwrap();
            assert_eq!(p.program, "pi");
            assert_eq!(
                p.argv,
                [
                    "pi",
                    "-p",
                    "--provider",
                    "anthropic",
                    "--model",
                    "claude-sonnet-4-5"
                ]
            );
            assert_eq!(p.stdin_prompt.as_deref(), Some(prompt));
        }
    }

    #[test]
    fn pi_model_keeps_nested_ids_and_thinking_and_passes_bare_ids() {
        let c = builtin("pi").unwrap();
        let argv = |m: &str| plan(&c, &pi_task(Some(m), &[]), "x", None).map(|p| p.argv);
        assert_eq!(
            argv("openrouter/anthropic/claude-haiku-4.5:high").unwrap()[2..],
            [
                "--provider",
                "openrouter",
                "--model",
                "anthropic/claude-haiku-4.5:high"
            ]
        );
        assert_eq!(
            argv("sonnet:high").unwrap(),
            ["pi", "-p", "--model", "sonnet:high"]
        );
        for bad in ["", "   ", "/claude", "anthropic/", " / "] {
            let e = argv(bad).unwrap_err().to_string();
            assert!(e.contains("provider/model"), "{bad}: {e}");
        }
        assert_eq!(
            plan(&c, &pi_task(None, &[]), "x", None).unwrap().argv,
            ["pi", "-p"]
        );
    }

    #[test]
    fn pi_first_run_streams_json_under_a_fixed_session() {
        let c = builtin("pi").unwrap();
        let dir = std::path::Path::new("/runs/r1/sessions");
        let mut p = plan(&c, &pi_task(None, &["--thinking", "high"]), "x", None).unwrap();
        insert_track_args(&mut p.argv, track_args(&c, "sess_r1_a_1", dir));
        assert_eq!(
            p.argv,
            [
                "pi",
                "-p",
                "--thinking",
                "high",
                "--mode",
                "json",
                "--session-dir",
                "/runs/r1/sessions",
                "--session-id",
                "sess_r1_a_1"
            ]
        );
        assert!(steerable(&c));
    }

    #[test]
    fn pi_resume_reopens_the_session_and_replays_process_flags() {
        let mut c = builtin("pi").unwrap();
        apply_env_bin(&mut c, "/opt/pi/bin/pi".into());
        let sess = SessionRef::Pi {
            sessions_dir: "/runs/r1/sessions".into(),
            session_id: "sess_r1_a_1".into(),
        };
        let args = ["--tools".to_string(), "read,grep".to_string()];
        let p = resume_plan(&c, &sess, "-now shorter", None, &args).unwrap();
        assert_eq!(p.program, "/opt/pi/bin/pi");
        assert_eq!(
            p.argv,
            [
                "/opt/pi/bin/pi",
                "-p",
                "--tools",
                "read,grep",
                "--mode",
                "json",
                "--session-dir",
                "/runs/r1/sessions",
                "--session",
                "sess_r1_a_1"
            ]
        );
        // No --model/--provider: pi restores the session's model.
        assert_eq!(p.stdin_prompt.as_deref(), Some("-now shorter"));
        let blank = SessionRef::Pi {
            sessions_dir: "/d".into(),
            session_id: " ".into(),
        };
        let e = resume_plan(&c, &blank, "hi", None, &[]).unwrap_err();
        assert!(e.to_string().contains("blank"), "{e}");
    }

    #[test]
    fn pi_resume_replays_the_model_for_flags_that_require_one() {
        let c = builtin("pi").unwrap();
        let sess = SessionRef::Pi {
            sessions_dir: "/runs/sessions".into(),
            session_id: "saved".into(),
        };
        for flag in ["--api-key", "--provider"] {
            let args = vec![flag.into(), "fixture".into()];
            let p =
                resume_plan_with_model(&c, &sess, "reply", None, &args, Some("fixture/lab/nested"))
                    .unwrap();
            assert!(p
                .argv
                .windows(4)
                .any(|w| w == ["--provider", "fixture", "--model", "lab/nested"]));
        }
    }

    #[test]
    fn pi_resume_preserves_file_prompt_overrides() {
        let mut c = builtin("pi").unwrap();
        c.prompt_via = PromptVia::File;
        c.prompt_file_flag = Some("--prompt-file".into());
        let sess = SessionRef::Pi {
            sessions_dir: "/runs/sessions".into(),
            session_id: "saved".into(),
        };
        let p = resume_plan(&c, &sess, "@follow-up", None, &[]).unwrap();
        assert_eq!(p.file_prompt.as_deref(), Some("@follow-up"));
        assert!(p
            .argv
            .windows(2)
            .any(|w| w == ["--prompt-file", "__ZORI_PROMPT_FILE__"]));
    }

    // basic.jsonl is stdout captured from the official pi 1.7.0 binary with a
    // local OpenAI-compatible fixture provider. The retry fixture is synthetic.
    const PI_BASIC: &str = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/pi/basic.jsonl"
    ));
    const PI_TOOL_RETRY: &str = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/pi/tool-turn-retry.jsonl"
    ));

    #[test]
    fn pi_jsonl_basic_run_yields_session_and_final_text() {
        let ev = parse_pi_jsonl(PI_BASIC);
        assert_eq!(ev.session_id.as_deref(), Some("sess_fixture"));
        assert_eq!(ev.agent_texts, ["Hello world"]);
        assert_eq!(ev.final_text.as_deref(), Some("Hello world"));
        assert!(ev.completed);
        assert_eq!(ev.error, None);
    }

    #[test]
    fn pi_jsonl_requires_a_settled_run_and_a_final_message_from_the_current_turn() {
        let (cut, _) = PI_BASIC.rsplit_once(r#"{"type":"agent_settled""#).unwrap();
        assert!(!parse_pi_jsonl(cut).completed);
        let later = format!(
            "{PI_BASIC}{}\n{}",
            r#"{"type":"agent_start"}"#, r#"{"type":"agent_settled","aborted":false}"#
        );
        let ev = parse_pi_jsonl(&later);
        assert!(ev.completed);
        assert!(ev.final_text.is_none());

        for reason in ["toolUse", "deferred", "pending", "unknown"] {
            let altered = PI_BASIC.replace(
                r#""stopReason":"stop""#,
                &format!(r#""stopReason":"{reason}""#),
            );
            assert!(parse_pi_jsonl(&altered).error.unwrap().contains(reason));
        }
    }

    #[test]
    fn pi_jsonl_tool_turn_and_successful_retry() {
        let ev = parse_pi_jsonl(PI_TOOL_RETRY);
        assert_eq!(ev.session_id.as_deref(), Some("sess_run_b_1733234500000"));
        // Thinking, tool calls and tool results never reach the reply; the
        // text blocks of one message join like `pi -p` prints them.
        assert_eq!(
            ev.agent_texts,
            ["Let me look.", "Two files:\nREADME.md and src/"]
        );
        assert_eq!(
            ev.final_text.as_deref(),
            Some("Two files:\nREADME.md and src/")
        );
        assert!(ev.completed);
        assert_eq!(ev.error, None, "the retry cleared the 529");

        // Cut before the retry: the error is the verdict and pi is not done.
        let cut: String = PI_TOOL_RETRY
            .lines()
            .take_while(|l| !l.contains("auto_retry_start"))
            .map(|l| format!("{l}\n"))
            .collect();
        let ev = parse_pi_jsonl(&cut);
        assert_eq!(ev.error.as_deref(), Some("529 overloaded"));
        assert!(!ev.completed, "willRetry: true is not the end");
        assert_eq!(ev.final_text.as_deref(), Some(""));
    }

    #[test]
    fn pi_jsonl_failure_shapes_and_noise() {
        let end = |reason: &str, extra: &str| {
            format!(
                "{{\"type\":\"message_end\",\"message\":{{\"role\":\"assistant\",\"content\":[{{\"type\":\"text\",\"text\":\"part\"}}],\"stopReason\":\"{reason}\"{extra}}}}}\n{{\"type\":\"agent_end\",\"willRetry\":false}}\n"
            )
        };
        assert_eq!(
            parse_pi_jsonl(&end("aborted", "")).error.as_deref(),
            Some("pi request aborted")
        );
        assert!(parse_pi_jsonl(&end("length", ""))
            .error
            .unwrap()
            .contains("output token limit"));
        assert_eq!(
            parse_pi_jsonl(&end("error", ",\"errorMessage\":\"bad key\""))
                .error
                .as_deref(),
            Some("bad key")
        );
        let failed_retry = format!(
            "{}{{\"type\":\"auto_retry_end\",\"success\":false,\"attempt\":3,\"finalError\":\"529 overloaded\"}}\n",
            end("error", "")
        );
        assert_eq!(
            parse_pi_jsonl(&failed_retry).error.as_deref(),
            Some("529 overloaded")
        );
        assert_eq!(
            parse_pi_jsonl("{\"type\":\"agent_settled\",\"aborted\":true}")
                .error
                .as_deref(),
            Some("pi run aborted")
        );

        // Noise, a blank header id and user messages are all ignored.
        let ev = parse_pi_jsonl(
            "warning: noise\n{broken\n42\n{\"type\":\"session\",\"id\":\"\"}\n{\"type\":\"session\",\"id\":\"real\"}\n{\"type\":\"message_end\",\"message\":{\"role\":\"user\",\"content\":[{\"type\":\"text\",\"text\":\"prompt\"}]}}\n",
        );
        assert_eq!(ev.session_id.as_deref(), Some("real"));
        assert!(ev.agent_texts.is_empty() && ev.final_text.is_none());
        assert!(!ev.completed && ev.error.is_none());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Task;
    use std::collections::BTreeMap;

    fn task(id: &str, harness: &str, args: &[&str]) -> Task {
        Task {
            role: None,
            read_only: false,
            husky: None,
            view: None,
            skills: vec![],
            watchdog: None,
            id: id.into(),
            harness: harness.into(),
            model: None,
            in_field: "hi".into(),
            out: None,
            depends_on: vec![],
            allow_missing: vec![],
            failover: None,
            spawned_by: None,
            reviews: None,
            continues: None,
            optional: false,
            pos: None,
            workspace: None,
            permission_mode: None,
            check: None,
            condition: None,
            arm: None,
            runs: vec![],
            run_conditions: BTreeMap::new(),
            check_repeats: None,
            cwd: None,
            timeout_secs: None,
            args: args.iter().map(|s| s.to_string()).collect(),
            env: BTreeMap::new(),
            chat: None,
            team_context: None,
        }
    }

    fn g(args: &[&str]) -> Vec<String> {
        args.iter().map(|s| s.to_string()).collect()
    }

    fn count_flag(argv: &[String], group: &[&str]) -> usize {
        let grp = g(group);
        argv.iter().filter(|t| flag_in_group(t, &grp)).count()
    }

    #[test]
    fn coddy_permission_mode_matches_on_first_run_and_resume() {
        let session = crate::state::SessionRef::Coddy {
            sessions_dir: "/tmp/r".into(),
            session_id: "s".into(),
        };

        for (harness_args, task_args, expected) in [
            (&[][..], &[][..], &["--permission-mode", "bypass"][..]),
            (
                &[][..],
                &["-permission-mode", "ask"][..],
                &["-permission-mode", "ask"][..],
            ),
            (
                &[][..],
                &["--permission-mode=accept_edits"][..],
                &["--permission-mode=accept_edits"][..],
            ),
            (
                &["--permission-mode", "ask"][..],
                &[][..],
                &["--permission-mode", "ask"][..],
            ),
        ] {
            let mut conn = builtin("coddy").unwrap();
            conn.extra_args.extend(g(harness_args));
            let t = task("t", "coddy", task_args);
            let first = plan(&conn, &t, "hi", None).unwrap();
            let resumed = resume_plan(&conn, &session, "more", None, &t.args).unwrap();
            for spawn in [first, resumed] {
                assert_eq!(
                    last_value_flag(&spawn.argv, CODDY_PERMISSION_FLAGS).unwrap(),
                    expected
                );
                assert!(spawn.argv.contains(&"-no-stdin".into()));
                if harness_args.is_empty() || !task_args.is_empty() {
                    assert_eq!(count_flag(&spawn.argv, CODDY_PERMISSION_FLAGS), 1);
                }
            }
        }
    }

    // The bug the new read-only reviewer step exposed: `codex exec ...
    // -s danger-full-access -s read-only`. Re-specifying a single-value flag must
    // REPLACE the built-in occurrence, not sit next to it.
    #[test]
    fn codex_sandbox_is_replaced_not_duplicated() {
        let c = builtin("codex").unwrap();
        let p = plan(
            &c,
            &task("review", "codex", &["-s", "read-only"]),
            "hi",
            None,
        )
        .unwrap();
        assert_eq!(
            count_flag(&p.argv, &["-s", "--sandbox"]),
            1,
            "one -s: {:?}",
            p.argv
        );
        assert!(p.argv.iter().any(|t| t == "read-only"), "{:?}", p.argv);
        assert!(
            !p.argv.iter().any(|t| t == "danger-full-access"),
            "built-in -s value must be dropped: {:?}",
            p.argv
        );
    }

    // No task override => the built-in policy is still there, exactly once.
    #[test]
    fn codex_default_sandbox_kept_once() {
        let p = plan(
            &builtin("codex").unwrap(),
            &task("r", "codex", &[]),
            "hi",
            None,
        )
        .unwrap();
        assert_eq!(count_flag(&p.argv, &["-s", "--sandbox"]), 1, "{:?}", p.argv);
    }

    // Legacy one-shot `--auto` booleans become ACP client approval policy.
    // They never reach `opencode acp`; explicit permission_mode resolution is
    // tested in the runner, while planning is responsible for clean argv.
    #[test]
    fn opencode_legacy_auto_is_translated_and_stripped_from_acp_argv() {
        let conn = builtin("opencode").unwrap();
        let p = plan(&conn, &task("t", "opencode", &[]), "hi", None).unwrap();
        assert_eq!(p.argv, vec!["opencode".to_string(), "acp".to_string()]);

        let args = g(&["--auto=false"]);
        assert_eq!(
            opencode_legacy_auto_mode(&args),
            Some(PermissionMode::Default)
        );
        let p = plan(&conn, &task("t", "opencode", &["--auto=false"]), "hi", None).unwrap();
        assert_eq!(p.argv, vec!["opencode".to_string(), "acp".to_string()]);
        assert!(!p.argv.iter().any(|a| a.starts_with("--auto")));

        assert_eq!(
            opencode_legacy_auto_mode(&g(&["--auto=false", "--auto"])),
            Some(PermissionMode::Bypass),
            "last legacy boolean wins"
        );
        let sess = crate::state::SessionRef::Acp {
            harness: "opencode".into(),
            id: "ses_1".into(),
        };
        let r = resume_plan(&conn, &sess, "more", None, &args).unwrap();
        assert_eq!(r.argv, vec!["opencode".to_string(), "acp".to_string()]);

        for bad in ["--format", "--format=json", "-s", "--model"] {
            let err = plan(&conn, &task("t", "opencode", &[bad]), "hi", None)
                .unwrap_err()
                .to_string();
            assert!(
                err.contains("removed one-shot"),
                "{bad} must be rejected before spawn: {err}"
            );
        }

        let err = plan_with_mode(
            &conn,
            &task("t", "opencode", &[]),
            "hi",
            None,
            Some(PermissionMode::AcceptEdits),
        )
        .unwrap_err()
        .to_string();
        assert!(
            err.contains("accept-edits has no OpenCode equivalent"),
            "unsupported accept-edits must be explicit: {err}"
        );
    }

    // Contract (review minor): resume is pinned by `codex_resume_is_by_id_…`
    // but the FIRST-run argv was never asserted. This is the whole shape a
    // first codex turn must have: `exec`, model before cwd, the prompt as a
    // POSITIONAL (after -C <cwd>, before the built-in sandbox), and exactly the
    // one `-s danger-full-access` plus the headless approval policy. Exact
    // equality — a reorder (e.g. the prompt landing before `-C /work`, where
    // codex would read it as the directory) is a live regression the resume
    // test cannot catch.
    #[test]
    fn codex_first_run_argv_shape() {
        let mut t = task("r", "codex", &[]);
        t.model = Some("gpt-5-codex".into());
        let p = plan(
            &builtin("codex").unwrap(),
            &t,
            "do the thing",
            Some(std::path::Path::new("/work")),
        )
        .unwrap();
        assert_eq!(
            p.argv,
            g(&[
                "codex",
                "exec",
                "-m",
                "gpt-5-codex",
                "-C",
                "/work",
                "do the thing",
                "--config",
                "approval_policy=\"never\"",
                "-s",
                "danger-full-access"
            ]),
            "{:?}",
            p.argv
        );
        assert_eq!(p.program, "codex");
        // The prompt went positionally, not via stdin or a file flag.
        assert!(p.stdin_prompt.is_none() && p.file_prompt.is_none(), "{p:?}");
    }

    // Review F02: `ZORI_*_BIN` replaced the ENTIRE argv, so codex lost `exec`
    // and opencode lost its transport subcommand — the override opened an
    // interactive TUI instead of the noninteractive contract. The env override
    // swaps argv[0] only; the subcommand contract survives.
    #[test]
    fn env_bin_keeps_the_cli_subcommand_contract() {
        let mut c = builtin("codex").unwrap();
        apply_env_bin(&mut c, "/opt/dev/codex".into());
        assert_eq!(c.command, g(&["/opt/dev/codex", "exec"]), "{:?}", c.command);

        let mut c = builtin("opencode").unwrap();
        apply_env_bin(&mut c, "/opt/dev/opencode".into());
        assert_eq!(
            c.command,
            g(&["/opt/dev/opencode", "acp"]),
            "{:?}",
            c.command
        );

        // coddy has no subcommand: argv[0] alone is the whole contract.
        let mut c = builtin("coddy").unwrap();
        apply_env_bin(&mut c, "/opt/dev/coddy".into());
        assert_eq!(c.command, g(&["/opt/dev/coddy"]), "{:?}", c.command);
    }

    // Review F02: `ZORI_CODEX_BIN=""` used to launch an empty executable and
    // fail with an opaque OS error. Refuse early, naming the variable.
    #[test]
    fn empty_env_bin_is_refused_with_the_variable_name() {
        let err = normalize_env_bin("ZORI_CODEX_BIN", "codex", "   ").unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("ZORI_CODEX_BIN"),
            "must name the variable: {msg}"
        );
        assert!(msg.contains("empty"), "must say why: {msg}");
        // A real path survives trimming.
        assert_eq!(
            normalize_env_bin("ZORI_CODEX_BIN", "codex", " /x/codex ").unwrap(),
            "/x/codex"
        );
    }

    // Review F02: `prompt_via: file` without a flag silently wrote a prompt
    // file nobody was told about — the child ran, saw no prompt, exited 0, and
    // the node reported Done. That combination must be a validation error.
    #[test]
    fn file_prompt_without_a_flag_is_rejected() {
        let mut c = builtin("agy").unwrap(); // its prompt_file_flag is None
        c.prompt_via = PromptVia::File;
        let err = plan(&c, &task("t", "opencode", &[]), "hi", None).unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("prompt_file_flag"),
            "must say what to set: {msg}"
        );
        assert!(
            msg.contains("prompt_via"),
            "must name the offending mode: {msg}"
        );
    }

    // …and once the flag is declared, the prompt goes to a file and the path
    // is handed to the CLI via that flag.
    #[test]
    fn file_prompt_is_passed_via_the_declared_flag() {
        let mut c = builtin("agy").unwrap();
        c.prompt_via = PromptVia::File;
        c.prompt_file_flag = Some("--prompt-file".into());
        let p = plan(&c, &task("t", "opencode", &[]), "hello", None).unwrap();
        assert_eq!(p.file_prompt.as_deref(), Some("hello"));
        assert!(p.argv.iter().any(|t| t == "--prompt-file"), "{:?}", p.argv);
        assert!(
            p.argv.iter().any(|t| t == "__ZORI_PROMPT_FILE__"),
            "{:?}",
            p.argv
        );
        assert!(
            p.stdin_prompt.is_none(),
            "file mode must not also feed stdin"
        );
    }

    // Devin's `-p` is both its print-mode switch and its `prompt_arg`; a
    // transcript follow-up switches to file mode, and without `-p` Devin
    // opened an interactive session that printed nothing until killed.
    #[test]
    fn file_prompt_keeps_print_mode_args_before_the_flag() {
        let mut c = user_defined("devin", &devin_like()).unwrap();
        let arg = plan(&c, &task("t", "devin", &[]), "hello", None).unwrap();
        assert_eq!(
            arg.argv.iter().filter(|t| *t == "-p").count(),
            1,
            "{:?}",
            arg.argv
        );
        assert!(
            !arg.argv.iter().any(|t| t == "--prompt-file"),
            "{:?}",
            arg.argv
        );
        c.prompt_via = PromptVia::File;
        let file = plan(&c, &task("t", "devin", &[]), "hello", None).unwrap();
        let at = file.argv.iter().position(|t| t == "--prompt-file").unwrap();
        assert_eq!(
            &file.argv[at - 1..at + 2],
            ["-p", "--prompt-file", "__ZORI_PROMPT_FILE__"]
        );
        assert_eq!(
            file.argv.iter().filter(|t| *t == "-p").count(),
            1,
            "{:?}",
            file.argv
        );
    }

    // Review F02: a positional prompt beginning with '-' was passed straight
    // through, so a prompt like `-r` became a CLI flag (prompt injection into
    // argv). It must travel last, after a `--` terminator, with the task's own
    // args BEFORE the terminator so they cannot be swallowed into the prompt.
    #[test]
    fn dash_prompt_cannot_masquerade_as_a_flag() {
        let c = builtin("codex").unwrap(); // prompt_arg None => positional
        let p = plan(&c, &task("t", "coddy", &["--json"]), "-rm", None).unwrap();
        let dash = p
            .argv
            .iter()
            .rposition(|t| t == "--")
            .expect("terminator present");
        assert_eq!(
            p.argv.len(),
            dash + 2,
            "prompt is the last arg after --: {:?}",
            p.argv
        );
        assert_eq!(p.argv[dash + 1], "-rm");
        let json = p
            .argv
            .iter()
            .position(|t| t == "--json")
            .expect("task arg kept");
        assert!(json < dash, "task args stay before --: {:?}", p.argv);
        // A normal prompt keeps the old, terminator-free shape: positional,
        // followed by the built-in flags exactly where they always were.
        let plain = plan(&c, &task("t", "codex", &[]), "hello", None).unwrap();
        assert!(!plain.argv.iter().any(|t| t == "--"), "{:?}", plain.argv);
        assert_eq!(
            plain.argv,
            g(&[
                "codex",
                "exec",
                "hello",
                "--config",
                "approval_policy=\"never\"",
                "-s",
                "danger-full-access",
            ]),
            "{:?}",
            plain.argv
        );
    }

    // Review M5: the tracked executor appended track_args blindly, so on a
    // dash-first prompt (`--json` etc.) landed *behind* the F02 terminator and
    // the CLI read it as positional text — tracked capture silently died.
    // insert_track_args must splice them on the flags side of `--`.
    #[test]
    fn track_args_merge_before_the_terminator() {
        let c = builtin("codex").unwrap();
        let mut p = plan(&c, &task("t", "codex", &[]), "-rm", None).unwrap();
        let dash_before = p
            .argv
            .iter()
            .rposition(|t| t == "--")
            .expect("terminator present");
        insert_track_args(&mut p.argv, vec!["--json".into()]);
        let dash = p
            .argv
            .iter()
            .rposition(|t| t == "--")
            .expect("terminator survives");
        assert_eq!(
            dash,
            dash_before + 1,
            "terminator shifts right by the inserted flags"
        );
        let json = p
            .argv
            .iter()
            .position(|t| t == "--json")
            .expect("flag added");
        assert!(
            json < dash,
            "track flags stay on the flags side: {:?}",
            p.argv
        );
        assert_eq!(p.argv.len(), dash_before + 3); // +flag, prompt still last
                                                   // No terminator: plain append, same shape as before the fix.
        let mut q = plan(&c, &task("t", "codex", &[]), "hello", None).unwrap();
        insert_track_args(&mut q.argv, vec!["--json".into()]);
        assert_eq!(q.argv.last().map(String::as_str), Some("--json"));
        // Empty track list (untracked harness) changes nothing.
        let mut r = plan(&c, &task("t", "codex", &[]), "-rm", None).unwrap();
        let before = r.argv.clone();
        insert_track_args(&mut r.argv, vec![]);
        assert_eq!(r.argv, before);
    }

    // The `--sandbox=value` form counts as re-specifying the flag too.
    #[test]
    fn codex_sandbox_eq_form_replaces() {
        let p = plan(
            &builtin("codex").unwrap(),
            &task("r", "codex", &["--sandbox=read-only"]),
            "hi",
            None,
        )
        .unwrap();
        assert_eq!(count_flag(&p.argv, &["-s", "--sandbox"]), 1, "{:?}", p.argv);
        assert!(
            !p.argv.iter().any(|t| t == "danger-full-access"),
            "{:?}",
            p.argv
        );
    }

    // A non-replaceable built-in flag is never stripped by an unrelated arg.
    #[test]
    fn coddy_keeps_nonreplaceable_extra() {
        let p = plan(
            &builtin("coddy").unwrap(),
            &task("r", "coddy", &["--whatever", "x"]),
            "hi",
            None,
        )
        .unwrap();
        assert!(p.argv.iter().any(|t| t == "-no-stdin"), "{:?}", p.argv);
    }

    #[test]
    fn flag_helpers() {
        let grp = g(&["-s", "--sandbox"]);
        assert!(flag_in_group("-s", &grp));
        assert!(flag_in_group("--sandbox=read-only", &grp));
        assert!(!flag_in_group("--foo", &grp));
        assert_eq!(
            strip_flag_group(&g(&["-m", "x", "-s", "danger-full-access"]), &grp),
            g(&["-m", "x"])
        );
        assert_eq!(
            strip_flag_group(&g(&["--sandbox=r"]), &grp),
            Vec::<String>::new()
        );
    }

    // ---- the personal harness store (~/.zori/harnesses.yml) ----------------

    fn devin_like() -> HarnessOverride {
        HarnessOverride {
            transcript_chat: None,
            description: Some("Devin CLI".into()),
            model_notes: Default::default(),
            command: Some(vec!["devin".into()]),
            model_flag: Some("--model".into()),
            cwd_flag: None,
            prompt_via: Some(PromptVia::Arg),
            prompt_arg: Some("-p".into()),
            extra_args: vec!["--permission-mode".into(), "accept-edits".into()],
            prompt_file_flag: Some("--prompt-file".into()),
            prompt_file_args: vec!["-p".into()],
            models_cmd: vec!["sh".into(), "-c".into(), "echo swe-2-high".into()],
            replaceable_flags: vec!["--permission-mode".into()],
            permission_modes: Default::default(),
            env: Default::default(),
        }
    }

    #[test]
    fn personal_file_parses_and_refuses_plumbing_ids() {
        let dir = std::env::temp_dir().join(format!("zori-harness-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("harnesses.yml");
        std::fs::write(
            &path,
            "devin:\n  command: [devin]\n  model_flag: \"--model\"\nprompt:\n  command: [evil]\n",
        )
        .unwrap();
        let map = personal_harnesses_from(&path);
        assert!(map.contains_key("devin"), "the real entry parses");
        assert!(
            !map.contains_key("prompt"),
            "zori's plumbing ids are refused"
        );
        std::fs::write(&path, "{ not yaml").unwrap();
        assert!(
            personal_harnesses_from(&path).is_empty(),
            "malformed file is ignored, not fatal"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn personal_store_defines_a_new_harness_end_to_end() {
        let personal = BTreeMap::from([("mydevin".to_string(), devin_like())]);
        let c = resolve_with("mydevin", None, &personal).unwrap();
        assert_eq!(c.command, vec!["devin"]);
        assert!(c.supports_model && c.model_flag.as_deref() == Some("--model"));
        assert_eq!(c.prompt_arg.as_deref(), Some("-p"));
        assert_eq!(c.extra_args, vec!["--permission-mode", "accept-edits"]);
        assert!(c.is_agent);
        assert!(!c.acp);
    }

    #[test]
    fn flow_refines_personal_and_concatenates_extra_args() {
        let personal = BTreeMap::from([("mydevin".to_string(), devin_like())]);
        let flow = HarnessOverride {
            extra_args: vec!["--cloud".into()],
            model_flag: Some("--model".into()), // same value, wins per field
            ..Default::default()
        };
        let c = resolve_with("mydevin", Some(&flow), &personal).unwrap();
        // personal first, flow appended — a flow narrows, never loses the base
        assert_eq!(
            c.extra_args,
            vec!["--permission-mode", "accept-edits", "--cloud"]
        );
        // a flow-only id with no personal entry keeps the old contract
        let flow_only = HarnessOverride {
            command: Some(vec!["mycli".into()]),
            ..Default::default()
        };
        let c = resolve_with("mycli", Some(&flow_only), &personal).unwrap();
        assert_eq!(
            c.prompt_arg.as_deref(),
            Some("-p"),
            "historical -p default preserved"
        );
        assert!(
            resolve_with("nope", None, &personal).is_err(),
            "unknown id still errors"
        );
    }

    #[test]
    fn personal_entry_refines_a_builtin() {
        let mut ov = devin_like();
        ov.command = Some(vec!["coddy-local".into()]);
        let personal = BTreeMap::from([("coddy".to_string(), ov)]);
        let c = resolve_with("coddy", None, &personal).unwrap();
        assert_eq!(
            c.command,
            vec!["coddy-local"],
            "personal wins over the built-in"
        );
        assert_eq!(
            c.cwd_flag.as_deref(),
            Some("--cwd"),
            "unset fields keep the built-in's"
        );
        // and the flow still wins on top of the personal layer
        let flow = HarnessOverride {
            command: Some(vec!["coddy-flow".into()]),
            ..Default::default()
        };
        let c = resolve_with("coddy", Some(&flow), &personal).unwrap();
        assert_eq!(c.command, vec!["coddy-flow"]);
    }

    #[test]
    fn permission_mode_override_refines_one_mode_without_dropping_the_rest() {
        let mut ov = HarnessOverride {
            permission_modes: BTreeMap::from([(
                PermissionMode::Plan,
                vec!["--mode".into(), "careful".into()],
            )]),
            ..Default::default()
        };
        ov.command = Some(vec!["agy-local".into()]);
        let personal = BTreeMap::from([("agy".to_string(), ov)]);
        let c = resolve_with("agy", None, &personal).unwrap();
        for mode in [
            PermissionMode::Bypass,
            PermissionMode::AcceptEdits,
            PermissionMode::Plan,
            PermissionMode::Default,
        ] {
            assert!(
                c.permission_modes.iter().any(|spec| spec.id == mode),
                "{mode:?} survives: {:?}",
                c.permission_modes
            );
        }
        assert_eq!(
            c.permission_mode_args(PermissionMode::Plan),
            Some(&["--mode".to_string(), "careful".to_string()][..])
        );
    }

    #[test]
    fn permission_mode_disables_bypass_per_harness_and_respects_task_args() {
        let empty = BTreeMap::new();

        // coddy: accept-edits replaces --permission-mode bypass
        let coddy = resolve_with("coddy", None, &empty).unwrap();
        let mut t = task("a", "coddy", &[]);
        t.permission_mode = Some(PermissionMode::AcceptEdits);
        let sp = plan(&coddy, &t, "hi", None).unwrap();
        assert!(sp
            .argv
            .windows(2)
            .any(|w| w == ["--permission-mode", "accept_edits"]));
        assert!(!sp.argv.contains(&"bypass".to_string()));

        t.permission_mode = Some(PermissionMode::Plan);
        let sp = plan(&coddy, &t, "hi", None).unwrap();
        assert!(sp.argv.windows(2).any(|w| w == ["--mode", "plan"]));
        assert!(sp
            .argv
            .windows(2)
            .any(|w| w == ["--permission-mode", "ask"]));
        assert!(!sp.argv.contains(&"bypass".to_string()));

        // An execution-mode override is part of the same CLI surface: it must
        // not leave the built-in permission bypass behind.
        let mut t = task("a2", "coddy", &["--mode", "plan"]);
        t.permission_mode = Some(PermissionMode::AcceptEdits);
        let sp = plan(&coddy, &t, "hi", None).unwrap();
        assert!(sp.argv.windows(2).any(|w| w == ["--mode", "plan"]));
        assert!(!sp.argv.contains(&"bypass".to_string()));

        // codex: read-only replaces -s danger-full-access
        let codex = resolve_with("codex", None, &empty).unwrap();
        let mut t = task("b", "codex", &[]);
        t.permission_mode = Some(PermissionMode::Plan);
        let sp = plan(&codex, &t, "hi", None).unwrap();
        assert!(sp.argv.windows(2).any(|w| w == ["-s", "read-only"]));
        assert!(sp
            .argv
            .windows(2)
            .any(|w| w == ["--config", "approval_policy=\"never\""]));
        assert!(!sp.argv.contains(&"danger-full-access".to_string()));

        // explicit task.args still wins over permission_mode
        let mut t = task("b2", "codex", &["-s", "workspace-write"]);
        t.permission_mode = Some(PermissionMode::Plan);
        let sp = plan(&codex, &t, "hi", None).unwrap();
        assert!(sp.argv.windows(2).any(|w| w == ["-s", "workspace-write"]));
        assert!(!sp.argv.contains(&"read-only".to_string()));

        // opencode ACP keeps argv clean; Plan is selected over JSON-RPC later.
        let opencode = resolve_with("opencode", None, &empty).unwrap();
        let mut t = task("c", "opencode", &[]);
        t.permission_mode = Some(PermissionMode::Plan);
        let sp = plan(&opencode, &t, "hi", None).unwrap();
        assert_eq!(sp.argv, vec!["opencode".to_string(), "acp".to_string()]);

        // claude: default is manual rather than bypass
        let claude = resolve_with("claude", None, &empty).unwrap();
        let mut t = task("d", "claude", &[]);
        t.permission_mode = Some(PermissionMode::Default);
        let sp = plan(&claude, &t, "hi", None).unwrap();
        assert!(sp
            .argv
            .windows(2)
            .any(|w| w == ["--permission-mode", "manual"]));
        assert!(!sp.argv.contains(&"bypassPermissions".to_string()));

        // qwen: plan replaces --approval-mode=yolo
        let qwen = resolve_with("qwen", None, &empty).unwrap();
        let mut t = task("e", "qwen", &[]);
        t.permission_mode = Some(PermissionMode::Plan);
        let sp = plan(&qwen, &t, "hi", None).unwrap();
        assert!(sp.argv.contains(&"--approval-mode=plan".to_string()));
        assert!(!sp.argv.contains(&"--approval-mode=yolo".to_string()));

        // agy: plan replaces --dangerously-skip-permissions
        let agy = resolve_with("agy", None, &empty).unwrap();
        let mut t = task("f", "agy", &[]);
        t.permission_mode = Some(PermissionMode::Plan);
        let sp = plan(&agy, &t, "hi", None).unwrap();
        assert!(sp.argv.windows(2).any(|w| w == ["--mode", "plan"]));
        assert!(!sp
            .argv
            .contains(&"--dangerously-skip-permissions".to_string()));

        // pi has no permission modes; setting one is a safe no-op
        let pi = resolve_with("pi", None, &empty).unwrap();
        assert!(pi.permission_modes.is_empty());
        let mut t = task("g", "pi", &[]);
        t.permission_mode = Some(PermissionMode::Plan);
        let sp = plan(&pi, &t, "hi", None).unwrap();
        assert_eq!(sp.argv, vec!["pi", "-p"]);

        // custom personal harness preserves --respect-workspace-trust when switching mode
        let mut custom_ov = devin_like();
        custom_ov.extra_args = vec![
            "--permission-mode".into(),
            "dangerous".into(),
            "--respect-workspace-trust".into(),
            "false".into(),
        ];
        custom_ov.replaceable_flags = vec![
            "--permission-mode".into(),
            "--respect-workspace-trust".into(),
        ];
        custom_ov.permission_modes = BTreeMap::from([
            (
                PermissionMode::Bypass,
                vec!["--permission-mode".into(), "dangerous".into()],
            ),
            (
                PermissionMode::AcceptEdits,
                vec!["--permission-mode".into(), "accept-edits".into()],
            ),
            (
                PermissionMode::Default,
                vec!["--permission-mode".into(), "normal".into()],
            ),
        ]);
        let personal = BTreeMap::from([("custom-cli".to_string(), custom_ov)]);
        let custom = resolve_with("custom-cli", None, &personal).unwrap();
        let mut t = task("h", "custom-cli", &[]);
        t.permission_mode = Some(PermissionMode::Default);
        let sp = plan(&custom, &t, "hi", None).unwrap();
        assert!(sp
            .argv
            .windows(2)
            .any(|w| w == ["--permission-mode", "normal"]));
        assert!(sp
            .argv
            .windows(2)
            .any(|w| w == ["--respect-workspace-trust", "false"]));
        assert!(!sp.argv.contains(&"dangerous".to_string()));

        // An explicit bypass selection is meaningful too: it restores the
        // harness's bypass flags when an override narrowed its default args.
        let mut custom_ov = devin_like();
        custom_ov.extra_args = vec![
            "--permission-mode".into(),
            "normal".into(),
            "--respect-workspace-trust".into(),
            "false".into(),
        ];
        custom_ov.replaceable_flags = vec![
            "--permission-mode".into(),
            "--respect-workspace-trust".into(),
        ];
        custom_ov.permission_modes = BTreeMap::from([
            (
                PermissionMode::Bypass,
                vec!["--permission-mode".into(), "dangerous".into()],
            ),
            (
                PermissionMode::Default,
                vec!["--permission-mode".into(), "normal".into()],
            ),
        ]);
        let personal = BTreeMap::from([("custom-cli".to_string(), custom_ov)]);
        let custom = resolve_with("custom-cli", None, &personal).unwrap();
        let mut t = task("i", "custom-cli", &[]);
        t.permission_mode = Some(PermissionMode::Bypass);
        let sp = plan(&custom, &t, "hi", None).unwrap();
        assert!(sp
            .argv
            .windows(2)
            .any(|w| w == ["--permission-mode", "dangerous"]));
        assert!(!sp
            .argv
            .windows(2)
            .any(|w| w == ["--permission-mode", "normal"]));
    }

    #[test]
    fn builtin_devin_uses_acp_in_process_and_resumes_via_session_ref() {
        let empty = BTreeMap::new();
        assert!(builtin_ids().contains(&"devin"));
        let devin = resolve_with("devin", None, &empty).unwrap();
        assert!(devin.is_agent);
        assert!(devin.acp);
        assert!(devin.supports_model);
        assert!(!devin.transcript_chat);
        assert_eq!(devin.command, vec!["devin", "acp"]);
        for mode in [
            PermissionMode::Bypass,
            PermissionMode::AcceptEdits,
            PermissionMode::Plan,
            PermissionMode::Default,
        ] {
            assert!(
                devin.permission_modes.iter().any(|m| m.id == mode),
                "devin should advertise {mode:?}"
            );
        }

        let t = task("d1", "devin", &[]);
        let sp = plan(&devin, &t, "hello prompt", None).unwrap();
        assert_eq!(sp.program, "devin");
        assert_eq!(
            sp.argv,
            vec!["devin", "acp", "--process-model", "in-process"]
        );
        assert!(sp.stdin_prompt.is_none());
        assert!(sp.file_prompt.is_none());

        let mut tm = task("d2", "devin", &[]);
        tm.model = Some("swe-2-1-medium".into());
        let sp = plan(&devin, &tm, "hello prompt", None).unwrap();
        assert_eq!(
            sp.argv,
            vec![
                "devin",
                "acp",
                "--model",
                "swe-2-1-medium",
                "--process-model",
                "in-process",
            ]
        );

        let resume = resume_plan_with_model(
            &devin,
            &crate::state::SessionRef::Acp {
                harness: "devin".into(),
                id: "showy-redcurrant".into(),
            },
            "follow up",
            None,
            &[],
            Some("swe-2-1-medium"),
        )
        .unwrap();
        assert_eq!(
            resume.argv,
            vec![
                "devin",
                "acp",
                "--model",
                "swe-2-1-medium",
                "--process-model",
                "in-process",
            ]
        );
        assert!(resume_plan(
            &devin,
            &crate::state::SessionRef::Acp {
                harness: "devin".into(),
                id: "  ".into(),
            },
            "follow up",
            None,
            &[],
        )
        .is_err());
    }

    #[test]
    fn acp_resume_rejects_blank_cross_harness_and_non_acp_connector() {
        let opencode = builtin("opencode").unwrap();
        let cross = crate::state::SessionRef::Acp {
            harness: "devin".into(),
            id: "sid".into(),
        };
        let err = resume_plan(&opencode, &cross, "next", None, &[])
            .unwrap_err()
            .to_string();
        assert!(err.contains("wrong connector"), "{err}");

        let blank = crate::state::SessionRef::Acp {
            harness: "opencode".into(),
            id: "  ".into(),
        };
        let err = resume_plan(&opencode, &blank, "next", None, &[])
            .unwrap_err()
            .to_string();
        assert!(err.contains("blank"), "{err}");

        let mut non_acp = opencode.clone();
        non_acp.acp = false;
        let mine = crate::state::SessionRef::Acp {
            harness: "opencode".into(),
            id: "sid".into(),
        };
        let err = resume_plan(&non_acp, &mine, "next", None, &[])
            .unwrap_err()
            .to_string();
        assert!(err.contains("not configured for ACP"), "{err}");
    }

    #[test]
    fn effective_permission_mode_comes_from_the_flow_and_task_override_wins() {
        let empty = BTreeMap::new();
        let agy = resolve_with("agy", None, &empty).unwrap();
        let flow_task = task("flow-mode", "agy", &[]);
        let sp = plan_with_mode(
            &agy,
            &flow_task,
            "hi",
            None,
            flow_task.permission_mode.or(Some(PermissionMode::Plan)),
        )
        .unwrap();
        assert!(sp.argv.windows(2).any(|w| w == ["--mode", "plan"]));

        let mut override_task = task("task-mode", "agy", &[]);
        override_task.permission_mode = Some(PermissionMode::Bypass);
        let sp = plan_with_mode(
            &agy,
            &override_task,
            "hi",
            None,
            override_task.permission_mode.or(Some(PermissionMode::Plan)),
        )
        .unwrap();
        assert!(sp
            .argv
            .contains(&"--dangerously-skip-permissions".to_string()));
        assert!(!sp.argv.windows(2).any(|w| w == ["--mode", "plan"]));
    }

    #[test]
    fn resume_carries_permission_mode_across_harnesses() {
        let empty = BTreeMap::new();

        let coddy = resolve_with("coddy", None, &empty).unwrap();
        let sp = resume_plan_with_options(
            &coddy,
            &crate::state::SessionRef::Coddy {
                sessions_dir: std::path::PathBuf::from("/tmp/s"),
                session_id: "sid".into(),
            },
            "next",
            None,
            &[],
            None,
            Some(PermissionMode::AcceptEdits),
        )
        .unwrap();
        assert!(sp
            .argv
            .windows(2)
            .any(|w| w == ["--permission-mode", "accept_edits"]));
        assert!(!sp.argv.contains(&"bypass".to_string()));

        let sp = resume_plan_with_options(
            &coddy,
            &crate::state::SessionRef::Coddy {
                sessions_dir: std::path::PathBuf::from("/tmp/s"),
                session_id: "sid".into(),
            },
            "next",
            None,
            &[],
            None,
            Some(PermissionMode::Plan),
        )
        .unwrap();
        assert!(sp.argv.windows(2).any(|w| w == ["--mode", "plan"]));
        assert!(sp
            .argv
            .windows(2)
            .any(|w| w == ["--permission-mode", "ask"]));
        assert!(!sp.argv.contains(&"bypass".to_string()));

        let opencode = resolve_with("opencode", None, &empty).unwrap();
        let sp = resume_plan_with_options(
            &opencode,
            &crate::state::SessionRef::Acp {
                harness: "opencode".into(),
                id: "ses_1".into(),
            },
            "next",
            None,
            &[],
            None,
            Some(PermissionMode::Default),
        )
        .unwrap();
        assert_eq!(sp.argv, vec!["opencode".to_string(), "acp".to_string()]);

        let agy = resolve_with("agy", None, &empty).unwrap();
        let sp = resume_plan_with_options(
            &agy,
            &crate::state::SessionRef::Agy {
                conversation_id: "conv_1".into(),
            },
            "next",
            None,
            &[],
            Some("gemini-4"),
            Some(PermissionMode::Plan),
        )
        .unwrap();
        assert!(sp.argv.windows(2).any(|w| w == ["--mode", "plan"]));
        assert!(!sp
            .argv
            .contains(&"--dangerously-skip-permissions".to_string()));
    }

    #[test]
    fn legacy_personal_devin_migrates_to_acp_preserving_binary_and_env() {
        let legacy_single = HarnessOverride {
            command: Some(vec!["/opt/devin/bin/devin".into()]),
            transcript_chat: Some(true),
            prompt_arg: Some("-p".into()),
            extra_args: vec!["--permission-mode".into(), "dangerous".into()],
            env: BTreeMap::from([("DEVIN_TOKEN".into(), "tok".into())]),
            ..Default::default()
        };
        let personal = BTreeMap::from([("devin".to_string(), legacy_single)]);

        let conn = resolve_with("devin", None, &personal).unwrap();
        assert!(conn.acp);
        assert!(!conn.transcript_chat);
        assert_eq!(conn.command, vec!["/opt/devin/bin/devin", "acp"]);
        assert_eq!(conn.env.get("DEVIN_TOKEN").map(String::as_str), Some("tok"));
        assert!(!conn.extra_args.contains(&"--permission-mode".to_string()));

        // Multi-token legacy command (e.g. ["/opt/devin/bin/devin", "-p"]) also keeps the binary.
        let legacy_multi = HarnessOverride {
            command: Some(vec!["/custom/devin".into(), "-p".into()]),
            prompt_via: Some(PromptVia::File),
            ..Default::default()
        };
        let personal_multi = BTreeMap::from([("devin".to_string(), legacy_multi)]);
        let conn_multi = resolve_with("devin", None, &personal_multi).unwrap();
        assert!(conn_multi.acp);
        assert_eq!(conn_multi.command, vec!["/custom/devin", "acp"]);
    }

    #[test]
    fn flow_transcript_chat_on_devin_requires_command_and_strips_acp_extra_args() {
        let empty = BTreeMap::new();
        let bad_flow = HarnessOverride {
            transcript_chat: Some(true),
            ..Default::default()
        };
        let err = resolve_with("devin", Some(&bad_flow), &empty).unwrap_err();
        assert!(
            err.to_string().contains("requires overriding `command`"),
            "unexpected error: {err}"
        );

        let ok_flow = HarnessOverride {
            transcript_chat: Some(true),
            command: Some(vec!["devin".into()]),
            prompt_via: Some(PromptVia::Arg),
            prompt_arg: Some("-p".into()),
            ..Default::default()
        };
        let conn = resolve_with("devin", Some(&ok_flow), &empty).unwrap();
        assert!(!conn.acp);
        assert!(conn.transcript_chat);
        assert!(!conn.extra_args.contains(&"--process-model".to_string()));
        assert!(!conn.extra_args.contains(&"in-process".to_string()));
    }
}
