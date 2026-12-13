//! Types shared across the backend and the UI (was src/shared/ipc.ts).

use serde::{Deserialize, Serialize};

/// What an agent pane is doing, as the status dot shows it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PaneStatus {
    Working,
    WaitingInput,
    WaitingApproval,
    Idle,
}

/// Where a status came from. `Heuristic` is a guess from an agent's terminal
/// going quiet (see quiet_status): shown as ≈, never `WaitingApproval`, and
/// nothing acts on it unattended, not the babysitter, not an approve.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum StatusSource {
    Hook,
    Transcript,
    Heuristic,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StatusUpdate {
    pub pane_id: String,
    pub status: PaneStatus,
    /// Name of the most recent tool Claude invoked (Edit/Bash/...), if any.
    pub last_tool: Option<String>,
    /// Timestamp (ms) of the last transcript change for this session.
    pub last_activity: u64,
    /// None means Claude's hooks or transcript, as always.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<StatusSource>,
}
