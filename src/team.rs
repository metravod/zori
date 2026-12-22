//! Runtime situational awareness for agents running inside a Zori DAG.
//!
//! Splits static teamwork guidance (`skills/zori-team.md`, attached as a skill)
//! from live runtime context (`TeamContext`, assembled on demand from the
//! current [`RunState`] and [`Flow`]). The same builder powers both prompt
//! injection at task start and the `zori context` / `zori team` / `zori whoami`
//! CLI commands.

use std::collections::{BTreeMap, HashMap, HashSet};

use serde::{Deserialize, Serialize};

use crate::config::{Flow, Task, Workspace};
use crate::state::{AgentMessage, ReviewVerdict, RunState, TaskNode};

/// Structured situational context for one node inside a multi-agent workflow.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TeamContext {
    pub run_id: String,
    pub flow_name: String,
    pub goal: String,
    pub identity: AgentIdentity,
    pub colleagues: Vec<ColleagueInfo>,
    pub responsibilities: Vec<String>,
    pub available_actions: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unread_messages: Vec<AgentMessage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub orchestration: Option<OrchestrationSummary>,
}

/// Resolved orchestration posture and the caller's current position inside it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OrchestrationSummary {
    pub mode: String,
    pub max_nodes: usize,
    pub live_nodes: usize,
    pub max_depth: u32,
    pub current_depth: u32,
    pub max_review_rounds: u32,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allowed_huskies: Vec<String>,
    /// Whether a live `zori ui` control plane is attached to this run.
    /// Headless `zori run` executions have no control plane and therefore
    /// cannot accept `zori spawn` or `zori verdict`.
    #[serde(default = "default_true", skip_serializing_if = "is_true")]
    pub live_control: bool,
}

fn default_true() -> bool {
    true
}

