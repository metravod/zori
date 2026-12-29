//! zori CLI.
//!
//!   zori run <flow.yml> [--input k=v]... [--dry-run]
//!
//! The flow file is YAML describing tasks wired into a DAG. Each task runs one
//! prompt through one CLI harness with a
//! chosen model. Run artifacts land under `zori-runs/` (override:
//! `ZORI_RUNS_ROOT`).

use std::io::{self, IsTerminal, Write};
use std::net::SocketAddr;
use std::path::PathBuf;

use anyhow::{Context, Result};
use clap::{Args, Parser, Subcommand};

use zori::cli_runtime::{self, NodeAddArgs, RuntimeOpts};
use zori::config::Flow;
use zori::runner;
use zori::state::{Emitter, RunEvent, RunState, RunStatus, TaskStatus};

#[derive(Parser)]
#[command(
    name = "zori",
    version,
    about = "Run a task across several CLI coding agents as a small DAG"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Run a flow defined in a YAML file.
    Run {
        /// Path to the flow YAML.
        flow: PathBuf,
        /// Override/add a flow input, e.g. --input prompt="fix the bug".
        #[arg(long = "input", value_parser = parse_kv)]
        inputs: Vec<(String, String)>,
        /// Print the plan and the command each task would run; spawn nothing.
        #[arg(long)]
        dry_run: bool,
    },
    /// Blind-judge whole runs against each other (run derby). Creates a
    /// single-node judge run whose arms are the compared runs' evidence.
    Derby {
        /// Run ids to compare, comma-separated (2–8; each must exist under
        /// the runs root and be a pipeline run).
        #[arg(long, value_delimiter = ',')]
        runs: Vec<String>,
        /// Judge harness id. Optional when a `derby` husky preset (fleet or
        /// personal) supplies one; the run fails at plan time otherwise.
        #[arg(long)]
        harness: Option<String>,
        /// Judge model id.
        #[arg(long)]
        model: Option<String>,
        /// Optional objective check run inside each compared run's surviving
        /// terminal worktree.
        #[arg(long)]
        check: Option<String>,
        /// Judge instructions and rubric overrides (the task `in:`).
        #[arg(long = "in")]
        in_text: Option<String>,
        /// Condition labels `run_id=condition`, comma-separated — groups the
        /// compared runs into trial groups for the judge.
        #[arg(long, value_delimiter = ',')]
        label: Vec<String>,
        /// Experiment name; the judge run's flow name becomes
        /// `run-derby:<name>`.
        #[arg(long)]
        name: Option<String>,
        /// Repeat the objective check N times per arm (1–10).
        #[arg(long)]
        check_repeats: Option<u32>,
    },
    /// Emit the planner's JSON inventory of harnesses, models, limits and operator notes.
    Catalog {
        /// Include overrides and routing notes from this trusted flow.
        #[arg(long)]
        flow: Option<PathBuf>,
    },
    /// Print the built-in harnesses and whether each supports per-run model.
    Harnesses,
    /// List the skills available to attach to a task: built-ins plus every
    /// `<name>.md` in the per-project `zori-skills/` and the global
    /// `~/.zori/skills`. Pass a flow to include its `skills_dirs` too.
    Skills {
        /// Also search this flow's `skills_dirs`.
        #[arg(long)]
        flow: Option<PathBuf>,
    },
    /// List the models a harness reports on this machine. With no harness,
    /// lists every model-capable built-in.
    Models {
        /// Harness id, as listed by `zori harnesses`. Omit for all.
        harness: Option<String>,
    },
    /// Update this binary to the latest GitHub release. Homebrew installs
    /// are told to `brew upgrade` instead.
    Update {
        /// Only report the latest release; download and install nothing.
        #[arg(long)]
        check: bool,
        /// Reinstall even when the running version already matches.
        #[arg(long)]
        force: bool,
    },
    /// Configure console authentication (password, sessions, Bearer tokens)
    /// stored in ~/.zori/auth.json.
    Auth {
        #[command(subcommand)]
        action: AuthCommand,
    },
    /// Serve the interactive console: run a flow (or none) and steer its
    /// agents live from a browser at the printed URL.
    Ui {
        /// Optional flow YAML to boot immediately; prior runs are reloaded
        /// regardless, and new flows can be booted from the UI.
        flow: Option<PathBuf>,
        /// Override/add a flow input for the initial flow, e.g. --input prompt="…".
        #[arg(long = "input", value_parser = parse_kv)]
        inputs: Vec<(String, String)>,
        /// Address:port to bind. Loopback only by default; non-loopback binds
        /// require configured auth (`zori auth set-password`) unless `--no-auth`.
        #[arg(long, default_value = "127.0.0.1:8787")]
        bind: String,
        /// Public origin served by a reverse proxy or tunnel, e.g.
        /// `https://zori.example.com` (repeatable; also reads `ZORI_PUBLIC_URL`).
        /// Adds the host/origin to the allowlist, marks cookies `Secure` for
        /// `https://`, and requires authentication.
        #[arg(long = "public-url")]
        public_urls: Vec<String>,
        /// Trust the right-most `X-Forwarded-For` IP and `X-Forwarded-Proto`
        /// header from a reverse proxy in front of `zori ui`
        /// (also reads `ZORI_TRUST_PROXY=1`).
        #[arg(long)]
        trust_proxy: bool,
        /// Explicitly disable console authentication (escape hatch for private
        /// networks such as LAN/Tailscale).
        #[arg(long)]
        no_auth: bool,
        /// Explicitly allow serving authenticated credentials over plain HTTP
        /// on a non-loopback `--bind` or `http://` `--public-url` (e.g. over
        /// an encrypted Tailscale/WireGuard link; also reads
        /// `ZORI_ALLOW_INSECURE_HTTP=1`).
        #[arg(long)]
        allow_insecure_http: bool,
        /// Directory holding each run's state.json, artifacts and sessions.
        #[arg(long, default_value = "zori-runs")]
        runs_root: PathBuf,
        /// Directory the flow builder saves its YAML to (created if missing).
        #[arg(long, default_value = "zori-flows")]
        flows_root: PathBuf,
    },
    /// Inspect, watch, or stop live and completed runs. With no subcommand, lists runs.
    Runs {
        #[command(flatten)]
        conn: ConnArgs,
        #[command(subcommand)]
        action: Option<RunsCommand>,
    },
    /// Wait for a run (or one node) to reach a terminal state via SSE.
    Wait {
        #[command(flatten)]
        conn: ConnArgs,
        /// Run id to wait on.
        run_id: String,
        /// Optional node id; omit to wait for the entire run.
        node: Option<String>,
        /// Maximum seconds to wait before exiting with code 124.
        #[arg(long)]
        timeout: Option<u64>,
    },
    /// Inspect and control individual nodes in a run.
    Node {
        #[command(flatten)]
        conn: ConnArgs,
        #[command(subcommand)]
        action: NodeCommand,
    },
    /// Dynamically spawn a node or subgraph through the scoped orchestration endpoint (uses ZORI_RUN_ID).
    Spawn {
        #[command(flatten)]
        conn: ConnArgs,
        /// Override ZORI_RUN_ID.
        #[arg(long = "run")]
        run_id: Option<String>,
        /// Read an atomically spawned subgraph batch from a YAML file.
        #[arg(
            long,
            conflicts_with_all = [
                "id",
                "husky",
                "harness",
                "model",
                "task",
                "task_file",
                "out",
                "after",
                "reviews",
                "independent",
                "skills",
                "permission_mode",
            ]
        )]
        file: Option<PathBuf>,
        /// Explicit node id (server generates one when omitted).
        #[arg(long)]
        id: Option<String>,
        /// Fleet Husky preset name.
        #[arg(long)]
        husky: Option<String>,
        /// Harness id (optional when --husky provides one).
        #[arg(long)]
        harness: Option<String>,
        /// Per-run model override.
        #[arg(long)]
        model: Option<String>,
        /// Task prompt text.
        #[arg(long)]
        task: Option<String>,
        /// Read the task prompt from a file.
        #[arg(long)]
        task_file: Option<PathBuf>,
        /// Expected deliverable description.
        #[arg(long)]
        out: Option<String>,
        /// Upstream dependency node id (repeatable; `self` means the calling node).
        #[arg(long = "after")]
        after: Vec<String>,
        /// Do not add the implicit dependency on the calling agent node.
        #[arg(long, conflicts_with = "after")]
        independent: bool,
        /// Formal review target node (`self` means the calling node).
        #[arg(long)]
        reviews: Option<String>,
        /// Attach a skill by name (repeatable).
        #[arg(long = "skill")]
        skills: Vec<String>,
        /// Permission mode for the spawned agent.
        #[arg(long, value_parser = parse_permission_mode)]
        permission_mode: Option<zori::config::PermissionMode>,
        /// Human-readable reason shown to the operator in assisted mode.
        #[arg(long)]
        reason: Option<String>,
    },
    /// Submit a structured review verdict (the canonical reviewer interface).
    Verdict {
        #[command(flatten)]
        conn: ConnArgs,
        #[command(subcommand)]
        action: VerdictCommand,
    },
    /// Ergonomic review feedback shorthand over the verdict endpoint.
    Feedback {
        #[command(flatten)]
        conn: ConnArgs,
        /// Target node receiving the feedback.
        target: String,
        /// Primary feedback message.
        #[arg(long)]
        message: String,
        /// Verdict kind.
        #[arg(long, default_value = "changes_requested", value_parser = ["approved", "changes_requested", "blocked"])]
        verdict: String,
        /// Severity of the primary finding.
        #[arg(long, default_value = "high", value_parser = ["blocker", "high", "medium", "low", "info"])]
        severity: String,
        /// File for the primary finding.
        #[arg(long)]
        file: Option<String>,
        /// Line for the primary finding.
        #[arg(long)]
        line: Option<u32>,
        /// Additional finding (`sev:msg` or `sev:file:line:msg`; repeatable).
        #[arg(long = "finding")]
        findings: Vec<String>,
        /// Additional findings as JSON array, `@file`, or `-` for stdin.
        #[arg(long)]
        findings_json: Option<String>,
        /// Override ZORI_RUN_ID.
        #[arg(long = "run")]
        run_id: Option<String>,
    },
    /// Show the current agent node's identity and runtime context (uses ZORI_RUN_ID / ZORI_NODE_ID).
    Whoami {
        #[command(flatten)]
        conn: ConnArgs,
        /// Override ZORI_RUN_ID.
        #[arg(long = "run")]
        run_id: Option<String>,
        /// Override ZORI_NODE_ID.
        #[arg(long = "node")]
        node_id: Option<String>,
    },
    /// Show all nodes in the current run and their live statuses (uses ZORI_RUN_ID).
    Team {
        #[command(flatten)]
        conn: ConnArgs,
        /// Override ZORI_RUN_ID.
        #[arg(long = "run")]
        run_id: Option<String>,
        /// Override ZORI_NODE_ID (highlighted with `*`).
        #[arg(long = "node")]
        node_id: Option<String>,
    },
    /// Show configured Fleet models and available Huskies.
    Fleet {
        #[command(flatten)]
        conn: ConnArgs,
    },
    /// Render the live situational team context for the current node (uses ZORI_RUN_ID / ZORI_NODE_ID).
    Context {
        #[command(flatten)]
        conn: ConnArgs,
        /// Override ZORI_RUN_ID.
        #[arg(long = "run")]
        run_id: Option<String>,
        /// Override ZORI_NODE_ID.
        #[arg(long = "node")]
        node_id: Option<String>,
    },
    /// Read another node's output in the current run (uses ZORI_RUN_ID).
    Output {
        #[command(flatten)]
        conn: ConnArgs,
        /// Target node id in the run.
        node: String,
        /// Override ZORI_RUN_ID.
        #[arg(long = "run")]
        run_id: Option<String>,
    },
    /// Send a lightweight message to a colleague node in the current run (uses ZORI_RUN_ID).
    Message {
        #[command(flatten)]
        conn: ConnArgs,
        /// Target node id in the run.
        to: String,
        /// Message text to leave for the target node.
        text: String,
        /// Override ZORI_RUN_ID.
        #[arg(long = "run")]
        run_id: Option<String>,
    },
    /// Inventory zori run retention and safely reclaim old run dirs, worktrees,
    /// zori branches and zori-owned caches. Dry-run is the default.
    Gc {
        /// Runs directory to inspect (defaults to ZORI_RUNS_ROOT or `zori-runs`).
        #[arg(long)]
        runs_root: Option<PathBuf>,
        /// Emit machine-readable JSON on stdout.
        #[arg(long)]
        json: bool,
        /// Actually delete the candidates shown by the dry-run inventory.
        #[arg(long)]
        apply: bool,
        /// Confirm deletion non-interactively. Without this flag --apply asks
        /// for interactive confirmation when candidates exist and refuses to
        /// delete on a pipe.
        #[arg(long)]
        yes: bool,
        /// Minimum age in seconds since the newest observed run/object activity.
        #[arg(long, default_value_t = zori::gc::DEFAULT_MIN_AGE_SECS)]
        min_age_secs: u64,
        /// Resource family to evaluate (repeatable). Default: all families.
        #[arg(long = "kind", value_enum)]
        kinds: Vec<zori::gc::GcKind>,
        /// Restrict inventory/deletion to these run IDs (repeatable).
        #[arg(long = "run")]
        run_ids: Vec<String>,
    },
    /// Interact with a persistent Zori Crew team (agent & operator CLI).
    Crew {
        #[command(flatten)]
        conn: ConnArgs,
        #[command(subcommand)]
        action: CrewCommand,
    },
    /// List inter-agent messages in the current run (uses ZORI_RUN_ID / ZORI_NODE_ID).
    Messages {
        #[command(flatten)]
        conn: ConnArgs,
        /// Only show unread messages.
        #[arg(long)]
        unread: bool,
        /// Show messages for all nodes in the run.
        #[arg(long)]
        all: bool,
        /// Mark returned unread messages addressed to you as read.
        #[arg(long)]
        mark_read: bool,
        /// Override ZORI_RUN_ID.
        #[arg(long = "run")]
        run_id: Option<String>,
        /// Override ZORI_NODE_ID.
        #[arg(long = "node")]
        node_id: Option<String>,
    },
}

