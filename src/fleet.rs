//! The operator's model fleet — the curated (harness, model) pairs the
//! console's Fleet picker saves to `~/.zori/fleet.json`.
//!
//! The model dropdowns and the chat picker list *everything* a CLI advertises;
//! the fleet is the operator's answer to "which of those do I actually run".
//! [`brief`] renders it as the planner-facing section appended after
//! `harness_brief` (see `start_chat`), so a proposal draws its `model:` values
//! from the operator's roster instead of the whole catalog.
//!
//! The file is machine-personal state, so it lives in the zori home next to
//! the global skills store, never in a project checkout (D11). It is small,
//! human-editable JSON:
//!
//! ```json
//! { "models": [ { "harness": "coddy", "model": "neuraldeep/kimi-k2.6" } ] }
//! ```

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

use crate::config::HarnessOverride;
use crate::husky::Husky;

/// One pick: a model on a harness. The *pair* is the identity — the same
/// model id on two harnesses (a proxy and a native CLI) is two picks.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct FleetEntry {
    pub harness: String,
    pub model: String,
}

/// Where the fleet lives: `~/.zori/fleet.json` (see [`crate::skills::personal_dir`]).
pub fn path() -> PathBuf {
    crate::skills::personal_dir().join("fleet.json")
}

#[derive(Serialize, Deserialize, Default)]
#[serde(bound(deserialize = "H: Deserialize<'de>"))]
pub struct FileShape<H = Husky> {
    #[serde(default)]
    pub models: Vec<FleetEntry>,
    #[serde(default)]
    pub huskies: Vec<H>,
}

pub fn load() -> Vec<FleetEntry> {
    load_all().models
}

pub fn load_all() -> FileShape {
    load_from(&path())
}

fn load_from(path: &Path) -> FileShape {
    let Ok(text) = std::fs::read_to_string(path) else {
        return FileShape::default();
    };
    let shape = match serde_json::from_str::<FileShape<serde_json::Value>>(&text) {
        Ok(shape) => shape,
        Err(e) => {
            eprintln!(
                "  [warning] fleet file {} unparseable ({e}); ignoring it",
                path.display()
            );
            return FileShape::default();
        }
    };

    let mut huskies = Vec::new();
    if !shape.huskies.is_empty() {
        let personal = crate::connectors::personal_harnesses();
        let mut seen = HashSet::new();
        for (index, entry) in shape.huskies.into_iter().enumerate() {
            let parsed = serde_json::from_value::<Husky>(entry)
                .map_err(anyhow::Error::from)
                .and_then(|husky| {
                    validate_husky(&husky, &personal, &mut seen)?;
                    Ok(husky)
                });
            match parsed {
                Ok(husky) => huskies.push(husky),
                Err(e) => eprintln!(
                    "  [warning] fleet file {} husky #{}: {e:#}; ignoring it",
                    path.display(),
                    index + 1
                ),
            }
        }
    }
    FileShape {
        models: dedupe(shape.models),
        huskies,
    }
}

/// Model-only callers keep the stored huskies.
pub fn save(entries: &[FleetEntry]) -> anyhow::Result<()> {
    save_with_huskies(entries, None).map(|_| ())
}

/// Validate and persist atomically. Serialize saves within the console so the
/// keep-on-absent read and replacement use the same version of the fleet.
pub fn save_with_huskies(
    entries: &[FleetEntry],
    huskies: Option<Vec<Husky>>,
) -> anyhow::Result<FileShape> {
    save_to(&path(), entries, huskies)
}