fn is_true(v: &bool) -> bool {
    *v
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentIdentity {
    pub node: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    pub harness: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    pub workspace: String,
    pub status: String,
    pub depends_on: Vec<String>,
    #[serde(default, skip_serializing_if = "crate::config::is_zero_u32")]
    pub depth: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spawned_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reviews: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub continues: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub iteration: Option<u32>,
    #[serde(default, skip_serializing_if = "crate::config::is_zero_u32")]
    pub review_round: u32,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skills: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ColleagueInfo {
    pub node: String,
    pub status: String,
    pub relation: String,
    pub harness: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spawned_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reviews: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub continues: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub iteration: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verdict: Option<ReviewVerdict>,
}

/// Decide whether a task should receive the `# Zori team context` block at
/// launch. Task-level `team_context` overrides flow-level `team_context`; when
/// unset on both, attaching `zori-team` or `zori-subplanner` (or enabling
/// dynamic orchestration) opts the node in.
pub fn should_inject_team_context(flow: &Flow, task: &Task, effective_skills: &[String]) -> bool {
    if let Some(flag) = task.team_context {
        return flag;
    }
    if let Some(flag) = flow.team_context {
        return flag;
    }
    effective_skills
        .iter()
        .any(|s| s == "zori-team" || s == "zori-subplanner")
        || flow
            .orchestration
            .as_ref()
            .is_some_and(|o| o.mode != crate::config::OrchestrationMode::Manual)
}

/// Return a copy of `flow` whose inputs reflect the values effective for this
/// run (boot `--input` overrides merged over YAML defaults). Team context is
/// situational runtime state, so its goal must come from those effective
/// values rather than from the reusable flow spec alone.
pub fn with_runtime_inputs(flow: &Flow, inputs: &HashMap<String, String>) -> Flow {
    let mut flow = flow.clone();
    for (key, value) in inputs {
        flow.inputs.insert(key.clone(), value.clone());
    }
    flow
}

/// Build the live [`TeamContext`] for `node_id` from `state` and `flow`,
/// assuming a live control plane is attached.
pub fn build_team_context(
    state: &RunState,
    flow: &Flow,
    node_id: &str,
    workspace_label: Option<&str>,
) -> Option<TeamContext> {
    build_team_context_with_control(state, flow, node_id, workspace_label, true)
}

/// Build the [`TeamContext`] for `node_id` from `state` and `flow`, gating
/// dynamic orchestration actions (`zori spawn` / `zori verdict`) on whether
/// a live `zori ui` control plane is actually attached (`live_control`).
pub fn build_team_context_with_control(
    state: &RunState,
    flow: &Flow,
    node_id: &str,
    workspace_label: Option<&str>,
    live_control: bool,
) -> Option<TeamContext> {
    let self_node = state.nodes.get(node_id)?;
    let tasks_by_id: BTreeMap<&str, &Task> =
        flow.tasks.iter().map(|t| (t.id.as_str(), t)).collect();
    let self_task = tasks_by_id.get(node_id).copied();

    let goal = derive_goal(flow);
    let workspace = workspace_label
        .map(str::to_string)
        .unwrap_or_else(|| workspace_description(self_task));

    let effective_skills = self_task
        .map(|t| crate::skills::effective(flow, t))
        .unwrap_or_default();

    let identity = AgentIdentity {
        node: node_id.to_string(),
        role: self_task.and_then(|t| t.husky.clone()),
        harness: self_node.harness.clone(),
        model: self_node.model.clone(),
        workspace,
        status: self_node.status.label().to_string(),
        depends_on: self_node.depends_on.clone(),
        depth: self_node.depth,
        spawned_by: self_node.spawned_by.clone(),
        reviews: self_node.reviews.clone(),
        continues: self_node.continues.clone(),
        iteration: self_node.iteration,
        review_round: self_node.review_round,
        skills: effective_skills,
    };

    let ordered_ids = ordered_node_ids(state);
    let upstream_set: HashSet<&str> = self_node.depends_on.iter().map(String::as_str).collect();
    let mut colleagues = Vec::new();
    for id in ordered_ids {
        if id == node_id {
            continue;
        }
        let Some(other_node) = state.nodes.get(&id) else {
            continue;
        };
        let other_task = tasks_by_id.get(id.as_str()).copied();
        let relation = if upstream_set.contains(id.as_str()) {
            "upstream"
        } else if other_node.depends_on.iter().any(|d| d == node_id) {
            "downstream"
        } else {
            "peer"
        };
        colleagues.push(ColleagueInfo {
            node: id,
            status: other_node.status.label().to_string(),
            relation: relation.to_string(),
            harness: other_node.harness.clone(),
            model: other_node.model.clone(),
            role: other_task.and_then(|t| t.husky.clone()),
            summary: other_task.and_then(task_summary),
            spawned_by: other_node.spawned_by.clone(),
            reviews: other_node.reviews.clone(),
            continues: other_node.continues.clone(),
            iteration: other_node.iteration,
            verdict: other_node.review_verdict.clone(),
        });
    }

    let mut responsibilities = Vec::new();
    if let Some(task) = self_task {
        if let Some(out) = task
            .out
            .as_deref()
            .and_then(|s| first_meaningful_line(s, 180))
        {
            responsibilities.push(out);
        } else if let Some(line) = first_meaningful_line(task.in_text(), 180) {
            responsibilities.push(line);
        }
    }
    let downstream_names: Vec<&str> = colleagues
        .iter()
        .filter(|c| c.relation == "downstream")
        .map(|c| c.node.as_str())
        .collect();
    if !downstream_names.is_empty() {
        responsibilities.push(format!(
            "Leave a clear, self-contained handoff for downstream node(s): {}.",
            downstream_names.join(", ")
        ));
    }

    let orch = crate::config::ResolvedOrchestration::from_flow(flow);
    let orchestration =
        (orch.mode != crate::config::OrchestrationMode::Manual).then(|| OrchestrationSummary {
            mode: orch.mode.as_str().to_string(),
            max_nodes: orch.max_nodes,
            live_nodes: state.nodes.len(),
            max_depth: orch.max_depth,
            current_depth: self_node.depth,
            max_review_rounds: orch.max_review_rounds,
            allowed_huskies: orch.allowed_huskies.clone(),
            live_control,
        });

    if live_control {
        if let (Some(target), Some(orch)) = (&self_node.reviews, &orchestration) {
            responsibilities.push(format!(
                "You are the formal reviewer of `{target}` (round {}/{}). Inspect the result and submit exactly one structured verdict before finishing: `zori verdict approve` or `zori verdict request-changes` (or `zori verdict blocked` if the branch cannot proceed).",
                self_node.review_round.max(1),
                orch.max_review_rounds
            ));
        }
    }

    let mut available_actions = vec![
        "zori whoami".to_string(),
        "zori team".to_string(),
        "zori context".to_string(),
        "zori output <node>".to_string(),
        "zori fleet".to_string(),
    ];
    if live_control && !state.is_chat {
        available_actions.push("zori message <node> \"<text>\"".to_string());
        available_actions.push("zori messages".to_string());
    }
    if live_control
        && orch.mode != crate::config::OrchestrationMode::Manual
        && !state.is_chat
        && self_task.and_then(|t| t.view.as_deref()) != Some("derby")
        && self_node.depth < orch.max_depth
        && state.nodes.len() < orch.max_nodes
    {
        let husky = orch
            .allowed_huskies
            .first()
            .cloned()
            .unwrap_or_else(|| "<husky>".to_string());
        available_actions.push(format!(
            "zori spawn --husky {husky} --after self --reviews self --task \"<review task>\""
        ));
        available_actions.push(
            "zori spawn --file \"$ZORI_TASK_WORK/subgraph.yml\" --reason \"<reason>\"".to_string(),
        );
    }
    if live_control
        && orch.mode != crate::config::OrchestrationMode::Manual
        && self_node.reviews.is_some()
    {
        available_actions.push("zori verdict approve --summary \"<why accepted>\"".to_string());
        available_actions.push(
            "zori verdict request-changes --summary \"<what must change>\" --finding \"high:<file>:<line>:<issue>\""
                .to_string(),
        );
        available_actions.push("zori verdict blocked --summary \"<why blocked>\"".to_string());
    }

    let unread_messages = state
        .messages
        .iter()
        .filter(|m| m.to == node_id && m.read_at.is_none())
        .cloned()
        .collect();

    Some(TeamContext {
        run_id: state.run_id.clone(),
        flow_name: state.flow_name.clone(),
        goal,
        identity,
        colleagues,
        responsibilities,
        available_actions,
        unread_messages,
        orchestration,
    })
}

impl TeamContext {
    /// Render the `# Zori team context` markdown section injected into the
    /// starting prompt and printed by `zori context`.
    pub fn to_markdown(&self) -> String {
        let mut out = String::new();
        out.push_str("# Zori team context\n\n");
        out.push_str("You are working inside a multi-agent Zori workflow.\n\n");
        out.push_str(&format!("Run: {}\n", self.run_id));
        out.push_str(&format!("Goal: {}\n", self.goal));
        if let Some(orch) = &self.orchestration {
            let allowed = if orch.allowed_huskies.is_empty() {
                "any".to_string()
            } else {
                format!("[{}]", orch.allowed_huskies.join(", "))
            };
            let control_note = if orch.live_control {
                ""
            } else {
                ", control_plane=unavailable (headless run; dynamic mutations disabled)"
            };
            out.push_str(&format!(
                "Orchestration: {} (nodes {}/{}, depth {}/{}, max_review_rounds={}, allowed_huskies={}{})\n",
                orch.mode,
                orch.live_nodes,
                orch.max_nodes,
                orch.current_depth,
                orch.max_depth,
                orch.max_review_rounds,
                allowed,
                control_note
            ));
        }
        out.push('\n');

        out.push_str("## Your identity\n");
        out.push_str(&format!("- Node: {}\n", self.identity.node));
        if let Some(role) = &self.identity.role {
            out.push_str(&format!("- Role: {role}\n"));
        }
        match &self.identity.model {
            Some(model) => out.push_str(&format!(
                "- Harness: {} ({})\n",
                self.identity.harness, model
            )),
            None => out.push_str(&format!("- Harness: {}\n", self.identity.harness)),
        }
        out.push_str(&format!("- Workspace: {}\n", self.identity.workspace));
        if !self.identity.depends_on.is_empty() {
            out.push_str(&format!(
                "- Upstream inputs: {}\n",
                self.identity.depends_on.join(", ")
            ));
        }
        if let Some(spawner) = &self.identity.spawned_by {
            out.push_str(&format!("- Spawned by: {spawner}\n"));
        }
        if let Some(target) = &self.identity.reviews {
            let round = self.identity.review_round.max(1);
            let max = self
                .orchestration
                .as_ref()
                .map(|o| o.max_review_rounds.to_string())
                .unwrap_or_else(|| "?".to_string());
            out.push_str(&format!("- Reviewing: {target} (round {round}/{max})\n"));
        }
        if let Some(previous) = &self.identity.continues {
            let iteration = self.identity.iteration.unwrap_or(1);
            out.push_str(&format!(
                "- Continues: {previous} (iteration v{iteration})\n"
            ));
        }

        out.push_str("\n## Your colleagues\n");
        if self.colleagues.is_empty() {
            out.push_str("- (you are currently the only node in this run)\n");
        } else {
            for c in &self.colleagues {
                let mut meta = vec![c.status.clone(), c.relation.clone()];
                if let Some(role) = &c.role {
                    meta.push(format!("role={role}"));
                }
                match &c.summary {
                    Some(summary) => out.push_str(&format!(
                        "- {}: {} — {}\n",
                        c.node,
                        meta.join(", "),
                        summary
                    )),
                    None => out.push_str(&format!("- {}: {}\n", c.node, meta.join(", "))),
                }
            }
        }

        if !self.responsibilities.is_empty() {
            out.push_str("\n## Your responsibilities\n");
            for item in &self.responsibilities {
                out.push_str(&format!("- {item}\n"));
            }
        }

        if !self.unread_messages.is_empty() {
            out.push_str("\n## Unread messages\n");
            for m in &self.unread_messages {
                out.push_str(&format!("- [{}] from {}: {}\n", m.id, m.from, m.body));
            }
        }

        out.push_str("\n## Available Zori CLI actions\n");
        for act in &self.available_actions {
            out.push_str(&format!("- `{act}` (supports `--json`)\n"));
        }
        // Crew context block is provided alongside TeamContext (see ADR §4.5).
        out
    }
}

/// Structured Crew situational context built from `RunState` + `Flow` (§4.5).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CrewMemberInfo {
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    pub harness: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    pub status: String,
    pub queue_len: usize,
    pub read_only: bool,
}

/// Structured `# Zori crew context` view for one member invocation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CrewContext {
    pub run_id: String,
    pub crew_name: String,
    pub member: CrewMemberInfo,
    pub cwd: String,
    pub session_mode: String,
    pub colleagues: Vec<CrewMemberInfo>,
}

