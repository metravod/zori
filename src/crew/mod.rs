//! Zori Crew: persistent multi-agent teams with shared Team Chat, structured
//! inter-agent routing (`ask`/`handoff`/`reply`), non-invasive workspace diffs,
//! and restart-safe history.

pub mod context;
pub mod diff;
pub mod model;
pub mod scheduler;

pub use context::{
    attach_crew_skill, is_connector_resumable, is_member_read_only, render_resume_prompt, roster_of,
};
pub use model::CrewState;
pub use scheduler::{CrewCoordinator, CrewError};

#[cfg(test)]
mod tests;
pub mod workspace;