#[derive(Args, Clone, Default)]
struct ConnArgs {
    /// Live `zori ui` base URL (defaults to ZORI_ENDPOINT or `<runs_root>/.zori-control.json`).
    #[arg(long, global = true)]
    endpoint: Option<String>,
    /// Bearer token (defaults to ZORI_TOKEN, then ZORI_AUTH_TOKEN).
    #[arg(long, global = true)]
    token: Option<String>,
    /// Runs directory for discovery and offline disk fallback (defaults to ZORI_RUNS_ROOT or `zori-runs`).
    #[arg(long, global = true)]
    runs_root: Option<PathBuf>,
    /// Emit machine-readable JSON on stdout.
    #[arg(long, global = true)]
    json: bool,
}

impl From<ConnArgs> for RuntimeOpts {
    fn from(c: ConnArgs) -> Self {
        RuntimeOpts {
            endpoint: c.endpoint,
            token: c.token,
            runs_root: c.runs_root,
            json: c.json,
        }
    }
}

#[derive(Subcommand)]
enum RunsCommand {
    /// List known runs (live console first, falling back to runs on disk).
    List,
    /// Show detailed status and nodes for one run.
    Show {
        /// Run id.
        run_id: String,
    },
    /// Stream live status transitions for a run until it settles.
    Watch {
        /// Run id.
        run_id: String,
        /// Optional timeout in seconds (exits 124 on timeout).
        #[arg(long)]
        timeout: Option<u64>,
    },
    /// Stop all active work in a live run.
    Stop {
        /// Run id.
        run_id: String,
    },
    /// List orchestration actions awaiting or already resolved by the operator.
    Actions {
        /// Run id.
        run_id: String,
    },
    /// Approve a pending orchestration action.
    Approve {
        /// Run id.
        run_id: String,
        /// Pending action id (act-N).
        action_id: String,
        /// Escalation or failover resolution.
        #[arg(long, value_parser = ["continue_downstream", "spawn_extra_round", "retry_same_pair"])]
        resolution: Option<String>,
        /// Failover candidate as harness or harness/model.
        #[arg(long)]
        candidate: Option<String>,
        /// Operator note recorded with the decision.
        #[arg(long)]
        note: Option<String>,
    },
    /// Reject a pending orchestration action.
    Reject {
        /// Run id.
        run_id: String,
        /// Pending action id (act-N).
        action_id: String,
        /// Reason recorded with the rejection.
        #[arg(long)]
        reason: Option<String>,
    },
}