/// Build [`CrewContext`] for `member_id` from `state` and `flow`.
pub fn build_crew_context(
    state: &RunState,
    flow: &Flow,
    member_id: &str,
    cwd: &str,
    session_mode: &str,
    read_only_for: impl Fn(&Task) -> bool,
) -> Option<CrewContext> {
    let tasks_by_id: BTreeMap<&str, &Task> =
        flow.tasks.iter().map(|t| (t.id.as_str(), t)).collect();
    let self_node = state.nodes.get(member_id)?;
    let self_task = tasks_by_id.get(member_id).copied();
    let queue_len = |id: &str| {
        state
            .crew
            .as_ref()
            .and_then(|c| c.queues.get(id))
            .map_or(0, Vec::len)
    };
    let member = CrewMemberInfo {
        id: member_id.to_string(),
        role: self_task
            .and_then(|t| t.role.clone())
            .or_else(|| self_node.role.clone()),
        harness: self_node.harness.clone(),
        model: self_node.model.clone(),
        status: self_node.status.label().to_string(),
        queue_len: queue_len(member_id),
        read_only: self_task.is_some_and(&read_only_for),
    };
    let mut colleagues = Vec::new();
    for (id, node) in &state.nodes {
        if id == member_id {
            continue;
        }
        let task = tasks_by_id.get(id.as_str()).copied();
        colleagues.push(CrewMemberInfo {
            id: id.clone(),
            role: task
                .and_then(|t| t.role.clone())
                .or_else(|| node.role.clone()),
            harness: node.harness.clone(),
            model: node.model.clone(),
            status: node.status.label().to_string(),
            queue_len: queue_len(id),
            read_only: task.is_some_and(&read_only_for),
        });
    }
    Some(CrewContext {
        run_id: state.run_id.clone(),
        crew_name: state.flow_name.clone(),
        member,
        cwd: cwd.to_string(),
        session_mode: session_mode.to_string(),
        colleagues,
    })
}

