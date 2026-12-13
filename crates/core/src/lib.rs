//! Light Code's backend: everything the Electron main process did, without UI.
//!
//! Ported module by module from `src/main` and `src/shared`. Each module keeps
//! the reasoning of its TypeScript original, because most of it records a real
//! bug that a simpler version had.

pub mod agent_bins;
pub mod agent_result;
pub mod agents;
pub mod inherited_env;
pub mod instance;
pub mod ps_quote;
pub mod quiet_status;
pub mod types;