#[derive(Subcommand)]
enum NodeCommand {
    /// List all nodes in a run.
    List {
        /// Run id.
        run_id: String,
    },
    /// Inspect metadata, status, activity, and output of one node.
    Inspect {
        /// Run id.
        run_id: String,
        /// Node id.
        node: String,
    },
    /// Print a node's output text.
    Output {
        /// Run id.
        run_id: String,
        /// Node id.
        node: String,
    },
    /// Print a node's transcript turns (or stderr with --stderr).
    Logs {
        /// Run id.
        run_id: String,
        /// Node id.
        node: String,
        /// Show stderr instead of transcript/stdout.
        #[arg(long)]
        stderr: bool,
    },
    /// Stop a single active or pending node in a live run.
    Stop {
        /// Run id.
        run_id: String,
        /// Node id.
        node: String,
    },
    /// Resume a finished or stopped node's session with a follow-up message.
    Steer {
        /// Run id.
        run_id: String,
        /// Node id.
        node: String,
        /// Follow-up instruction.
        message: String,
    },
    /// Re-run a settled node from scratch.
    Rerun {
        /// Run id.
        run_id: String,
        /// Node id.
        node: String,
    },
    /// Run a skipped/pending node without terminal non-done dependencies.
    Unblock {
        /// Run id.
        run_id: String,
        /// Node id.
        node: String,
        /// Dependency to treat as explicitly missing (repeatable).
        #[arg(long = "without", required = true)]
        without: Vec<String>,
    },
    /// Answer a parked node's `ASK:` question.
    Answer {
        /// Run id.
        run_id: String,
        /// Node id.
        node: String,
        /// Answer text.
        text: String,
        /// Specific question id when multiple questions exist.
        #[arg(long)]
        question_id: Option<usize>,
    },
    /// Add a new node to a live run via atomic GraphPatch.
    Add {
        /// Run id.
        run_id: String,
        /// Explicit node id (auto-generated from husky/harness if omitted).
        #[arg(long)]
        id: Option<String>,
        /// Fleet Husky preset name.
        #[arg(long)]
        husky: Option<String>,
        /// Harness id (optional when --husky provides one).
        #[arg(long)]
        harness: Option<String>,
        /// Per-run model override.
        #[arg(long)]
        model: Option<String>,
        /// Upstream dependency node id (repeatable).
        #[arg(long = "after")]
        after: Vec<String>,
        /// Attach a skill by name (repeatable).
        #[arg(long = "skill")]
        skills: Vec<String>,
        /// Task prompt (`in`).
        #[arg(long)]
        prompt: String,
        /// Expected deliverable description (`out`).
        #[arg(long)]
        out: Option<String>,
    },
}

#[derive(Subcommand)]
enum CrewCommand {
    /// Structured inter-agent routing (`--ask`, `--handoff`, or `--reply`/`--result`).
    Say {
        /// Target teammate id(s) (repeatable; required for --ask and --handoff).
        #[arg(long = "to")]
        to: Vec<String>,
        /// Consult teammate(s) and resume once they reply.
        #[arg(long, conflicts_with_all = ["handoff", "reply", "result"])]
        ask: bool,
        /// Hand off the task to teammate(s) and finish.
        #[arg(long, conflicts_with_all = ["ask", "reply", "result"])]
        handoff: bool,
        /// Publish an explicit concise summary message for Team Chat.
        #[arg(long, conflicts_with_all = ["ask", "handoff", "result"])]
        reply: bool,
        /// Alias for --reply.
        #[arg(long, conflicts_with_all = ["ask", "handoff", "reply"])]
        result: bool,
        /// File path(s) (auto-published) or existing artifact id(s) to attach (repeatable).
        #[arg(long = "artifact")]
        artifacts: Vec<String>,
        /// Override ZORI_RUN_ID.
        #[arg(long = "run")]
        run_id: Option<String>,
        /// Message body text.
        text: String,
    },
    /// Publish a local file as a Crew artifact attached to the current invocation.
    Publish {
        /// Local file path to publish.
        file: PathBuf,
        /// Optional alias filename (defaults to file basename).
        #[arg(long)]
        name: Option<String>,
        /// Artifact kind: document, log, diff, or file.
        #[arg(long)]
        kind: Option<String>,
        /// Short human-readable description.
        #[arg(long)]
        description: Option<String>,
        /// Override ZORI_RUN_ID.
        #[arg(long = "run")]
        run_id: Option<String>,
    },
    /// Show Crew roster, roles, statuses, and queues.
    Members {
        /// Override ZORI_RUN_ID.
        #[arg(long = "run")]
        run_id: Option<String>,
    },
    /// Read recent Team Chat messages.
    History {
        /// Maximum number of messages to return.
        #[arg(long, default_value_t = 20)]
        limit: usize,
        /// Filter messages involving this member.
        #[arg(long)]
        member: Option<String>,
        /// Filter messages by chain id.
        #[arg(long)]
        chain: Option<String>,
        /// Return messages strictly after this sequence number.
        #[arg(long, default_value_t = 0)]
        after_seq: u64,
        /// Override ZORI_RUN_ID.
        #[arg(long = "run")]
        run_id: Option<String>,
    },
    /// List artifacts produced in this Crew.
    Artifacts {
        /// Filter by producing member id.
        #[arg(long)]
        member: Option<String>,
        /// Filter by invocation id.
        #[arg(long)]
        invocation: Option<String>,
        /// Filter by chain id.
        #[arg(long)]
        chain: Option<String>,
        /// Override ZORI_RUN_ID.
        #[arg(long = "run")]
        run_id: Option<String>,
    },
    /// Read or save one Crew artifact by id.
    Artifact {
        /// Artifact id (`art-...`).
        artifact_id: String,
        /// Optional output path (writes to stdout if omitted).
        #[arg(long)]
        out: Option<PathBuf>,
        /// Override ZORI_RUN_ID.
        #[arg(long = "run")]
        run_id: Option<String>,
    },
    /// Send an operator message to one or more Crew members.
    Send {
        /// Target member id(s) (repeatable).
        #[arg(long = "to", required = true)]
        to: Vec<String>,
        /// Optional message id this replies to.
        #[arg(long = "reply-to")]
        reply_to: Option<String>,
        /// Start fresh sessions for target member(s).
        #[arg(long = "new-session")]
        new_session: bool,
        /// Override ZORI_RUN_ID.
        #[arg(long = "run")]
        run_id: Option<String>,
        /// Message text.
        text: String,
    },
    /// Pause autonomous inter-agent communication.
    Pause {
        /// Override ZORI_RUN_ID.
        #[arg(long = "run")]
        run_id: Option<String>,
    },
    /// Resume autonomous inter-agent communication.
    Resume {
        /// Override ZORI_RUN_ID.
        #[arg(long = "run")]
        run_id: Option<String>,
    },
    /// Land the integrated Crew trunk on its target branch (worktree mode).
    Land {
        /// Landing mode; defaults to crew.land.mode or squash.
        #[arg(long, value_parser = ["squash", "merge"], conflicts_with_all = ["squash", "merge"])]
        mode: Option<String>,
        /// Land as one content commit on top of the target branch.
        #[arg(long, conflicts_with = "merge")]
        squash: bool,
        /// Land as a merge commit preserving Crew trunk history.
        #[arg(long)]
        merge: bool,
        /// Commit message for the land commit.
        #[arg(long, short = 'm')]
        message: Option<String>,
        /// Override ZORI_RUN_ID.
        #[arg(long = "run")]
        run_id: Option<String>,
    },
    /// Stop one invocation or an entire chain.
    Stop {
        /// Invocation id (`inv-...`) to stop.
        #[arg(long, conflicts_with = "chain")]
        invocation: Option<String>,
        /// Chain id (`chain-...`) to stop.
        #[arg(long, conflicts_with = "invocation")]
        chain: Option<String>,
        /// Override ZORI_RUN_ID.
        #[arg(long = "run")]
        run_id: Option<String>,
    },
}

#[derive(Args, Clone, Default)]
struct VerdictCliArgs {
    /// Target node; optional for a formal reviewer with a configured target.
    #[arg(long)]
    target: Option<String>,
    /// Human-readable verdict summary.
    #[arg(long)]
    summary: Option<String>,
    /// Finding (`sev:msg` or `sev:file:line:msg`; repeatable).
    #[arg(long = "finding")]
    findings: Vec<String>,
    /// Findings as a JSON array, `@file`, or `-` for stdin.
    #[arg(long)]
    findings_json: Option<String>,
    /// Additional instruction for the next implementation iteration.
    #[arg(long)]
    next_task: Option<String>,
    /// Override ZORI_RUN_ID.
    #[arg(long = "run")]
    run_id: Option<String>,
}

