//! Named task presets stored alongside the operator's model picks.

use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::config::{Flow, HarnessOverride, Task};

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct Husky {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub harness: Option<String>,
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cwd: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skills: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub out: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
    pub view: Option<String>,
}

pub fn builtins() -> [Husky; 3] {
    [
        Husky {
            name: "compare".into(),
            description: Some(
                "Reads the outputs wired into it and maps which ideas all, some, or only one agent had"
                    .into(),
            ),
            skills: vec!["zori-compare".into()],
            out: Some(
                "A short human-readable analysis, then exactly one ```zori-compare block as the zori-compare skill specifies."
                    .into(),
            ),
            view: Some("compare".into()),
            ..Husky::default()
        },
        Husky {
            name: "derby".into(),
            description: Some(
                "Blind-judges the wired arms that did the same work: checks, diffs, metrics, rubric scores with evidence"
                    .into(),
            ),
            skills: vec!["zori-derby".into()],
            out: Some(
                "A short human-readable analysis, then exactly one ```zori-derby block as the zori-derby skill specifies."
                    .into(),
            ),
            view: Some("derby".into()),
            ..Husky::default()
        },
        Husky {
            name: "planner".into(),
            description: Some(
                "Decomposes a delegated task into a small subgraph and spawns it atomically via zori spawn --file"
                    .into(),
            ),
            skills: vec!["zori-subplanner".into()],
            out: Some(
                "Concise summary of the delegated subgraph, the spawned node IDs or pending approval action ID returned by zori spawn --file, and any key assumptions (never a ```zori-flow block)."
                    .into(),
            ),
            ..Husky::default()
        },
    ]
}

pub(crate) fn validate(
    husky: &Husky,
    personal: &BTreeMap<String, HarnessOverride>,
) -> anyhow::Result<()> {
    use anyhow::{ensure, Context};
    let name = husky.name.as_bytes();
    let alnum = |c: u8| c.is_ascii_lowercase() || c.is_ascii_digit();
    ensure!(
        (1..=40).contains(&name.len())
            && alnum(name[0])
            && name.iter().all(|&c| alnum(c) || c == b'-'),
        "name must match ^[a-z0-9][a-z0-9-]{{0,39}}$"
    );
    ensure!(
        husky
            .description
            .as_ref()
            .is_none_or(|s| !s.contains(['\n', '\r'])),
        "description must be one line"
    );
    ensure!(
        husky
            .cwd
            .as_deref()
            .is_none_or(|p| p.is_absolute() || p.to_str().is_some_and(|s| s.starts_with("~/"))),
        "cwd must be absolute or start with ~/"
    );
    ensure!(
        husky
            .view
            .as_deref()
            .is_none_or(|view| view == "compare" || view == "derby"),
        "view must be 'compare', 'derby' or null"
    );
    if let Some(harness) = &husky.harness {
        let conn = crate::connectors::resolve_with(harness, None, personal)
            .with_context(|| format!("harness '{harness}'"))?;
        ensure!(conn.is_agent, "harness '{harness}' is not an agent");
        if let Some(model) = &husky.model {
            ensure!(!model.trim().is_empty(), "model must not be empty");
            ensure!(
                conn.supports_model,
                "harness '{harness}' cannot take a per-run model"
            );
        }
    } else {
        ensure!(husky.model.is_none(), "a model requires a harness");
    }
    Ok(())
}

pub type Table = BTreeMap<String, Husky>;

pub fn effective(personal: Vec<Husky>) -> Table {
    builtins()
        .into_iter()
        .chain(personal)
        .map(|husky| (husky.name.clone(), husky))
        .collect()
}

pub fn expand(flow: &mut Flow) -> Result<(), Vec<String>> {
    expand_tasks(&mut flow.tasks)
}

pub fn expand_tasks(tasks: &mut [Task]) -> Result<(), Vec<String>> {
    if tasks.iter().all(|task| task.husky.is_none()) {
        return Ok(());
    }
    expand_tasks_with(tasks, &effective(crate::fleet::load_all().huskies))
}

pub fn expand_with(flow: &mut Flow, table: &Table) -> Result<(), Vec<String>> {
    expand_tasks_with(&mut flow.tasks, table)
}

