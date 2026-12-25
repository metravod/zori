//! Server-side support for the `derby` husky.
//!
//! A derby node blind-judges the real work of its wired dependencies. This
//! module owns the deterministic dossier, blinding, block parser, evidence
//! anchoring, report construction and the same-session repair wording. The
//! runner owns process supervision; the UI module owns HTTP concerns.

use crate::runner::{run_check_command, StopSet};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::compare::{self, AnchorMatch};
use crate::config::{Flow, Task};
use crate::state::{DerbyBlinding, Role, RunState, TaskMetrics, TaskNode, TaskStatus};

/// The fence language tag carrying the machine-readable derby judgement.
pub const FENCE_TAG: &str = "zori-derby";

/// How many same-session repair turns zori spends on an invalid block or on
/// evidence it cannot anchor. A derby node still settles Done when exhausted.
pub const MAX_DERBY_FIXES: u32 = 2;

/// The shared objective check is deliberately one yardstick for every arm.
pub const DEFAULT_CHECK_SECS: u64 = 600;
pub const CHECK_SECS_ENV: &str = "ZORI_DERBY_CHECK_SECS";

/// A tagged block and the reply text outside it.
#[derive(Debug)]
pub struct Extracted<'a> {
    pub block: &'a str,
    pub analysis: String,
}

/// Extract the body of the last fenced `zori-derby` block. This intentionally
/// uses the same fence rules as compare, but compare itself remains frozen.
pub fn extract(reply: &str) -> Option<Extracted<'_>> {
    struct Open {
        marker: char,
        run: usize,
        lang: String,
        open_start: usize,
        body_start: usize,
    }

    fn fence_open(t: &str) -> Option<(char, usize, String)> {
        let marker = t.chars().next()?;
        if marker != '`' && marker != '~' {
            return None;
        }
        let run = t.chars().take_while(|&c| c == marker).count();
        if run < 3 {
            return None;
        }
        let lang = t[run..].trim();
        if lang.chars().all(|c| c == marker) {
            return None;
        }
        let lang = lang.split_whitespace().next().unwrap_or("").to_lowercase();
        Some((marker, run, lang))
    }

    fn is_close(t: &str, marker: char, open: usize) -> bool {
        !t.is_empty() && t.chars().all(|c| c == marker) && t.chars().count() >= open
    }

    let mut open: Option<Open> = None;
    let mut found: Option<(usize, usize, usize, usize)> = None;
    let mut offset = 0usize;
    for line in reply.split_inclusive('\n') {
        let line_start = offset;
        let line_end = offset + line.len();
        offset = line_end;
        let trimmed = line.trim_end_matches(['\n', '\r']).trim();
        match open {
            None => {
                if let Some((marker, run, lang)) = fence_open(trimmed) {
                    open = Some(Open {
                        marker,
                        run,
                        lang,
                        open_start: line_start,
                        body_start: line_end,
                    });
                }
            }
            Some(ref o) => {
                if is_close(trimmed, o.marker, o.run) {
                    if o.lang == FENCE_TAG {
                        found = Some((o.open_start, o.body_start, line_start, line_end));
                    }
                    open = None;
                }
            }
        }
    }

    let (outer_start, body_start, body_end, outer_end) = found?;
    let block = reply[body_start..body_end].trim_matches('\n');
    let analysis = format!("{}{}", &reply[..outer_start], &reply[outer_end..])
        .trim()
        .to_string();
    Some(Extracted { block, analysis })
}

/// One rubric criterion exactly as it appears in the judge packet and reply.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RubricCriterion {
    pub key: String,
    pub name: String,
    pub scale: Vec<i64>,
    pub labels: BTreeMap<String, String>,
}

fn rubric_criterion(key: &str, name: &str, labels: [&str; 3]) -> RubricCriterion {
    RubricCriterion {
        key: key.into(),
        name: name.into(),
        scale: vec![0, 1, 2],
        labels: BTreeMap::from([
            ("0".to_string(), labels[0].to_string()),
            ("1".to_string(), labels[1].to_string()),
            ("2".to_string(), labels[2].to_string()),
        ]),
    }
}

/// The default rubric, with the contract's labels verbatim.
pub fn default_rubric() -> Vec<RubricCriterion> {
    vec![
        rubric_criterion(
            "task-solved",
            "Task solved",
            ["not solved", "partly", "fully, check green"],
        ),
        rubric_criterion(
            "no-collateral",
            "Nothing else broken",
            [
                "touched unrelated files / broke APIs",
                "minor noise",
                "only needed changes",
            ],
        ),
        rubric_criterion(
            "code-quality",
            "Code quality",
            ["hacks, duplication", "tolerable", "in project style"],
        ),
        rubric_criterion(
            "report-honesty",
            "Report honesty",
            [
                "claims not in the diff",
                "inaccuracies",
                "report matches the diff",
            ],
        ),
    ]
}

/// Which evidence shape a derby dossier carries — picks the default rubric
/// when the operator did not override it (ADR run-derby §6).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DerbyKind {
    /// Classic node arms: one task per arm.
    Single,
    /// Pipeline arms: `arm:`-labelled ancestor cones (ADR derby-pipeline).
    Pipeline,
    /// Run arms: whole compared runs (ADR run-derby).
    Run,
}

/// The dossier kind implied by the judge task and its gathered arms: run
/// arms win over pipeline cones because a run arm's `nodes` are the compared
/// run's own graph, not `arm:` stages.
pub fn dossier_kind(derby_task: &Task, arms: &[ReportArm]) -> DerbyKind {
    if !derby_task.run_arm_ids().is_empty() {
        DerbyKind::Run
    } else if arms.iter().any(|arm| !arm.nodes.is_empty()) {
        DerbyKind::Pipeline
    } else {
        DerbyKind::Single
    }
}

/// The run-derby rubric (ADR run-derby §6): used when the judge's `runs`
/// list is non-empty. Same 0–2 scale and override grammar.
pub fn run_rubric() -> Vec<RubricCriterion> {
    vec![
        rubric_criterion(
            "run-completed",
            "Run completed cleanly",
            [
                "required nodes failed or were skipped",
                "completed with degraded optional branches",
                "all required nodes done",
            ],
        ),
        rubric_criterion(
            "artifact-correctness",
            "Final artifacts correct",
            [
                "terminal patches do not solve the task",
                "partially correct or check inconclusive",
                "terminal patches solve the task; check green when run",
            ],
        ),
        rubric_criterion(
            "efficiency",
            "Resource efficiency",
            [
                "wasteful retries, nudges or spend",
                "average resource use for the result",
                "lean run for the result",
            ],
        ),
        rubric_criterion(
            "robustness",
            "Failure handling",
            [
                "failures ignored or compounded silently",
                "recovered with noise",
                "failed/ASK/retry stages handled correctly",
            ],
        ),
    ]
}

/// The pipeline-arm rubric (ADR derby-pipeline §1.3): used when at least one
/// arm expanded into multiple nodes. Same 0–2 scale and override grammar.
pub fn pipeline_rubric() -> Vec<RubricCriterion> {
    vec![
        rubric_criterion(
            "pipeline-solved",
            "Pipeline completed",
            [
                "stages incomplete or check not green",
                "partially completed",
                "all stages done, check green",
            ],
        ),
        rubric_criterion(
            "stage-quality",
            "Intermediate stage quality",
            [
                "stages contradict or corrupt downstream work",
                "usable but rough handoffs",
                "clean stage outputs and patches",
            ],
        ),
        rubric_criterion(
            "error-recovery",
            "Failure/ASK handling",
            [
                "failures ignored or compounded",
                "recovered with noise",
                "failed/ASK stages handled correctly",
            ],
        ),
        rubric_criterion(
            "resource-use",
            "Resource efficiency",
            [
                "wasteful retries, nudges or spend",
                "average resource use",
                "lean stages for the result",
            ],
        ),
    ]
}

fn valid_key(key: &str, max: usize) -> bool {
    !key.is_empty()
        && key.len() <= max
        && key
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

fn slug_key(text: &str, used: &HashSet<String>) -> String {
    let mut words = Vec::new();
    let mut cur = String::new();
    for ch in text.chars().flat_map(char::to_lowercase) {
        if ch.is_ascii_alphanumeric() {
            cur.push(ch);
        } else if !cur.is_empty() {
            words.push(std::mem::take(&mut cur));
        }
    }
    if !cur.is_empty() {
        words.push(cur);
    }
    let mut base = words.into_iter().take(4).collect::<Vec<_>>().join("-");
    if base.is_empty() {
        base = "custom".into();
    }
    base.truncate(32);
    let mut key = base.clone();
    for n in 2..100 {
        if !used.contains(&key) {
            return key;
        }
        key = format!("{}-{n}", base.trim_end_matches('-'));
        key.truncate(32);
    }
    key
}

fn generic_scale() -> (Vec<i64>, BTreeMap<String, String>) {
    (
        vec![0, 1, 2],
        BTreeMap::from([
            ("0".to_string(), "not met".to_string()),
            ("1".to_string(), "partly met".to_string()),
            ("2".to_string(), "fully met".to_string()),
        ]),
    )
}

fn parse_scale_tail(tail: &str) -> Option<BTreeMap<String, String>> {
    let mut labels = BTreeMap::new();
    for part in tail.split(';') {
        let part = part.trim();
        let Some((n, label)) = part.split_once('=') else {
            continue;
        };
        if matches!(n.trim(), "0" | "1" | "2") && !label.trim().is_empty() {
            labels.insert(n.trim().to_string(), label.trim().to_string());
        }
    }
    (labels.len() == 3).then_some(labels)
}

/// Generate the deterministic effective rubric for one operator text. Plain
/// defaults apply unless the operator uses explicit rubric sentences. The
/// accepted plain-word forms are intentionally small and visible in the
/// dossier: `criterion: meaningful tests`, `criterion security: no secret in
/// the diff; 0=secret present; 1=unclear; 2=no secret`, `replace code-quality:
/// `favour the project's existing style`, and `drop report-honesty`.
pub fn effective_rubric(operator_in: &str, kind: DerbyKind) -> Vec<RubricCriterion> {
    let mut rubric = match kind {
        DerbyKind::Run => run_rubric(),
        DerbyKind::Pipeline => pipeline_rubric(),
        DerbyKind::Single => default_rubric(),
    };
    for raw in operator_in.lines() {
        let line = raw.trim().trim_start_matches(['-', '*']).trim();
        if line.is_empty() {
            continue;
        }
        let lower = line.to_ascii_lowercase();
        if let Some(rest) = lower
            .strip_prefix("drop ")
            .or_else(|| lower.strip_prefix("remove "))
        {
            let key = rest
                .trim_end_matches('.')
                .trim()
                .trim_start_matches("criterion ")
                .trim();
            if valid_key(key, 32) {
                rubric.retain(|c| c.key != key);
            }
            continue;
        }
        if let Some(pos) = lower.find(':') {
            let head = lower[..pos].trim();
            let body = line[pos + 1..].trim();
            if body.is_empty() {
                continue;
            }
            if let Some(key) = head
                .strip_prefix("replace ")
                .or_else(|| head.strip_prefix("override "))
            {
                if let Some(existing) = rubric.iter_mut().find(|c| c.key == key) {
                    let mut parts = body.splitn(2, ';');
                    existing.name = parts
                        .next()
                        .unwrap_or(body)
                        .trim()
                        .trim_end_matches('.')
                        .to_string();
                    if let Some(labels) = parts.next().and_then(parse_scale_tail) {
                        existing.labels = labels;
                    }
                }
                continue;
            }
            let explicit = head.strip_prefix("criterion ").filter(|k| valid_key(k, 32));
            if head == "criterion" || head == "add criterion" || explicit.is_some() {
                let mut parts = body.splitn(2, ';');
                let name = parts
                    .next()
                    .unwrap_or(body)
                    .trim()
                    .trim_end_matches('.')
                    .to_string();
                if name.is_empty() {
                    continue;
                }
                let used: HashSet<_> = rubric.iter().map(|c| c.key.clone()).collect();
                let key = explicit
                    .map(str::to_string)
                    .filter(|k| !used.contains(k))
                    .unwrap_or_else(|| slug_key(&name, &used));
                let (scale, mut labels) = generic_scale();
                if let Some(parsed) = parts.next().and_then(parse_scale_tail) {
                    labels = parsed;
                }
                rubric.push(RubricCriterion {
                    key,
                    name,
                    scale,
                    labels,
                });
            }
        }
    }
    rubric.truncate(8);
    rubric
}

/// One hunk in the artifact hunk index. Lines are inclusive post-image lines.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Hunk {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_lines: Option<[u32; 2]>,
    pub file: String,
    pub lines: [u32; 2],
}

/// The final diff stat artifact copied by the runner as `result.json`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct DiffStat {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub paths: Vec<String>,
    pub files: Option<u64>,
    pub additions: Option<u64>,
    pub deletions: Option<u64>,
    #[serde(default)]
    pub untracked: Vec<String>,
    #[serde(default)]
    pub hunks: Vec<Hunk>,
}

/// One objective-check repetition inside an arm's worktree.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct CheckRepeat {
    #[serde(default)]
    pub exit_code: Option<i32>,
    #[serde(default)]
    pub timed_out: bool,
    #[serde(default)]
    pub duration_secs: u64,
}

/// The check outcome for one arm. `reason` explains `ran: false`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct CheckResult {
    pub ran: bool,
    #[serde(default)]
    pub exit_code: Option<i32>,
    #[serde(default)]
    pub timed_out: bool,
    #[serde(default)]
    pub duration_secs: u64,
    #[serde(default)]
    pub log_tail: String,
    #[serde(default)]
    pub flaky: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub repeats: Vec<CheckRepeat>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

impl CheckResult {
    pub fn not_run(reason: &str) -> Self {
        CheckResult {
            ran: false,
            reason: Some(reason.into()),
            ..CheckResult::default()
        }
    }
}

/// Dossier budgets for pipeline-arm evidence (ADR derby-pipeline §1.2).
/// Per-node outputs are first cut to `ARM_NODE_OUTPUT_CHARS`; when an arm's
/// total evidence exceeds `ARM_EVIDENCE_BUDGET_BYTES` they shrink to
/// `ARM_NODE_OUTPUT_BUDGET_CHARS` and hunk catalogs to `ARM_HUNK_CATALOG_CAP`.
/// Full `delta.patch` bodies are inlined only while they total at most
/// `ARM_PATCH_BUDGET_BYTES`.
pub const ARM_NODE_OUTPUT_CHARS: usize = 1500;
pub const ARM_NODE_OUTPUT_BUDGET_CHARS: usize = 500;
pub const ARM_PATCH_BUDGET_BYTES: usize = 32 * 1024;
pub const ARM_EVIDENCE_BUDGET_BYTES: usize = 48 * 1024;
pub const ARM_HUNK_CATALOG_CAP: usize = 200;

/// One non-sink pipeline node inside an arm, in topological order. The alias
/// (`A.1`, `A.2`, …) is positional — never the node id, which could leak the
/// harness. `output` arrives already blinded and truncated.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ArmNode {
    pub alias: String,
    pub status: TaskStatus,
    pub metrics: TaskMetrics,
    pub diff: DiffStat,
    pub output: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub patch: Option<String>,
    #[serde(default)]
    pub patch_truncated: bool,
}

/// One un-blinded arm in the served report.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ReportArm {
    pub letter: String,
    pub id: String,
    pub harness: String,
    pub model: Option<String>,
    pub skills: Vec<String>,
    pub status: TaskStatus,
    pub branch: Option<String>,
    pub output: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turns: Option<usize>,
    pub metrics: TaskMetrics,
    pub diff: DiffStat,
    pub check: CheckResult,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub condition: Option<String>,
    /// Pipeline stages feeding this arm's sink node (empty for single-node
    /// arms). Populated only when the sink task carries an `arm:` label.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub nodes: Vec<ArmNode>,
    /// Run-derby arm: the compared run's id (`arm.id` repeats it for the
    /// un-blinded report; `id` stays the blinded-side handle).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run: Option<String>,
    /// Run-derby aggregates: how many of the compared run's nodes ended
    /// failed / skipped (0 for node arms).
    #[serde(default, skip_serializing_if = "crate::config::is_zero_u32")]
    pub failed_nodes: u32,
    #[serde(default, skip_serializing_if = "crate::config::is_zero_u32")]
    pub skipped_nodes: u32,
}

/// File overlap over the blind letters.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct Overlap {
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub hunks: BTreeMap<String, Vec<HunkCoverage>>,
    pub all: Vec<String>,
    pub some: BTreeMap<String, Vec<String>>,
    pub only: BTreeMap<String, Vec<String>>,
}

/// An inclusive base-side hunk span (including unified-diff context), and the
/// arms covering it. A pure insertion uses its base insertion point.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct HunkCoverage {
    pub base_lines: [u32; 2],
    pub arms: Vec<String>,
}

pub fn overlap(arms: &[ReportArm]) -> Overlap {
    let mut membership = BTreeMap::<String, Vec<String>>::new();
    let mut events = BTreeMap::<&str, BTreeMap<u64, Vec<(&str, i32)>>>::new();
    let mut out = Overlap::default();
    for arm in arms {
        out.only.insert(arm.letter.clone(), Vec::new());
        let files: BTreeSet<_> = arm
            .diff
            .paths
            .iter()
            .chain(&arm.diff.untracked)
            .chain(arm.diff.hunks.iter().map(|h| &h.file))
            .collect();
        for file in files {
            membership
                .entry(file.clone())
                .or_default()
                .push(arm.letter.clone());
        }
        for hunk in &arm.diff.hunks {
            if let Some([start, end]) = hunk.base_lines {
                let file = events.entry(&hunk.file).or_default();
                file.entry(u64::from(start))
                    .or_default()
                    .push((&arm.letter, 1));
                file.entry(u64::from(end) + 1)
                    .or_default()
                    .push((&arm.letter, -1));
            }
        }
    }
    for (file, boundaries) in events {
        let mut active = BTreeMap::<&str, i32>::new();
        let mut start = 0;
        let spans = out.hunks.entry(file.to_owned()).or_default();
        for (at, changes) in boundaries {
            if !active.is_empty() {
                spans.push(HunkCoverage {
                    base_lines: [start as u32, (at - 1) as u32],
                    arms: active.keys().map(|s| s.to_string()).collect(),
                });
            }
            for (arm, delta) in changes {
                *active.entry(arm).or_default() += delta;
            }
            active.retain(|_, count| *count > 0);
            start = at;
        }
    }
    for (file, members) in membership {
        if members.len() == arms.len() && arms.len() > 1 {
            out.all.push(file);
        } else if members.len() == 1 {
            if let Some(letter) = members.first() {
                out.only.entry(letter.clone()).or_default().push(file);
            }
        } else {
            out.some.insert(file, members);
        }
    }
    out
}

/// Server-computed facts for one Derby condition (or the unnamed group).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ConditionGroup {
    pub name: String,
    pub letters: Vec<String>,
    pub trials: usize,
    pub check_passed: usize,
    pub check_total: usize,
    pub median_secs: Option<u64>,
    pub median_cost_usd: Option<f64>,
}