impl From<VerdictCliArgs> for cli_runtime::VerdictArgs {
    fn from(v: VerdictCliArgs) -> Self {
        Self {
            run_id: v.run_id,
            target: v.target,
            summary: v.summary,
            findings: v.findings,
            findings_json: v.findings_json,
            next_task: v.next_task,
        }
    }
}

#[derive(Subcommand)]
enum VerdictCommand {
    /// Accept the reviewed work.
    Approve {
        #[command(flatten)]
        args: VerdictCliArgs,
    },
    /// Request another implementation iteration.
    RequestChanges {
        #[command(flatten)]
        args: VerdictCliArgs,
    },
    /// Report that the reviewed branch cannot proceed.
    Blocked {
        #[command(flatten)]
        args: VerdictCliArgs,
    },
}

fn parse_permission_mode(s: &str) -> Result<zori::config::PermissionMode, String> {
    match s {
        "bypass" => Ok(zori::config::PermissionMode::Bypass),
        "accept-edits" => Ok(zori::config::PermissionMode::AcceptEdits),
        "plan" => Ok(zori::config::PermissionMode::Plan),
        "default" => Ok(zori::config::PermissionMode::Default),
        _ => Err("expected bypass, accept-edits, plan or default".to_string()),
    }
}

#[derive(Subcommand)]
enum AuthCommand {
    /// Set or replace the console sign-in password (stored as an Argon2id hash
    /// in ~/.zori/auth.json) and revoke existing browser sessions.
    SetPassword {
        /// Read the password from a single line of stdin instead of prompting
        /// interactively.
        #[arg(long)]
        password_stdin: bool,
    },
    /// Show whether console authentication is configured and active.
    Status,
    /// Rotate the session signing key, signing out all active browser sessions.
    Revoke,
    /// Remove ~/.zori/auth.json, disabling file-backed console authentication.
    Disable,
    /// Manage API / Bearer tokens (`Authorization: Bearer <token>`).
    Token {
        #[command(subcommand)]
        action: AuthTokenCommand,
    },
}

#[derive(Subcommand)]
enum AuthTokenCommand {
    /// Create a named Bearer token and print it once.
    Create {
        /// Short label for this token (e.g. `cli`, `ci`, `phone`).
        name: String,
    },
    /// List configured Bearer tokens (ids, names, creation times).
    List,
    /// Revoke a Bearer token by id or unique name.
    Revoke {
        /// Token id (`tok_...`) or unique name.
        target: String,
    },
}

fn parse_kv(s: &str) -> Result<(String, String), String> {
    let (k, v) = s
        .split_once('=')
        .ok_or_else(|| format!("expected key=value, got '{s}'"))?;
    Ok((k.to_string(), v.to_string()))
}

#[tokio::main]
async fn main() {
    if let Err(e) = real().await {
        eprintln!("error: {e:#}");
        std::process::exit(1);
    }
}