fn expand_tasks_with(tasks: &mut [Task], table: &Table) -> Result<(), Vec<String>> {
    let errors: Vec<_> = tasks
        .iter()
        .filter_map(|task| {
            let name = task.husky.as_ref()?;
            (!table.contains_key(name)).then(|| {
                let known = table.keys().cloned().collect::<Vec<_>>().join(", ");
                format!(
                    "task '{}': unknown husky '{name}' (known: {known})",
                    task.id
                )
            })
        })
        .collect();
    if !errors.is_empty() {
        return Err(errors);
    }

    for task in tasks {
        let Some(name) = &task.husky else {
            continue;
        };
        let husky = &table[name];
        if task.model.is_none()
            && (task.harness.is_empty() || husky.harness.as_ref() == Some(&task.harness))
        {
            task.model.clone_from(&husky.model);
        }
        if task.harness.is_empty() {
            task.harness = husky.harness.clone().unwrap_or_default();
        }
        if let Some(cwd) = task.cwd.as_ref().or(husky.cwd.as_ref()) {
            task.cwd = Some(crate::artifacts::expand_tilde(cwd));
        }
        task.out = task.out.take().or_else(|| husky.out.clone());
        task.view = task.view.take().or_else(|| husky.view.clone());
        let mut seen = HashSet::new();
        task.skills = husky
            .skills
            .iter()
            .chain(&task.skills)
            .filter(|skill| seen.insert(*skill))
            .cloned()
            .collect();
        let mut env = husky.env.clone();
        env.append(&mut task.env);
        task.env = env;
        if task.args.is_empty() {
            task.args.clone_from(&husky.args);
        }
    }
    Ok(())
}

/// Expanded run files stay runnable if their presets change or are removed.
pub const SNAPSHOT_HEADER: &str = "# zori run: expanded task presets\n";

pub fn snapshot_yaml(flow: &Flow) -> serde_yaml::Result<String> {
    Ok(format!("{SNAPSHOT_HEADER}{}", serde_yaml::to_string(flow)?))
}

pub fn brief() -> Option<String> {
    let fleet = crate::fleet::load_all();
    brief_for(fleet.huskies)
}