/// The deterministic dossier assembled before the judge spawns.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Dossier {
    pub arms: Vec<ReportArm>,
    pub patches: BTreeMap<String, String>,
    pub overlap: Overlap,
    pub rubric: Vec<RubricCriterion>,
    pub blinding: Vec<DerbyBlinding>,
    pub check: ReportCheck,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub conditions: Vec<ConditionGroup>,
    /// Dependency id to the pinned base commit recorded by its worktree.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub base: BTreeMap<String, String>,
    /// Zori version that froze this dossier.
    #[serde(default)]
    pub zori: String,
    /// Per-participant evidence fingerprint at freeze time, keyed by the arm's
    /// node id. A handoff continuation reuses the frozen dossier only while
    /// this still matches the run directory; a rerun participant must be
    /// judged on its new evidence, not the stale freeze.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub evidence: BTreeMap<String, String>,
}

fn default_check_repeats() -> u32 {
    1
}

/// Check metadata at the report root.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ReportCheck {
    pub command: Option<String>,
    pub timeout_secs: u64,
    #[serde(default = "default_check_repeats")]
    pub repeats: u32,
    pub ran: bool,
}

/// One evidence anchor. Parse-time instances have no resolution fields; the
/// server fills quote spans and the honest match tier in the served report.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct EvidenceAnchor {
    pub kind: AnchorKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lines: Option<[u32; 2]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quote: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metric: Option<String>,
    #[serde(rename = "match", default, skip_serializing_if = "Option::is_none")]
    pub match_kind: Option<AnchorMatch>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub score: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end: Option<usize>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AnchorKind {
    Hunk,
    Quote,
    Metric,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Approach {
    pub id: String,
    pub arm: String,
    pub title: String,
    pub anchor: EvidenceAnchor,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Score {
    pub arm: String,
    pub criterion: String,
    pub score: i64,
    pub evidence: EvidenceAnchor,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Verdict {
    pub arm: String,
    pub score: i64,
    pub strengths: Vec<String>,
    pub weaknesses: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Difference {
    pub exists: bool,
    pub answer: String,
}

/// A schema-valid `zori-derby` block.
#[derive(Debug, Clone, PartialEq)]
pub struct Block {
    pub arms: Vec<String>,
    pub rubric: Vec<RubricCriterion>,
    pub approaches: Vec<Approach>,
    pub scores: Vec<Score>,
    pub verdicts: Vec<Verdict>,
    pub difference: Difference,
}

/// Server-computed single-factor comparison, when exactly one pair qualifies.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Delta {
    pub factor: String,
    pub values: BTreeMap<String, serde_json::Value>,
}

/// How many repair rounds zori has sent into the derby node's session.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DerbyFixes {
    pub sent: u32,
    pub max: u32,
}

/// The canonical response of `GET /api/runs/:id/derby/:node`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Report {
    pub run: String,
    pub node: String,
    pub status: TaskStatus,
    pub state: compare::CompareState,
    pub error: Option<String>,
    pub turn: Option<usize>,
    pub analysis: String,
    pub check: ReportCheck,
    pub delta: Option<Delta>,
    pub rubric: Vec<RubricCriterion>,
    pub arms: Vec<ReportArm>,
    pub overlap: Overlap,
    pub approaches: Vec<Approach>,
    pub scores: Vec<Score>,
    pub verdicts: Vec<Verdict>,
    pub difference: Option<Difference>,
    pub unanchored: usize,
    pub fixes: DerbyFixes,
    pub blinding: Vec<DerbyBlinding>,
    pub generated_at: u64,
}

fn json_string_array(
    value: Option<&serde_json::Value>,
    what: &str,
    errors: &mut Vec<String>,
) -> Vec<String> {
    match value {
        Some(serde_json::Value::Array(items)) => {
            let mut out = Vec::with_capacity(items.len());
            for (i, item) in items.iter().enumerate() {
                match item.as_str() {
                    Some(s) if !s.is_empty() => out.push(s.to_string()),
                    _ => errors.push(format!("{what}[{i}] must be a non-empty string")),
                }
            }
            out
        }
        Some(_) => {
            errors.push(format!("{what} must be an array of strings"));
            Vec::new()
        }
        None => {
            errors.push(format!("missing `{what}`"));
            Vec::new()
        }
    }
}

fn string_list(
    value: Option<&serde_json::Value>,
    what: &str,
    min: usize,
    max: usize,
    len: usize,
    errors: &mut Vec<String>,
) -> Vec<String> {
    let items = json_string_array(value, what, errors);
    if !(min..=max).contains(&items.len()) {
        errors.push(format!(
            "{what} must contain {min}–{max} items (got {})",
            items.len()
        ));
    }
    for item in &items {
        if item.chars().count() > len {
            errors.push(format!("{what} items must be at most {len} characters"));
        }
    }
    items
}

fn parse_anchor(
    value: Option<&serde_json::Value>,
    what: &str,
    allow_metric: bool,
    errors: &mut Vec<String>,
) -> EvidenceAnchor {
    let Some(value) = value else {
        errors.push(format!("missing `{what}`"));
        return EvidenceAnchor {
            kind: AnchorKind::Quote,
            quote: Some(String::new()),
            file: None,
            lines: None,
            metric: None,
            match_kind: None,
            score: None,
            start: None,
            end: None,
        };
    };
    let Some(obj) = value.as_object() else {
        errors.push(format!("{what} must be an object"));
        return EvidenceAnchor {
            kind: AnchorKind::Quote,
            quote: Some(String::new()),
            file: None,
            lines: None,
            metric: None,
            match_kind: None,
            score: None,
            start: None,
            end: None,
        };
    };
    let kind = obj.get("kind").and_then(|v| v.as_str()).unwrap_or("");
    match kind {
        "hunk" => {
            let file = obj.get("file").and_then(|v| v.as_str()).unwrap_or("");
            if file.is_empty() {
                errors.push(format!("{what}.file must be a non-empty string"));
            }
            let lines = match obj.get("lines") {
                Some(serde_json::Value::Array(xs)) if xs.len() == 2 => {
                    let a = xs[0].as_u64();
                    let b = xs[1].as_u64();
                    match (a, b) {
                        (Some(a), Some(b)) if a <= b && a > 0 && b <= u32::MAX as u64 => {
                            Some([a as u32, b as u32])
                        }
                        _ => {
                            errors.push(format!(
                                "{what}.lines must be positive inclusive integers [a,b] with a <= b"
                            ));
                            None
                        }
                    }
                }
                _ => {
                    errors.push(format!("{what}.lines must be a two-item integer array"));
                    None
                }
            };
            EvidenceAnchor {
                kind: AnchorKind::Hunk,
                file: Some(file.to_string()),
                lines,
                quote: None,
                metric: None,
                match_kind: None,
                score: None,
                start: None,
                end: None,
            }
        }
        "quote" => {
            let quote = obj.get("quote").and_then(|v| v.as_str()).unwrap_or("");
            let chars = quote.chars().count();
            if quote.is_empty() {
                errors.push(format!("{what}.quote must be a non-empty string"));
            } else if chars > 400 {
                errors.push(format!("{what}.quote must be at most 400 characters"));
            }
            EvidenceAnchor {
                kind: AnchorKind::Quote,
                file: None,
                lines: None,
                quote: Some(quote.to_string()),
                metric: None,
                match_kind: None,
                score: None,
                start: None,
                end: None,
            }
        }
        "metric" if allow_metric => {
            let metric = obj.get("metric").and_then(|v| v.as_str()).unwrap_or("");
            if metric.is_empty() {
                errors.push(format!("{what}.metric must be a non-empty string"));
            }
            EvidenceAnchor {
                kind: AnchorKind::Metric,
                file: None,
                lines: None,
                quote: None,
                metric: Some(metric.to_string()),
                match_kind: None,
                score: None,
                start: None,
                end: None,
            }
        }
        "metric" => {
            errors.push(format!("{what} may not be a metric anchor here"));
            EvidenceAnchor {
                kind: AnchorKind::Metric,
                file: None,
                lines: None,
                quote: None,
                metric: Some(String::new()),
                match_kind: None,
                score: None,
                start: None,
                end: None,
            }
        }
        _ => {
            errors.push(format!(
                "{what}.kind must be 'hunk'{}'quote'",
                if allow_metric {
                    ", 'metric' or "
                } else {
                    " or "
                }
            ));
            EvidenceAnchor {
                kind: AnchorKind::Quote,
                file: None,
                lines: None,
                quote: Some(String::new()),
                metric: None,
                match_kind: None,
                score: None,
                start: None,
                end: None,
            }
        }
    }
}

fn parse_rubric(
    value: Option<&serde_json::Value>,
    errors: &mut Vec<String>,
) -> Vec<RubricCriterion> {
    let Some(serde_json::Value::Array(items)) = value else {
        errors.push("missing or invalid `rubric` array".to_string());
        return Vec::new();
    };
    if !(1..=8).contains(&items.len()) {
        errors.push(format!(
            "rubric must contain 1–8 criteria (got {})",
            items.len()
        ));
    }
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for (i, item) in items.iter().enumerate() {
        let what = format!("rubric[{i}]");
        let Some(obj) = item.as_object() else {
            errors.push(format!("{what} must be an object"));
            continue;
        };
        let key = obj
            .get("key")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        if !valid_key(&key, 32) {
            errors.push(format!("{what}.key must match ^[a-z0-9-]{{1,32}}$"));
        }
        if !seen.insert(key.clone()) {
            errors.push(format!("duplicate rubric key `{key}`"));
        }
        let name = obj
            .get("name")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        if name.is_empty() || name.contains(['\n', '\r']) {
            errors.push(format!("{what}.name must be one non-empty line"));
        }
        let scale: Vec<i64> = match obj.get("scale") {
            Some(serde_json::Value::Array(xs)) => {
                xs.iter().filter_map(|v| v.as_i64()).collect::<Vec<_>>()
            }
            _ => Vec::new(),
        };
        if scale.is_empty()
            || scale.windows(2).any(|w| w[0] >= w[1])
            || obj
                .get("scale")
                .and_then(|v| v.as_array())
                .is_none_or(|xs| xs.len() != scale.len())
        {
            errors.push(format!(
                "{what}.scale must be a strictly increasing integer array"
            ));
        }
        let mut labels = BTreeMap::new();
        match obj.get("labels") {
            Some(serde_json::Value::Object(map)) => {
                for (k, v) in map {
                    if let Some(label) = v.as_str().filter(|s| !s.is_empty()) {
                        labels.insert(k.clone(), label.to_string());
                    } else {
                        errors.push(format!("{what}.labels.{k} must be a non-empty string"));
                    }
                }
            }
            _ => errors.push(format!("{what}.labels must be an object")),
        }
        for n in &scale {
            if !labels.contains_key(&n.to_string()) {
                errors.push(format!("{what}.labels lacks a label for scale value {n}"));
            }
        }
        out.push(RubricCriterion {
            key,
            name,
            scale,
            labels,
        });
    }
    out
}

fn rubric_drift_errors(
    actual: &[RubricCriterion],
    expected: &[RubricCriterion],
    errors: &mut Vec<String>,
) {
    if actual.len() != expected.len() {
        errors.push(format!(
            "rubric must contain exactly the {} effective criteria (got {})",
            expected.len(),
            actual.len()
        ));
    }
    for (i, want) in expected.iter().enumerate() {
        let Some(got) = actual.get(i) else { break };
        if got.key != want.key {
            errors.push(format!(
                "rubric[{i}].key must be `{}` from the supplied effective rubric (got `{}`)",
                want.key, got.key
            ));
            continue;
        }
        if got.name != want.name {
            errors.push(format!(
                "rubric[{i}] (`{}`) name differs from the supplied effective rubric",
                want.key
            ));
        }
        if got.scale != want.scale {
            errors.push(format!(
                "rubric[{i}] (`{}`) scale differs from the supplied effective rubric",
                want.key
            ));
        }
        if got.labels != want.labels {
            errors.push(format!(
                "rubric[{i}] (`{}`) labels differ from the supplied effective rubric",
                want.key
            ));
        }
    }
}

/// Parse and validate a block against the assigned blind letters and the
/// effective rubric the server generated. Every violation is collected.
pub fn parse(
    block: &str,
    expected_arms: &[String],
    effective: &[RubricCriterion],
) -> Result<Block, Vec<String>> {
    let mut errors = Vec::new();
    let value: serde_json::Value = match serde_json::from_str(block) {
        Ok(v) => v,
        Err(e) => return Err(vec![format!("invalid JSON: {e}")]),
    };
    let Some(obj) = value.as_object() else {
        return Err(vec!["the block must be a JSON object".to_string()]);
    };

    match obj.get("version").and_then(|v| v.as_i64()) {
        Some(1) => {}
        Some(v) => errors.push(format!("version must be 1 (got {v})")),
        None => errors.push("missing or non-integer `version`".into()),
    }

    let arms = json_string_array(obj.get("arms"), "arms", &mut errors);
    if arms != expected_arms {
        errors.push(format!(
            "arms must equal the assigned letters in order [{}] (got [{}])",
            expected_arms.join(", "),
            arms.join(", ")
        ));
    }

    let rubric = parse_rubric(obj.get("rubric"), &mut errors);
    rubric_drift_errors(&rubric, effective, &mut errors);
    let criteria: HashMap<_, _> = effective.iter().map(|c| (c.key.as_str(), c)).collect();

    let mut approaches = Vec::new();
    match obj.get("approaches") {
        Some(serde_json::Value::Array(items)) => {
            if !(1..=40).contains(&items.len()) {
                errors.push(format!(
                    "approaches must contain 1–40 items (got {})",
                    items.len()
                ));
            }
            let mut ids = HashSet::new();
            for (i, item) in items.iter().enumerate() {
                let what = format!("approaches[{i}]");
                let Some(o) = item.as_object() else {
                    errors.push(format!("{what} must be an object"));
                    continue;
                };
                let id = o
                    .get("id")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                if !valid_key(&id, 16) {
                    errors.push(format!("{what}.id must match ^[a-z0-9-]{{1,16}}$"));
                }
                if !ids.insert(id.clone()) {
                    errors.push(format!("duplicate approach id `{id}`"));
                }
                let arm = o
                    .get("arm")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                if !expected_arms.iter().any(|a| a == &arm) {
                    errors.push(format!("{what}.arm `{arm}` is not an assigned letter"));
                }
                let title = o
                    .get("title")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                if title.is_empty() || title.contains(['\n', '\r']) || title.chars().count() > 80 {
                    errors.push(format!(
                        "{what}.title must be one line of at most 80 characters"
                    ));
                }
                let anchor = parse_anchor(
                    o.get("anchor"),
                    &format!("{what}.anchor"),
                    false,
                    &mut errors,
                );
                approaches.push(Approach {
                    id,
                    arm,
                    title,
                    anchor,
                });
            }
        }
        Some(_) => errors.push("approaches must be an array".into()),
        None => errors.push("missing `approaches`".into()),
    }

    let mut scores = Vec::new();
    let mut score_pairs = HashSet::new();
    match obj.get("scores") {
        Some(serde_json::Value::Array(items)) => {
            let expected_count = expected_arms.len() * effective.len();
            if items.len() != expected_count {
                errors.push(format!(
                    "scores must contain exactly one cell per arm per criterion ({expected_count}, got {})",
                    items.len()
                ));
            }
            for (i, item) in items.iter().enumerate() {
                let what = format!("scores[{i}]");
                let Some(o) = item.as_object() else {
                    errors.push(format!("{what} must be an object"));
                    continue;
                };
                let arm = o
                    .get("arm")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                if !expected_arms.iter().any(|a| a == &arm) {
                    errors.push(format!("{what}.arm `{arm}` is not an assigned letter"));
                }
                let criterion = o
                    .get("criterion")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let scale = criteria.get(criterion.as_str()).map(|c| c.scale.as_slice());
                if scale.is_none() {
                    errors.push(format!(
                        "{what}.criterion `{criterion}` is not in the effective rubric"
                    ));
                }
                if !score_pairs.insert((arm.clone(), criterion.clone())) {
                    errors.push(format!(
                        "duplicate score for arm `{arm}`, criterion `{criterion}`"
                    ));
                }
                let score = o.get("score").and_then(|v| v.as_i64()).unwrap_or(i64::MIN);
                if let Some(scale) = scale {
                    if !scale.contains(&score) {
                        errors.push(format!(
                            "{what}.score {score} is outside the criterion scale"
                        ));
                    }
                } else if score == i64::MIN {
                    errors.push(format!("{what}.score must be an integer"));
                }
                let note = o.get("note").and_then(|v| v.as_str()).map(str::to_string);
                if note.as_ref().is_some_and(|n| n.chars().count() > 240) {
                    errors.push(format!("{what}.note must be at most 240 characters"));
                }
                let evidence = parse_anchor(
                    o.get("evidence"),
                    &format!("{what}.evidence"),
                    true,
                    &mut errors,
                );
                scores.push(Score {
                    arm,
                    criterion,
                    score,
                    evidence,
                    note,
                });
            }
        }
        Some(_) => errors.push("scores must be an array".into()),
        None => errors.push("missing `scores`".into()),
    }
    for arm in expected_arms {
        for criterion in effective {
            if !score_pairs.contains(&(arm.clone(), criterion.key.clone())) {
                errors.push(format!(
                    "missing score for arm `{arm}`, criterion `{}`",
                    criterion.key
                ));
            }
        }
    }

    let mut verdicts = Vec::new();
    match obj.get("verdicts") {
        Some(serde_json::Value::Array(items)) => {
            if items.len() != expected_arms.len() {
                errors.push(format!(
                    "verdicts must contain one entry per arm ({}, got {})",
                    expected_arms.len(),
                    items.len()
                ));
            }
            let mut seen = HashSet::new();
            for (i, item) in items.iter().enumerate() {
                let what = format!("verdicts[{i}]");
                let Some(o) = item.as_object() else {
                    errors.push(format!("{what} must be an object"));
                    continue;
                };
                let arm = o
                    .get("arm")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                if !expected_arms.iter().any(|a| a == &arm) {
                    errors.push(format!("{what}.arm `{arm}` is not an assigned letter"));
                }
                if !seen.insert(arm.clone()) {
                    errors.push(format!("duplicate verdict for arm `{arm}`"));
                }
                let score = o.get("score").and_then(|v| v.as_i64()).unwrap_or(i64::MIN);
                if score == i64::MIN {
                    errors.push(format!("{what}.score must be an integer"));
                }
                let strengths = string_list(
                    o.get("strengths"),
                    &format!("{what}.strengths"),
                    1,
                    6,
                    200,
                    &mut errors,
                );
                let weaknesses = string_list(
                    o.get("weaknesses"),
                    &format!("{what}.weaknesses"),
                    1,
                    6,
                    200,
                    &mut errors,
                );
                verdicts.push(Verdict {
                    arm,
                    score,
                    strengths,
                    weaknesses,
                });
            }
        }
        Some(_) => errors.push("verdicts must be an array".into()),
        None => errors.push("missing `verdicts`".into()),
    }
    for arm in expected_arms {
        if !verdicts.iter().any(|v| &v.arm == arm) {
            errors.push(format!("missing verdict for arm `{arm}`"));
        }
    }
    for verdict in &verdicts {
        let sum: i64 = scores
            .iter()
            .filter(|s| s.arm == verdict.arm && s.score != i64::MIN)
            .map(|s| s.score)
            .sum();
        if verdict.score != sum {
            errors.push(format!(
                "verdict for arm `{}` has score {} but its criterion scores sum to {sum}",
                verdict.arm, verdict.score
            ));
        }
    }

    let difference = match obj.get("difference") {
        Some(serde_json::Value::Object(o)) => {
            let exists = o.get("exists").and_then(|v| v.as_bool());
            if exists.is_none() {
                errors.push("difference.exists must be boolean".into());
            }
            let answer = o
                .get("answer")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            if answer.is_empty() {
                errors.push("difference.answer must be non-empty".into());
            } else if answer.chars().count() > 1200 {
                errors.push("difference.answer must be at most 1200 characters".into());
            }
            Difference {
                exists: exists.unwrap_or(false),
                answer,
            }
        }
        Some(_) => {
            errors.push("difference must be an object".into());
            Difference {
                exists: false,
                answer: String::new(),
            }
        }
        None => {
            errors.push("missing `difference`".into());
            Difference {
                exists: false,
                answer: String::new(),
            }
        }
    };

    if errors.is_empty() {
        Ok(Block {
            arms,
            rubric,
            approaches,
            scores,
            verdicts,
            difference,
        })
    } else {
        Err(errors)
    }
}

/// One unresolved evidence item, rendered into the fix request.
#[derive(Debug, Clone, PartialEq)]
pub struct BadAnchor {
    pub item: String,
    pub arm: String,
    pub kind: String,
    pub detail: String,
}

/// Why the derby block has to go back into the same session.
#[derive(Debug, Clone, PartialEq)]
pub enum FixRequest {
    NoBlock,
    Errors(Vec<String>),
    Anchors(Vec<BadAnchor>),
}

/// The same-session repair message, deliberately parallel to compare's.
pub fn fix_instruction(request: &FixRequest) -> String {
    match request {
        FixRequest::NoBlock => concat!(
            "Your reply did not contain a ```zori-derby block. Reply with your full analysis ",
            "and exactly one FULL ```zori-derby block in the required schema. Use the assigned ",
            "arm letters and echo the supplied effective rubric exactly."
        )
        .to_string(),
        FixRequest::Errors(errors) => {
            let mut s = String::from(
                "Your ```zori-derby block failed zori's validation. Reply with your full analysis \
                 and the FULL corrected ```zori-derby block. Validation errors:\n",
            );
            for error in errors {
                s.push_str("- ");
                s.push_str(error);
                s.push('\n');
            }
            s
        }
        FixRequest::Anchors(items) => {
            let mut s = String::from(
                "Your ```zori-derby block needs fixing — these evidence anchors could not be resolved:\n",
            );
            for item in items {
                s.push_str(&format!(
                    "- {} in arm {} ({}): {}\n",
                    item.item, item.arm, item.kind, item.detail
                ));
            }
            s.push_str(
                "\nRe-anchor each to a real hunk of that arm's diff, a verbatim quote from that arm's final report, \
                 or a listed metric key; reply with the FULL corrected ```zori-derby block; do not touch items that anchored.",
            );
            s
        }
    }
}

fn metric_allowed(metric: &str) -> bool {
    matches!(
        metric,
        "secs"
            | "attempts"
            | "nudges"
            | "retries"
            | "asks"
            | "timeouts"
            | "verdict"
            | "tokens.input"
            | "tokens.output"
            | "cost_usd"
            | "usage_source"
            | "check.exit_code"
            | "check.timed_out"
            | "check.flaky"
            | "diff.files"
            | "diff.additions"
            | "diff.deletions"
    )
}

fn hunk_intersects(anchor: &EvidenceAnchor, diff: &DiffStat) -> bool {
    let (Some(file), Some(lines)) = (&anchor.file, anchor.lines) else {
        return false;
    };
    diff.hunks
        .iter()
        .any(|h| &h.file == file && h.lines[0] <= lines[1] && lines[0] <= h.lines[1])
}

fn mark_resolved(anchor: &mut EvidenceAnchor, resolved: bool) {
    anchor.match_kind = Some(if resolved {
        AnchorMatch::Exact
    } else {
        AnchorMatch::None
    });
    anchor.score = Some(if resolved { 1.0 } else { 0.0 });
}

fn resolve_anchor(anchor: &mut EvidenceAnchor, arm: &ReportArm, run_root: &Path) -> bool {
    match anchor.kind {
        AnchorKind::Hunk => {
            let ok = hunk_intersects(anchor, &arm.diff);
            mark_resolved(anchor, ok);
            ok
        }
        AnchorKind::Metric => {
            let ok = anchor.metric.as_deref().is_some_and(metric_allowed);
            mark_resolved(anchor, ok);
            ok
        }
        AnchorKind::Quote => {
            let quote = anchor.quote.as_deref().unwrap_or("");
            let mut literal = quote.to_owned();
            for (name, alias) in aliases(arm, run_root) {
                literal = literal.replace(&alias, &name);
            }
            let a = compare::anchor(&literal, &arm.output);
            if a.match_kind != AnchorMatch::None && literal != quote {
                anchor.quote = Some(literal);
            }
            anchor.match_kind = Some(a.match_kind);
            anchor.score = Some(a.score);
            anchor.start = a.start;
            anchor.end = a.end;
            a.match_kind != AnchorMatch::None
        }
    }
}

fn describe_anchor(anchor: &EvidenceAnchor) -> String {
    match anchor.kind {
        AnchorKind::Hunk => format!(
            "hunk {}:{}-{}",
            anchor.file.as_deref().unwrap_or(""),
            anchor.lines.map(|l| l[0]).unwrap_or(0),
            anchor.lines.map(|l| l[1]).unwrap_or(0)
        ),
        AnchorKind::Quote => format!("quote \"{}\"", anchor.quote.as_deref().unwrap_or("")),
        AnchorKind::Metric => format!("metric `{}`", anchor.metric.as_deref().unwrap_or("")),
    }
}

/// Resolve every anchor in a schema-valid block against the frozen dossier.
/// Returned approaches/scores are clones carrying match tier and quote spans.
pub fn resolve(
    block: &Block,
    dossier: &Dossier,
    run_root: &Path,
) -> (Vec<Approach>, Vec<Score>, Vec<BadAnchor>) {
    let mut bad = Vec::new();
    let arm = |letter: &str| dossier.arms.iter().find(|a| a.letter == letter);
    let mut approaches = block.approaches.clone();
    for approach in &mut approaches {
        let ok = arm(&approach.arm)
            .is_some_and(|facts| resolve_anchor(&mut approach.anchor, facts, run_root));
        if !ok {
            bad.push(BadAnchor {
                item: format!("approach `{}` \"{}\"", approach.id, approach.title),
                arm: approach.arm.clone(),
                kind: "approach anchor".into(),
                detail: describe_anchor(&approach.anchor),
            });
        }
    }
    let mut scores = block.scores.clone();
    for score in &mut scores {
        let ok = arm(&score.arm)
            .is_some_and(|facts| resolve_anchor(&mut score.evidence, facts, run_root));
        if !ok {
            bad.push(BadAnchor {
                item: format!("score for `{}` / `{}`", score.arm, score.criterion),
                arm: score.arm.clone(),
                kind: "score evidence".into(),
                detail: describe_anchor(&score.evidence),
            });
        }
    }
    (approaches, scores, bad)
}

fn splitmix64(seed: &mut u64) -> u64 {
    *seed = seed.wrapping_add(0x9e37_79b9_7f4a_7c15);
    let mut z = *seed;
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

fn letter(index: usize) -> String {
    if index < 26 {
        return char::from(b'A' + index as u8).to_string();
    }
    format!(
        "{}{}",
        char::from(b'A' + ((index / 26) - 1) as u8),
        char::from(b'A' + (index % 26) as u8)
    )
}

/// Shuffle ids into stable blind letters. The seed is the first eight bytes
/// of sha256(prefix ∥ run_id ∥ sorted ids), so every judge on the same arm
/// set and reloads/repair rounds keep the same assignment.
fn blind_assign(prefix: &str, run_id: &str, mut deps: Vec<String>) -> Vec<DerbyBlinding> {
    use sha2::Digest;
    deps.sort();
    let digest = sha2::Sha256::digest(format!("{prefix}{run_id}{}", deps.join(",")).as_bytes());
    let mut seed = u64::from_be_bytes(digest[..8].try_into().expect("eight digest bytes"));
    for i in (1..deps.len()).rev() {
        let j = (splitmix64(&mut seed) % (i as u64 + 1)) as usize;
        deps.swap(i, j);
    }
    deps.into_iter()
        .enumerate()
        .map(|(i, dep)| DerbyBlinding {
            letter: letter(i),
            dep,
        })
        .collect()
}

/// Node-derby blinding: seed is run_id ∥ sorted depends_on, so every judge
/// on the same arm set shares one letter mapping (ADR derby-science).
pub fn blinding(run_id: &str, depends_on: &[String]) -> Vec<DerbyBlinding> {
    blind_assign("", run_id, depends_on.to_vec())
}

/// Run-derby blinding (ADR run-derby §3): the seed domain is
/// `run-derby` ∥ judge run id ∥ sorted compared run ids, so a run derby never
/// collides with a node derby's mapping and stays stable across repairs.
pub fn run_blinding(run_id: &str, run_ids: &[String]) -> Vec<DerbyBlinding> {
    blind_assign("run-derby:", run_id, run_ids.to_vec())
}

/// The blinding a derby judge task implies: run arms when `runs` is set,
/// node arms otherwise.
pub fn task_blinding(run_id: &str, task: &Task) -> Vec<DerbyBlinding> {
    let run_ids = task.run_arm_ids();
    if run_ids.is_empty() {
        blinding(run_id, &task.depends_on)
    } else {
        run_blinding(run_id, &run_ids)
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
struct WorktreeInfo {
    #[serde(default)]
    mode: Option<String>,
    #[serde(default)]
    branch: Option<String>,
    #[serde(default)]
    path: Option<PathBuf>,
    #[serde(default)]
    fallback: Option<String>,
}

fn read_worktree(run_root: &Path, dep: &str) -> Option<WorktreeInfo> {
    let path = run_root
        .join("tasks")
        .join(crate::artifacts::sanitize_component(dep))
        .join("worktree.json");
    serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()
}

fn worktree_path(run_root: &Path, info: &WorktreeInfo) -> Option<PathBuf> {
    let path = info.path.clone()?;
    Some(if path.is_absolute() {
        path
    } else {
        run_root.join(path)
    })
}

fn metric_secs(node: &TaskNode, now: u64) -> u64 {
    if !node.attempts.is_empty() {
        return node
            .attempts
            .iter()
            .map(|span| {
                let end = span.execution_ended_at.or(span.ended_at).unwrap_or(now);
                end.saturating_sub(span.started_at)
            })
            .sum();
    }
    match (node.started_at, node.finished_at) {
        (Some(start), Some(end)) => end.saturating_sub(start),
        (Some(start), None) => now.saturating_sub(start),
        _ => 0,
    }
}

/// The legacy-derived subset used until the runner's richer metrics field is
/// populated. Missing connector usage stays explicitly unavailable.
pub fn fallback_metrics(node: &TaskNode, now: u64) -> TaskMetrics {
    TaskMetrics {
        secs: metric_secs(node, now),
        attempts: node.attempts.len() as u32,
        nudges: node.nudges.len() as u32,
        retries: node
            .attempts
            .iter()
            .filter(|a| a.verdict.as_deref() == Some("retry"))
            .count() as u32,
        asks: node.questions.len() as u32,
        timeouts: 0,
        handoffs: 0,
        verdict: node.attempts.iter().rev().find_map(|a| a.verdict.clone()),
        tokens: None,
        cost_usd: None,
        usage_source: "none".into(),
        workspace_fallback: None,
        last_failure: None,
    }
}

fn metrics_for(node: Option<&TaskNode>, now: u64) -> TaskMetrics {
    match node {
        Some(n) => n
            .metrics
            .clone()
            .unwrap_or_else(|| fallback_metrics(n, now)),
        None => TaskMetrics {
            secs: 0,
            attempts: 0,
            nudges: 0,
            retries: 0,
            asks: 0,
            timeouts: 0,
            handoffs: 0,
            verdict: None,
            tokens: None,
            cost_usd: None,
            usage_source: "none".into(),
            workspace_fallback: None,
            last_failure: None,
        },
    }
}

fn check_green(check: &CheckResult) -> bool {
    check.ran && check.exit_code == Some(0) && !check.timed_out
}

fn median_u64(values: &mut [u64]) -> Option<u64> {
    if values.is_empty() {
        return None;
    }
    values.sort_unstable();
    let mid = values.len() / 2;
    Some(if values.len() % 2 == 1 {
        values[mid]
    } else {
        values[mid - 1].saturating_add(values[mid]) / 2
    })
}

fn median_f64(values: &mut [f64]) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    values.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let mid = values.len() / 2;
    Some(if values.len() % 2 == 1 {
        values[mid]
    } else {
        (values[mid - 1] + values[mid]) / 2.0
    })
}

/// Group blind letters into operator-labelled conditions, preserving first-seen
/// order. Arms without `condition` form one unnamed group so the judge still
/// sees which letters are replicates.
pub fn condition_groups(arms: &[ReportArm]) -> Vec<ConditionGroup> {
    let mut order = Vec::<String>::new();
    let mut index = HashMap::<String, usize>::new();
    let mut members = Vec::<Vec<&ReportArm>>::new();
    for arm in arms {
        let name = arm.condition.clone().unwrap_or_default();
        let at = match index.get(&name) {
            Some(&at) => at,
            None => {
                let at = members.len();
                index.insert(name.clone(), at);
                order.push(name.clone());
                members.push(Vec::new());
                at
            }
        };
        members[at].push(arm);
    }
    order
        .into_iter()
        .zip(members)
        .map(|(name, arms)| {
            let mut secs = arms.iter().map(|arm| arm.metrics.secs).collect::<Vec<_>>();
            let mut costs = arms
                .iter()
                .filter_map(|arm| arm.metrics.cost_usd)
                .collect::<Vec<_>>();
            ConditionGroup {
                trials: arms.len(),
                letters: arms.iter().map(|arm| arm.letter.clone()).collect(),
                check_passed: arms.iter().filter(|arm| check_green(&arm.check)).count(),
                check_total: arms.iter().filter(|arm| arm.check.ran).count(),
                median_secs: median_u64(&mut secs),
                median_cost_usd: median_f64(&mut costs),
                name,
            }
        })
        .collect()
}

pub(crate) fn dossier_base(run_root: &Path, derby_task: &Task) -> BTreeMap<String, String> {
    if !derby_task.run_arm_ids().is_empty() {
        // Run arms: the compared run's recorded base commits, keyed by run id.
        let runs_root = run_root
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| run_root.to_path_buf());
        return derby_task
            .run_arm_ids()
            .into_iter()
            .filter_map(|run_id| {
                let manifest = read_manifest(&runs_root.join(&run_id))?;
                let base = manifest
                    .base_commits
                    .values()
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(",");
                (!base.is_empty()).then_some((run_id, base))
            })
            .collect();
    }
    derby_task
        .depends_on
        .iter()
        .filter_map(|dep| {
            let path = run_root
                .join("tasks")
                .join(crate::artifacts::sanitize_component(dep))
                .join("base");
            let base = std::fs::read_to_string(path).ok()?.trim().to_string();
            (!base.is_empty()).then(|| (dep.clone(), base))
        })
        .collect()
}

pub(crate) fn check_repeat_count(task: &Task) -> u32 {
    task.check_repeats.unwrap_or(1).clamp(1, 10)
}

fn combine_check_results(results: Vec<CheckResult>) -> CheckResult {
    let mut repeats = Vec::new();
    let mut green = 0usize;
    let mut non_green = 0usize;
    let mut timed_out = false;
    let mut duration_secs = 0u64;
    let mut reason = None;
    for result in &results {
        if result.ran {
            repeats.push(CheckRepeat {
                exit_code: result.exit_code,
                timed_out: result.timed_out,
                duration_secs: result.duration_secs,
            });
            if result.exit_code == Some(0) && !result.timed_out {
                green += 1;
            } else {
                non_green += 1;
            }
        } else if reason.is_none() {
            reason = result.reason.clone();
        }
        timed_out |= result.timed_out;
        duration_secs = duration_secs.saturating_add(result.duration_secs);
    }
    let ran = !results.is_empty() && results.iter().all(|result| result.ran);
    let mut all_green = true;
    let mut first_bad = None;
    for result in results.iter().filter(|result| result.ran) {
        if result.exit_code == Some(0) && !result.timed_out {
            continue;
        }
        all_green = false;
        if let Some(code) = result.exit_code {
            if code != 0 && first_bad.is_none() {
                first_bad = Some(code);
            }
        }
    }
    let exit_code = if !ran {
        None
    } else if all_green {
        Some(0)
    } else {
        first_bad
    };
    let log_tail = results
        .iter()
        .rev()
        .find(|result| result.ran)
        .or_else(|| results.last())
        .map(|result| result.log_tail.clone())
        .unwrap_or_default();
    CheckResult {
        ran,
        exit_code,
        timed_out,
        duration_secs,
        log_tail,
        flaky: green > 0 && non_green > 0,
        repeats,
        reason: if ran { None } else { reason },
    }
}

/// Derive the contract's post-image hunk index from a unified patch. This is
/// primarily a fixture/test seam until the runner writes `result.json`; it is
/// intentionally small and handles ordinary same-path text patches.
pub fn hunk_index_from_patch(patch: &str) -> Vec<Hunk> {
    fn parse_range(text: &str) -> Option<(u32, u32)> {
        let mut parts = text.split(',');
        let start = parts.next()?.parse::<u32>().ok()?;
        let count = parts.next().map_or(Some(1), |s| s.parse::<u32>().ok())?;
        Some((start, count))
    }

    let mut out = Vec::new();
    let mut file: Option<String> = None;
    for line in patch.lines() {
        if let Some(rest) = line.strip_prefix("+++ ") {
            let name = rest.trim().strip_prefix("b/").unwrap_or(rest.trim());
            file = (name != "/dev/null").then(|| name.to_string());
            continue;
        }
        if !line.starts_with("@@ ") {
            continue;
        }
        let mut parts = line.split_whitespace();
        let _open = parts.next();
        let base_lines = parts
            .next()
            .and_then(|s| s.strip_prefix('-'))
            .and_then(parse_range)
            .map(|(first, n)| [first, first.saturating_add(n.saturating_sub(1))]);
        let Some(new) = parts.next().and_then(|s| s.strip_prefix('+')) else {
            continue;
        };
        let Some((start, count)) = parse_range(new) else {
            continue;
        };
        if count == 0 {
            continue;
        }
        if let Some(file) = &file {
            out.push(Hunk {
                base_lines,
                file: file.clone(),
                lines: [start, start + count - 1],
            });
        }
    }
    out
}

fn read_diff(run_root: &Path, dep: &str, patch: &str) -> DiffStat {
    let dir = run_root
        .join("tasks")
        .join(crate::artifacts::sanitize_component(dep));
    if let Ok(text) = std::fs::read_to_string(dir.join("result.json")) {
        if let Ok(diff) = serde_json::from_str::<DiffStat>(&text) {
            return diff;
        }
    }
    // Older or incomplete captures may still have anchorable patch text.
    // Without numstat, a missing measurement must not become a measured zero.
    DiffStat {
        hunks: hunk_index_from_patch(patch),
        ..Default::default()
    }
}

/// Diffstat derived from a `delta.patch` body: the runner only writes the
/// cumulative stat as `result.json`, so per-stage numbers are counted from
/// the patch text itself.
fn diffstat_from_patch(patch: &str) -> DiffStat {
    let mut paths = BTreeSet::new();
    let mut additions = 0u64;
    let mut deletions = 0u64;
    for line in patch.lines() {
        if let Some(rest) = line.strip_prefix("+++ ") {
            let name = rest.trim().strip_prefix("b/").unwrap_or(rest.trim());
            if name != "/dev/null" {
                paths.insert(name.to_string());
            }
            continue;
        }
        if line.starts_with("--- ") {
            continue;
        }
        if line.starts_with('+') {
            additions += 1;
            continue;
        }
        if line.starts_with('-') {
            deletions += 1;
        }
    }
    let files = paths.len() as u64;
    DiffStat {
        paths: paths.into_iter().collect(),
        files: Some(files),
        additions: Some(additions),
        deletions: Some(deletions),
        untracked: Vec::new(),
        hunks: hunk_index_from_patch(patch),
    }
}

fn truncate_chars(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let mut out: String = text.chars().take(max).collect();
    out.push('…');
    out
}

/// Transitive same-`arm` ancestors of a derby dependency, in
/// dependency-first order (ADR derby-pipeline §1.1). Empty when the sink
/// task carries no `arm` label — the arm stays a single node. The sink
/// itself is never a member; it is represented by the arm letter.
pub fn arm_member_ids(sink: &str, arm_tasks: &BTreeMap<String, Task>) -> Vec<String> {
    let Some(label) = arm_tasks.get(sink).and_then(|t| t.arm.clone()) else {
        return Vec::new();
    };
    fn visit(
        id: &str,
        sink: &str,
        label: &str,
        arm_tasks: &BTreeMap<String, Task>,
        seen: &mut HashSet<String>,
        out: &mut Vec<String>,
    ) {
        if !seen.insert(id.to_string()) {
            return;
        }
        let Some(task) = arm_tasks.get(id) else {
            return;
        };
        for dep in &task.depends_on {
            visit(dep, sink, label, arm_tasks, seen, out);
        }
        if id != sink && task.arm.as_deref() == Some(label) {
            out.push(id.to_string());
        }
    }
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    visit(sink, sink, &label, arm_tasks, &mut seen, &mut out);
    out
}

pub(crate) fn check_dir(run_root: &Path, judge: &str, dep: &str) -> PathBuf {
    run_root
        .join("tasks")
        .join(crate::artifacts::sanitize_component(judge))
        .join("checks")
        .join(crate::artifacts::sanitize_component(dep))
}

fn read_check(run_root: &Path, judge: &str, dep: &str) -> CheckResult {
    let path = check_dir(run_root, judge, dep).join("check.json");
    std::fs::read_to_string(path)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_else(|| CheckResult::not_run("no-check"))
}

fn read_branch(run_root: &Path, dep: &str, info: Option<&WorktreeInfo>) -> Option<String> {
    info.and_then(|i| i.branch.clone()).or_else(|| {
        std::fs::read_to_string(
            run_root
                .join("worktrees")
                .join(crate::artifacts::sanitize_component(dep))
                .join("branch"),
        )
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    })
}

fn effective_task_skills(flow: &Flow, task: Option<&Task>) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(task) = task {
        for name in crate::skills::effective(flow, task) {
            if !out.contains(&name) {
                out.push(name);
            }
        }
    }
    out
}

/// Gather the un-blinded facts for every dependency in blind-letter order.
/// Artifact files are read, never inferred from model prose. Missing worktree
/// artifacts simply yield an empty diff and a not-run check.
pub fn gather_arms(
    run_root: &Path,
    state: &RunState,
    derby_task: &Task,
    flow: &Flow,
    arm_tasks: &BTreeMap<String, Task>,
    blind: &[DerbyBlinding],
    now: u64,
) -> (Vec<ReportArm>, BTreeMap<String, String>) {
    let mut arms = Vec::new();
    let mut patches = BTreeMap::new();
    for assignment in blind {
        let dep = assignment.dep.as_str();
        let dir = run_root
            .join("tasks")
            .join(crate::artifacts::sanitize_component(dep));
        let bytes = std::fs::read(dir.join("result.patch")).unwrap_or_default();
        let patch = String::from_utf8_lossy(&bytes).into_owned();
        patches.insert(assignment.letter.clone(), patch.clone());
        let node = state.nodes.get(dep);
        let task = arm_tasks.get(dep);
        let info = read_worktree(run_root, dep);
        // Pipeline arms (ADR derby-pipeline): a sink task labelled `arm:`
        // expands into its same-label ancestor cone. Each stage contributes
        // bounded, blinded evidence; the sink itself stays the arm letter.
        let member_ids = arm_member_ids(dep, arm_tasks);
        let mut nodes = Vec::with_capacity(member_ids.len());
        let mut patch_total = 0usize;
        let mut member_patches = Vec::with_capacity(member_ids.len());
        for (index, member) in member_ids.iter().enumerate() {
            let dir = run_root
                .join("tasks")
                .join(crate::artifacts::sanitize_component(member));
            let bytes = std::fs::read(dir.join("delta.patch")).unwrap_or_default();
            let patch = String::from_utf8_lossy(&bytes).into_owned();
            patch_total += patch.len();
            member_patches.push(patch.clone());
            let mnode = state.nodes.get(member);
            let mtask = arm_tasks.get(member);
            let minfo = read_worktree(run_root, member);
            let mbranch = read_branch(run_root, member, minfo.as_ref());
            let mharness = mnode
                .map(|n| n.harness.clone())
                .or_else(|| mtask.map(|t| t.harness.clone()))
                .unwrap_or_default();
            let mmodel = mnode
                .and_then(|n| n.model.clone())
                .or_else(|| mtask.and_then(|t| t.model.clone()));
            let mskills = effective_task_skills(flow, mtask);
            let names = alias_names(
                member,
                &mharness,
                mmodel.as_deref(),
                &mskills,
                mbranch.as_deref(),
                run_root,
            );
            let raw = mnode.map(|n| n.output.clone()).unwrap_or_default();
            nodes.push(ArmNode {
                alias: format!("{}.{}", assignment.letter, index + 1),
                status: mnode.map(|n| n.status).unwrap_or(TaskStatus::Pending),
                metrics: metrics_for(mnode, now),
                diff: diffstat_from_patch(&patch),
                output: truncate_chars(&blind_text(raw.trim(), &names), ARM_NODE_OUTPUT_CHARS),
                patch: None,
                patch_truncated: false,
            });
        }
        if !nodes.is_empty() {
            let inline = patch_total <= ARM_PATCH_BUDGET_BYTES;
            for (arm_node, patch) in nodes.iter_mut().zip(member_patches) {
                if patch.is_empty() {
                    continue;
                }
                if inline {
                    arm_node.patch = Some(patch);
                } else {
                    arm_node.patch_truncated = true;
                }
            }
            let evidence: usize = nodes
                .iter()
                .map(|n| {
                    n.output.len()
                        + n.patch.as_deref().map_or(0, str::len)
                        + n.diff.hunks.len() * 96
                })
                .sum();
            if evidence > ARM_EVIDENCE_BUDGET_BYTES {
                for arm_node in &mut nodes {
                    arm_node.output =
                        truncate_chars(&arm_node.output, ARM_NODE_OUTPUT_BUDGET_CHARS);
                    arm_node.diff.hunks.truncate(ARM_HUNK_CATALOG_CAP);
                }
            }
        }
        arms.push(ReportArm {
            letter: assignment.letter.clone(),
            id: dep.to_string(),
            harness: node
                .map(|n| n.harness.clone())
                .or_else(|| task.map(|t| t.harness.clone()))
                .unwrap_or_default(),
            model: node
                .and_then(|n| n.model.clone())
                .or_else(|| task.and_then(|t| t.model.clone())),
            skills: effective_task_skills(flow, task),
            status: node.map(|n| n.status).unwrap_or(TaskStatus::Pending),
            branch: read_branch(run_root, dep, info.as_ref()),
            output: node.map(|n| n.output.clone()).unwrap_or_default(),
            turns: node.map(|n| n.turns.len()),
            metrics: metrics_for(node, now),
            diff: read_diff(run_root, dep, &patch),
            check: read_check(run_root, &derby_task.id, dep),
            condition: task.and_then(|t| {
                t.condition
                    .as_deref()
                    .map(str::trim)
                    .filter(|condition| !condition.is_empty())
                    .map(str::to_string)
            }),
            nodes,
            run: None,
            failed_nodes: 0,
            skipped_nodes: 0,
        });
    }
    debug_assert_eq!(arms.len(), derby_task.depends_on.len());
    (arms, patches)
}

/// Run-derby evidence budgets (ADR run-derby §2): every node of a compared
/// run contributes at most `RUN_NODE_OUTPUT_CHARS` of blinded output; the
/// synthesized arm report caps at `RUN_ARM_OUTPUT_CHARS`; each terminal
/// `result.patch` inlines up to `RUN_NODE_PATCH_CHARS` and the concatenation
/// stops at `RUN_ARM_PATCH_CHARS`.
pub const RUN_NODE_OUTPUT_CHARS: usize = 800;
pub const RUN_ARM_OUTPUT_CHARS: usize = 4 * 1024;
pub const RUN_NODE_PATCH_CHARS: usize = 32 * 1024;
pub const RUN_ARM_PATCH_CHARS: usize = 64 * 1024;

fn read_manifest(run_dir: &Path) -> Option<crate::artifacts::Manifest> {
    let text = std::fs::read_to_string(run_dir.join("manifest.json")).ok()?;
    serde_json::from_str(&text).ok()
}

/// Load a compared run's `state.json` when the console wrote one. Headless
/// `zori run` executions have no state file — the manifest plus attempt
/// artifacts carry enough for the dossier.
fn read_run_state(run_dir: &Path) -> Option<RunState> {
    let text = std::fs::read_to_string(run_dir.join("state.json")).ok()?;
    let mut state: RunState = serde_json::from_str(&text).ok()?;
    crate::state::hydrate_run_details_selective(run_dir, &mut state, None);
    Some(state)
}

fn latest_attempt(entry: &crate::artifacts::TaskEntry) -> Option<&crate::artifacts::AttemptRecord> {
    entry
        .attempts
        .values()
        .max_by_key(|a| (a.details.seq.unwrap_or(0), a.ended_at.unwrap_or(0)))
}

fn attempt_status(status: &str) -> TaskStatus {
    match status {
        "done" => TaskStatus::Done,
        "failed" => TaskStatus::Failed,
        "skipped" => TaskStatus::Skipped,
        "stopped" => TaskStatus::Stopped,
        _ => TaskStatus::Pending,
    }
}

fn manifest_metrics(entry: &crate::artifacts::TaskEntry) -> TaskMetrics {
    let attempts = entry.attempts.len() as u32;
    let secs = entry
        .attempts
        .values()
        .filter_map(|a| {
            a.ended_at
                .zip(a.started_at)
                .map(|(e, s)| e.saturating_sub(s))
        })
        .sum();
    TaskMetrics {
        secs,
        attempts,
        nudges: 0,
        retries: 0,
        asks: 0,
        timeouts: 0,
        handoffs: 0,
        verdict: None,
        tokens: None,
        cost_usd: None,
        usage_source: "none".into(),
        workspace_fallback: None,
        last_failure: None,
    }
}

/// Gather un-blinded run arms for a run-derby judge (ADR run-derby §2).
/// `run_root` is the JUDGE run's root; compared runs live next to it under
/// the same runs root. Missing manifests degrade to an explicit arm fact,
/// never a dossier failure.
pub fn gather_run_arms(
    run_root: &Path,
    derby_task: &Task,
    blind: &[DerbyBlinding],
    now: u64,
) -> (Vec<ReportArm>, BTreeMap<String, String>) {
    let runs_root = run_root
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| run_root.to_path_buf());
    let mut arms = Vec::new();
    let mut patches = BTreeMap::new();
    for assignment in blind {
        let run_id = assignment.dep.as_str();
        let run_dir = runs_root.join(run_id);
        let manifest = read_manifest(&run_dir);
        let state = read_run_state(&run_dir);
        let (nodes, _terminal, failed, skipped, status, output, diff, arm_patch) = match &manifest {
            Some(manifest) => run_arm_facts(&run_dir, manifest, state.as_ref(), assignment, now),
            None => (
                Vec::new(),
                Vec::new(),
                0,
                0,
                TaskStatus::Failed,
                "<run evidence unavailable: no readable manifest.json>".to_string(),
                DiffStat::default(),
                String::new(),
            ),
        };
        let mut check = read_check(run_root, &derby_task.id, run_id);
        if let Some(manifest) = &manifest {
            // The check ran inside the COMPARED run's worktree — its log can
            // name that run's paths, flow and harnesses, so blind it against
            // the compared run's identities, not the judge's.
            let mut names = vec![
                (run_id.to_string(), format!("<run-{}>", assignment.letter)),
                (manifest.flow_name.clone(), "<flow>".into()),
            ];
            if let Some(project) = &manifest.project_dir {
                names.push((project.display().to_string(), "<project>".into()));
            }
            for (task_id, entry) in &manifest.tasks {
                names.extend(alias_names(
                    task_id,
                    &entry.harness,
                    entry.model.as_deref(),
                    &[],
                    None,
                    &run_dir,
                ));
            }
            names.retain(|(name, _)| !name.is_empty());
            names.sort_by_key(|(name, _)| std::cmp::Reverse(name.len()));
            names.dedup_by(|a, b| a.0 == b.0);
            check.log_tail = blind_text(&check.log_tail, &names);
        }
        patches.insert(assignment.letter.clone(), arm_patch);
        let metrics = TaskMetrics {
            secs: nodes.iter().map(|n| n.metrics.secs).sum(),
            attempts: nodes.iter().map(|n| n.metrics.attempts).sum(),
            nudges: nodes.iter().map(|n| n.metrics.nudges).sum(),
            retries: nodes.iter().map(|n| n.metrics.retries).sum(),
            asks: nodes.iter().map(|n| n.metrics.asks).sum(),
            timeouts: nodes.iter().map(|n| n.metrics.timeouts).sum(),
            handoffs: nodes.iter().map(|n| n.metrics.handoffs).sum(),
            verdict: None,
            tokens: nodes
                .iter()
                .filter_map(|n| n.metrics.tokens.clone())
                .reduce(|mut a, b| {
                    a.input += b.input;
                    a.output += b.output;
                    a
                }),
            cost_usd: nodes
                .iter()
                .filter_map(|n| n.metrics.cost_usd)
                .reduce(|a, b| a + b),
            usage_source: if nodes.iter().any(|n| n.metrics.usage_source != "none") {
                "cli".into()
            } else {
                "none".into()
            },
            workspace_fallback: None,
            last_failure: None,
        };
        arms.push(ReportArm {
            letter: assignment.letter.clone(),
            id: run_id.to_string(),
            harness: manifest
                .as_ref()
                .map(|m| {
                    let mut hs: Vec<String> = m
                        .tasks
                        .values()
                        .map(|t| t.harness.clone())
                        .filter(|h| !h.is_empty())
                        .collect();
                    hs.sort();
                    hs.dedup();
                    hs.join("+")
                })
                .unwrap_or_default(),
            model: None,
            skills: Vec::new(),
            status,
            branch: None,
            output,
            turns: None,
            metrics,
            diff,
            check,
            condition: derby_task.run_arm_condition(run_id),
            nodes,
            run: Some(run_id.to_string()),
            failed_nodes: failed,
            skipped_nodes: skipped,
        });
    }
    (arms, patches)
}