async fn real() -> Result<()> {
    let cli = Cli::parse();
    match cli.command {
        Command::Harnesses => {
            let personal_ids = zori::connectors::personal_harnesses();
            for id in zori::connectors::all_ids() {
                let c = zori::connectors::resolve(&id, None)?;
                let src = if personal_ids.contains_key(&id) {
                    if zori::connectors::builtin_ids().contains(&id.as_str()) {
                        "builtin+personal"
                    } else {
                        "personal"
                    }
                } else {
                    "builtin"
                };
                let found = c
                    .command
                    .first()
                    .map(|cmd| zori::catalog::executable_found(cmd, c.env.get("PATH")))
                    .unwrap_or(false);
                println!(
                    "{:<10} {:<18} model-per-run={}  found={}  cmd={}  prompt={:?}",
                    c.id,
                    src,
                    c.supports_model,
                    if found { "yes" } else { "no" },
                    c.command.join(" "),
                    c.prompt_via
                );
            }
            Ok(())
        }
        Command::Skills { flow } => {
            // With a flow we honour its extra `skills_dirs` too; without one
            // we list what the operator can reach right now (project + global
            // + built-ins), so a skill can be picked before any flow exists.
            let resolver = match flow {
                Some(path) => {
                    let yaml = std::fs::read_to_string(&path)
                        .with_context(|| format!("reading {}", path.display()))?;
                    let mut flow: Flow = serde_yaml::from_str(&yaml)
                        .with_context(|| format!("parsing flow {}", path.display()))?;
                    zori::husky::expand(&mut flow)
                        .map_err(|errors| anyhow::anyhow!(errors.join("; ")))?;
                    zori::skills::Resolver::for_flow(&flow)
                }
                None => zori::skills::Resolver::standard(),
            };
            println!("skill stores searched:");
            for d in resolver.dirs() {
                println!("  {}", d.display());
            }
            println!("  (built-ins compiled into zori)");
            let all = resolver.list();
            if all.is_empty() {
                println!("\n(no skills found — add <name>.md to a store above)");
                return Ok(());
            }
            println!("\n{} skill(s):", all.len());
            for s in &all {
                let src = match &s.source {
                    zori::skills::SkillSource::BuiltIn => "built-in".to_string(),
                    zori::skills::SkillSource::File(p) => p.display().to_string(),
                };
                match &s.description {
                    Some(d) => println!("  {:<18} {d}", s.name),
                    None => println!("  {:<18}", s.name),
                }
                println!("      {src}");
            }
            Ok(())
        }
        Command::Catalog { flow } => {
            // Personal harnesses participate even without --flow; a flow's own
            // block wins per id on top of them.
            let mut overrides = zori::connectors::personal_harnesses();
            if let Some(path) = flow {
                let yaml = std::fs::read_to_string(&path)
                    .with_context(|| format!("reading {}", path.display()))?;
                let mut flow: Flow = serde_yaml::from_str(&yaml)?;
                zori::husky::expand(&mut flow)
                    .map_err(|errors| anyhow::anyhow!(errors.join("; ")))?;
                overrides.extend(flow.harnesses);
            }
            let catalog = zori::catalog::discover(&overrides).await;
            println!("{}", serde_json::to_string_pretty(&catalog)?);
            Ok(())
        }
        Command::Models { harness } => {
            let ids: Vec<String> = match harness {
                Some(h) => vec![h],
                // Everything resolvable here that takes a per-run model.
                None => {
                    let mut v = Vec::new();
                    for id in zori::connectors::all_ids() {
                        if let Ok(c) = zori::connectors::resolve(&id, None) {
                            if c.supports_model {
                                v.push(c.id);
                            }
                        }
                    }
                    v
                }
            };
            let mut failed = false;
            for id in ids {
                // resolve fails loudly for an unknown id — the user's typo
                // should say so, not silently print nothing.
                let conn = zori::connectors::resolve(&id, None)?;
                // A personal harness lists models through its models_cmd.
                let personal = zori::connectors::personal_harnesses().get(&id).cloned();
                match zori::models::list_models(&conn, personal.as_ref()).await {
                    Ok(list) => {
                        println!("{} ({}):", list.harness, list.source);
                        if let Some(d) = &list.default {
                            println!("  default: {d}");
                        }
                        for m in &list.models {
                            println!("  {m}");
                        }
                        if list.models.is_empty() {
                            println!("  (none reported)");
                        }
                    }
                    Err(e) => {
                        failed = true;
                        println!("{id}: error: {e:#}");
                    }
                }
            }
            if failed {
                std::process::exit(1);
            }
            Ok(())
        }
        Command::Run {
            flow: path,
            inputs,
            dry_run,
        } => {
            let text = std::fs::read_to_string(&path)
                .with_context(|| format!("reading flow {}", path.display()))?;
            let mut flow: Flow = serde_yaml::from_str(&text)
                .with_context(|| format!("parsing flow {}", path.display()))?;

            zori::husky::expand(&mut flow).map_err(|errors| anyhow::anyhow!(errors.join("; ")))?;
            zori::ui::validate_harness_presence(&flow)?;
            if flow
                .orchestration
                .as_ref()
                .is_some_and(|o| o.mode != zori::config::OrchestrationMode::Manual)
            {
                eprintln!(
                    "warning: dynamic orchestration requires the control plane (`zori ui`); `zori run` will execute only the static graph"
                );
            }
            let plan = runner::plan(&flow)?;
            let interactive = io::stdin().is_terminal();
            if dry_run {
                return runner::dry_run(&flow, &plan, &inputs, !interactive);
            }

            run_in_terminal(
                flow,
                plan,
                path.clone(),
                &inputs,
                interactive,
                // `zori run` has no --flows-root flag; the console default
                // `zori-flows/` is the same directory a saved template lives in.
                Some(zori::state::RunOrigin::template(
                    &PathBuf::from("zori-flows"),
                    &path,
                )),
            )
            .await
        }
        Command::Derby {
            runs,
            harness,
            model,
            check,
            in_text,
            label,
            name,
            check_repeats,
        } => {
            cmd_derby(
                runs,
                harness,
                model,
                check,
                in_text,
                label,
                name,
                check_repeats,
            )
            .await
        }
        Command::Update { check, force } => zori::update::run(check, force),
        Command::Auth { action } => run_auth(action),
        Command::Ui {
            flow,
            inputs,
            bind,
            public_urls,
            trust_proxy,
            no_auth,
            allow_insecure_http,
            runs_root,
            flows_root,
        } => {
            let addr: SocketAddr = bind.parse().with_context(|| {
                format!("invalid --bind '{bind}' (want ADDR:PORT, e.g. 127.0.0.1:8787)")
            })?;
            let mut raw_public = public_urls;
            if let Ok(env_urls) = std::env::var("ZORI_PUBLIC_URL") {
                for entry in env_urls.split(',') {
                    let trimmed = entry.trim();
                    if !trimmed.is_empty() {
                        raw_public.push(trimmed.to_string());
                    }
                }
            }
            let parsed_public = raw_public
                .iter()
                .map(|raw| zori::auth::PublicUrl::parse(raw))
                .collect::<Result<Vec<_>>>()?;
            let env_trust_proxy = std::env::var("ZORI_TRUST_PROXY").ok().is_some_and(|v| {
                matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes")
            });
            let env_allow_insecure_http = std::env::var("ZORI_ALLOW_INSECURE_HTTP")
                .ok()
                .is_some_and(|v| {
                    matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes")
                });
            zori::ui::start(zori::ui::UiOptions {
                bind: addr,
                runs_root,
                flows_root,
                initial_flow: flow,
                initial_inputs: inputs,
                public_urls: parsed_public,
                trust_proxy: trust_proxy || env_trust_proxy,
                no_auth,
                allow_insecure_http: allow_insecure_http || env_allow_insecure_http,
            })
            .await
        }
        Command::Runs { conn, action } => {
            let opts: RuntimeOpts = conn.into();
            match action.unwrap_or(RunsCommand::List) {
                RunsCommand::List => cli_runtime::cmd_runs_list(&opts),
                RunsCommand::Show { run_id } => cli_runtime::cmd_runs_show(&opts, &run_id),
                RunsCommand::Watch { run_id, timeout } => {
                    let code = cli_runtime::cmd_runs_watch(&opts, &run_id, timeout)?;
                    if code != 0 {
                        std::process::exit(code);
                    }
                    Ok(())
                }
                RunsCommand::Stop { run_id } => cli_runtime::cmd_runs_stop(&opts, &run_id),
                RunsCommand::Actions { run_id } => cli_runtime::cmd_runs_actions(&opts, &run_id),
                RunsCommand::Approve {
                    run_id,
                    action_id,
                    resolution,
                    candidate,
                    note,
                } => cli_runtime::cmd_runs_action_decision(
                    &opts,
                    &run_id,
                    &action_id,
                    true,
                    resolution.as_deref(),
                    note.as_deref(),
                    None,
                    candidate.as_deref(),
                ),
                RunsCommand::Reject {
                    run_id,
                    action_id,
                    reason,
                } => cli_runtime::cmd_runs_action_decision(
                    &opts,
                    &run_id,
                    &action_id,
                    false,
                    None,
                    None,
                    reason.as_deref(),
                    None,
                ),
            }
        }
        Command::Wait {
            conn,
            run_id,
            node,
            timeout,
        } => {
            let opts: RuntimeOpts = conn.into();
            let code = cli_runtime::cmd_wait(&opts, &run_id, node.as_deref(), timeout)?;
            if code != 0 {
                std::process::exit(code);
            }
            Ok(())
        }
        Command::Node { conn, action } => {
            let opts: RuntimeOpts = conn.into();
            match action {
                NodeCommand::List { run_id } => cli_runtime::cmd_node_list(&opts, &run_id),
                NodeCommand::Inspect { run_id, node } => {
                    cli_runtime::cmd_node_inspect(&opts, &run_id, &node)
                }
                NodeCommand::Output { run_id, node } => {
                    cli_runtime::cmd_node_output(&opts, &run_id, &node)
                }
                NodeCommand::Logs {
                    run_id,
                    node,
                    stderr,
                } => cli_runtime::cmd_node_logs(&opts, &run_id, &node, stderr),
                NodeCommand::Stop { run_id, node } => {
                    cli_runtime::cmd_node_stop(&opts, &run_id, &node)
                }
                NodeCommand::Steer {
                    run_id,
                    node,
                    message,
                } => cli_runtime::cmd_node_steer(&opts, &run_id, &node, &message),
                NodeCommand::Rerun { run_id, node } => {
                    cli_runtime::cmd_node_rerun(&opts, &run_id, &node)
                }
                NodeCommand::Unblock {
                    run_id,
                    node,
                    without,
                } => cli_runtime::cmd_node_unblock(&opts, &run_id, &node, &without),
                NodeCommand::Answer {
                    run_id,
                    node,
                    text,
                    question_id,
                } => cli_runtime::cmd_node_answer(&opts, &run_id, &node, &text, question_id),
                NodeCommand::Add {
                    run_id,
                    id,
                    husky,
                    harness,
                    model,
                    after,
                    skills,
                    prompt,
                    out,
                } => cli_runtime::cmd_node_add(
                    &opts,
                    NodeAddArgs {
                        run_id,
                        id,
                        husky,
                        harness,
                        model,
                        after,
                        skills,
                        prompt,
                        out,
                    },
                ),
            }
        }
        Command::Spawn {
            conn,
            run_id,
            file,
            id,
            husky,
            harness,
            model,
            task,
            task_file,
            out,
            after,
            independent,
            reviews,
            skills,
            permission_mode,
            reason,
        } => {
            let opts: RuntimeOpts = conn.into();
            cli_runtime::cmd_spawn(
                &opts,
                cli_runtime::SpawnArgs {
                    run_id,
                    file,
                    id,
                    husky,
                    harness,
                    model,
                    task,
                    task_file,
                    out,
                    after,
                    independent,
                    reviews,
                    skills,
                    permission_mode: permission_mode.map(|m| m.as_str().to_string()),
                    reason,
                },
            )
        }
        Command::Verdict { conn, action } => {
            let opts: RuntimeOpts = conn.into();
            let (kind, args) = match action {
                VerdictCommand::Approve { args } => ("approved", args),
                VerdictCommand::RequestChanges { args } => ("changes_requested", args),
                VerdictCommand::Blocked { args } => ("blocked", args),
            };
            cli_runtime::cmd_verdict(&opts, kind, args.into())
        }
        Command::Feedback {
            conn,
            target,
            message,
            verdict,
            severity,
            file,
            line,
            findings,
            findings_json,
            run_id,
        } => {
            let opts: RuntimeOpts = conn.into();
            cli_runtime::cmd_feedback(
                &opts,
                &target,
                &message,
                &verdict,
                &severity,
                file.as_deref(),
                line,
                cli_runtime::VerdictArgs {
                    run_id,
                    target: None,
                    summary: None,
                    findings,
                    findings_json,
                    next_task: None,
                },
            )
        }
        Command::Whoami {
            conn,
            run_id,
            node_id,
        } => {
            let opts: RuntimeOpts = conn.into();
            cli_runtime::cmd_whoami(&opts, run_id.as_deref(), node_id.as_deref())
        }
        Command::Team {
            conn,
            run_id,
            node_id,
        } => {
            let opts: RuntimeOpts = conn.into();
            cli_runtime::cmd_team(&opts, run_id.as_deref(), node_id.as_deref())
        }
        Command::Fleet { conn } => {
            let opts: RuntimeOpts = conn.into();
            cli_runtime::cmd_fleet(&opts)
        }
        Command::Context {
            conn,
            run_id,
            node_id,
        } => {
            let opts: RuntimeOpts = conn.into();
            cli_runtime::cmd_context(&opts, run_id.as_deref(), node_id.as_deref())
        }
        Command::Output { conn, node, run_id } => {
            let opts: RuntimeOpts = conn.into();
            cli_runtime::cmd_agent_output(&opts, &node, run_id.as_deref())
        }
        Command::Message {
            conn,
            to,
            text,
            run_id,
        } => {
            let opts: RuntimeOpts = conn.into();
            cli_runtime::cmd_message(&opts, &to, &text, run_id.as_deref())
        }
        Command::Gc {
            runs_root,
            json,
            apply,
            yes,
            min_age_secs,
            kinds,
            run_ids,
        } => {
            let runs_root = runs_root.unwrap_or_else(zori::artifacts::runs_root);
            let kinds = if kinds.is_empty() {
                zori::gc::GcKind::all()
            } else {
                kinds.into_iter().collect()
            };
            let options = zori::gc::GcOptions {
                runs_root,
                min_age_secs,
                kinds,
                run_ids,
                now: None,
            };
            let mut report = zori::gc::collect(&options)?;
            if apply && !yes && report.totals.candidates > 0 {
                if !io::stdin().is_terminal() {
                    anyhow::bail!(
                        "--apply requires --yes when stdin is not interactive; re-run the dry-run, inspect it, then pass --yes"
                    );
                }
                eprint!(
                    "About to permanently delete {} object(s), estimated {}. Type 'delete' to continue: ",
                    report.totals.candidates,
                    zori::gc::format_bytes(report.totals.candidate_bytes)
                );
                io::stderr().flush().ok();
                let mut answer = String::new();
                io::stdin().read_line(&mut answer)?;
                if answer.trim() != "delete" {
                    anyhow::bail!("apply confirmation refused; nothing was deleted");
                }
            }
            if apply {
                zori::gc::apply(&mut report);
            }
            if json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                zori::gc::print_human(&report);
            }
            if apply && report.totals.failed > 0 {
                std::process::exit(1);
            }
            Ok(())
        }
        Command::Crew { conn, action } => {
            let opts: RuntimeOpts = conn.into();
            match action {
                CrewCommand::Say {
                    to,
                    ask,
                    handoff,
                    reply,
                    result,
                    artifacts,
                    run_id,
                    text,
                } => {
                    let kind = if ask {
                        "ask"
                    } else if handoff {
                        "handoff"
                    } else if reply {
                        "reply"
                    } else if result {
                        "result"
                    } else {
                        anyhow::bail!("specify one of --ask, --handoff, --reply, or --result");
                    };
                    cli_runtime::cmd_crew_say(&opts, to, kind, artifacts, &text, run_id.as_deref())
                }
                CrewCommand::Publish {
                    file,
                    name,
                    kind,
                    description,
                    run_id,
                } => cli_runtime::cmd_crew_publish(
                    &opts,
                    &file,
                    name.as_deref(),
                    kind.as_deref(),
                    description.as_deref(),
                    run_id.as_deref(),
                ),
                CrewCommand::Members { run_id } => {
                    cli_runtime::cmd_crew_members(&opts, run_id.as_deref())
                }
                CrewCommand::History {
                    limit,
                    member,
                    chain,
                    after_seq,
                    run_id,
                } => cli_runtime::cmd_crew_history(
                    &opts,
                    limit,
                    member.as_deref(),
                    chain.as_deref(),
                    after_seq,
                    run_id.as_deref(),
                ),
                CrewCommand::Artifacts {
                    member,
                    invocation,
                    chain,
                    run_id,
                } => cli_runtime::cmd_crew_artifacts(
                    &opts,
                    member.as_deref(),
                    invocation.as_deref(),
                    chain.as_deref(),
                    run_id.as_deref(),
                ),
                CrewCommand::Artifact {
                    artifact_id,
                    out,
                    run_id,
                } => cli_runtime::cmd_crew_artifact(
                    &opts,
                    &artifact_id,
                    out.as_deref(),
                    run_id.as_deref(),
                ),
                CrewCommand::Send {
                    to,
                    reply_to,
                    new_session,
                    run_id,
                    text,
                } => cli_runtime::cmd_crew_send(
                    &opts,
                    to,
                    reply_to.as_deref(),
                    new_session,
                    &text,
                    run_id.as_deref(),
                ),
                CrewCommand::Pause { run_id } => {
                    cli_runtime::cmd_crew_pause(&opts, true, run_id.as_deref())
                }
                CrewCommand::Resume { run_id } => {
                    cli_runtime::cmd_crew_pause(&opts, false, run_id.as_deref())
                }
                CrewCommand::Land {
                    mode,
                    squash,
                    merge,
                    message,
                    run_id,
                } => {
                    let mode = mode.or(if squash {
                        Some("squash".to_string())
                    } else if merge {
                        Some("merge".to_string())
                    } else {
                        None
                    });
                    cli_runtime::cmd_crew_land(
                        &opts,
                        mode.as_deref(),
                        message.as_deref(),
                        run_id.as_deref(),
                    )
                }
                CrewCommand::Stop {
                    invocation,
                    chain,
                    run_id,
                } => cli_runtime::cmd_crew_stop(
                    &opts,
                    invocation.as_deref(),
                    chain.as_deref(),
                    run_id.as_deref(),
                ),
            }
        }
        Command::Messages {
            conn,
            unread,
            all,
            mark_read,
            run_id,
            node_id,
        } => {
            let opts: RuntimeOpts = conn.into();
            cli_runtime::cmd_messages(
                &opts,
                unread,
                all,
                mark_read,
                run_id.as_deref(),
                node_id.as_deref(),
            )
        }
    }
}

