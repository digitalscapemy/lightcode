//! Light Code app logic without UI: ported from the renderer and src/shared.
//!
//! Pure and testable. Each module keeps the reasoning comments of its
//! TypeScript original, since most of them record a real bug.

pub mod types;
pub mod layouts;
pub mod split_tree;
pub mod pane_nav;
pub mod crew;
pub mod crew_events;
pub mod lc_policy;
pub mod keys;
pub mod fuzzy;
pub mod commands;
pub mod coexist;
pub mod agent_picker;
pub mod paths;
pub mod recent_projects;
pub mod squad;
pub mod fan_out;
pub mod babysitter;
pub mod store;
pub mod pause_guard;
pub mod external_url;
pub mod changelog;
pub mod guides;