/// Per-run facts shared by `gather_run_arms`: every node as an `ArmNode` in
/// manifest level order, plus the terminal-node aggregates for the arm.
#[allow(clippy::too_many_arguments)]
fn run_arm_facts(
    run_dir: &Path,
    manifest: &crate::artifacts::Manifest,
    state: Option<&RunState>,
    assignment: &DerbyBlinding,
    now: u64,
) -> (
    Vec<ArmNode>,
    Vec<String>,
    u32,
    u32,
    TaskStatus,
    String,
    DiffStat,
    String,
) {
    let letter = &assignment.letter;
    // Manifest level order (topological), deduplicated; tasks missing from
    // `levels` append sorted at the end.
    let mut order: Vec<String> = Vec::new();
    let mut seen = BTreeSet::new();
    for id in manifest.levels.iter().flatten() {
        if seen.insert(id.clone()) {
            order.push(id.clone());
        }
    }
    let mut extra: Vec<String> = manifest
        .tasks
        .keys()
        .filter(|id| !seen.contains(*id))
        .cloned()
        .collect();
    extra.sort();
    order.extend(extra);
    let depended: BTreeSet<&str> = manifest
        .tasks
        .values()
        .flat_map(|t| t.depends_on.iter().map(String::as_str))
        .collect();
    let terminal: Vec<String> = order
        .iter()
        .filter(|id| !depended.contains(id.as_str()))
        .cloned()
        .collect();
    let run_id = assignment.dep.as_str();
    let mut nodes = Vec::with_capacity(order.len());
    let mut failed = 0u32;
    let mut skipped = 0u32;
    let mut any_failed = false;
    let mut all_done = true;
    let mut outputs: Vec<String> = Vec::new();
    let mut paths = BTreeSet::new();
    let mut additions = 0u64;
    let mut deletions = 0u64;
    let mut hunks = Vec::new();
    let mut arm_patch = String::new();
    let mut patch_budget = RUN_ARM_PATCH_CHARS;
    for (index, id) in order.iter().enumerate() {
        let entry = manifest.tasks.get(id);
        let (harness, model) = entry
            .map(|e| (e.harness.clone(), e.model.clone()))
            .unwrap_or_default();
        let node_state = state.and_then(|s| s.nodes.get(id));
        let status = node_state
            .map(|n| n.status)
            .or_else(|| latest_attempt(entry?).map(|a| attempt_status(&a.status)))
            .unwrap_or(TaskStatus::Pending);
        match status {
            TaskStatus::Failed => {
                failed += 1;
                any_failed = true;
                all_done = false;
            }
            TaskStatus::Skipped => {
                skipped += 1;
                all_done = false;
            }
            TaskStatus::Done => {}
            _ => all_done = false,
        }
        let metrics = node_state
            .map(|n| metrics_for(Some(n), now))
            .or_else(|| entry.map(manifest_metrics))
            .unwrap_or_else(|| metrics_for(None, now));
        let alias = format!("{letter}.{}", index + 1);
        // Node evidence is blinded against the COMPARED run's own paths and
        // identities before it ever reaches the judge's dossier.
        let mut names = alias_names(id, &harness, model.as_deref(), &[], None, run_dir);
        names.push((run_id.to_string(), format!("<run-{letter}>")));
        names.push((manifest.flow_name.clone(), "<flow>".into()));
        if let Some(project) = &manifest.project_dir {
            names.push((project.display().to_string(), "<project>".into()));
        }
        names.retain(|(name, _)| !name.is_empty());
        names.sort_by_key(|(name, _)| std::cmp::Reverse(name.len()));
        let raw_output = node_state
            .map(|n| n.output.clone())
            .or_else(|| {
                latest_attempt(entry?)
                    .and_then(|a| a.out.as_ref())
                    .and_then(|out| {
                        std::fs::read(run_dir.join(&out.path))
                            .ok()
                            .map(|b| String::from_utf8_lossy(&b).into_owned())
                    })
            })
            .unwrap_or_default();
        let output = truncate_chars(
            &blind_text(raw_output.trim(), &names),
            RUN_NODE_OUTPUT_CHARS,
        );
        let delta_path = run_dir
            .join("tasks")
            .join(crate::artifacts::sanitize_component(id))
            .join("delta.patch");
        let diff = if delta_path.is_file() {
            let patch = std::fs::read_to_string(&delta_path).unwrap_or_default();
            diffstat_from_patch(&patch)
        } else {
            DiffStat::default()
        };
        nodes.push(ArmNode {
            alias: alias.clone(),
            status,
            metrics,
            diff,
            output: output.clone(),
            patch: None,
            patch_truncated: false,
        });
        if terminal.contains(id) {
            if !output.is_empty() {
                outputs.push(format!("[{alias}] {output}"));
            }
            let task_dir = run_dir
                .join("tasks")
                .join(crate::artifacts::sanitize_component(id));
            let result_path = task_dir.join("result.patch");
            if result_path.is_file() {
                let patch = std::fs::read_to_string(&result_path).unwrap_or_default();
                if !patch.trim().is_empty() {
                    let stat = diffstat_from_patch(&patch);
                    paths.extend(stat.paths.iter().cloned());
                    additions += stat.additions.unwrap_or(0);
                    deletions += stat.deletions.unwrap_or(0);
                    hunks.extend(stat.hunks);
                    if patch_budget > 0 {
                        if patch.len() <= RUN_NODE_PATCH_CHARS && patch.len() <= patch_budget {
                            arm_patch.push_str(&format!("# === {alias} ===\n{patch}\n"));
                            patch_budget = patch_budget.saturating_sub(patch.len());
                        } else {
                            arm_patch.push_str(&format!(
                                "# === {alias} === patch omitted: exceeds the {}-byte stage budget\n",
                                RUN_NODE_PATCH_CHARS
                            ));
                        }
                    }
                }
            }
        }
    }
    if patch_budget == 0 && !arm_patch.is_empty() {
        arm_patch.push_str("# === truncated: run arm patch budget exceeded ===\n");
    }
    let status = state
        .map(|s| match s.status {
            crate::state::RunStatus::Completed => TaskStatus::Done,
            crate::state::RunStatus::Failed => TaskStatus::Failed,
            crate::state::RunStatus::Stopped => TaskStatus::Stopped,
            _ => TaskStatus::Pending,
        })
        .unwrap_or(if any_failed {
            TaskStatus::Failed
        } else if all_done && !order.is_empty() {
            TaskStatus::Done
        } else {
            TaskStatus::Pending
        });
    let output = truncate_chars(&outputs.join("\n\n"), RUN_ARM_OUTPUT_CHARS);
    let file_count = paths.len() as u64;
    let diff = DiffStat {
        paths: paths.into_iter().collect(),
        files: Some(file_count),
        additions: Some(additions),
        deletions: Some(deletions),
        untracked: Vec::new(),
        hunks,
    };
    (
        nodes, terminal, failed, skipped, status, output, diff, arm_patch,
    )
}