/// Default judge brief for `zori derby` when `--in` is omitted. The `in`
/// field doubles as the rubric-override carrier, so it must be non-empty
/// (a run-derby judge has no `depends_on` to source a prompt from).
const RUN_DERBY_DEFAULT_IN: &str =
    "You are blind-judging several whole runs of the same kind of work. \
Score every arm on the effective rubric and anchor each score to the evidence aliases shown.";

/// `zori derby --runs …`: validate the compared runs, synthesize a
/// single-judge flow (`view: derby` via `husky: derby`) and boot it as an
/// ordinary pipeline run — the judge run's arms are the external run ids.
#[allow(clippy::too_many_arguments)]
async fn cmd_derby(
    runs: Vec<String>,
    harness: Option<String>,
    model: Option<String>,
    check: Option<String>,
    in_text: Option<String>,
    label: Vec<String>,
    name: Option<String>,
    check_repeats: Option<u32>,
) -> Result<()> {
    let runs_root = zori::artifacts::runs_root();
    // Normalize first: validation, condition keys and the synthesized flow
    // must all see the same trimmed `run_id[=cond]` entries.
    let runs: Vec<String> = runs.iter().map(|r| r.trim().to_string()).collect();
    anyhow::ensure!(
        (2..=8).contains(&runs.len()),
        "--runs must list 2–8 run ids (got {})",
        runs.len()
    );
    if check.is_none() && check_repeats.is_some() {
        eprintln!("warning: --check-repeats has no effect without --check");
    }
    let mut seen = std::collections::BTreeSet::new();
    let mut flow_names = std::collections::BTreeSet::new();
    for entry in &runs {
        let run_id = entry
            .split_once('=')
            .map(|(id, _)| id)
            .unwrap_or(entry)
            .trim();
        anyhow::ensure!(
            !run_id.is_empty()
                && !run_id.contains('/')
                && run_id != "."
                && run_id != ".."
                && run_id.chars().count() <= 200,
            "invalid run id '{run_id}' in --runs"
        );
        anyhow::ensure!(
            seen.insert(run_id.to_string()),
            "duplicate run id '{run_id}' in --runs"
        );
        let manifest_path = runs_root.join(run_id).join("manifest.json");
        let text = std::fs::read_to_string(&manifest_path).with_context(|| {
            format!(
                "run '{run_id}' not found under {} (no readable manifest.json)",
                runs_root.display()
            )
        })?;
        let manifest: zori::artifacts::Manifest = serde_json::from_str(&text)
            .with_context(|| format!("parsing manifest for run '{run_id}'"))?;
        anyhow::ensure!(
            manifest.kind.is_pipeline(),
            "run '{run_id}' is a {} run — run derby compares pipeline runs only",
            manifest.kind.as_str()
        );
        flow_names.insert(manifest.flow_name.clone());
    }
    let different_flows = flow_names.len() > 1;
    if different_flows {
        eprintln!(
            "warning: compared runs come from different flows ({}); the judge scores each arm against the same brief",
            flow_names.iter().cloned().collect::<Vec<_>>().join(", ")
        );
    }
    // K2: the warning must also reach the judge — bake it into `in:` so it
    // lands in the dossier/prompt, not only on the operator's stderr.
    let mut judge_in = in_text
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty())
        .unwrap_or_else(|| RUN_DERBY_DEFAULT_IN.to_string());
    if different_flows {
        judge_in.push_str(&format!(
            "\n\nNote: compared runs come from different flows: {}. Score every arm against the same brief.",
            flow_names.iter().cloned().collect::<Vec<_>>().join(", ")
        ));
    }
    let mut run_conditions = std::collections::BTreeMap::new();
    for entry in &label {
        let (id, condition) = entry
            .split_once('=')
            .with_context(|| format!("--label '{entry}' must be run_id=condition"))?;
        run_conditions.insert(id.trim().to_string(), condition.trim().to_string());
    }
    let mut task = serde_json::json!({
        "id": "judge",
        "husky": "derby",
        // Explicit view: a personal husky named `derby` cannot strip the
        // judge's view during expansion (`task.view` wins over the husky's).
        "view": "derby",
        "in": judge_in,
        "runs": runs,
    });
    if let Some(harness) = harness {
        task["harness"] = serde_json::json!(harness);
    }
    if let Some(model) = model {
        task["model"] = serde_json::json!(model);
    }
    if let Some(check) = check {
        task["check"] = serde_json::json!(check);
    }
    if let Some(repeats) = check_repeats {
        task["check_repeats"] = serde_json::json!(repeats);
    }
    if !run_conditions.is_empty() {
        task["run_conditions"] = serde_json::to_value(&run_conditions)?;
    }
    let flow_name = match name.as_deref().map(str::trim).filter(|n| !n.is_empty()) {
        Some(n) => format!("run-derby:{n}"),
        None => "run-derby".to_string(),
    };
    let yaml = serde_yaml::to_string(&serde_json::json!({
        "name": flow_name,
        "tasks": [task],
    }))?;
    let mut flow: Flow =
        serde_yaml::from_str(&yaml).context("building the run-derby judge flow")?;
    zori::husky::expand(&mut flow).map_err(|errors| anyhow::anyhow!(errors.join("; ")))?;
    zori::ui::validate_harness_presence(&flow)?;
    let plan = runner::plan(&flow)?;
    let interactive = io::stdin().is_terminal();
    // Judge provenance: the compared run ids (without any `=cond` suffix) and
    // the operator-facing --name, so the console can file this under Research.
    let judge_runs: Vec<String> = runs
        .iter()
        .map(|entry| {
            entry
                .split_once('=')
                .map(|(id, _)| id)
                .unwrap_or(entry)
                .trim()
                .to_string()
        })
        .collect();
    let judge_name = name
        .as_deref()
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .map(str::to_string);
    run_in_terminal(
        flow,
        plan,
        PathBuf::from("<run-derby>"),
        &[],
        interactive,
        Some(zori::state::RunOrigin::Judge {
            runs: judge_runs,
            name: judge_name,
        }),
    )
    .await
}