fn brief_for(personal: Vec<Husky>) -> Option<String> {
    let personal_names: HashSet<_> = personal.iter().map(|h| h.name.clone()).collect();
    let rows: Vec<_> = effective(personal)
        .into_values()
        .map(|husky| {
            let builtin = if personal_names.contains(&husky.name) {
                ""
            } else {
                " (built-in)"
            };
            let mut row = format!("- **{}**{builtin}", husky.name);
            if let Some(harness) = &husky.harness {
                row.push_str(&format!(
                    " — {harness}{}",
                    crate::fleet::installation_marker(harness)
                ));
                if let Some(model) = &husky.model {
                    row.push_str(&format!(" · {model}"));
                }
            } else {
                row.push_str(" — NO harness: set `harness:` and `model:` from the fleet");
            }
            if let Some(cwd) = &husky.cwd {
                row.push_str(&format!(" · cwd {}", cwd.display()));
            }
            if !husky.skills.is_empty() {
                row.push_str(&format!(" · skills {}", husky.skills.join(", ")));
            }
            if let Some(view) = &husky.view {
                row.push_str(&format!(" · view {view}"));
            }
            if let Some(description) = &husky.description {
                row.push_str(&format!(" — {description}"));
            }
            row
        })
        .collect();
    (!rows.is_empty()).then(|| format!(
        "# Huskies (the operator's named presets)\n\n\
         Use one with `husky: <name>` on a task instead of restating its fields. Fields you set on the task win.\n\n{}",
        rows.join("\n")
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn flow(tasks: &str) -> Flow {
        serde_yaml::from_str(&format!("name: husky-test\ntasks:\n{tasks}")).unwrap()
    }

    fn reviewer() -> Husky {
        Husky {
            name: "reviewer".into(),
            harness: Some("codex".into()),
            model: Some("gpt".into()),
            cwd: Some("~/zori-review".into()),
            skills: vec!["inspect".into(), "report".into()],
            out: Some("Review findings".into()),
            args: vec!["--review".into()],
            env: BTreeMap::from([("A".into(), "preset".into()), ("B".into(), "preset".into())]),
            view: Some("compare".into()),
            ..Husky::default()
        }
    }

    #[test]
    fn expands_once_with_explicit_fields_winning() {
        let mut flow = flow(
            "  - {id: inherited, husky: reviewer, in: read}\n  \
             - {id: edited, husky: reviewer, harness: claude, model: opus, in: read, out: '', cwd: /tmp, view: other, args: [own], skills: [report, extra], env: {B: own}}\n  \
             - {id: switched, husky: reviewer, harness: claude, in: read}\n  \
             - {id: same, husky: reviewer, harness: codex, in: read}\n  \
             - {id: bare, harness: echo, in: hi}",
        );
        let table = effective(vec![reviewer()]);
        expand_with(&mut flow, &table).unwrap();
        let inherited = &flow.tasks[0];
        assert_eq!(inherited.husky.as_deref(), Some("reviewer"));
        assert_eq!(inherited.harness, "codex");
        assert_eq!(inherited.model.as_deref(), Some("gpt"));
        assert_eq!(
            inherited.cwd,
            Some(crate::artifacts::expand_tilde(&PathBuf::from(
                "~/zori-review"
            )))
        );
        assert_eq!(inherited.out.as_deref(), Some("Review findings"));
        assert_eq!(inherited.view.as_deref(), Some("compare"));
        assert_eq!(inherited.args, ["--review"]);
        let edited = &flow.tasks[1];
        assert_eq!(edited.harness, "claude");
        assert_eq!(edited.model.as_deref(), Some("opus"));
        assert_eq!(edited.cwd, Some("/tmp".into()));
        assert_eq!(edited.out.as_deref(), Some(""));
        assert_eq!(edited.view.as_deref(), Some("other"));
        assert_eq!(edited.args, ["own"]);
        assert_eq!(edited.skills, ["inspect", "report", "extra"]);
        assert_eq!(edited.env["A"], "preset");
        assert_eq!(edited.env["B"], "own");
        assert_eq!(
            flow.tasks[2].model, None,
            "do not graft in another harness's model"
        );
        assert_eq!(flow.tasks[3].model.as_deref(), Some("gpt"));
        assert_eq!(flow.tasks[4].harness, "echo");
        let before = serde_yaml::to_string(&flow).unwrap();
        expand_with(&mut flow, &table).unwrap();
        assert_eq!(serde_yaml::to_string(&flow).unwrap(), before);
    }

    #[test]
    fn personal_husky_fully_shadows_builtin() {
        let mut flow = flow("  - {id: map, husky: compare, in: read}");
        let personal = Husky {
            name: "compare".into(),
            harness: Some("codex".into()),
            ..Husky::default()
        };
        expand_with(&mut flow, &effective(vec![personal])).unwrap();
        let task = &flow.tasks[0];
        assert_eq!(task.harness, "codex");
        assert!(task.skills.is_empty());
        assert!(task.out.is_none());
        assert!(task.view.is_none());
    }

    #[test]
    fn validation_explains_harnessless_tasks_and_lists_known_presets() {
        let mut bare = flow(
            "  - {id: a, husky: compare, in: read}\n  \
             - {id: p, husky: planner, in: plan}\n  \
             - {id: b, in: read}",
        );
        let table = effective(vec![reviewer()]);
        expand_with(&mut bare, &table).unwrap();
        let errors = crate::ui::validate_flow_spec(&bare).unwrap_err();
        assert_eq!(errors, [
            "task 'a': husky 'compare' has no harness — put a harness on it (pick a harness + model from your Fleet)",
            "task 'p': husky 'planner' has no harness — put a harness on it (pick a harness + model from your Fleet)",
            "task 'b': needs a harness",
        ]);
        let mut unknown = flow("  - {id: c, husky: unknown, in: read}");
        assert_eq!(
            expand_with(&mut unknown, &table).unwrap_err(),
            ["task 'c': unknown husky 'unknown' (known: compare, derby, planner, reviewer)"]
        );
    }

    #[test]
    fn brief_lists_the_harnessless_builtin() {
        let text = brief_for(vec![]).unwrap();
        assert!(text.contains("# Huskies (the operator's named presets)"));
        assert!(text.contains(
            "**compare** (built-in) — NO harness: set `harness:` and `model:` from the fleet"
        ));
        assert!(text.contains("view compare"));
        assert!(text.contains(
            "**planner** (built-in) — NO harness: set `harness:` and `model:` from the fleet"
        ));
        assert!(text.contains("skills zori-subplanner"));
    }

    #[test]
    fn builtins_are_valid_and_reference_resolvable_builtin_skills() {
        let personal = BTreeMap::new();
        let resolver = crate::skills::Resolver::with_dirs(vec![]);
        for husky in builtins() {
            validate(&husky, &personal).unwrap_or_else(|e| {
                panic!("built-in husky '{}' failed validation: {e:#}", husky.name)
            });
            for skill in &husky.skills {
                let resolved = resolver.resolve(skill).unwrap().unwrap_or_else(|| {
                    panic!("skill '{skill}' on husky '{}' did not resolve", husky.name)
                });
                assert!(matches!(
                    resolved.source,
                    crate::skills::SkillSource::BuiltIn
                ));
            }
        }
    }

    #[test]
    fn planner_builtin_expands_harnessless_with_subplanner_skill() {
        let table = effective(vec![]);
        let planner = &table["planner"];
        assert_eq!(planner.harness, None);
        assert_eq!(planner.model, None);
        assert_eq!(planner.view, None);
        assert_eq!(planner.skills, ["zori-subplanner"]);
        assert!(!planner.skills.iter().any(|s| s == "zori-planner"));

        let mut flow = flow(
            "  - {id: subplan, husky: planner, harness: codex, model: gpt, in: decompose}\n  \
             - {id: custom, husky: planner, harness: codex, in: decompose, out: Custom out, skills: [zori-team]}",
        );
        expand_with(&mut flow, &table).unwrap();

        let subplan = &flow.tasks[0];
        assert_eq!(subplan.husky.as_deref(), Some("planner"));
        assert_eq!(subplan.harness, "codex");
        assert_eq!(subplan.model.as_deref(), Some("gpt"));
        assert_eq!(subplan.view, None);
        assert_eq!(subplan.skills, ["zori-subplanner"]);
        assert!(subplan
            .out
            .as_deref()
            .is_some_and(|o| o.contains("zori spawn --file")));

        let custom = &flow.tasks[1];
        assert_eq!(custom.out.as_deref(), Some("Custom out"));
        assert_eq!(custom.skills, ["zori-subplanner", "zori-team"]);
    }
}