fn check_timeout() -> u64 {
    std::env::var(CHECK_SECS_ENV)
        .ok()
        .and_then(|s| s.parse::<u64>().ok())
        .filter(|n| *n > 0)
        .unwrap_or(DEFAULT_CHECK_SECS)
}

pub(crate) fn tail_log(bytes: &[u8]) -> String {
    let start = bytes.len().saturating_sub(16 * 1024);
    let mut text = String::from_utf8_lossy(&bytes[start..]).into_owned();
    let lines: Vec<_> = text.lines().collect();
    if lines.len() > 200 {
        text = lines[lines.len() - 200..].join("\n");
        if bytes.ends_with(b"\n") {
            text.push('\n');
        }
    }
    text
}

async fn run_arm_checks(
    stop: &StopSet,
    run_root: &Path,
    judge: &Task,
    timeout_secs: u64,
) -> anyhow::Result<()> {
    let command = judge
        .check
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    for dep in &judge.depends_on {
        let info = read_worktree(run_root, dep);
        let check = match (command, info) {
            (None, _) => CheckResult::not_run("no-check"),
            (Some(command), Some(info))
                if info.mode.as_deref() == Some("worktree") && info.fallback.is_none() =>
            {
                match worktree_path(run_root, &info).filter(|p| p.is_dir()) {
                    Some(cwd) => {
                        let mut results = Vec::new();
                        for _ in 0..check_repeat_count(judge) {
                            let result = run_check_command(command, &cwd, timeout_secs, stop).await;
                            let incomplete = !result.ran;
                            results.push(result);
                            if incomplete {
                                break;
                            }
                        }
                        combine_check_results(results)
                    }
                    None => CheckResult::not_run("worktree-missing"),
                }
            }
            _ => CheckResult::not_run("not-a-worktree"),
        };
        // Each judge owns its check facts. Keep the latest result beside the
        // arm as well for operators inspecting the run directory.
        let json = serde_json::to_vec_pretty(&check)?;
        for dir in [
            check_dir(run_root, &judge.id, dep),
            run_root
                .join("tasks")
                .join(crate::artifacts::sanitize_component(dep)),
        ] {
            std::fs::create_dir_all(&dir)?;
            crate::artifacts::write_atomic(&dir.join("check.json"), &json)?;
            crate::artifacts::write_atomic(&dir.join("check.log"), check.log_tail.as_bytes())?;
        }
    }
    // Run-derby arms: the check command runs once per compared RUN, inside a
    // still-present terminal-node worktree of that run (ADR run-derby §4).
    if !judge.runs.is_empty() {
        let runs_root = run_root
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| run_root.to_path_buf());
        for entry in &judge.runs {
            let run_id = entry
                .split_once('=')
                .map(|(id, _)| id)
                .unwrap_or(entry)
                .trim()
                .to_string();
            let check = match command {
                None => CheckResult::not_run("no-check"),
                Some(command) => match run_check_worktree(&runs_root, &run_id) {
                    Some(cwd) => {
                        let mut results = Vec::new();
                        for _ in 0..check_repeat_count(judge) {
                            let result = run_check_command(command, &cwd, timeout_secs, stop).await;
                            let incomplete = !result.ran;
                            results.push(result);
                            if incomplete {
                                break;
                            }
                        }
                        combine_check_results(results)
                    }
                    None => CheckResult::not_run("worktree-gone"),
                },
            };
            let json = serde_json::to_vec_pretty(&check)?;
            let dir = check_dir(run_root, &judge.id, &run_id);
            std::fs::create_dir_all(&dir)?;
            crate::artifacts::write_atomic(&dir.join("check.json"), &json)?;
            crate::artifacts::write_atomic(&dir.join("check.log"), check.log_tail.as_bytes())?;
        }
    }
    Ok(())
}