async fn run_in_terminal(
    flow: Flow,
    plan: zori::dag::ExecutionPlan,
    path: PathBuf,
    inputs: &[(String, String)],
    interactive: bool,
    origin: Option<zori::state::RunOrigin>,
) -> Result<()> {
    let wanted = zori::artifacts::new_run_id(&flow.name);
    let (out_dir, run_id) =
        zori::artifacts::reserve_run_dir(&zori::artifacts::runs_root(), &wanted)
            .with_context(|| format!("reserving run dir for '{wanted}'"))?;
    // Hold the same cross-process ownership lock used by the console. GC uses
    // it as authoritative active-run evidence; without it a long-running
    // terminal `zori run` would be indistinguishable from an old crashed one.
    let _run_ownership = zori::artifacts::lock_run_directory(&out_dir)
        .with_context(|| format!("taking ownership of run dir {}", out_dir.display()))?;
    let tasks = flow
        .tasks
        .iter()
        .map(|t| {
            (
                t.id.clone(),
                t.harness.clone(),
                t.model.clone(),
                t.optional,
                t.depends_on.clone(),
            )
        })
        .collect::<Vec<_>>();
    // Keep the effective spec with the run even when no husky expansion is
    // involved: after the headless process exits, runtime CLI disk fallback
    // can no longer rely on the original flow file still existing at the same
    // path.
    let snapshot = out_dir.join("flow.yml");
    std::fs::write(&snapshot, zori::husky::snapshot_yaml(&flow)?)
        .with_context(|| format!("saving {}", snapshot.display()))?;
    let mut state = RunState::new(
        run_id.clone(),
        flow.name.clone(),
        path,
        Some(out_dir.clone()),
        plan.levels.clone(),
        &tasks,
    );
    for t in &flow.tasks {
        if let Some(n) = state.nodes.get_mut(&t.id) {
            n.permission_mode = t.permission_mode.or(flow.permission_mode);
            n.apply_task_relations(t);
        }
    }
    state.orchestration = flow.orchestration.clone();
    state.origin = origin;
    state.recompute_status();
    let emitter = Emitter::new(state).with_event_handler(|event| match event {
        RunEvent::Notice(..) => eprintln!("{event}"),
        _ => println!("{event}"),
    });
    let tracked = runner::TrackedRun::new(
        flow,
        plan,
        inputs,
        out_dir.clone(),
        out_dir.join("sessions"),
    )
    .with_context(|| format!("initialising run '{run_id}'"))?
    .with_unattended(!interactive)
    .with_external_shutdown();

    let signal = runner::shutdown_signal()?;
    let run = async {
        let drive = tracked.run_all(&emitter);
        tokio::pin!(drive);
        if interactive {
            tokio::select! {
                () = &mut drive => return,
                result = answer_questions(&tracked, &emitter) => {
                    if let Err(e) = result {
                        eprintln!("operator input: {e:#}");
                    }
                    tracked.close_operator_input();
                }
            }
        }
        drive.await;
    };
    tokio::pin!(run);
    tokio::select! {
        () = &mut run => {}
        code = signal => {
            tracked.shutdown();
            run.await;
            std::process::exit(code);
        }
    }

    let state = emitter.persistence_snapshot();
    let (mut done, mut failed, mut skipped, mut degraded) = (0, 0, 0, 0);
    for node in state.nodes.values() {
        match node.status {
            TaskStatus::Done => done += 1,
            TaskStatus::Failed if node.optional => degraded += 1,
            TaskStatus::Failed => failed += 1,
            TaskStatus::Skipped => skipped += 1,
            _ => {}
        }
    }
    let degraded_note = if degraded > 0 {
        format!(", {degraded} degraded (best-effort)")
    } else {
        String::new()
    };
    println!(
        "\nflow '{}': {done} done, {failed} failed, {skipped} skipped{degraded_note} → {}",
        state.flow_name,
        out_dir.display(),
    );
    match state.status {
        RunStatus::Completed => Ok(()),
        RunStatus::Failed => std::process::exit(1),
        _ => anyhow::bail!("flow '{}' did not complete", state.flow_name),
    }
}

async fn answer_questions(tracked: &runner::TrackedRun, emitter: &Emitter) -> Result<()> {
    let mut updates = emitter.subscribe();
    let requests = start_terminal_reader()?;
    loop {
        let snapshot = emitter.persistence_snapshot();
        let Some((id, question)) = snapshot.nodes.iter().find_map(|(id, node)| {
            node.status
                .accepts_answers()
                .then(|| {
                    node.questions
                        .iter()
                        .find(|q| !q.closed && q.answer.is_none())
                })
                .flatten()
                .map(|question| (id, question))
        }) else {
            let _ = updates.recv().await;
            continue;
        };

        {
            let mut stderr = io::stderr().lock();
            writeln!(stderr, "  [{id}] ASK: {}", question.text)?;
            if !question.options.is_empty() {
                writeln!(stderr, "  Options: {}", question.options.join(" / "))?;
            }
            write!(stderr, "  Answer: ")?;
            stderr.flush()?;
        }
        let (reply, mut answer) = tokio::sync::oneshot::channel();
        requests
            .send(reply)
            .ok()
            .context("terminal reader stopped")?;
        loop {
            tokio::select! {
                value = &mut answer => {
                    let line = value.context("terminal reader stopped")??;
                    if line.is_empty() {
                        return Ok(());
                    }
                    let text = line.trim();
                    if !text.is_empty() {
                        if let Err(e) = tracked.answer_question(emitter, id, Some(question.id), text, None) {
                            eprintln!("  [{id}] {e}");
                        }
                    }
                    break;
                }
                _ = updates.recv() => {
                    let current = emitter.persistence_snapshot();
                    let node = &current.nodes[id];
                    let still_open = node.status.accepts_answers()
                        && node.questions.iter().any(|q| q.id == question.id && !q.closed && q.answer.is_none());
                    if !still_open {
                        eprintln!();
                        break;
                    }
                }
            }
        }
    }
}