impl CrewContext {
    /// Render the identity + roster header of `# Zori crew context` (§4.5,
    /// bounded to <= 4 KiB for the team roster section).
    pub fn render_header_markdown(&self) -> String {
        let mut out = String::new();
        out.push_str("# Zori crew context\n");
        let role_part = self
            .member
            .role
            .as_deref()
            .filter(|r| !r.trim().is_empty())
            .map(|r| format!(" ({r})"))
            .unwrap_or_default();
        let model_part = self
            .member
            .model
            .as_deref()
            .map(|m| format!("/{m}"))
            .unwrap_or_default();
        let access = if self.member.read_only {
            "read-only"
        } else {
            "read-write"
        };
        out.push_str(&format!(
            "You are `@{}`{role_part} in Crew `{}` (run `{}`).\n",
            self.member.id, self.crew_name, self.run_id
        ));
        out.push_str(&format!(
            "Harness: `{}{model_part}` | Working directory: `{}` | Access: `{access}` | Session: `{}`\n",
            self.member.harness, self.cwd, self.session_mode
        ));
        if !self.colleagues.is_empty() {
            out.push_str("\n## Teammates\n");
            let mut roster_bytes = 0usize;
            for c in &self.colleagues {
                let role = c
                    .role
                    .as_deref()
                    .filter(|r| !r.trim().is_empty())
                    .unwrap_or("specialist");
                let model = c
                    .model
                    .as_deref()
                    .map(|m| format!("/{m}"))
                    .unwrap_or_default();
                let line = format!(
                    "- `@{}` — {role} [{}{model}, {}, queue={}]\n",
                    c.id, c.harness, c.status, c.queue_len
                );
                if roster_bytes + line.len() > 4096 {
                    out.push_str("- … (use `zori crew members` for full roster)\n");
                    break;
                }
                roster_bytes += line.len();
                out.push_str(&line);
            }
        }
        out
    }
}