fn save_to(
    path: &Path,
    entries: &[FleetEntry],
    huskies: Option<Vec<Husky>>,
) -> anyhow::Result<FileShape> {
    static WRITE: Mutex<()> = Mutex::new(());
    let _write = WRITE.lock().expect("fleet write lock");
    let personal = crate::connectors::personal_harnesses();
    let models = validate_with(entries, &personal)?;
    let huskies = match huskies {
        Some(huskies) => {
            let mut seen = HashSet::new();
            for husky in &huskies {
                validate_husky(husky, &personal, &mut seen)?;
            }
            huskies
        }
        None => load_from(path).huskies,
    };
    let shape = FileShape { models, huskies };
    let dir = path.parent().expect("fleet path has a parent");
    std::fs::create_dir_all(dir).map_err(|e| anyhow::anyhow!("creating {}: {e}", dir.display()))?;
    let tmp = path.with_extension("json.tmp");
    let body = serde_json::to_string_pretty(&shape)
        .map_err(|e| anyhow::anyhow!("serialising the fleet: {e}"))?;
    std::fs::write(&tmp, body.as_bytes())
        .map_err(|e| anyhow::anyhow!("writing {}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, path)
        .map_err(|e| anyhow::anyhow!("renaming {} → {}: {e}", tmp.display(), path.display()))?;
    Ok(shape)
}

fn validate_husky(
    husky: &Husky,
    personal: &BTreeMap<String, HarnessOverride>,
    seen: &mut HashSet<String>,
) -> anyhow::Result<()> {
    crate::husky::validate(husky, personal)
        .map_err(|e| anyhow::anyhow!("husky '{}': {e:#}", husky.name))?;
    anyhow::ensure!(
        seen.insert(husky.name.clone()),
        "duplicate husky '{}'",
        husky.name
    );
    Ok(())
}

/// Check every entry against the connector table and de-duplicate. An entry
/// must name a resolve-able **agent** harness that honours per-run `model:`
/// — anything else would let the picker save a pair the runner refuses at
/// boot. The harness's *live* model list is deliberately NOT checked:
/// catalogs are slow, flaky and TTL-cached, and the Model field already lets
/// an operator type an id the CLI has not advertised.
pub fn validate(entries: &[FleetEntry]) -> anyhow::Result<Vec<FleetEntry>> {
    validate_with(entries, &crate::connectors::personal_harnesses())
}

/// The pure half of [`validate`], on an explicit personal store (test seam,
/// same principle as [`crate::connectors::resolve_with`]): a unit test must
/// not depend on the machine's real `~/.zori/harnesses.yml`.
fn validate_with(
    entries: &[FleetEntry],
    personal: &BTreeMap<String, HarnessOverride>,
) -> anyhow::Result<Vec<FleetEntry>> {
    let mut out: Vec<FleetEntry> = Vec::new();
    for entry in entries {
        let harness = entry.harness.trim();
        let model = entry.model.trim();
        if harness.is_empty() || model.is_empty() {
            anyhow::bail!(
                "a fleet entry needs both a harness and a model (got '{harness}' / '{model}')"
            );
        }
        let conn = crate::connectors::resolve_with(harness, None, personal)
            .map_err(|e| anyhow::anyhow!("harness '{harness}': {e:#}"))?;
        if !conn.is_agent {
            anyhow::bail!("harness '{harness}' is not an agent");
        }
        if !conn.supports_model {
            anyhow::bail!("harness '{harness}' cannot take a per-run model");
        }
        let clean = FleetEntry {
            harness: harness.to_string(),
            model: model.to_string(),
        };
        if !out.contains(&clean) {
            out.push(clean);
        }
    }
    Ok(out)
}

fn dedupe(entries: Vec<FleetEntry>) -> Vec<FleetEntry> {
    let mut out: Vec<FleetEntry> = Vec::new();
    for e in entries {
        if !out.contains(&e) {
            out.push(e);
        }
    }
    out
}

/// The planner-facing fleet section, rendered from the saved file. `None`
/// when no fleet exists — no section, no behaviour change.
pub fn brief() -> Option<String> {
    brief_for(&load())
}

/// The pure half of [`brief`], so the rendering is testable without touching
/// the operator's real `~/.zori`. Picks on a harness whose CLI has vanished
/// stay listed but marked NOT installed: the planner avoids them instead of
/// silently planning around the operator's roster.
pub fn brief_for(fleet: &[FleetEntry]) -> Option<String> {
    if fleet.is_empty() {
        return None;
    }
    let mut by_harness: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for e in fleet {
        by_harness
            .entry(e.harness.as_str())
            .or_default()
            .push(e.model.as_str());
    }
    let rows: Vec<String> = by_harness
        .iter()
        .map(|(h, models)| format!("- **{h}**{}: {}", installation_marker(h), models.join(", ")))
        .collect();
    Some(format!(
        "# Model fleet (the operator's picks)\n\n\
         The operator chose these models for this machine. Pick `model:` values from this list when a task fits one; a model outside it needs a reason the operator would accept.\n\n{}",
        rows.join("\n")
    ))
}

pub(crate) fn installation_marker(harness: &str) -> &'static str {
    let installed = crate::connectors::resolve(harness, None).is_ok_and(|conn| {
        conn.command
            .first()
            .is_some_and(|cmd| crate::catalog::executable_found(cmd, conn.env.get("PATH")))
    });
    if installed {
        ""
    } else {
        " — NOT installed on this machine; do not use"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pick(h: &str, m: &str) -> FleetEntry {
        FleetEntry {
            harness: h.into(),
            model: m.into(),
        }
    }

    #[test]
    fn validate_keeps_order_dedupes_and_trims() {
        let got = validate(&[
            pick(" coddy ", " neuraldeep/kimi-k2.6 "),
            pick("codex", "gpt-6.2-sol"),
            pick("coddy", "neuraldeep/kimi-k2.6"),
        ])
        .unwrap();
        assert_eq!(
            got,
            vec![
                pick("coddy", "neuraldeep/kimi-k2.6"),
                pick("codex", "gpt-6.2-sol")
            ]
        );
    }

    #[test]
    fn validate_rejects_empty_and_non_agent() {
        assert!(validate(&[pick("coddy", "")]).is_err(), "empty model");
        assert!(validate(&[pick("", "m")]).is_err(), "empty harness");
        assert!(
            validate(&[pick("echo", "x")]).is_err(),
            "echo is not an agent"
        );
        assert!(
            validate(&[pick("definitely-not-a-connector", "x")]).is_err(),
            "unknown harness"
        );
    }

    // A user-defined harness with no model_flag resolves as an agent, but its
    // `model:` has no flag to ride — the fleet's whole identity is the
    // (harness, model) pair, so saving one must be refused here, not failed
    // at boot.
    #[test]
    fn validate_rejects_an_agent_without_a_model_flag() {
        let mut personal = BTreeMap::new();
        personal.insert(
            "flagless".into(),
            HarnessOverride {
                command: Some(vec!["true".into()]),
                ..Default::default()
            },
        );
        let e = validate_with(&[pick("flagless", "some-model")], &personal)
            .unwrap_err()
            .to_string();
        assert!(
            e.contains("cannot take a per-run model"),
            "agent without model_flag must be rejected loudly: {e}"
        );
    }

    // The save/load round-trip must never touch the operator's real ~/.zori:
    // an explicit path is the test seam, same principle as Resolver::with_dirs.
    fn tempdir(tag: &str) -> PathBuf {
        let mut p = std::env::temp_dir();
        p.push(format!("zori-fleet-test-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    #[test]
    fn saves_huskies_atomically_and_model_only_saves_keep_them() {
        let dir = tempdir("roundtrip");
        let file = dir.join("fleet.json");
        let husky = Husky {
            name: "review".into(),
            skills: vec!["local-review".into()],
            ..Husky::default()
        };
        save_to(&file, &[pick("coddy", "kimi")], Some(vec![husky.clone()])).unwrap();
        let loaded = load_from(&file);
        assert_eq!(loaded.models, vec![pick("coddy", "kimi")]);
        assert_eq!(loaded.huskies, vec![husky.clone()]);

        save_to(&file, &[pick("codex", "gpt")], None).unwrap();
        let loaded = load_from(&file);
        assert_eq!(loaded.models, vec![pick("codex", "gpt")]);
        assert_eq!(loaded.huskies, vec![husky]);
        assert!(!dir.join("fleet.json.tmp").exists());

        save_to(&file, &[], Some(vec![])).unwrap();
        let loaded = load_from(&file);
        assert!(loaded.models.is_empty());
        assert!(loaded.huskies.is_empty());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn loads_legacy_fleets_and_discards_invalid_huskies_individually() {
        let dir = tempdir("legacy");
        let file = dir.join("fleet.json");
        std::fs::write(&file, r#"{"models":[{"harness":"codex","model":"gpt"}]}"#).unwrap();
        let loaded = load_from(&file);
        assert_eq!(loaded.models, vec![pick("codex", "gpt")]);
        assert!(loaded.huskies.is_empty());
        std::fs::write(
            &file,
            r#"{"models":[{"harness":"codex","model":"gpt"}],"huskies":[
            {"name":"compare","description":"personal"},
            {"name":"compare","description":"duplicate"},
            {"name":"utility","harness":"echo"},
            {"name":"wrong-type","skills":"review"},
            {"name":"relative","cwd":"my-repo"},
            {"name":"good","cwd":"~/my-repo"}
        ]}"#,
        )
        .unwrap();
        let loaded = load_from(&file);
        assert_eq!(loaded.models, vec![pick("codex", "gpt")]);
        assert_eq!(
            loaded
                .huskies
                .iter()
                .map(|h| h.name.as_str())
                .collect::<Vec<_>>(),
            vec!["compare", "good"]
        );
        assert_eq!(loaded.huskies[0].description.as_deref(), Some("personal"));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn missing_and_malformed_files_are_empty() {
        let dir = tempdir("malformed");
        let bad = dir.join("bad.json");
        std::fs::write(&bad, "{ not json").unwrap();
        for path in [dir.join("absent.json"), bad] {
            let loaded = load_from(&path);
            assert!(loaded.models.is_empty());
            assert!(loaded.huskies.is_empty());
        }
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn brief_lists_models_by_harness_and_marks_missing_clis() {
        let fleet = vec![
            pick("definitely-not-a-cli", "some/model"),
            pick("definitely-not-a-cli", "other/model"),
        ];
        let text = brief_for(&fleet).unwrap();
        assert!(text.contains("# Model fleet"), "carries its heading");
        assert!(
            text.contains("**definitely-not-a-cli** — NOT installed"),
            "flags a vanished CLI: {text}"
        );
        assert!(
            text.contains("some/model, other/model"),
            "groups one harness's models on one row"
        );
        assert!(brief_for(&[]).is_none(), "no fleet → no section at all");
    }
}