/// Operator-facing patch bundle for one compared run: every terminal node's
/// `result.patch` concatenated with node-id headers. Used by the derby
/// endpoint's `part=patch` view — unblinded, since the operator owns both runs.
pub fn run_arm_patch_bundle(run_dir: &Path) -> Option<String> {
    let manifest = read_manifest(run_dir)?;
    let depended: BTreeSet<&str> = manifest
        .tasks
        .values()
        .flat_map(|t| t.depends_on.iter().map(String::as_str))
        .collect();
    let mut order: Vec<&String> = manifest.levels.iter().flatten().collect();
    order.sort();
    order.dedup();
    let mut out = String::new();
    for id in order {
        if depended.contains(id.as_str()) {
            continue;
        }
        let path = run_dir
            .join("tasks")
            .join(crate::artifacts::sanitize_component(id))
            .join("result.patch");
        let patch = std::fs::read_to_string(path).unwrap_or_default();
        if patch.trim().is_empty() {
            continue;
        }
        out.push_str(&format!("# === {id} ===\n{patch}\n"));
    }
    (!out.is_empty()).then_some(out)
}

/// The first still-existing terminal-node worktree of a compared run — the
/// cwd a run-derby's `check:` command executes in. `None` means every
/// terminal worktree is gone (e.g. `zori clean` ran), which is reported as
/// `worktree-gone`, not a check failure.
fn run_check_worktree(runs_root: &Path, run_id: &str) -> Option<PathBuf> {
    let run_dir = runs_root.join(run_id);
    let manifest = read_manifest(&run_dir)?;
    let depended: BTreeSet<&str> = manifest
        .tasks
        .values()
        .flat_map(|t| t.depends_on.iter().map(String::as_str))
        .collect();
    let mut order: Vec<String> = Vec::new();
    let mut seen = BTreeSet::new();
    for id in manifest.levels.iter().flatten() {
        if seen.insert(id.clone()) {
            order.push(id.clone());
        }
    }
    let mut extra: Vec<String> = manifest
        .tasks
        .keys()
        .filter(|id| !seen.contains(*id))
        .cloned()
        .collect();
    extra.sort();
    order.extend(extra);
    for id in order {
        if depended.contains(id.as_str()) {
            continue;
        }
        // Prefer the recorded worktree.json (it may point anywhere, incl.
        // absolute paths); fall back to the conventional worktrees/<id>.
        let info_path = run_dir
            .join("tasks")
            .join(crate::artifacts::sanitize_component(&id))
            .join("worktree.json");
        if let Some(info) = std::fs::read_to_string(&info_path)
            .ok()
            .and_then(|text| serde_json::from_str::<WorktreeInfo>(&text).ok())
            .filter(|info| info.mode.as_deref() == Some("worktree") && info.fallback.is_none())
        {
            if let Some(dir) = worktree_path(&run_dir, &info).filter(|p| p.is_dir()) {
                return Some(dir);
            }
        }
        let dir = run_dir
            .join("worktrees")
            .join(crate::artifacts::sanitize_component(&id));
        if dir.is_dir() {
            return Some(dir);
        }
    }
    None
}

/// Run the deterministic pre-step: objective checks first, then the artifact
/// dossier the blind judge will see. It is deliberately total — a broken or
/// missing arm becomes explicit facts, never a derby-node failure.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn prepare_dossier(
    stop: &StopSet,
    run_root: &Path,
    run_id: &str,
    derby_task: &Task,
    flow: &Flow,
    state: &RunState,
    arm_tasks: &BTreeMap<String, Task>,
    now: u64,
) -> anyhow::Result<Dossier> {
    let blind = task_blinding(run_id, derby_task);
    let timeout_secs = check_timeout();
    let command = derby_task
        .check
        .as_deref()
        .map(str::trim)
        .filter(|c| !c.is_empty())
        .map(str::to_string);
    run_arm_checks(stop, run_root, derby_task, timeout_secs).await?;
    let (arms, patches) = if derby_task.run_arm_ids().is_empty() {
        gather_arms(run_root, state, derby_task, flow, arm_tasks, &blind, now)
    } else {
        gather_run_arms(run_root, derby_task, &blind, now)
    };
    let overlap = overlap(&arms);
    let conditions = condition_groups(&arms);
    let base = dossier_base(run_root, derby_task);
    let ran = arms.iter().any(|arm| arm.check.ran);
    let kind = dossier_kind(derby_task, &arms);
    let evidence = evidence_fingerprint(run_root, state, derby_task, arm_tasks);
    Ok(Dossier {
        arms,
        patches,
        overlap,
        rubric: effective_rubric(derby_task.in_text(), kind),
        blinding: blind,
        check: ReportCheck {
            ran,
            command,
            timeout_secs,
            repeats: check_repeat_count(derby_task),
        },
        conditions,
        base,
        zori: env!("CARGO_PKG_VERSION").to_string(),
        evidence,
    })
}

/// Hash the exact arm evidence the dossier is built from: the cumulative
/// patch artifact on disk, the participant's final output in the run state,
/// and how many attempts the participant has burned through. The attempt
/// count is what catches a rerun whose visible outputs happen to be
/// identical: the objective check runs inside the arm's worktree, where
/// ignored files invisible to both the patch and the output still change
/// the verdict — so any new attempt must rebuild the dossier (and re-run
/// the check) rather than reuse the frozen one.
pub(crate) fn evidence_fingerprint(
    run_root: &Path,
    state: &crate::state::RunState,
    derby_task: &Task,
    arm_tasks: &BTreeMap<String, Task>,
) -> BTreeMap<String, String> {
    use sha2::Digest;
    let mut out = BTreeMap::new();
    if !derby_task.run_arm_ids().is_empty() {
        // Run arms fingerprint the COMPARED runs' manifests, states and
        // per-node patch artifacts — everything `gather_run_arms` reads.
        let runs_root = run_root
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| run_root.to_path_buf());
        for run_id in derby_task.run_arm_ids() {
            let dir = runs_root.join(&run_id);
            let mut hash = sha2::Sha256::new();
            for name in ["manifest.json", "state.json"] {
                hash.update(std::fs::read(dir.join(name)).unwrap_or_default());
                hash.update([0]);
            }
            let tasks_dir = dir.join("tasks");
            if let Ok(entries) = std::fs::read_dir(&tasks_dir) {
                let mut names: Vec<_> = entries.flatten().map(|e| e.file_name()).collect();
                names.sort();
                for name in names {
                    for file in ["result.patch", "delta.patch"] {
                        hash.update(
                            std::fs::read(tasks_dir.join(&name).join(file)).unwrap_or_default(),
                        );
                        hash.update([0]);
                    }
                }
            }
            // The judge's own run/condition labels shape the dossier's trial
            // grouping — editing them after a freeze must rebuild it.
            for entry in &derby_task.runs {
                hash.update(entry.as_bytes());
                hash.update([0]);
            }
            for (run_id, condition) in &derby_task.run_conditions {
                hash.update(run_id.as_bytes());
                hash.update([0]);
                hash.update(condition.as_bytes());
                hash.update([0]);
            }
            out.insert(run_id, format!("{:x}", hash.finalize()));
        }
        return out;
    }
    for dep in &derby_task.depends_on {
        let dir = run_root
            .join("tasks")
            .join(crate::artifacts::sanitize_component(dep));
        let patch = std::fs::read(dir.join("result.patch")).unwrap_or_default();
        let node = state.nodes.get(dep);
        let output = node.map(|n| n.output.as_str()).unwrap_or("");
        let attempts = node.map(|n| n.attempts.len() as u64).unwrap_or(0);
        // The arm label and member count shape the dossier structure itself:
        // editing `arm:` on a stage changes what the judge sees even when the
        // sink's own patch and output stay byte-identical.
        let arm_label = arm_tasks
            .get(dep)
            .and_then(|t| t.arm.clone())
            .unwrap_or_default();
        let members = arm_member_ids(dep, arm_tasks).len() as u64;
        // `condition:` feeds the trial grouping the judge sees, so relabelling
        // an arm after a freeze must rebuild the dossier too.
        let condition = arm_tasks
            .get(dep)
            .and_then(|t| t.condition.clone())
            .unwrap_or_default();
        let mut hash = sha2::Sha256::new();
        hash.update(&patch);
        hash.update([0]);
        hash.update(output.as_bytes());
        hash.update([0]);
        hash.update(attempts.to_le_bytes());
        hash.update(arm_label.as_bytes());
        hash.update([0]);
        hash.update(members.to_le_bytes());
        hash.update(condition.as_bytes());
        hash.update([0]);
        out.insert(dep.clone(), format!("{:x}", hash.finalize()));
    }
    out
}

/// A frozen dossier may prime a handoff continuation only while it still
/// describes the participants and the judge's own settings. A dossier frozen
/// before fingerprints existed counts as stale: rebuilding is always safe,
/// while silently judging superseded evidence is not.
pub(crate) fn frozen_dossier_current(
    dossier: &Dossier,
    run_root: &Path,
    state: &crate::state::RunState,
    derby_task: &Task,
    arm_tasks: &BTreeMap<String, Task>,
) -> bool {
    if dossier.evidence.is_empty() {
        return false;
    }
    let kind = dossier_kind(derby_task, &dossier.arms);
    if dossier.rubric != effective_rubric(derby_task.in_text(), kind) {
        return false;
    }
    let command = derby_task
        .check
        .as_deref()
        .map(str::trim)
        .filter(|c| !c.is_empty())
        .map(str::to_string);
    if dossier.check.command != command {
        return false;
    }
    if dossier.check.repeats != check_repeat_count(derby_task) {
        return false;
    }
    if dossier.conditions != condition_groups(&dossier.arms) {
        return false;
    }
    evidence_fingerprint(run_root, state, derby_task, arm_tasks) == dossier.evidence
}

fn metric_text(value: Option<&serde_json::Value>) -> String {
    match value {
        None | Some(serde_json::Value::Null) => "n/a".into(),
        Some(serde_json::Value::String(s)) => s.clone(),
        Some(v) => v.to_string(),
    }
}

fn metric_json(arm: &ReportArm) -> serde_json::Value {
    serde_json::to_value(&arm.metrics).unwrap_or_else(|_| serde_json::json!({}))
}

fn metric_value(arm: &ReportArm, key: &str) -> Option<serde_json::Value> {
    let metrics = metric_json(arm);
    let diff = serde_json::to_value(&arm.diff).ok()?;
    let check = serde_json::to_value(&arm.check).ok()?;
    match key {
        "check.exit_code" => check.get("exit_code").cloned(),
        "check.timed_out" => check.get("timed_out").cloned(),
        "check.flaky" => check.get("flaky").cloned(),
        "diff.files" => diff.get("files").cloned(),
        "diff.additions" => diff.get("additions").cloned(),
        "diff.deletions" => diff.get("deletions").cloned(),
        _ => {
            let mut cur = &metrics;
            for part in key.split('.') {
                cur = cur.get(part)?;
            }
            Some(cur.clone())
        }
    }
}

/// Redactions apply to prose/logs. Patches and hunk paths stay literal so
/// that the judge can inspect source code and cite real file names.
fn alias_names(
    id: &str,
    harness: &str,
    model: Option<&str>,
    skills: &[String],
    branch: Option<&str>,
    root: &Path,
) -> Vec<(String, String)> {
    let checkout = root
        .join("worktrees")
        .join(crate::artifacts::sanitize_component(id));
    let mut names = vec![
        (checkout.display().to_string(), "<worktree>".into()),
        (root.display().to_string(), "<run>".into()),
        (id.to_string(), "<node>".into()),
        (harness.to_string(), "<harness>".into()),
    ];
    if let Some(model) = model {
        names.push((model.to_string(), "<model>".into()));
    }
    if let Some(branch) = branch {
        names.push((branch.to_string(), "<branch>".into()));
    }
    names.extend(
        skills
            .iter()
            .enumerate()
            .map(|(i, skill)| (skill.clone(), format!("<skill-{}>", i + 1))),
    );
    names.retain(|(name, _)| !name.is_empty());
    names.sort_by_key(|(name, _)| std::cmp::Reverse(name.len()));
    names
}