/// Ordered node ids: DAG level order first, then any extra nodes by name.
pub fn ordered_node_ids(state: &RunState) -> Vec<String> {
    let mut out = Vec::with_capacity(state.nodes.len());
    let mut seen = HashSet::new();
    for level in &state.levels {
        for id in level {
            if state.nodes.contains_key(id) && seen.insert(id.clone()) {
                out.push(id.clone());
            }
        }
    }
    for id in state.nodes.keys() {
        if seen.insert(id.clone()) {
            out.push(id.clone());
        }
    }
    out
}

/// One-line summary of a task's intent for colleague listings.
pub fn task_summary(task: &Task) -> Option<String> {
    task.out
        .as_deref()
        .and_then(|s| first_meaningful_line(s, 120))
        .or_else(|| first_meaningful_line(task.in_text(), 120))
}

fn derive_goal(flow: &Flow) -> String {
    for key in ["goal", "task", "prompt", "objective"] {
        if let Some(val) = flow.inputs.get(key) {
            if let Some(line) = first_meaningful_line(val, 240) {
                return line;
            }
        }
    }
    flow.name.clone()
}

fn workspace_description(task: Option<&Task>) -> String {
    match task.and_then(|t| t.workspace) {
        Some(Workspace::Worktree) => "isolated git worktree".to_string(),
        Some(Workspace::Flow) => "shared flow workspace".to_string(),
        Some(Workspace::Task) => "isolated task directory".to_string(),
        None => "isolated git worktree (auto)".to_string(),
    }
}

