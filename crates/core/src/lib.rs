//! Light Code's backend: everything the Electron main process did, without UI.
//!
//! Ported module by module from `src/main` and `src/shared`. Each module keeps
//! the reasoning of its TypeScript original, because most of it records a real
//! bug that a simpler version had.

pub mod account_providers;
pub mod agent_hooks;
pub mod agent_bins;
pub mod agent_result;
pub mod agents;
pub mod git;
pub mod inherited_env;
pub mod instance;
pub mod lc;
pub mod lc_cli;
pub mod lc_server;
pub mod permission_check;
pub mod plan_limits;
pub mod proc;
pub mod ps_quote;
pub mod pty;
pub mod quiet_status;
pub mod release_notes;
pub mod roles;
pub mod shell;
pub mod shortcut_paths;
pub mod shortcuts;
pub mod squad_reports;
pub mod state_store;
pub mod tool_check;
pub mod tools;
pub mod types;
pub mod usage;