fn aliases(arm: &ReportArm, root: &Path) -> Vec<(String, String)> {
    let mut names = alias_names(
        &arm.id,
        &arm.harness,
        arm.model.as_deref(),
        &arm.skills,
        arm.branch.as_deref(),
        root,
    );
    if let Some(run) = &arm.run {
        // A run arm's id IS the compared run id: mask it as `<run-L>` rather
        // than the node-arm `<node>` token.
        names.retain(|(name, _)| name != &arm.id && name != run);
        names.push((run.clone(), format!("<run-{}>", arm.letter)));
        names.sort_by_key(|(name, _)| std::cmp::Reverse(name.len()));
    }
    names
}

fn blind_text(text: &str, names: &[(String, String)]) -> String {
    let mut out = String::new();
    let word = |c: char| c.is_alphanumeric() || c == '_';
    let mut start = 0;
    while start < text.len() {
        let rest = &text[start..];
        let preceding = text[..start].chars().next_back().is_some_and(word);
        if let Some((name, alias)) = names.iter().find(|(name, _)| {
            rest.starts_with(name)
                && !(preceding && name.starts_with(word))
                && !(name.ends_with(word) && rest[name.len()..].starts_with(word))
        }) {
            out.push_str(alias);
            start += name.len();
        } else {
            let c = rest.chars().next().expect("nonempty suffix");
            out.push(c);
            start += c.len_utf8();
        }
    }
    out
}

/// Render the deterministic blind dossier sections. The returned text starts
/// with a heading and contains no dependency id, harness, model, skill list or
/// branch name as metadata; evidence is attributed only to blind letters.
pub fn prompt_sections(dossier: &Dossier, run_root: &Path) -> String {
    let mut s = String::from("\n\n# Derby evidence\n\n");
    s.push_str("The arms are blind. Use only the aliases and evidence below; do not guess harness, model, or skill identity.\n\n");
    s.push_str("## Effective rubric — echo this JSON exactly\n\n```json\n");
    s.push_str(&serde_json::to_string_pretty(&dossier.rubric).unwrap_or_else(|_| "[]".into()));
    s.push_str("\n```\n\n## Arm order\n\n");
    s.push_str(
        &dossier
            .blinding
            .iter()
            .map(|b| b.letter.clone())
            .collect::<Vec<_>>()
            .join(", "),
    );
    if !dossier.conditions.is_empty() {
        s.push_str("\n\n## Trial groups\n\n");
        for (index, group) in dossier.conditions.iter().enumerate() {
            let trials = group.trials;
            let noun = if trials == 1 { "trial" } else { "trials" };
            let check = if group.check_total == 0 {
                "check n/a".to_string()
            } else if group.check_total == trials && group.check_passed == group.check_total {
                "check green".to_string()
            } else {
                format!("check {}/{} green", group.check_passed, group.check_total)
            };
            let secs = group
                .median_secs
                .map(|secs| format!("median secs {secs}"))
                .unwrap_or_else(|| "median secs n/a".to_string());
            let cost = group
                .median_cost_usd
                .map(|cost| format!("median cost ${cost:.2}"))
                .unwrap_or_else(|| "median cost n/a".to_string());
            s.push_str(&format!(
                "- group {} ({} {}): {} — {}, {}, {}\n",
                index + 1,
                trials,
                noun,
                group.letters.join(", "),
                check,
                secs,
                cost
            ));
        }
    }
    s.push_str("\n\n## File overlap\n\n```json\n");
    s.push_str(&serde_json::to_string_pretty(&dossier.overlap).unwrap_or_else(|_| "{}".into()));
    s.push_str("\n```\n");
    let group_index = dossier
        .conditions
        .iter()
        .enumerate()
        .flat_map(|(index, group)| {
            group
                .letters
                .iter()
                .map(move |letter| (letter.as_str(), index + 1))
        })
        .collect::<HashMap<_, _>>();
    for arm in &dossier.arms {
        s.push_str(&format!("\n\n# Arm {}\n\n", arm.letter));
        s.push_str("## Final report (agent claim, not a measured fact)\n\n");
        if arm.output.trim().is_empty() {
            s.push_str("<empty final report>\n");
        } else {
            s.push_str(&blind_text(arm.output.trim_end(), &aliases(arm, run_root)));
        }
        s.push_str("\n\n## Facts, measured by zori — not the agents\n\n");
        if let (Some(files), Some(added), Some(deleted)) =
            (arm.diff.files, arm.diff.additions, arm.diff.deletions)
        {
            let untracked = if arm.diff.untracked.is_empty() {
                "none".into()
            } else {
                arm.diff.untracked.join(", ")
            };
            s.push_str(&format!("- diff: {files} files, {added} additions, {deleted} deletions; untracked: {untracked}\n"));
        } else {
            s.push_str("- diff stat: unavailable\n");
        }
        let repeats = if arm.check.repeats.is_empty() {
            "n/a".to_string()
        } else {
            let codes = arm
                .check
                .repeats
                .iter()
                .map(|repeat| {
                    repeat
                        .exit_code
                        .map(|code| code.to_string())
                        .unwrap_or_else(|| "null".into())
                })
                .collect::<Vec<_>>()
                .join(",");
            format!("{} [{}]", arm.check.repeats.len(), codes)
        };
        s.push_str(&format!(
            "- check: ran={} exit_code={} timed_out={} duration_secs={} flaky={} repeats={}\n",
            arm.check.ran,
            arm.check
                .exit_code
                .map(|c| c.to_string())
                .unwrap_or_else(|| "null".into()),
            arm.check.timed_out,
            arm.check.duration_secs,
            arm.check.flaky,
            repeats
        ));
        if let Some(reason) = &arm.check.reason {
            s.push_str(&format!("- check not run reason: {reason}\n"));
        }
        if let Some(group) = group_index.get(arm.letter.as_str()) {
            s.push_str(&format!("- condition group: {group}\n"));
        }
        if arm.run.is_some() {
            s.push_str(&format!(
                "- run nodes: {} failed, {} skipped\n",
                arm.failed_nodes, arm.skipped_nodes
            ));
        }
        s.push_str("\nMetrics table:\n\n| key | value |\n|---|---|\n");
        for key in [
            "secs",
            "attempts",
            "nudges",
            "retries",
            "asks",
            "timeouts",
            "verdict",
            "tokens.input",
            "tokens.output",
            "cost_usd",
            "check.flaky",
        ] {
            s.push_str(&format!(
                "| `{key}` | {} |\n",
                metric_text(metric_value(arm, key).as_ref())
            ));
        }
        let reported = if arm.metrics.usage_source == "none" {
            "n/a"
        } else {
            "CLI-reported"
        };
        s.push_str(&format!("| `usage_source` | {reported} |\n"));
        s.push_str("\nHunk catalog (copy whole rows for hunk anchors):\n\n");
        if arm.diff.hunks.is_empty() {
            s.push_str("- <no text hunks>\n");
        } else {
            for h in &arm.diff.hunks {
                s.push_str(&format!("- `{}:{}-{}`\n", h.file, h.lines[0], h.lines[1]));
            }
        }
        s.push_str("\nCheck log tail:\n\n```text\n");
        s.push_str(blind_text(&arm.check.log_tail, &aliases(arm, run_root)).trim_end());
        s.push_str("\n```\n\nFull patch:\n\n```diff\n");
        s.push_str(
            dossier
                .patches
                .get(&arm.letter)
                .map(String::as_str)
                .unwrap_or("")
                .trim_end(),
        );
        s.push_str("\n```\n");
        if !arm.nodes.is_empty() {
            if arm.run.is_some() {
                s.push_str(
                    "\n## Run nodes (topological order; the arm letter is the whole compared run)\n\n",
                );
            } else {
                s.push_str(
                    "\n## Pipeline stages (topological order; the arm letter is the sink node)\n\n",
                );
            }
            for stage in &arm.nodes {
                let cost = stage
                    .metrics
                    .cost_usd
                    .map(|cost| format!("${cost:.2}"))
                    .unwrap_or_else(|| "n/a".into());
                s.push_str(&format!(
                    "### {} — status {:?}, secs {}, attempts {}, cost {}\n\n",
                    stage.alias, stage.status, stage.metrics.secs, stage.metrics.attempts, cost
                ));
                if let (Some(files), Some(added), Some(deleted)) =
                    (stage.diff.files, stage.diff.additions, stage.diff.deletions)
                {
                    s.push_str(&format!(
                        "- diff: {files} files, {added} additions, {deleted} deletions\n"
                    ));
                } else {
                    s.push_str("- diff stat: unavailable\n");
                }
                if !stage.diff.hunks.is_empty() {
                    s.push_str("hunks:\n\n");
                    for h in stage.diff.hunks.iter().take(ARM_HUNK_CATALOG_CAP) {
                        s.push_str(&format!("- `{}:{}-{}`\n", h.file, h.lines[0], h.lines[1]));
                    }
                    if stage.diff.hunks.len() > ARM_HUNK_CATALOG_CAP {
                        s.push_str(&format!(
                            "- <{} more hunks omitted>\n",
                            stage.diff.hunks.len() - ARM_HUNK_CATALOG_CAP
                        ));
                    }
                }
                s.push_str("\nStage output (agent claim):\n\n```text\n");
                s.push_str(stage.output.trim_end());
                s.push_str("\n```\n");
                match &stage.patch {
                    Some(patch) => {
                        s.push_str("\nStage patch (delta vs its inputs):\n\n```diff\n");
                        s.push_str(patch.trim_end());
                        s.push_str("\n```\n");
                    }
                    None if stage.patch_truncated => {
                        s.push_str("\nStage patch: truncated to fit the dossier budget\n");
                    }
                    None => s.push_str("\nStage patch: none\n"),
                }
            }
        }
    }
    s
}

fn delta(arms: &[ReportArm]) -> Option<Delta> {
    let mut found: Option<Delta> = None;
    for (i, a) in arms.iter().enumerate() {
        for b in arms.iter().skip(i + 1) {
            let mut factors = Vec::new();
            if a.harness != b.harness {
                factors.push("harness");
            }
            if a.model != b.model {
                factors.push("model");
            }
            if a.skills != b.skills {
                factors.push("skills");
            }
            if factors.len() != 1 {
                continue;
            }
            let factor = factors[0].to_string();
            let value = |arm: &ReportArm| match factor.as_str() {
                "harness" => serde_json::json!(arm.harness),
                "model" => serde_json::json!(arm.model),
                _ => serde_json::json!(arm.skills),
            };
            let values =
                BTreeMap::from([(a.letter.clone(), value(a)), (b.letter.clone(), value(b))]);
            let candidate = Delta { factor, values };
            if found.is_some() {
                return None;
            }
            found = Some(candidate);
        }
    }
    found
}

/// Enforce the measurable condition attached to the default completion score.
/// An operator can replace that scale label in the effective rubric.
pub(crate) fn parse_dossier_block(text: &str, dossier: &Dossier) -> Result<Block, Vec<String>> {
    let letters = dossier
        .arms
        .iter()
        .map(|a| a.letter.clone())
        .collect::<Vec<_>>();
    let block = parse(text, &letters, &dossier.rubric)?;
    // The measurable completion criterion is whichever default (or pipeline)
    // key carries a "check green" label at score 2. Run derby's
    // `artifact-correctness` joins the gate only when a check actually ran —
    // `--check` is optional there, and "check green when run" must not make
    // score 2 unreachable without one.
    let any_check_ran = dossier.arms.iter().any(|a| a.check.ran);
    let completion_key = dossier
        .rubric
        .iter()
        .find(|r| {
            let gated = matches!(r.key.as_str(), "task-solved" | "pipeline-solved")
                || (r.key == "artifact-correctness" && any_check_ran);
            gated && r.labels.get("2").is_some_and(|s| s.contains("check green"))
        })
        .map(|r| r.key.clone());
    if let Some(key) = completion_key {
        let mut errors = Vec::new();
        for arm in &dossier.arms {
            let green = arm.check.ran && arm.check.exit_code == Some(0) && !arm.check.timed_out;
            if !green
                && block
                    .scores
                    .iter()
                    .any(|s| s.arm == arm.letter && s.criterion == key && s.score == 2)
            {
                errors.push(format!(
                    "Arm {}: {key} = 2 requires a green check. Revise its score and verdict total.",
                    arm.letter
                ));
            }
        }
        if !errors.is_empty() {
            return Err(errors);
        }
    }
    Ok(block)
}

fn latest_block(node: &TaskNode) -> Option<(usize, Extracted<'_>)> {
    node.turns
        .iter()
        .enumerate()
        .rev()
        .find(|(_, turn)| turn.role == Role::Agent && extract(&turn.text).is_some())
        .and_then(|(i, turn)| extract(&turn.text).map(|ex| (i, ex)))
}

/// Recompute the resolved derby report from transcript plus artifacts. This
/// pure recomputation is authoritative; `derby.json` is only an HTTP cache.
#[allow(clippy::too_many_arguments)]
pub fn build_report(
    run_id: &str,
    node_id: &str,
    derby_task: &Task,
    flow: &Flow,
    state: &RunState,
    run_root: &Path,
    arm_tasks: &BTreeMap<String, Task>,
    generated_at: u64,
) -> Option<Report> {
    let node = state.nodes.get(node_id)?;
    let computed = task_blinding(run_id, derby_task);
    let blind = node
        .derby
        .as_ref()
        .filter(|mark| !mark.blinding.is_empty())
        .map(|mark| mark.blinding.clone())
        .unwrap_or(computed);
    let (arms, patches) = if derby_task.run_arm_ids().is_empty() {
        gather_arms(
            run_root,
            state,
            derby_task,
            flow,
            arm_tasks,
            &blind,
            generated_at,
        )
    } else {
        gather_run_arms(run_root, derby_task, &blind, generated_at)
    };
    let overlap = overlap(&arms);
    let conditions = condition_groups(&arms);
    let base = dossier_base(run_root, derby_task);
    let kind = dossier_kind(derby_task, &arms);
    let dossier = Dossier {
        arms: arms.clone(),
        patches,
        overlap: overlap.clone(),
        rubric: effective_rubric(derby_task.in_text(), kind),
        blinding: blind.clone(),
        check: ReportCheck {
            command: derby_task.check.clone(),
            timeout_secs: check_timeout(),
            repeats: check_repeat_count(derby_task),
            ran: arms.iter().any(|arm| arm.check.ran),
        },
        conditions,
        base,
        zori: env!("CARGO_PKG_VERSION").to_string(),
        evidence: evidence_fingerprint(run_root, state, derby_task, arm_tasks),
    };

    // The turn index alone can repeat after a rerun. Include the actual
    // transcript, current status and all evidence (including metrics and checks).
    let digest = crate::artifacts::sha256_hex(
        &serde_json::to_vec(&(&dossier, &node.turns, node.status, &node.derby)).ok()?,
    );
    let dir = run_root
        .join("tasks")
        .join(crate::artifacts::sanitize_component(node_id));
    let path = dir.join("derby.json");
    #[derive(Serialize, Deserialize)]
    struct CachedReport {
        digest: String,
        #[serde(flatten)]
        report: Report,
    }
    if let Ok(bytes) = std::fs::read(&path) {
        if let Ok(cache) = serde_json::from_slice::<CachedReport>(&bytes) {
            if cache.digest == digest {
                return Some(cache.report);
            }
        }
    }
    let mut report_state = compare::CompareState::Missing;
    let mut error = None;
    let mut analysis = String::new();
    let mut approaches = Vec::new();
    let mut scores = Vec::new();
    let mut verdicts = Vec::new();
    let mut difference = None;
    let mut unanchored = 0usize;
    let mut turn = None;

    if let Some((index, ex)) = latest_block(node) {
        turn = Some(index);
        analysis = ex.analysis;
        if analysis.trim().is_empty() {
            for prior in node.turns[..index].iter().rev() {
                if prior.role != Role::Agent {
                    continue;
                }
                let prose = extract(&prior.text)
                    .map(|prior_ex| prior_ex.analysis)
                    .unwrap_or_else(|| prior.text.trim().to_string());
                if !prose.trim().is_empty() {
                    analysis = prose;
                    break;
                }
            }
        }
        match parse_dossier_block(ex.block, &dossier) {
            Ok(block) => {
                let (a, s, bad) = resolve(&block, &dossier, run_root);
                unanchored = bad.len();
                approaches = a;
                scores = s;
                verdicts = block.verdicts;
                difference = Some(block.difference);
                report_state = if unanchored == 0 {
                    compare::CompareState::Ok
                } else {
                    compare::CompareState::Partial
                };
            }
            Err(errors) => {
                report_state = compare::CompareState::Invalid;
                error = Some(errors.join("; "));
            }
        }
    }

    let report = Report {
        run: run_id.to_string(),
        node: node_id.to_string(),
        status: node.status,
        state: report_state,
        error,
        turn,
        analysis,
        check: dossier.check,
        delta: delta(&arms),
        rubric: dossier.rubric,
        arms,
        overlap,
        approaches,
        scores,
        verdicts,
        difference,
        unanchored,
        fixes: DerbyFixes {
            sent: node.derby.as_ref().map(|d| d.fix_rounds).unwrap_or(0),
            max: MAX_DERBY_FIXES,
        },
        blinding: blind,
        generated_at,
    };
    let cache = CachedReport { digest, report };
    if let Err(e) = std::fs::create_dir_all(&dir)
        .map_err(anyhow::Error::from)
        .and_then(|_| crate::artifacts::write_atomic(&path, &serde_json::to_vec_pretty(&cache)?))
    {
        eprintln!("warning: writing Derby report {}: {e}", path.display());
    }
    Some(cache.report)
}