type AnswerRequest = tokio::sync::oneshot::Sender<io::Result<String>>;

fn start_terminal_reader() -> io::Result<std::sync::mpsc::Sender<AnswerRequest>> {
    #[cfg(unix)]
    let mut input = {
        use std::os::fd::AsFd;
        let stdin = io::stdin().as_fd().try_clone_to_owned()?;
        io::BufReader::new(std::fs::File::from(stdin))
    };
    let (tx, requests) = std::sync::mpsc::channel::<AnswerRequest>();
    // Detached from Tokio: a run can finish while the terminal still has
    // an outstanding read. Dropping the reply receiver cancels that request.
    std::thread::Builder::new()
        .name("zori-terminal-input".into())
        .spawn(move || {
            for reply in requests {
                #[cfg(unix)]
                let result = read_terminal_line(&mut input, &reply);
                #[cfg(not(unix))]
                let result = {
                    let mut line = String::new();
                    io::stdin().read_line(&mut line).map(|_| line)
                };
                let _ = reply.send(result);
            }
        })?;
    Ok(tx)
}

#[cfg(unix)]
fn read_terminal_line(
    input: &mut io::BufReader<std::fs::File>,
    reply: &AnswerRequest,
) -> io::Result<String> {
    use std::io::BufRead;
    use std::os::fd::AsRawFd;

    // Poll before reading so a question that times out releases stdin for
    // the next question even if the operator never presses Enter.
    let mut fd = libc::pollfd {
        fd: input.get_ref().as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    while input.buffer().is_empty() && !reply.is_closed() {
        match unsafe { libc::poll(&mut fd, 1, 100) } {
            0 => continue,
            n if n > 0 => break,
            _ => {
                let err = io::Error::last_os_error();
                if err.kind() != io::ErrorKind::Interrupted {
                    return Err(err);
                }
            }
        }
    }
    let mut line = String::new();
    if !reply.is_closed() {
        input.read_line(&mut line)?;
    }
    Ok(line)
}

fn run_auth(action: AuthCommand) -> Result<()> {
    let path = zori::auth::store_path();
    match action {
        AuthCommand::SetPassword { password_stdin } => {
            let password = if password_stdin {
                let mut line = String::new();
                io::stdin().read_line(&mut line)?;
                line.trim_end_matches(['\r', '\n']).to_string()
            } else {
                if !io::stdin().is_terminal() {
                    anyhow::bail!(
                        "stdin is not a terminal; pass --password-stdin to set the password non-interactively"
                    );
                }
                let first = read_secret_line(&format!(
                    "New console password (min {} chars): ",
                    zori::auth::MIN_PASSWORD_LEN
                ))?;
                let second = read_secret_line("Confirm password: ")?;
                if first != second {
                    anyhow::bail!("passwords do not match");
                }
                first
            };
            zori::auth::set_password(&path, &password)?;
            println!("saved console password to {}", path.display());
            println!("all existing browser sessions were revoked; restart `zori ui` if it is already running.");
            Ok(())
        }
        AuthCommand::Status => {
            let file = zori::auth::load_store(&path)?;
            let env = zori::auth::AuthEnv::from_process();
            let file_pw = file
                .as_ref()
                .and_then(|s| s.password_hash.as_ref())
                .is_some();
            let env_pw = env.password_hash.is_some() || env.password.is_some();
            let file_tokens = file.as_ref().map(|s| s.tokens.len()).unwrap_or(0);
            let env_tokens = usize::from(env.token.is_some());
            let active = file_pw || env_pw || file_tokens > 0 || env_tokens > 0;

            println!("auth:     {}", if active { "enabled" } else { "disabled" });
            println!(
                "store:    {} ({})",
                path.display(),
                if file.is_some() {
                    "present"
                } else {
                    "not found"
                }
            );
            let pw_desc = match (env_pw, file_pw) {
                (true, _) => "configured (env override)",
                (false, true) => "configured (file)",
                (false, false) => "not set",
            };
            println!("password: {pw_desc}");
            println!(
                "tokens:   {} total ({file_tokens} in file, {env_tokens} via ZORI_AUTH_TOKEN)",
                file_tokens + env_tokens
            );
            Ok(())
        }
        AuthCommand::Revoke => {
            if zori::auth::revoke_sessions(&path)? {
                println!("rotated session signing key in {}", path.display());
                println!("all existing browser sessions are invalidated once `zori ui` restarts.");
            } else {
                println!(
                    "no auth file found at {} — nothing to revoke.",
                    path.display()
                );
            }
            Ok(())
        }
        AuthCommand::Disable => {
            if zori::auth::disable_auth(&path)? {
                println!("removed {}", path.display());
            } else {
                println!(
                    "no auth file found at {} — already disabled.",
                    path.display()
                );
            }
            let env = zori::auth::AuthEnv::from_process();
            if env.password_hash.is_some() || env.password.is_some() || env.token.is_some() {
                eprintln!(
                    "note: ZORI_AUTH_* environment variables are still set in this shell and will keep auth active."
                );
            }
            Ok(())
        }
        AuthCommand::Token { action } => match action {
            AuthTokenCommand::Create { name } => {
                let (raw, rec) = zori::auth::add_token(&path, &name)?;
                println!("created token '{}' ({})", rec.name, rec.id);
                println!("secret (shown once — store it now):\n  {raw}");
                println!(
                    "\nuse with:\n  curl -H \"Authorization: Bearer {raw}\" http://127.0.0.1:8787/api/runs"
                );
                println!("restart `zori ui` if it is already running.");
                Ok(())
            }
            AuthTokenCommand::List => {
                let Some(store) = zori::auth::load_store(&path)? else {
                    println!("no tokens configured ({} not found).", path.display());
                    return Ok(());
                };
                if store.tokens.is_empty() {
                    println!("no API tokens in {}.", path.display());
                    return Ok(());
                }
                for tok in &store.tokens {
                    println!(
                        "  {:<14} {:<24} created={}",
                        tok.id, tok.name, tok.created_at
                    );
                }
                Ok(())
            }
            AuthTokenCommand::Revoke { target } => {
                if let Some(removed) = zori::auth::revoke_token(&path, &target)? {
                    println!("revoked token '{}' ({})", removed.name, removed.id);
                    println!("restart `zori ui` if it is already running.");
                } else {
                    anyhow::bail!("no token matching '{target}' found in {}", path.display());
                }
                Ok(())
            }
        },
    }
}

#[cfg(unix)]
fn read_secret_line(prompt: &str) -> Result<String> {
    use std::os::fd::AsRawFd;
    let stdin = io::stdin();
    let fd = stdin.as_raw_fd();
    let mut orig: libc::termios = unsafe { std::mem::zeroed() };
    if unsafe { libc::tcgetattr(fd, &mut orig) } != 0 {
        anyhow::bail!(
            "could not read terminal attributes (pass --password-stdin for non-interactive use)"
        );
    }
    struct Restore(i32, libc::termios);
    impl Drop for Restore {
        fn drop(&mut self) {
            unsafe {
                libc::tcsetattr(self.0, libc::TCSANOW, &self.1);
            }
        }
    }
    let mut no_echo = orig;
    no_echo.c_lflag &= !libc::ECHO;
    if unsafe { libc::tcsetattr(fd, libc::TCSANOW, &no_echo) } != 0 {
        anyhow::bail!("could not disable terminal echo");
    }
    let _restore = Restore(fd, orig);

    {
        let mut stderr = io::stderr().lock();
        write!(stderr, "{prompt}")?;
        stderr.flush()?;
    }
    let mut line = String::new();
    let n = stdin.read_line(&mut line)?;
    eprintln!();
    if n == 0 {
        anyhow::bail!("aborted (EOF)");
    }
    Ok(line.trim_end_matches(['\r', '\n']).to_string())
}

#[cfg(not(unix))]
fn read_secret_line(prompt: &str) -> Result<String> {
    {
        let mut stderr = io::stderr().lock();
        write!(stderr, "{prompt}")?;
        stderr.flush()?;
    }
    let mut line = String::new();
    let n = io::stdin().read_line(&mut line)?;
    if n == 0 {
        anyhow::bail!("aborted (EOF)");
    }
    Ok(line.trim_end_matches(['\r', '\n']).to_string())
}