fn first_meaningful_line(raw: &str, max_chars: usize) -> Option<String> {
    for line in raw.lines() {
        let trimmed = line.trim().trim_start_matches('#').trim();
        if trimmed.is_empty() || trimmed.starts_with("```") {
            continue;
        }
        // Skip pure placeholder lines like "${steps.a.output}".
        if trimmed.starts_with("${") && trimmed.ends_with('}') && !trimmed.contains(' ') {
            continue;
        }
        let collapsed: String = trimmed.split_whitespace().collect::<Vec<_>>().join(" ");
        if collapsed.is_empty() {
            continue;
        }
        if collapsed.chars().count() <= max_chars {
            return Some(collapsed);
        }
        let truncated: String = collapsed
            .chars()
            .take(max_chars.saturating_sub(1))
            .collect();
        return Some(format!("{truncated}…"));
    }
    None
}

/// Build a compact team roster entry for `zori team`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TeamMember {
    pub node: String,
    pub status: String,
    pub harness: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    pub depends_on: Vec<String>,
    pub is_self: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spawned_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reviews: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub continues: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub iteration: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verdict: Option<ReviewVerdict>,
}

pub fn build_team_roster(
    state: &RunState,
    flow: Option<&Flow>,
    self_node_id: Option<&str>,
) -> Vec<TeamMember> {
    let tasks_by_id: BTreeMap<&str, &Task> = flow
        .map(|f| f.tasks.iter().map(|t| (t.id.as_str(), t)).collect())
        .unwrap_or_default();
    ordered_node_ids(state)
        .into_iter()
        .filter_map(|id| {
            let node: &TaskNode = state.nodes.get(&id)?;
            let task = tasks_by_id.get(id.as_str()).copied();
            Some(TeamMember {
                is_self: self_node_id.is_some_and(|s| s == id),
                node: id,
                status: node.status.label().to_string(),
                harness: node.harness.clone(),
                model: node.model.clone(),
                role: task.and_then(|t| t.husky.clone()),
                depends_on: node.depends_on.clone(),
                summary: task.and_then(task_summary),
                spawned_by: node.spawned_by.clone(),
                reviews: node.reviews.clone(),
                continues: node.continues.clone(),
                iteration: node.iteration,
                verdict: node.review_verdict.clone(),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::TaskStatus;

    fn sample_flow() -> Flow {
        serde_yaml::from_str(
            r#"
name: acp-migration
inputs:
  goal: Migrate CLI connectors to ACP cleanly
tasks:
  - id: architect
    harness: codex
    in: Design the ACP interface
    out: Architecture decisions and trait signatures
  - id: backend
    harness: coddy
    model: glm-5
    husky: backend
    depends_on: [architect]
    in: Implement OpenCode ACP integration
    out: Working connector with unit tests
  - id: peer
    harness: devin
    depends_on: [architect]
    in: Implement Gemini ACP integration
  - id: reviewer
    harness: claude
    depends_on: [backend, peer]
    in: Review both implementations
"#,
        )
        .unwrap()
    }

    #[test]
    fn builds_and_renders_team_context_with_relations() {
        let flow = sample_flow();
        let meta = flow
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
        let mut state = RunState::new(
            "acp-1".into(),
            flow.name.clone(),
            std::path::PathBuf::from("flow.yml"),
            None,
            vec![
                vec!["architect".into()],
                vec!["backend".into(), "peer".into()],
                vec!["reviewer".into()],
            ],
            &meta,
        );
        state.nodes.get_mut("architect").unwrap().status = TaskStatus::Done;
        state.nodes.get_mut("backend").unwrap().status = TaskStatus::Running;
        state.nodes.get_mut("peer").unwrap().status = TaskStatus::Running;

        let ctx = build_team_context(&state, &flow, "backend", Some("isolated git worktree"))
            .expect("team context");
        assert_eq!(ctx.goal, "Migrate CLI connectors to ACP cleanly");
        assert_eq!(ctx.identity.node, "backend");
        assert_eq!(ctx.identity.role.as_deref(), Some("backend"));
        assert_eq!(ctx.colleagues.len(), 3);
        assert_eq!(ctx.colleagues[0].node, "architect");
        assert_eq!(ctx.colleagues[0].relation, "upstream");
        assert_eq!(ctx.colleagues[0].status, "done");
        assert_eq!(ctx.colleagues[1].node, "peer");
        assert_eq!(ctx.colleagues[1].relation, "peer");
        assert_eq!(ctx.colleagues[2].node, "reviewer");
        assert_eq!(ctx.colleagues[2].relation, "downstream");

        let md = ctx.to_markdown();
        assert!(md.contains("# Zori team context"));
        assert!(md.contains("Goal: Migrate CLI connectors to ACP cleanly"));
        assert!(md.contains("- Node: backend"));
        assert!(md.contains("- architect: done, upstream"));
        assert!(md.contains("- peer: running, peer"));
        assert!(md.contains("- reviewer: pending, downstream"));
        assert!(md.contains("`zori team`"));
    }

    #[test]
    fn injection_precedence_respects_task_flow_and_skill() {
        let mut flow = sample_flow();
        let mut task = flow.tasks[0].clone();
        assert!(!should_inject_team_context(&flow, &task, &[]));
        assert!(should_inject_team_context(
            &flow,
            &task,
            &["zori-team".to_string()]
        ));
        assert!(should_inject_team_context(
            &flow,
            &task,
            &["zori-subplanner".to_string()]
        ));

        flow.team_context = Some(true);
        assert!(should_inject_team_context(&flow, &task, &[]));

        task.team_context = Some(false);
        assert!(!should_inject_team_context(
            &flow,
            &task,
            &["zori-team".to_string()]
        ));
    }

    #[test]
    fn orchestration_context_is_capability_aware() {
        let mut flow = sample_flow();
        flow.orchestration = Some(crate::config::Orchestration {
            mode: crate::config::OrchestrationMode::Autonomous,
            max_nodes: Some(8),
            max_depth: Some(2),
            max_review_rounds: Some(2),
            allowed_huskies: vec!["reviewer".into()],
            max_parallel: None,
            timeout_minutes: None,
        });
        let meta = flow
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
        let mut state = RunState::new(
            "orch-1".into(),
            flow.name.clone(),
            std::path::PathBuf::from("flow.yml"),
            None,
            vec![
                vec!["architect".into()],
                vec!["backend".into(), "peer".into()],
                vec!["reviewer".into()],
            ],
            &meta,
        );
        {
            let reviewer = state.nodes.get_mut("reviewer").unwrap();
            reviewer.reviews = Some("backend".into());
            reviewer.depth = 1;
            reviewer.review_round = 1;
            reviewer.spawned_by = Some("backend".into());
        }

        assert!(should_inject_team_context(&flow, &flow.tasks[0], &[]));
        let ctx = build_team_context(&state, &flow, "reviewer", None).unwrap();
        assert_eq!(ctx.orchestration.as_ref().unwrap().mode, "autonomous");
        assert_eq!(ctx.identity.reviews.as_deref(), Some("backend"));
        assert!(ctx
            .available_actions
            .iter()
            .any(|a| a.starts_with("zori spawn --file")));
        assert!(ctx
            .available_actions
            .iter()
            .any(|a| a.starts_with("zori verdict approve")));
        let md = ctx.to_markdown();
        assert!(
            md.contains("Orchestration: autonomous (nodes 4/8, depth 1/2"),
            "{md}"
        );
        assert!(md.contains("- Reviewing: backend (round 1/2)"), "{md}");
        assert!(md.contains("formal reviewer of `backend`"), "{md}");

        // Depth cap and manual mode both hide the ability to spawn more work.
        state.nodes.get_mut("reviewer").unwrap().depth = 2;
        let capped = build_team_context(&state, &flow, "reviewer", None).unwrap();
        assert!(!capped
            .available_actions
            .iter()
            .any(|a| a.starts_with("zori spawn")));
        state.nodes.get_mut("reviewer").unwrap().depth = 1;
        flow.orchestration.as_mut().unwrap().mode = crate::config::OrchestrationMode::Manual;
        let manual = build_team_context(&state, &flow, "reviewer", None).unwrap();
        assert!(manual.orchestration.is_none());
        assert!(!manual
            .available_actions
            .iter()
            .any(|a| a.starts_with("zori spawn")));
        assert!(!manual
            .available_actions
            .iter()
            .any(|a| a.starts_with("zori verdict")));

        // Headless runs without a live control plane must not advertise
        // mutation commands that cannot be executed without `zori ui`.
        flow.orchestration.as_mut().unwrap().mode = crate::config::OrchestrationMode::Autonomous;
        let headless =
            build_team_context_with_control(&state, &flow, "reviewer", None, false).unwrap();
        assert!(!headless.orchestration.as_ref().unwrap().live_control);
        assert!(!headless
            .available_actions
            .iter()
            .any(|a| a.starts_with("zori spawn")));
        assert!(!headless
            .available_actions
            .iter()
            .any(|a| a.starts_with("zori verdict")));
        assert!(!headless
            .responsibilities
            .iter()
            .any(|r| r.contains("zori verdict")));
        let headless_md = headless.to_markdown();
        assert!(
            headless_md.contains("control_plane=unavailable"),
            "{headless_md}"
        );
        assert!(!headless_md.contains("zori spawn"), "{headless_md}");
        assert!(
            !headless_md.contains("zori verdict approve"),
            "{headless_md}"
        );
    }

    #[test]
    fn team_context_includes_unread_messages_and_live_messaging_actions() {
        let flow = sample_flow();
        let meta = flow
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
        let mut state = RunState::new(
            "msg-1".into(),
            flow.name.clone(),
            std::path::PathBuf::from("flow.yml"),
            None,
            vec![
                vec!["architect".into()],
                vec!["backend".into(), "peer".into()],
                vec!["reviewer".into()],
            ],
            &meta,
        );
        state.messages.push(AgentMessage {
            id: "msg-1".into(),
            from: "architect".into(),
            to: "backend".into(),
            body: "Use trait Foo for the ACP adapter".into(),
            created_at: 100,
            read_at: None,
        });
        state.messages.push(AgentMessage {
            id: "msg-2".into(),
            from: "peer".into(),
            to: "backend".into(),
            body: "Already read note".into(),
            created_at: 101,
            read_at: Some(102),
        });
        state.messages.push(AgentMessage {
            id: "msg-3".into(),
            from: "architect".into(),
            to: "peer".into(),
            body: "Note for peer only".into(),
            created_at: 103,
            read_at: None,
        });

        let live = build_team_context_with_control(&state, &flow, "backend", None, true).unwrap();
        assert_eq!(live.unread_messages.len(), 1);
        assert_eq!(live.unread_messages[0].id, "msg-1");
        assert!(live
            .available_actions
            .iter()
            .any(|a| a == "zori message <node> \"<text>\""));
        assert!(live.available_actions.iter().any(|a| a == "zori messages"));
        let md = live.to_markdown();
        assert!(md.contains("## Unread messages"), "{md}");
        assert!(
            md.contains("- [msg-1] from architect: Use trait Foo for the ACP adapter"),
            "{md}"
        );
        assert!(!md.contains("Already read note"), "{md}");
        assert!(!md.contains("Note for peer only"), "{md}");

        let headless =
            build_team_context_with_control(&state, &flow, "backend", None, false).unwrap();
        assert_eq!(headless.unread_messages.len(), 1);
        assert!(!headless
            .available_actions
            .iter()
            .any(|a| a.starts_with("zori message")));
    }
}