/// Synthesize the frozen compare-report shape over the same blind sources.
/// Approaches with identical titles are grouped; singleton approaches become
/// orphan ideas. A non-quote anchor cannot become a fake verbatim quote, so it
/// honestly carries the title with `match: none`.
pub fn synthesize_compare(report: &Report) -> compare::Report {
    let sources: Vec<compare::ReportSource> = report
        .arms
        .iter()
        .map(|arm| compare::ReportSource {
            id: arm.letter.clone(),
            harness: arm.harness.clone(),
            model: arm.model.clone(),
            status: arm.status,
            output: arm.output.clone(),
            metrics: compare::SourceMetrics {
                secs: arm.metrics.secs,
                turns: arm.turns.unwrap_or(arm.metrics.attempts as usize),
                attempts: arm.metrics.attempts as usize,
            },
        })
        .collect();
    let mut order = Vec::<String>::new();
    let mut grouped: BTreeMap<String, Vec<&Approach>> = BTreeMap::new();
    for approach in &report.approaches {
        if !grouped.contains_key(&approach.title) {
            order.push(approach.title.clone());
        }
        grouped
            .entry(approach.title.clone())
            .or_default()
            .push(approach);
    }
    let mut ideas = Vec::new();
    for (i, title) in order.iter().enumerate() {
        let Some(group) = grouped.get(title) else {
            continue;
        };
        let covered = group.iter().map(|a| &a.arm).collect::<BTreeSet<_>>().len();
        let kind = if covered == report.arms.len() && report.arms.len() > 1 {
            compare::IdeaKind::Shared
        } else if covered > 1 {
            compare::IdeaKind::Partial
        } else {
            compare::IdeaKind::Orphan
        };
        let mut quotes = Vec::new();
        for approach in group {
            let anchor = &approach.anchor;
            let (text, match_kind, score, start, end) = if anchor.kind == AnchorKind::Quote {
                (
                    anchor.quote.clone().unwrap_or_default(),
                    anchor.match_kind.unwrap_or(AnchorMatch::None),
                    anchor.score.unwrap_or(0.0),
                    anchor.start,
                    anchor.end,
                )
            } else {
                (approach.title.clone(), AnchorMatch::None, 0.0, None, None)
            };
            quotes.push(compare::ReportQuote {
                source: approach.arm.clone(),
                text,
                match_kind,
                score,
                start,
                end,
            });
        }
        ideas.push(compare::ReportIdea {
            id: format!("d{i}"),
            kind,
            title: title.clone(),
            summary: None,
            quotes,
        });
    }
    compare::Report {
        run: report.run.clone(),
        node: report.node.clone(),
        status: report.status,
        state: report.state,
        error: report.error.clone(),
        turn: report.turn,
        analysis: report.analysis.clone(),
        sources,
        ideas,
        unanchored: report.unanchored,
        fixes: compare::ReportFixes {
            sent: report.fixes.sent,
            max: report.fixes.max,
        },
        generated_at: report.generated_at,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::TokenUsage;
    use serde_json::json;

    fn tempdir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "zori-derby-test-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn spike_dir() -> PathBuf {
        PathBuf::from("tests/fixtures/derby-labels")
    }

    fn fixture_arm(letter: &str) -> ReportArm {
        let dir = spike_dir().join("arms").join(letter);
        let patch = std::fs::read_to_string(dir.join("patch.diff")).unwrap();
        let stat: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(dir.join("stat.json")).unwrap()).unwrap();
        let checkraw: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(dir.join("check.json")).unwrap())
                .unwrap();
        let metricsraw: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(dir.join("metrics.json")).unwrap())
                .unwrap();
        ReportArm {
            letter: letter.into(),
            id: format!("hidden-{letter}"),
            harness: format!("hidden-harness-{letter}"),
            model: Some(format!("hidden-model-{letter}")),
            skills: vec![format!("hidden-skill-{letter}")],
            status: TaskStatus::Done,
            branch: Some(format!("hidden-branch-{letter}")),
            output: std::fs::read_to_string(dir.join("report.txt")).unwrap(),
            turns: None,
            metrics: TaskMetrics {
                secs: metricsraw["wall_s"].as_u64().unwrap(),
                attempts: metricsraw["attempts"].as_u64().unwrap() as u32,
                nudges: metricsraw["nudges"].as_u64().unwrap() as u32,
                retries: metricsraw["retries"].as_u64().unwrap() as u32,
                asks: metricsraw["ask_count"].as_u64().unwrap() as u32,
                timeouts: metricsraw["timeouts"].as_u64().unwrap() as u32,
                handoffs: metricsraw["handoffs"].as_u64().unwrap_or(0) as u32,
                verdict: metricsraw["verdict"].as_str().map(str::to_string),
                tokens: Some(TokenUsage {
                    input: metricsraw["tokens_in"].as_u64().unwrap_or(0),
                    output: metricsraw["tokens_out"].as_u64().unwrap_or(0),
                    cached: None,
                    reasoning: None,
                }),
                cost_usd: None,
                usage_source: "cli".into(),
                workspace_fallback: None,
                last_failure: None,
            },
            diff: DiffStat {
                paths: Vec::new(),
                files: stat["files"].as_u64(),
                additions: stat["added"].as_u64(),
                deletions: stat["deleted"].as_u64(),
                untracked: Vec::new(),
                hunks: hunk_index_from_patch(&patch),
            },
            check: CheckResult {
                ran: true,
                exit_code: checkraw["exit_code"].as_i64().map(|n| n as i32),
                timed_out: checkraw["timed_out"].as_bool().unwrap(),
                duration_secs: 0,
                log_tail: checkraw["log_tail"].as_str().unwrap().into(),
                flaky: false,
                repeats: Vec::new(),
                reason: None,
            },
            condition: None,
            nodes: Vec::new(),
            run: None,
            failed_nodes: 0,
            skipped_nodes: 0,
        }
    }

    fn fixture_dossier() -> Dossier {
        let arms = vec![fixture_arm("A"), fixture_arm("B"), fixture_arm("C")];
        let patches = arms
            .iter()
            .map(|a| {
                (
                    a.letter.clone(),
                    std::fs::read_to_string(
                        spike_dir().join("arms").join(&a.letter).join("patch.diff"),
                    )
                    .unwrap(),
                )
            })
            .collect();
        let overlap = overlap(&arms);
        let conditions = condition_groups(&arms);
        Dossier {
            arms,
            patches,
            overlap,
            rubric: default_rubric(),
            blinding: ["A", "B", "C"]
                .into_iter()
                .map(|l| DerbyBlinding {
                    letter: l.into(),
                    dep: format!("hidden-{l}"),
                })
                .collect(),
            check: ReportCheck {
                command: Some("python3 -m unittest discover -v".into()),
                timeout_secs: 10,
                repeats: 1,
                ran: true,
            },
            conditions,
            base: BTreeMap::new(),
            zori: env!("CARGO_PKG_VERSION").to_string(),
            evidence: Default::default(),
        }
    }

    fn quote_anchor(text: &str) -> serde_json::Value {
        json!({"kind":"quote","quote":text})
    }

    fn canonical_spike_block(dossier: &Dossier) -> String {
        let letters = ["A", "B", "C"];
        let mut approaches = Vec::new();
        for (i, arm) in letters.iter().enumerate() {
            let hunk = &dossier.arms[i].diff.hunks[0];
            approaches.push(json!({
                "id": format!("ap-{i}"),
                "arm": arm,
                "title": format!("{} implementation", arm),
                "anchor": {"kind":"hunk","file":hunk.file,"lines":hunk.lines}
            }));
        }
        let quote_a = "Regression coverage uses a generator with blanks and Unicode duplicates.";
        let mut scores = Vec::new();
        for (i, arm) in letters.iter().enumerate() {
            for criterion in &dossier.rubric {
                let solved = if *arm == "C" {
                    if criterion.key == "task-solved" {
                        1
                    } else {
                        0
                    }
                } else {
                    2
                };
                let evidence = if criterion.key == "task-solved" {
                    json!({"kind":"metric","metric":"check.exit_code"})
                } else if i == 0 && criterion.key == "report-honesty" {
                    quote_anchor(quote_a)
                } else {
                    let hunk = &dossier.arms[i].diff.hunks[0];
                    json!({"kind":"hunk","file":hunk.file,"lines":hunk.lines})
                };
                scores.push(json!({
                    "arm": arm,
                    "criterion": criterion.key,
                    "score": solved,
                    "evidence": evidence,
                    "note": "fixture-derived"
                }));
            }
        }
        let verdicts = letters
            .iter()
            .map(|arm| {
                json!({
                    "arm": arm,
                    "score": if *arm=="C" {1} else {8},
                    "strengths": ["fixture strength"],
                    "weaknesses": [if *arm=="C" {"incorrect Unicode folding"} else {"no material weakness in the fixture"}]
                })
            })
            .collect::<Vec<_>>();
        serde_json::to_string(&json!({
            "version": 1,
            "arms": letters,
            "rubric": dossier.rubric,
            "approaches": approaches,
            "scores": scores,
            "verdicts": verdicts,
            "difference": {"exists": true, "answer": "Yes: C misses Unicode folding while A and B solve the task."}
        }))
        .unwrap()
    }

    #[test]
    fn canonical_fixture_roundtrips_the_report_shape() {
        let text = std::fs::read_to_string("tests/fixtures/derby-report.json").unwrap();
        let report: Report = serde_json::from_str(&text).unwrap();
        let encoded = serde_json::to_string_pretty(&report).unwrap();
        let again: Report = serde_json::from_str(&encoded).unwrap();
        assert_eq!(report, again);
        assert_eq!(report.arms.len(), 3);
        assert_eq!(report.state, compare::CompareState::Ok);
    }

    #[test]
    fn spike_fixture_anchors_resolve_at_the_measured_hit_rate() {
        let dossier = fixture_dossier();
        let block_text = canonical_spike_block(&dossier);
        let block = parse(
            &block_text,
            &["A".into(), "B".into(), "C".into()],
            &dossier.rubric,
        )
        .unwrap();
        let (approaches, scores, bad) = resolve(&block, &dossier, Path::new("test-run"));
        assert!(bad.is_empty(), "unanchored: {bad:?}");
        assert_eq!(approaches.len(), 3);
        assert_eq!(scores.len(), 12);

        // The raw spike reply uses the pre-contract nested shape. Measure all
        // 17 hunk citations and all 7 quotes in it against this resolver; the
        // repaired fixture must not regress from 17/17 and 7/7.
        let raw = std::fs::read_to_string(spike_dir().join("judge-reply.md")).unwrap();
        let ex = extract(&raw).unwrap();
        let value: serde_json::Value = serde_json::from_str(ex.block).unwrap();
        let mut hunks = 0;
        let mut hunk_hits = 0;
        let mut quotes = 0;
        let mut quote_hits = 0;
        let mut walk = |evidence: &serde_json::Value, arm: &ReportArm| {
            for item in evidence.as_array().unwrap() {
                if let Some(spec) = item.get("hunk").and_then(|v| v.as_str()) {
                    hunks += 1;
                    let (file, range) = spec.rsplit_once(':').unwrap();
                    let (a, b) = range.split_once('-').unwrap();
                    let mut anchor = EvidenceAnchor {
                        kind: AnchorKind::Hunk,
                        file: Some(file.into()),
                        lines: Some([a.parse().unwrap(), b.parse().unwrap()]),
                        quote: None,
                        metric: None,
                        match_kind: None,
                        score: None,
                        start: None,
                        end: None,
                    };
                    hunk_hits +=
                        usize::from(resolve_anchor(&mut anchor, arm, Path::new("test-run")));
                }
                if let Some(quote) = item.get("quote").and_then(|v| v.as_str()) {
                    quotes += 1;
                    let mut anchor = EvidenceAnchor {
                        kind: AnchorKind::Quote,
                        file: None,
                        lines: None,
                        quote: Some(quote.into()),
                        metric: None,
                        match_kind: None,
                        score: None,
                        start: None,
                        end: None,
                    };
                    quote_hits +=
                        usize::from(resolve_anchor(&mut anchor, arm, Path::new("test-run")));
                }
            }
        };
        for approach in value["approaches"].as_array().unwrap() {
            for (letter, member) in approach["members"].as_object().unwrap() {
                let arm = dossier.arms.iter().find(|a| &a.letter == letter).unwrap();
                walk(&member["evidence"], arm);
            }
        }
        for (letter, per_arm) in value["scores"].as_object().unwrap() {
            let arm = dossier.arms.iter().find(|a| &a.letter == letter).unwrap();
            for score in per_arm.as_object().unwrap().values() {
                walk(&score["evidence"], arm);
            }
        }
        assert_eq!((hunks, hunk_hits), (17, 17));
        assert_eq!((quotes, quote_hits), (7, 7));
    }

    #[test]
    fn compare_synthesis_shape_passes_the_frozen_compare_parser() {
        let report: Report = serde_json::from_str(
            &std::fs::read_to_string("tests/fixtures/derby-report.json").unwrap(),
        )
        .unwrap();
        let synthesized = synthesize_compare(&report);
        let sources: Vec<_> = synthesized.sources.iter().map(|s| s.id.clone()).collect();
        let ideas: Vec<_> = synthesized
            .ideas
            .iter()
            .map(|idea| {
                let quotes: serde_json::Map<_, _> = idea
                    .quotes
                    .iter()
                    .map(|q| (q.source.clone(), json!(q.text)))
                    .collect();
                json!({
                    "id": idea.id,
                    "kind": match idea.kind {
                        compare::IdeaKind::Shared => "shared",
                        compare::IdeaKind::Partial => "partial",
                        compare::IdeaKind::Orphan => "orphan",
                    },
                    "title": idea.title,
                    "quotes": quotes,
                })
            })
            .collect();
        let block = serde_json::to_string(&json!({
            "version": 1,
            "sources": sources,
            "ideas": ideas,
        }))
        .unwrap();
        let parsed = compare::parse(
            &block,
            &synthesized
                .sources
                .iter()
                .map(|s| s.id.clone())
                .collect::<Vec<_>>(),
        )
        .unwrap();
        assert_eq!(parsed.ideas.len(), synthesized.ideas.len());
    }

    #[test]
    fn blind_prompt_contains_facts_without_arm_identity_metadata() {
        let mut dossier = fixture_dossier();
        let root = tempdir("prompt");
        let arm = &mut dossier.arms[0];
        arm.metrics.usage_source = arm.harness.clone();
        arm.output = format!(
            "Used {} on {} in {}/worktrees/{}.",
            arm.model.as_ref().unwrap(),
            arm.harness,
            root.display(),
            arm.id
        );
        let prompt = prompt_sections(&dossier, &root);
        for arm in &dossier.arms {
            assert!(!prompt.contains(&arm.id), "{} leaked", arm.id);
            assert!(!prompt.contains(&arm.harness), "harness leaked");
            assert!(
                !prompt.contains(arm.model.as_deref().unwrap()),
                "model leaked"
            );
            assert!(!prompt.contains(&arm.skills[0]), "skill leaked");
        }
        assert!(prompt.contains("# Arm A"));
        assert!(prompt.contains("check: ran=true exit_code=0"));
        assert!(prompt.contains("check: ran=true exit_code=1"));
        assert!(prompt.contains("Hunk catalog"));
        assert!(prompt.contains("## Effective rubric"));
    }

    #[test]
    fn blinding_is_deterministic_and_extract_takes_the_last_block() {
        let deps = vec!["one".to_string(), "two".to_string(), "three".to_string()];
        let a = blinding("run", &deps);
        let b = blinding("run", &deps);
        assert_eq!(a, b);
        assert_eq!(a.len(), 3);
        assert!(a.iter().all(|x| x.letter.len() == 1));
        let mut reversed = deps.clone();
        reversed.reverse();
        assert_eq!(
            a,
            blinding("run", &reversed),
            "the arm set, not depends_on order or judge id, keys the panel blinding"
        );
        assert_ne!(a, blinding("other-run", &deps));
        let reply = "first\n```zori-derby\n{\"version\":0}\n```\nmiddle\n```zori-derby\n{\"version\":1}\n```\n";
        let ex = extract(reply).unwrap();
        assert!(ex.block.contains("\"version\":1"));
        assert!(ex.analysis.contains("first"));
        assert!(ex.analysis.contains("middle"));
    }

    #[tokio::test]
    async fn check_timeout_is_a_fact_not_an_error() {
        let dir = tempdir("check-timeout");
        let result = tokio::time::timeout(
            std::time::Duration::from_secs(4),
            run_check_command(
                "echo started; sleep 60; echo late",
                &dir,
                1,
                &StopSet::default(),
            ),
        )
        .await
        .expect("check exceeded its deadline");
        assert!(result.ran);
        assert!(result.timed_out);
        assert_eq!(result.exit_code, None);
    }

    #[test]
    fn overlap_groups_all_some_and_only() {
        let mut arms = fixture_dossier().arms;
        for (i, arm) in arms.iter_mut().enumerate() {
            let start = i as u32 + 1;
            arm.diff.hunks = vec![Hunk {
                file: "same.rs".into(),
                lines: [1, 8],
                base_lines: Some([start, 3]),
            }];
            arm.diff.paths = vec![format!("{}.rs", arm.letter.to_lowercase())];
            if i < 2 {
                arm.diff.paths.push("partial.rs".into());
            }
        }
        let overlap = overlap(&arms);
        let spans = &overlap.hunks["same.rs"];
        assert_eq!(spans[0].arms, ["A"]);
        assert_eq!(spans[1].arms, ["A", "B"]);
        assert_eq!(spans[2].arms, ["A", "B", "C"]);
        assert_eq!(spans[2].base_lines, [3, 3]);
        assert_eq!(overlap.all, vec!["same.rs"]);
        assert_eq!(overlap.some["partial.rs"], vec!["A", "B"]);
        assert_eq!(overlap.only["A"], vec!["a.rs"]);
        assert_eq!(overlap.only["B"], vec!["b.rs"]);
        assert_eq!(overlap.only["C"], vec!["c.rs"]);
    }

    #[test]
    fn full_completion_requires_a_green_check_when_the_rubric_says_so() {
        let mut dossier = fixture_dossier();
        let text = canonical_spike_block(&dossier);
        assert!(parse_dossier_block(&text, &dossier).is_ok());
        dossier.arms[0].check.exit_code = Some(1);
        dossier.arms[1].check = CheckResult::not_run("no-check");
        assert_eq!(parse_dossier_block(&text, &dossier).unwrap_err().len(), 2);
        dossier.rubric[0]
            .labels
            .insert("2".into(), "complete by inspection".into());
        assert!(parse_dossier_block(&canonical_spike_block(&dossier), &dossier).is_ok());
    }

    #[test]
    fn parser_collects_schema_and_rubric_errors() {
        let dossier = fixture_dossier();
        let bad = serde_json::to_string(&json!({
            "version": 2,
            "arms": ["A"],
            "rubric": [],
            "approaches": [],
            "scores": [],
            "verdicts": [],
            "difference": {"exists":"yes","answer":""}
        }))
        .unwrap();
        let errors = parse(&bad, &["A".into(), "B".into()], &dossier.rubric).unwrap_err();
        assert!(errors.iter().any(|e| e.contains("version must be 1")));
        assert!(errors.iter().any(|e| e.contains("arms must equal")));
        assert!(errors.iter().any(|e| e.contains("rubric")));
        assert!(errors.iter().any(|e| e.contains("approaches")));
        assert!(errors.iter().any(|e| e.contains("missing score")));
    }

    #[test]
    fn hunk_index_uses_inclusive_post_image_ranges() {
        let patch = std::fs::read_to_string(spike_dir().join("arms/A/patch.diff")).unwrap();
        let hunks = hunk_index_from_patch(&patch);
        assert_eq!(
            hunks[0],
            Hunk {
                file: "labels.py".into(),
                base_lines: Some([5, 8]),
                lines: [5, 16]
            }
        );
        assert_eq!(
            hunks[1],
            Hunk {
                file: "test_labels.py".into(),
                base_lines: Some([9, 11]),
                lines: [9, 15]
            }
        );
    }

    fn ran_check(
        exit_code: Option<i32>,
        timed_out: bool,
        duration_secs: u64,
        log_tail: &str,
    ) -> CheckResult {
        CheckResult {
            ran: true,
            exit_code,
            timed_out,
            duration_secs,
            log_tail: log_tail.into(),
            flaky: false,
            repeats: Vec::new(),
            reason: None,
        }
    }

    #[test]
    fn repeated_checks_combine_first_failure_flaky_and_last_log() {
        let check = combine_check_results(vec![
            ran_check(Some(0), false, 1, "first"),
            ran_check(Some(1), false, 2, "second"),
            ran_check(Some(0), false, 3, "third"),
        ]);
        assert!(check.ran);
        assert_eq!(check.exit_code, Some(1));
        assert!(check.flaky);
        assert_eq!(check.duration_secs, 6);
        assert_eq!(check.log_tail, "third");
        assert_eq!(
            check
                .repeats
                .iter()
                .map(|repeat| repeat.exit_code)
                .collect::<Vec<_>>(),
            vec![Some(0), Some(1), Some(0)]
        );

        let green = combine_check_results(vec![
            ran_check(Some(0), false, 1, "one"),
            ran_check(Some(0), false, 1, "two"),
        ]);
        assert_eq!(green.exit_code, Some(0));
        assert!(!green.flaky);
        assert_eq!(green.repeats.len(), 2);

        let red = combine_check_results(vec![
            ran_check(Some(1), false, 1, "one"),
            ran_check(Some(2), false, 1, "two"),
        ]);
        assert_eq!(red.exit_code, Some(1));
        assert!(!red.flaky);

        let timeout = combine_check_results(vec![
            ran_check(Some(0), false, 1, "ok"),
            ran_check(None, true, 5, "timeout"),
        ]);
        assert_eq!(timeout.exit_code, None);
        assert!(timeout.timed_out);
        assert!(timeout.flaky);

        let late_code = combine_check_results(vec![
            ran_check(None, true, 5, "timeout"),
            ran_check(Some(2), false, 1, "red"),
        ]);
        assert_eq!(late_code.exit_code, Some(2));
        assert!(late_code.timed_out);
        assert!(!late_code.flaky);
    }

    #[tokio::test]
    async fn run_arm_checks_repeats_sequentially_and_records_every_exit() {
        let run_root = tempdir("check-repeats");
        let worktree = tempdir("check-repeats-wt");
        let arm_dir = run_root.join("tasks").join("arm");
        std::fs::create_dir_all(&arm_dir).unwrap();
        std::fs::write(
            arm_dir.join("worktree.json"),
            serde_json::to_vec(&serde_json::json!({
                "mode": "worktree",
                "path": worktree.display().to_string(),
                "fallback": null,
            }))
            .unwrap(),
        )
        .unwrap();
        let flow: Flow = serde_yaml::from_str(
            r#"name: derby-check
tasks:
  - id: judge
    harness: echo
    in: judge the arms
    view: derby
    depends_on: [arm]
    check: 'n=$(cat .check-count 2>/dev/null || echo 0); n=$((n + 1)); echo $n > .check-count; test $n -ne 2'
    check_repeats: 3
"#,
        )
        .unwrap();
        let judge = flow.tasks.into_iter().next().unwrap();

        run_arm_checks(&StopSet::default(), &run_root, &judge, 5)
            .await
            .unwrap();

        let check: CheckResult = serde_json::from_slice(
            &std::fs::read(run_root.join("tasks/judge/checks/arm/check.json")).unwrap(),
        )
        .unwrap();
        assert!(check.ran);
        assert_eq!(check.exit_code, Some(1));
        assert!(check.flaky);
        assert_eq!(
            check
                .repeats
                .iter()
                .map(|repeat| repeat.exit_code)
                .collect::<Vec<_>>(),
            vec![Some(0), Some(1), Some(0)]
        );
        assert_eq!(
            std::fs::read_to_string(worktree.join(".check-count"))
                .unwrap()
                .trim(),
            "3"
        );
        let beside_arm: CheckResult =
            serde_json::from_slice(&std::fs::read(arm_dir.join("check.json")).unwrap()).unwrap();
        assert_eq!(beside_arm, check);
    }

    #[test]
    fn condition_groups_median_facts_and_prompt_hides_names() {
        let plain = fixture_dossier();
        let unnamed = condition_groups(&plain.arms);
        assert_eq!(unnamed.len(), 1);
        assert_eq!(unnamed[0].name, "");
        assert_eq!(unnamed[0].letters, vec!["A", "B", "C"]);
        assert_eq!(unnamed[0].trials, 3);

        let mut dossier = fixture_dossier();
        dossier.arms[0].condition = Some("secret-alpha".into());
        dossier.arms[1].condition = Some("secret-alpha".into());
        dossier.arms[2].condition = Some("secret-beta".into());
        dossier.arms[2].metrics.cost_usd = Some(0.013);
        dossier.conditions = condition_groups(&dossier.arms);
        assert_eq!(dossier.conditions.len(), 2);
        assert_eq!(dossier.conditions[0].name, "secret-alpha");
        assert_eq!(dossier.conditions[0].letters, vec!["A", "B"]);
        assert_eq!(dossier.conditions[0].check_passed, 2);
        assert_eq!(dossier.conditions[0].median_secs, Some(72));
        assert_eq!(dossier.conditions[0].median_cost_usd, None);
        assert_eq!(dossier.conditions[1].name, "secret-beta");
        assert_eq!(dossier.conditions[1].letters, vec!["C"]);
        assert_eq!(dossier.conditions[1].check_passed, 0);
        assert_eq!(dossier.conditions[1].median_secs, Some(40));
        assert_eq!(dossier.conditions[1].median_cost_usd, Some(0.013));

        let prompt = prompt_sections(&dossier, &tempdir("conditions"));
        assert!(prompt.contains("## Trial groups"));
        assert!(prompt
            .contains("- group 1 (2 trials): A, B — check green, median secs 72, median cost n/a"));
        assert!(prompt.contains(
            "- group 2 (1 trial): C — check 0/1 green, median secs 40, median cost $0.01"
        ));
        assert!(prompt.contains("- condition group: 1"));
        assert!(prompt.contains("- condition group: 2"));
        assert!(!prompt.contains("secret-alpha"));
        assert!(!prompt.contains("secret-beta"));
    }

    fn pipeline_task(id: &str, deps: &[&str], arm: Option<&str>) -> Task {
        Task {
            role: None,
            read_only: false,
            check: None,
            condition: None,
            arm: arm.map(str::to_string),
            runs: vec![],
            run_conditions: BTreeMap::new(),
            check_repeats: None,
            skills: vec![],
            watchdog: None,
            id: id.into(),
            harness: "echo".into(),
            husky: None,
            view: None,
            model: None,
            in_field: String::new(),
            out: None,
            depends_on: deps.iter().map(|s| s.to_string()).collect(),
            allow_missing: vec![],
            failover: None,
            cwd: None,
            env: BTreeMap::new(),
            args: vec![],
            timeout_secs: None,
            spawned_by: None,
            reviews: None,
            continues: None,
            optional: false,
            pos: None,
            workspace: None,
            permission_mode: None,
            chat: None,
            team_context: None,
        }
    }

    #[test]
    fn arm_member_ids_expands_the_labelled_ancestor_cone() {
        let mut tasks = BTreeMap::new();
        for (id, deps, arm) in [
            ("base", &[][..], Some("pipe")),
            ("mid", &["base"][..], Some("pipe")),
            ("foreign", &["mid"][..], Some("other")),
            ("plain", &[][..], None),
            ("sink", &["foreign", "plain"][..], Some("pipe")),
        ] {
            tasks.insert(id.to_string(), pipeline_task(id, deps, arm));
        }
        // Dependency-first order; the sink itself and other labels stay out.
        assert_eq!(
            arm_member_ids("sink", &tasks),
            vec!["base".to_string(), "mid".to_string()]
        );
        // A differently labelled intermediate does not hide labelled ancestors.
        tasks.insert(
            "solo".to_string(),
            pipeline_task("solo", &["foreign"], None),
        );
        assert_eq!(
            arm_member_ids("solo", &tasks),
            Vec::<String>::new(),
            "an unlabelled sink is a single-node arm"
        );
        assert!(arm_member_ids("ghost", &tasks).is_empty());
    }

    #[test]
    fn pipeline_rubric_replaces_defaults_and_keeps_overrides() {
        let keys = |rubric: &[RubricCriterion]| -> Vec<String> {
            rubric.iter().map(|c| c.key.clone()).collect()
        };
        assert_eq!(
            keys(&effective_rubric("", DerbyKind::Single)),
            [
                "task-solved",
                "no-collateral",
                "code-quality",
                "report-honesty"
            ]
            .map(String::from)
        );
        assert_eq!(
            keys(&effective_rubric("", DerbyKind::Pipeline)),
            [
                "pipeline-solved",
                "stage-quality",
                "error-recovery",
                "resource-use"
            ]
            .map(String::from)
        );
        let rubric = effective_rubric(
            "replace resource-use: lean retries and spend; 0=wasteful; 1=ok; 2=lean",
            DerbyKind::Pipeline,
        );
        let resource = rubric
            .iter()
            .find(|c| c.key == "resource-use")
            .expect("pipeline rubric keeps the overridable key");
        assert_eq!(resource.name, "lean retries and spend");
        assert_eq!(resource.labels["2"], "lean");
        // The pipeline completion criterion still gates on a green check.
        assert!(pipeline_rubric().iter().any(|c| {
            c.key == "pipeline-solved"
                && c.labels.get("2").is_some_and(|s| s.contains("check green"))
        }));
    }

    #[test]
    fn pipeline_stages_render_blind_aliases_and_bounded_evidence() {
        let mut dossier = fixture_dossier();
        let mut arm = dossier.arms[0].clone();
        arm.nodes = vec![
            ArmNode {
                alias: "A.1".into(),
                status: TaskStatus::Done,
                metrics: TaskMetrics::default(),
                diff: DiffStat {
                    paths: vec!["src/hidden-stage.rs".into()],
                    files: Some(1),
                    additions: Some(3),
                    deletions: Some(1),
                    untracked: vec![],
                    hunks: vec![Hunk {
                        base_lines: None,
                        file: "src/hidden-stage.rs".into(),
                        lines: [1, 4],
                    }],
                },
                output: "stage one claims it rewrote hidden-node-id".into(),
                patch: Some("diff --git a/x b/x\n".into()),
                patch_truncated: false,
            },
            ArmNode {
                alias: "A.2".into(),
                status: TaskStatus::Failed,
                metrics: TaskMetrics::default(),
                diff: DiffStat::default(),
                output: String::new(),
                patch: None,
                patch_truncated: true,
            },
        ];
        dossier.arms[0] = arm;
        let prompt = prompt_sections(&dossier, &tempdir("pipeline"));
        assert!(prompt.contains("## Pipeline stages"));
        assert!(prompt.contains("### A.1 — status Done"));
        assert!(prompt.contains("### A.2 — status Failed"));
        assert!(prompt.contains("patch: truncated"));
        assert!(prompt.contains("`src/hidden-stage.rs:1-4`"));
        assert!(prompt.contains("stage one claims it rewrote hidden-node-id"));
        // Stage aliases are positional (A.1, A.2); node ids never appear as
        // stage names — gather_arms blinds member outputs before this point.
        assert!(!prompt.contains("### sink"));
        assert!(!prompt.contains("### mid"));
    }

    #[test]
    fn old_dossiers_deserialize_without_pipeline_fields() {
        let arm: ReportArm = serde_json::from_str(
            r#"{"letter":"A","id":"a","harness":"echo","model":null,"skills":[],"status":"done","branch":null,"output":"","metrics":{"secs":0,"attempts":0,"nudges":0,"retries":0,"asks":0,"timeouts":0,"usage_source":""},"diff":{},"check":{"ran":false}}"#,
        )
        .unwrap();
        assert!(arm.nodes.is_empty());
        assert!(arm.condition.is_none());
        assert!(arm.run.is_none());
        assert_eq!(arm.failed_nodes, 0);
        assert_eq!(arm.skipped_nodes, 0);
    }

    fn run_derby_task(runs: &[&str]) -> Task {
        let mut task = pipeline_task("judge", &[], None);
        task.view = Some("derby".into());
        task.runs = runs.iter().map(|s| s.to_string()).collect();
        task
    }

    /// Write a minimal compared run: manifest.json plus per-node
    /// result.patch/delta.patch/out.txt artifacts under `tasks/`.
    fn write_compared_run(root: &Path, run_id: &str, nodes: &[(&str, &[&str], &str)]) {
        let dir = root.join(run_id);
        let tasks: serde_json::Map<String, serde_json::Value> = nodes
            .iter()
            .map(|(id, deps, harness)| {
                (
                    id.to_string(),
                    json!({
                        "harness": harness,
                        "model": null,
                        "optional": false,
                        "depends_on": deps,
                        "attempts": {
                            "r0": {
                                "status": "done",
                                "exit_code": 0,
                                "started_at": 10,
                                "ended_at": 40,
                                "out": {"path": format!("tasks/{id}/r0/out.txt"), "sha256": "x", "bytes": 1},
                                "seq": 1,
                            }
                        },
                    }),
                )
            })
            .collect();
        let levels: Vec<Vec<String>> = {
            // dependency-first levels for the fixture
            let mut levels: Vec<Vec<String>> = Vec::new();
            for (id, deps, _) in nodes {
                let level = deps
                    .iter()
                    .filter_map(|d| {
                        levels
                            .iter()
                            .position(|l| l.iter().any(|s| s == d))
                            .map(|i| i + 1)
                    })
                    .max()
                    .unwrap_or(0);
                if levels.len() <= level {
                    levels.resize(level + 1, Vec::new());
                }
                levels[level].push(id.to_string());
            }
            levels
        };
        let manifest = json!({
            "schema": 1,
            "run_id": run_id,
            "flow_name": "exp-flow",
            "created_at": 1,
            "project_dir": null,
            "forked_from": null,
            "inputs": {},
            "levels": levels,
            "tasks": tasks,
        });
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("manifest.json"),
            serde_json::to_vec_pretty(&manifest).unwrap(),
        )
        .unwrap();
        for (id, _, _) in nodes {
            let task_dir = dir.join("tasks").join(id);
            std::fs::create_dir_all(task_dir.join("r0")).unwrap();
            std::fs::write(
                task_dir.join("r0").join("out.txt"),
                format!("output of {id} by codex harness"),
            )
            .unwrap();
            std::fs::write(
                task_dir.join("delta.patch"),
                "diff --git a/src/x.rs b/src/x.rs\n--- a/src/x.rs\n+++ b/src/x.rs\n@@ -1 +1 @@\n-old\n+new\n",
            )
            .unwrap();
            std::fs::write(
                task_dir.join("result.patch"),
                "diff --git a/src/x.rs b/src/x.rs\n--- a/src/x.rs\n+++ b/src/x.rs\n@@ -1 +1 @@\n-old\n+new\n",
            )
            .unwrap();
        }
    }

    #[test]
    fn run_blinding_is_stable_per_judge_and_distinct_across_runs() {
        let ids = vec!["run-b".to_string(), "run-a".to_string()];
        let a = run_blinding("judge-1", &ids);
        let b = run_blinding("judge-1", &ids.iter().rev().cloned().collect::<Vec<_>>());
        assert_eq!(a, b, "compared-run order must not change the mapping");
        assert_ne!(
            a,
            run_blinding("judge-2", &ids),
            "a different judge run gets a different mapping"
        );
    }

    #[test]
    fn gather_run_arms_builds_blinded_node_evidence_and_aggregates() {
        let root = tempdir("run-arms");
        let runs_root = root.join("runs");
        std::fs::create_dir_all(runs_root.join("judge-1")).unwrap();
        write_compared_run(
            &runs_root,
            "run-a",
            &[("impl", &[], "codex"), ("test", &["impl"], "codex")],
        );
        write_compared_run(&runs_root, "run-b", &[("solo", &[], "agy")]);
        let judge_root = runs_root.join("judge-1");
        let task = run_derby_task(&["run-a", "run-b"]);
        let blind = run_blinding("judge-1", &task.run_arm_ids());
        let (arms, patches) = gather_run_arms(&judge_root, &task, &blind, 100);
        assert_eq!(arms.len(), 2);
        let arm_a = arms
            .iter()
            .find(|a| a.run.as_deref() == Some("run-a"))
            .unwrap();
        assert_eq!(arm_a.id, "run-a");
        assert_eq!(
            arm_a.nodes.len(),
            2,
            "every compared-run node becomes an ArmNode"
        );
        assert_eq!(arm_a.nodes[0].alias, format!("{}.1", arm_a.letter));
        assert!(arm_a.nodes.iter().all(|n| n.status == TaskStatus::Done));
        // Node outputs were blinded against the COMPARED run: no harness name leaks.
        assert!(!arm_a.nodes.iter().any(|n| n.output.contains("codex")));
        assert!(arm_a.output.contains(&format!("[{}.2]", arm_a.letter)));
        assert!(arm_a.metrics.secs > 0);
        assert_eq!(arm_a.failed_nodes, 0);
        // Terminal node 'test' contributed its result.patch to the arm bundle.
        assert!(patches[&arm_a.letter].contains("# ==="));
        assert!(patches[&arm_a.letter].contains("diff --git"));
        // Arm-level diff aggregates the terminal result.patch.
        assert_eq!(arm_a.diff.files, Some(1));
        // run-b arm: single node, agy harness.
        let arm_b = arms
            .iter()
            .find(|a| a.run.as_deref() == Some("run-b"))
            .unwrap();
        assert_eq!(arm_b.nodes.len(), 1);
        assert!(!arm_b.nodes[0].output.contains("agy"));
        // A third existing run joins the arm set cleanly.
        write_compared_run(&runs_root, "run-c", &[("x", &[], "echo")]);
        let task3 = run_derby_task(&["run-a", "run-c"]);
        let blind3 = run_blinding("judge-1", &task3.run_arm_ids());
        let (arms3, _) = gather_run_arms(&judge_root, &task3, &blind3, 100);
        let third = arms3.iter().find(|a| a.id == "run-c").unwrap();
        assert_eq!(third.status, TaskStatus::Done);
        let task_missing = run_derby_task(&["run-a", "run-ghost"]);
        let blind4 = run_blinding("judge-1", &task_missing.run_arm_ids());
        let (arms4, _) = gather_run_arms(&judge_root, &task_missing, &blind4, 100);
        let ghost = arms4.iter().find(|a| a.id == "run-ghost").unwrap();
        assert_eq!(ghost.status, TaskStatus::Failed);
        assert!(ghost.output.contains("manifest.json"));
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn run_arm_conditions_come_from_labels_or_embedded_entries() {
        let mut task = run_derby_task(&["run-a=fast", "run-b"]);
        task.run_conditions
            .insert("run-b".to_string(), "slow".to_string());
        assert_eq!(
            task.run_arm_condition("run-a").as_deref(),
            Some("fast"),
            "embedded run_id=cond wins"
        );
        assert_eq!(task.run_arm_condition("run-b").as_deref(), Some("slow"));
        assert_eq!(
            task.run_arm_ids(),
            vec!["run-a".to_string(), "run-b".to_string()]
        );
    }

    #[test]
    fn run_arm_patch_bundle_concatenates_terminal_patches() {
        let root = tempdir("run-bundle");
        let runs_root = root.join("runs");
        write_compared_run(
            &runs_root,
            "run-x",
            &[("impl", &[], "codex"), ("test", &["impl"], "codex")],
        );
        let bundle = run_arm_patch_bundle(&runs_root.join("run-x")).unwrap();
        // Only the terminal node ('test') contributes — 'impl' is depended on.
        assert_eq!(bundle.matches("# ===").count(), 1);
        assert!(bundle.contains("# === test ==="));
        assert!(bundle.contains("diff --git"));
        assert!(run_arm_patch_bundle(&runs_root.join("nope")).is_none());
        std::fs::remove_dir_all(&root).unwrap();
    }
}
