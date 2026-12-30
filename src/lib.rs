//! zori — run one task across several CLI coding agents as a small DAG.
//!
//! Design summary (see `.omut/decisions.md`):
//! - `config`: the YAML surface, a `Flow` of `Task`s, each `{ in, harness,
//!   model, out, depends_on }`, per the owner's brief.
//! - `dag`: level-based plan ported from zymi-core (D1: scheduler only, not
//!   the event-sourced engine).
//! - `connectors`: built-in harnesses and user overrides;
//!   models selected per run where the CLI supports it.
//! - `artifacts`: the single owner of the on-disk run layout — per-task
//!   attempt dirs, the manifest, checksums.
//! - `runner`: our own driver, spawning a child per task, level by level.
//! - `watchdog`: the supervisor — verdicts over finished attempts (nudge /
//!   retry / park-a-question) and the ask-protocol preamble.

pub mod artifacts;
pub mod auth;
pub mod catalog;
pub mod cli_runtime;
pub mod compare;
pub mod config;
pub mod connectors;
pub mod control;
pub mod crew;
pub mod dag;
pub mod derby;
pub mod fleet;
pub mod gc;
pub mod husky;
pub mod limits;
pub mod models;
pub mod proposal;
pub mod runner;
pub mod skills;
pub mod state;
pub mod team;
pub mod ui;
pub mod update;
pub mod watchdog;

pub use config::{Flow, Task};
