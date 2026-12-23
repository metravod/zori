//! `zori ui` — the interactive console server.
//!
//! Turns zori's one-shot runner into a long-lived, collaborative console: the
//! server owns one or more [`TrackedRun`]s, exposes each as a live [`Emitter`]
//! (authoritative state + a broadcast of whole snapshots), persists every
//! snapshot to `state.json`, and offers HTTP endpoints to read a run, watch it
//! over SSE, steer a finished node (resume its harness session with a human
//! turn), and re-run nodes. The browser SPA is a pure function of the snapshot.
//!
//! Endpoints (JSON in/out unless noted):
//!   GET  /                                  the SPA (embedded HTML)
//!   GET  /api/settings                      {default_cwd: string | null}
//!   PATCH /api/settings {default_cwd}       save the console's default project folder
//!   GET  /api/runs                          list runs (id, name, status, …)
//!   POST /api/runs   {path, inputs?}        boot a flow file, returns run_id
//!   GET  /api/runs/:id                      the full RunState snapshot
//!   GET  /api/runs/:id/events               legacy SSE stream of RunState snapshots
//!   GET  /api/runs/:id/ui-events            compact browser SSE stream
//!   GET  /api/runs/:id/nodes/:node/details  lazy transcript/output detail for one node
//!   GET  /api/runs/:id/transcript/:node     a node's turn list
//!   GET  /api/runs/:id/team-context/:node   live team context for a node
//!   POST /api/runs/:id/steer  {node,text}   resume a Done node with a message
//!   POST /api/runs/:id/answer {node,text}   answer a Waiting node's parked question
//!   POST /api/runs/:id/rerun  {node,mode}   restart, or continue with a handoff brief
//!   POST /api/runs/:id/update-node        edit a Pending node before it starts
//!   POST /api/runs/:id/rerun-stale          re-run every Stale node
//!   POST /api/runs/:id/patch  {add,wire,unwire,remove,pos}  edit a live graph
//!   GET  /api/runs/:id/flow                 the run's effective flow spec
//!   GET  /api/version                       {version, latest, available, can_update, phase, …}
//!   POST /api/update                        install the latest release, then restart (202)
//!
//! Flow-builder endpoints (the "Build" tab of the SPA — click a pipeline
//! together instead of hand-writing YAML; the server is the single authority
//! on what is a valid flow, the browser never re-implements validation):
//!   GET  /api/harnesses                     built-in harness catalog (id, model support, cmd)
//!   GET  /api/harnesses/:id/models          live model list for that harness (?refresh=1)
//!   GET  /api/flows                         list *.yml under the flows dir
//!   GET  /api/flows/open?path=…             read + parse a flow file → {yaml, flow}
//!   POST /api/flows/validate {flow}         check a spec → {ok, levels} or {ok:false, error}
//!   POST /api/flows/save   {flow, path?}    validate, write YAML → {path, yaml}
//!   POST /api/flows/boot   {flow, path?, inputs?}  save then boot → {run_id, path}
//!
//! The `state.json` on disk is the same shape as `GET /api/runs/:id`; a restart
//! can reload a finished run's transcript from it (in-progress children do not
//! survive a restart and come back `Stale`).

use std::collections::HashMap;
use std::convert::Infallible;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use anyhow::Context as _;
use axum::body::Body;
use axum::extract::{Path as AxPath, Query, State};
use axum::http::header::{HOST, ORIGIN};
use axum::http::{header, Method, StatusCode};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures_util::Stream;
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::io::AsyncReadExt;
use tokio::sync::broadcast;

use crate::config::{Flow, Task};
use crate::runner::{plan, TrackedRun};
use crate::state::{Emitter, RunState, TaskStatus};

mod auth;
mod catalog;
mod chat;
mod compare;
mod control;
mod crew;
mod derby;
mod guard;
mod proposal;
mod router;
mod runs;
mod settings;
mod spec;
mod state;
mod version;

use auth::{
    agent_whoami, auth_guard, auth_login, auth_logout, auth_status, validate_exposure_policy,
};
use catalog::{
    get_fleet, harness_models, harnesses, list_flows, list_skills, open_flow, planner_catalog,
    put_fleet,
};
#[cfg(test)]
use chat::ChatRequest;
#[cfg(test)]
use chat::{chat_cwd, chat_flow_yaml, resolve_project_dir};
use chat::{planner_run_context, start_chat};
use compare::get_compare;
#[cfg(test)]
use control::validate_task_edit;
#[cfg(test)]
use control::UpdateNodeReq;
use control::{
    answer, approve_action, boot_flow, epoch_secs, list_actions, patch_graph, reject_action, rerun,
    rerun_stale, run_flow, slug, spawn_node, steer, stop, submit_verdict, team_context,
    unblock_node, update_node, BootReq,
};
#[cfg(test)]
use control::{RerunMode, RerunReq};
use derby::get_derby;
#[cfg(test)]
use guard::normalize_host;
use guard::{boundary_guard, AllowedHosts};
use proposal::{place_proposal, reject_proposal, run_proposal};
pub use router::{start, UiOptions};
use runs::{
    boot, events, get_run, list_runs, load_existing_runs, node_artifact_file, node_artifacts,
    node_details, spawn_persister, transcript, ui_events, ui_state,
};
#[cfg(test)]
use runs::{load_run, manifest_run_inputs};
#[cfg(test)]
use spec::claim_flow_file;
pub(crate) use spec::merge_ref_deps;
#[cfg(test)]
use spec::spec_to_yaml;
use spec::{
    boot_spec, expand_spec, input_refs, missing_inputs, missing_inputs_error,
    missing_inputs_filtered, missing_task_harness, parse_spec, save_flow, step_refs,
    upstream_closure, validate_flow, validate_spec, write_flow_file,
};
pub use spec::{missing_input_warnings, validate_flow_spec, validate_harness_presence};
#[cfg(test)]
use state::lock_recovering;
use state::{lookup, runs_guard, ApiError, AppState, ManagedRun, PersisterHandle, RunHandle};
use version::{restart_if_requested, version_get, version_post};

#[cfg(test)]
mod ui_tests;
