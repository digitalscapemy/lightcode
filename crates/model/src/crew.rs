//! Crews: panes that work together, and what has to stay true about them as
//! the layout around them changes (was src/shared/crew.ts).
//!
//! Pure, and shared, because both the layout code and the tests need the same
//! answers without a window to ask.
//!
//! A crew is an orchestra lead and the workers it drives. Membership lives on
//! each pane's own layout node (PaneNode::crew), so it is saved, restored and
//! carried through a reshape by the code that already does those things for a
//! pane's name and folder. Nothing here holds state of its own.

use crate::types::{Orientation, PaneNode, PaneNodeCrew};
use core_lc::types::PaneStatus;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::hash::Hash;

/// Copy what a pane remembers about itself onto the node that replaces it.
///
/// Reshaping a tab builds a fresh tree from a preset, and the preset knows only
/// pane ids. Everything else on the old node (its title, its folder, its squad
/// role) has to be carried across by hand, and the hand-written version copied
/// `cwd` and `name` and nothing more. A reshape therefore stripped every squad
/// pane of its role on disk while the pane on screen still showed it, and the
/// next restart brought the squad back as plain terminals.
///
/// Everything except identity is carried, rather than a list of known fields,
/// so a field added to PaneNode later survives a reshape without anyone having
/// to remember this function exists. In TS that was a spread of every key but
/// `type` and `id`; here the destructure below names every field with no `..`,
/// so a field added to PaneNode is a compile error until it is carried. `id`
/// belongs to the new node.
///
/// Like `Object.assign`, a field the old node does not have leaves the new
/// node's value alone. Mutates and returns `to`; `from` is left alone.
pub fn carry_node_meta<'a>(from: Option<&PaneNode>, to: &'a mut PaneNode) -> &'a mut PaneNode {
    let Some(from) = from else { return to };
    let PaneNode { id: _, name, cwd, role, crew, agent } = from;
    if name.is_some() {
        to.name = name.clone();
    }
    if cwd.is_some() {
        to.cwd = cwd.clone();
    }
    if role.is_some() {
        to.role = role.clone();
    }
    if crew.is_some() {
        to.crew = crew.clone();
    }
    if agent.is_some() {
        to.agent = agent.clone();
    }
    to
}

/// FNV-1a, 32 bits. Stable across runs and platforms, which is all it is for.
///
/// Over UTF-16 code units, as `charCodeAt` read them: crew ids derived from it
/// are saved in state.json, so the Electron app and this one must agree.
fn hash(text: &str) -> u32 {
    let mut h: u32 = 0x811c_9dc5;
    for unit in text.encode_utf16() {
        h ^= u32::from(unit);
        h = h.wrapping_mul(0x0100_0193);
    }
    h
}

/// `n.toString(36)`, for a u32.
fn base36(mut n: u32) -> String {
    const DIGITS: &[u8; 36] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    if n == 0 {
        return "0".into();
    }
    let mut out = Vec::new();
    while n > 0 {
        out.push(DIGITS[(n % 36) as usize]);
        n /= 36;
    }
    out.reverse();
    String::from_utf8(out).expect("base36 digits are ASCII")
}

/// The crew id a squad folder stands for.
///
/// Derived rather than minted so that the squad that opens today and the squad
/// from before crews existed, adopted on restore, arrive at the same id, and so
/// a pane adopted later joins the crew its siblings are already in.
pub fn crew_id_for(squad_dir: &str) -> String {
    format!("c_{}", base36(hash(&squad_dir.replace('\\', "/"))))
}

/// The colour a crew is drawn in, as a hue in degrees.
///
/// From the id, so the same crew is the same colour after a restart and two
/// crews in one window are told apart without anyone choosing a palette.
pub fn crew_hue(crew_id: &str) -> u32 {
    hash(crew_id) % 360
}

/// What a handle may look like: something you can type after an @ in a shell.
/// `^[a-z0-9][a-z0-9-]{0,23}$`.
fn is_handle(s: &str) -> bool {
    let b = s.as_bytes();
    !b.is_empty()
        && b.len() <= 24
        && (b[0].is_ascii_lowercase() || b[0].is_ascii_digit())
        && b[1..].iter().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-')
}

/// `@lead` always means the crew's lead (resolve_target looks it up before any
/// handle), so a worker called `lead` could never be reached by its own name.
/// The lead itself may wear it: there the two meanings agree.
const LEAD_HANDLE: &str = "lead";

fn taken_set<S: AsRef<str>>(taken: impl IntoIterator<Item = S>, lead: bool) -> HashSet<String> {
    let mut used: HashSet<String> = taken.into_iter().map(|h| h.as_ref().to_lowercase()).collect();
    if !lead {
        used.insert(LEAD_HANDLE.to_string());
    }
    used
}

/// Fold free text into handle shape: lowercase, every run of anything else a
/// single dash, no dash at either end, at most 20 long. Empty when nothing
/// usable was left.
fn slug(base: &str) -> String {
    let lower = base.to_lowercase();
    let mut out = String::new();
    let mut dash = false;
    for c in lower.chars() {
        if c.is_ascii_lowercase() || c.is_ascii_digit() {
            if dash && !out.is_empty() {
                out.push('-');
            }
            dash = false;
            out.push(c);
        } else {
            dash = true;
        }
    }
    // Leading dashes were never written and trailing ones never flushed, so
    // only the cut at 20 can leave one at the end.
    out.truncate(20);
    while out.ends_with('-') {
        out.pop();
    }
    out
}

/// A free handle, as close to `base` as the crew allows.
///
/// `base` is usually a role id or a word somebody typed, so it is folded into
/// handle shape first; a second developer becomes `developer-2` rather than
/// being refused, because the person asked for a developer, not for a name.
/// Only a lead (`lead` true) is handed `lead` itself; a worker gets `lead-2`.
pub fn next_handle<S: AsRef<str>>(base: &str, taken: impl IntoIterator<Item = S>, lead: bool) -> String {
    let used = taken_set(taken, lead);
    let mut slug = slug(base);
    if slug.is_empty() {
        slug = "worker".into();
    }
    if !used.contains(&slug) {
        return slug;
    }
    (2..)
        .map(|i| format!("{slug}-{i}"))
        .find(|candidate| !used.contains(candidate))
        .expect("an unbounded range always finds a free handle")
}

/// Why a typed handle will not do, or None when it will. For the dialogs.
pub fn handle_error<S: AsRef<str>>(value: &str, taken: impl IntoIterator<Item = S>, lead: bool) -> Option<String> {
    if !is_handle(value) {
        return Some("Lowercase letters, digits and dashes, starting with a letter or digit, up to 24.".into());
    }
    if !lead && value == LEAD_HANDLE {
        return Some("@lead always means the orchestra's lead, pick another name for a worker.".into());
    }
    if taken.into_iter().any(|h| h.as_ref().to_lowercase() == value) {
        return Some(format!("@{value} is already in this orchestra."));
    }
    None
}

/// Members of one crew, in the order given (reading order, when from a layout).
pub fn crew_members<'a>(nodes: &'a [PaneNode], crew_id: &str) -> Vec<&'a PaneNode> {
    nodes.iter().filter(|n| n.crew.as_ref().is_some_and(|c| c.id == crew_id)).collect()
}

/// A crew field that is a crew at all. In TS this also caught a crew that was
/// not an object; serde has already refused those, which leaves the empty id.
fn valid_crew(crew: &PaneNodeCrew) -> bool {
    !crew.id.is_empty()
}

/// Settle every crew into a shape the rest of the app can rely on.
///
/// A crew can be bent out of shape by things that are nobody's fault: a state
/// file from another version, a lead closed out from under its workers, two
/// panes linked under the same name. None of these is worth an error, so this
/// repairs them softly and in place:
///
///  - a crew field that is not a crew at all is dropped;
///  - a member with no handle is given one;
///  - a second lead stops being one, the first in reading order keeps it;
///  - a handle used twice is renamed on its second holder, and a worker
///    called `lead` is renamed too (`@lead` is the lead's, whatever its handle);
///  - a lone member that is not a lead is unlinked: a crew of one worker and
///    nobody to direct it is just a pane with a chip on it.
///
/// A lead alone is kept. That is an orchestra waiting for its first worker,
/// which is exactly what "Conduct from here" makes.
///
/// (The TS also dropped `lead` and `stripCollapsed` values that were not
/// `true`; here both are plain bools, so there is nothing of that to repair.)
///
/// Mutates the nodes; returns how many it changed.
pub fn normalise_crews(nodes: &mut [PaneNode]) -> usize {
    let mut changed = 0;
    // Crew ids in the order first seen, each with its members' indices.
    let mut groups: Vec<(String, Vec<usize>)> = Vec::new();
    for (i, node) in nodes.iter_mut().enumerate() {
        let Some(crew) = &node.crew else { continue };
        if !valid_crew(crew) {
            node.crew = None;
            changed += 1;
            continue;
        }
        match groups.iter_mut().find(|(id, _)| *id == crew.id) {
            Some((_, members)) => members.push(i),
            None => groups.push((crew.id.clone(), vec![i])),
        }
    }

    for (_, members) in &groups {
        let mut lead: Option<usize> = None;
        let mut taken: Vec<String> = Vec::new();
        for &i in members {
            let role_id = nodes[i].role.as_ref().map(|r| r.id.clone());
            let crew = nodes[i].crew.as_mut().expect("grouped nodes have a crew");
            if crew.lead {
                if lead.is_none() {
                    lead = Some(i);
                } else {
                    crew.lead = false;
                    changed += 1;
                }
            }
            let handle = crew.handle.to_lowercase();
            let is_lead = crew.lead;
            if !is_handle(&handle) || taken.contains(&handle) || (!is_lead && handle == LEAD_HANDLE) {
                let base = if is_handle(&handle) { handle } else { role_id.unwrap_or_else(|| "worker".into()) };
                crew.handle = next_handle(&base, &taken, is_lead);
                changed += 1;
            } else if crew.handle != handle {
                crew.handle = handle;
                changed += 1;
            }
            taken.push(crew.handle.clone());
        }
        if members.len() == 1 && lead.is_none() {
            nodes[members[0]].crew = None;
            changed += 1;
        }
    }
    changed
}

/// The default answer to "does this role lead?" for adopt_legacy_squads.
pub fn is_orchestrator_role(role_id: &str) -> bool {
    role_id == "orchestrator"
}

/// Turn squads opened before crews existed into crews, the orchestrator role
/// leading. See adopt_legacy_squads_with.
pub fn adopt_legacy_squads(nodes: &mut [PaneNode]) -> usize {
    adopt_legacy_squads_with(nodes, is_orchestrator_role)
}

/// Turn squads opened before crews existed into crews.
///
/// Those panes remember their role and their squad folder and nothing else, so
/// the folder is what groups them: every pane pointing at one squad folder was
/// opened by one squad. Its id comes from the folder (crew_id_for), which is
/// also how a squad opened today names its crew, so the two cannot disagree.
/// `is_lead_role` picks the role that leads; every handle is the role id.
///
/// Panes that already have a crew are left as they are. Mutates the nodes;
/// returns how many it adopted. Run normalise_crews afterwards: a squad whose
/// other panes were closed leaves a lone worker, and that is its job to tidy.
pub fn adopt_legacy_squads_with(nodes: &mut [PaneNode], is_lead_role: impl Fn(&str) -> bool) -> usize {
    let mut adopted = 0;
    for i in 0..nodes.len() {
        if nodes[i].crew.is_some() {
            continue;
        }
        let Some(role) = nodes[i].role.clone() else { continue };
        let id = crew_id_for(&role.squad_dir);
        let members = crew_members(nodes, &id);
        let lead = is_lead_role(&role.id) && !members.iter().any(|m| m.crew.as_ref().is_some_and(|c| c.lead));
        let handle = next_handle(&role.id, members.iter().filter_map(|m| m.crew.as_ref().map(|c| c.handle.as_str())), lead);
        nodes[i].crew = Some(PaneNodeCrew { id, handle, lead, strip_collapsed: false });
        adopted += 1;
    }
    adopted
}

/// One pane as target resolution needs to see it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CrewPane {
    pub pane: String,
    pub crew: Option<PaneNodeCrew>,
    /// Squad role id, which `@role` matches when no handle does.
    pub role: Option<String>,
}

/// What `lc` means by a target. Ok holds the pane ids it names.
///
///  - `p_xxx`  that pane, untouched; whether it exists is the caller's question;
///  - `@lead`  the lead of your crew;
///  - `@*`     everyone in your crew but you;
///  - `@name`  the member of your crew with that handle, or failing that the one
///    holding that role.
///
/// Inside your own crew first, because that is what a lead addressing
/// `@developer` means, and two orchestras in one window each have one. Only
/// when your crew has nobody by that name is the rest of the window searched:
/// a person in a plain pane addressing a crew by handle is a reasonable thing
/// to do, and whether driving it is wise is can_drive's question, not this one's.
///
/// A name that matches more than one pane is refused rather than guessed at:
/// sending to the wrong one of two developers is worse than being asked which.
pub fn resolve_target(target: &str, from: Option<&str>, all: &[CrewPane]) -> Result<Vec<String>, String> {
    let Some(rest) = target.strip_prefix('@') else { return Ok(vec![target.to_string()]) };
    let name = rest.to_lowercase();
    if name.is_empty() {
        return Err("An @ needs a name after it: @lead, @*, or a handle from `lc ls --crew`.".into());
    }
    let own: Option<&str> = from
        .and_then(|f| all.iter().find(|p| p.pane == f))
        .and_then(|p| p.crew.as_ref())
        .map(|c| c.id.as_str());
    let in_crew = |p: &&CrewPane| p.crew.as_ref().map(|c| c.id.as_str()) == own;
    let mine: Vec<&CrewPane> = if own.is_none() { Vec::new() } else { all.iter().filter(in_crew).collect() };

    if name == "*" {
        if own.is_none() {
            return Err("@* means everyone in your crew, and this pane is not in one.".into());
        }
        let others: Vec<String> = mine.iter().filter(|p| Some(p.pane.as_str()) != from).map(|p| p.pane.clone()).collect();
        if others.is_empty() {
            return Err("Your crew has nobody in it but you yet.".into());
        }
        return Ok(others);
    }

    let pick = |found: Vec<&CrewPane>| -> Option<Result<Vec<String>, String>> {
        match found.len() {
            0 => None,
            1 => Some(Ok(vec![found[0].pane.clone()])),
            _ => Some(Err(format!(
                "{target} could mean {}. Name the pane id instead.",
                found.iter().map(|p| p.pane.as_str()).collect::<Vec<_>>().join(" or ")
            ))),
        }
    };

    let everyone: Vec<&CrewPane> = all.iter().collect();

    if name == LEAD_HANDLE {
        let pool = if own.is_none() { &everyone } else { &mine };
        let leads = pool.iter().copied().filter(|p| p.crew.as_ref().is_some_and(|c| c.lead)).collect();
        if let Some(hit) = pick(leads) {
            return hit;
        }
        return Err(if own.is_none() {
            "There is no orchestra lead in this window to address.".into()
        } else {
            "Your crew has no lead right now.".into()
        });
    }

    let by_handle = |p: &&CrewPane| p.crew.as_ref().is_some_and(|c| c.handle == name);
    let by_role = |p: &&CrewPane| p.role.as_deref() == Some(name.as_str());
    let pools: Vec<&Vec<&CrewPane>> = if own.is_none() { vec![&everyone] } else { vec![&mine, &everyone] };
    for pool in pools {
        let hit = pick(pool.iter().copied().filter(by_handle).collect())
            .or_else(|| pick(pool.iter().copied().filter(by_role).collect()));
        if let Some(hit) = hit {
            return hit;
        }
    }
    Err(format!("Nobody answers to {target}. Try: lc ls --crew"))
}

/// What can_drive decided.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DriveVerdict {
    Allow { warning: Option<String> },
    Refuse { error: String },
}

impl DriveVerdict {
    pub fn allowed(&self) -> bool {
        matches!(self, DriveVerdict::Allow { .. })
    }

    fn ok() -> Self {
        DriveVerdict::Allow { warning: None }
    }
}

/// The question can_drive answers: may `from` drive `target`?
#[derive(Clone, Copy, Debug, Default)]
pub struct DriveRequest<'a> {
    /// The calling pane, when anyone can name it.
    pub from: Option<&'a str>,
    pub from_crew: Option<&'a PaneNodeCrew>,
    pub target: &'a str,
    pub target_crew: Option<&'a PaneNodeCrew>,
    /// Either side's crew is marked strict.
    pub strict: bool,
    /// The caller did not present the app's token.
    pub unverified: bool,
}

/// Whether one pane may drive another, judged by crew.
///
/// Warn, never block, by default. Driving outside your crew, or a worker
/// driving its own lead, is usually a mistake but not always one, so it goes
/// through with a warning the caller reads on stderr and an amber badge the
/// person sees on the pane. Only a crew the person has marked strict turns those
/// warnings into refusals; `strict` is true when either side's crew is.
///
/// Panes outside any crew, driven by panes outside any crew, are not this
/// function's business: that is how `lc` worked before crews, and it still does.
/// Nor is a caller nobody can name, except where a crew is strict: there a
/// caller without the app's token could be claiming to be anyone, so it is
/// refused rather than taken at its word.
pub fn can_drive(o: &DriveRequest) -> DriveVerdict {
    if o.strict && (o.from.is_none() || o.unverified) {
        return DriveVerdict::Refuse {
            error: "This crew is set to strict, and only lc run from a pane the app started (with its token) may drive it."
                .into(),
        };
    }
    if o.from.is_none() {
        return DriveVerdict::ok();
    }
    let target = o.target;
    let concern = match (o.from_crew, o.target_crew) {
        (Some(from), Some(to)) if from.id == to.id => (!from.lead && to.lead).then(|| {
            format!(
                "{target} is your lead (@{}). Workers report through the squad folder; typing into the lead lands in the middle of whatever it is directing.",
                to.handle
            )
        }),
        (Some(_), Some(to)) => Some(format!("{target} (@{}) plays in another orchestra, not yours.", to.handle)),
        (Some(_), None) => Some(format!("{target} is outside your crew.")),
        (None, Some(to)) => Some(format!(
            "{target} is @{} in an orchestra you are not part of; its lead may be driving it too.",
            to.handle
        )),
        (None, None) => None,
    };
    match concern {
        None => DriveVerdict::ok(),
        Some(c) if o.strict => DriveVerdict::Refuse { error: format!("{c} This crew is set to strict, so it was not done.") },
        Some(c) => DriveVerdict::Allow { warning: Some(c) },
    }
}

fn status_rank(s: PaneStatus) -> u8 {
    match s {
        PaneStatus::WaitingApproval => 3,
        PaneStatus::WaitingInput => 2,
        PaneStatus::Working => 1,
        PaneStatus::Idle => 0,
    }
}

/// The status a crew is shown with: its neediest member's.
///
/// A worker blocked on a permission prompt outranks everything, because nothing
/// in the crew moves past it until a person answers. Members with no status
/// count as idle; an empty crew is idle.
pub fn crew_status(statuses: impl IntoIterator<Item = Option<PaneStatus>>) -> PaneStatus {
    let mut worst = PaneStatus::Idle;
    for s in statuses.into_iter().flatten() {
        if status_rank(s) > status_rank(worst) {
            worst = s;
        }
    }
    worst
}

/// A pane's place in its tab, as fractions of the tab (pane_nav::pane_rects).
#[derive(Clone, Debug, PartialEq)]
pub struct CrewRect {
    pub id: String,
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

/// A crew member as link_segments needs to see it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LinkMember {
    pub pane: String,
    pub lead: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct LinkSegment {
    /// The worker the line runs to.
    pub pane: String,
    pub x1: f64,
    pub y1: f64,
    pub x2: f64,
    pub y2: f64,
}

/// The lines from a lead to each of its workers, centre to centre, in the same
/// 0..1 fractions as the rects: ready for an SVG with a 0 0 1 1 viewBox.
///
/// Only members with a rect are drawn: a worker in another tab is not on this
/// screen to point at. No lead on screen, no lines.
pub fn link_segments(rects: &[CrewRect], members: &[LinkMember]) -> Vec<LinkSegment> {
    let at: HashMap<&str, &CrewRect> = rects.iter().map(|r| (r.id.as_str(), r)).collect();
    let Some(lead) = members.iter().position(|m| m.lead && at.contains_key(m.pane.as_str())) else {
        return Vec::new();
    };
    let from = at[members[lead].pane.as_str()];
    members
        .iter()
        .enumerate()
        .filter(|(i, _)| *i != lead)
        .filter_map(|(_, m)| {
            let r = at.get(m.pane.as_str())?;
            Some(LinkSegment {
                pane: m.pane.clone(),
                x1: from.x + from.w / 2.0,
                y1: from.y + from.h / 2.0,
                x2: r.x + r.w / 2.0,
                y2: r.y + r.h / 2.0,
            })
        })
        .collect()
}

/// Where work_slot says a new worker goes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkerSlot {
    /// The pane to split.
    pub target: String,
    pub orientation: Orientation,
}

/// Where a new worker goes: beside the largest worker already on screen, or to
/// the right of the lead when there are none yet.
///
/// The largest, because splitting it costs the least legibility; across its
/// longer side, so a tall column of workers grows another row rather than
/// shredding into slivers.
pub fn worker_slot<S: AsRef<str>>(rects: &[CrewRect], lead_id: &str, worker_ids: &[S]) -> WorkerSlot {
    let mut best: Option<&CrewRect> = None;
    for r in rects {
        if !worker_ids.iter().any(|w| w.as_ref() == r.id) {
            continue;
        }
        if best.is_none_or(|b| r.w * r.h > b.w * b.h) {
            best = Some(r);
        }
    }
    match best {
        None => WorkerSlot { target: lead_id.to_string(), orientation: Orientation::Row },
        Some(b) => WorkerSlot {
            target: b.id.clone(),
            orientation: if b.w > b.h { Orientation::Row } else { Orientation::Column },
        },
    }
}

/// What happened in a crew, as `lc events` reports it and the panel's timeline
/// will show it. Only crew members produce these; a plain pane never does.
///
///  - `Status`      the member's agent moved: working, waiting, approval, idle;
///  - `Spawned`     a worker was opened (`lc spawn`);
///  - `Sent`        text was typed into it from outside, by `by`;
///  - `Approved` / `Denied` / `Interrupted`  its prompt answered, its turn stopped;
///  - `Exited` / `Closed`  its shell ended, or the pane went;
///  - `Paused` / `Resumed`  the person took the baton back, or handed it over;
///  - `Reported`    it filed a report in the squad folder (`detail` is the file).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CrewEventKind {
    Status,
    Spawned,
    Sent,
    Approved,
    Denied,
    Interrupted,
    Exited,
    Closed,
    Paused,
    Resumed,
    Reported,
}

impl CrewEventKind {
    /// The word `lc events` prints, the same one serde writes.
    pub fn as_str(self) -> &'static str {
        match self {
            CrewEventKind::Status => "status",
            CrewEventKind::Spawned => "spawned",
            CrewEventKind::Sent => "sent",
            CrewEventKind::Approved => "approved",
            CrewEventKind::Denied => "denied",
            CrewEventKind::Interrupted => "interrupted",
            CrewEventKind::Exited => "exited",
            CrewEventKind::Closed => "closed",
            CrewEventKind::Paused => "paused",
            CrewEventKind::Resumed => "resumed",
            CrewEventKind::Reported => "reported",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CrewEvent {
    /// Rises by one per event, across every crew. `lc events --since` takes it.
    pub seq: u64,
    /// When, in ms.
    pub at: u64,
    pub crew: String,
    pub pane: String,
    pub handle: String,
    pub kind: CrewEventKind,
    /// For `Status`: the word `lc ls` would show (working, waiting, approval, idle).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    /// Who did it: `you` (a person), `@handle`, or a pane id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by: Option<String>,
    /// A short note: the first of the text sent, the tool asked about.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// One run of group_by_crew: a crew's members, or rows in no crew (`crew` None).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CrewGroup<T, K = String> {
    pub crew: Option<K>,
    pub items: Vec<T>,
}

/// Rows in reading order, with each crew's members pulled together at the
/// place its first member appears: Mission Control's grouping. Rows in no
/// crew stay where they were, so a list with no crew in it comes back as one
/// plain group, exactly as it went in. Pure.
pub fn group_by_crew<T, K, F>(items: impl IntoIterator<Item = T>, crew_of: F) -> Vec<CrewGroup<T, K>>
where
    K: Eq + Hash + Clone,
    F: Fn(&T) -> Option<K>,
{
    let mut out: Vec<CrewGroup<T, K>> = Vec::new();
    let mut by_crew: HashMap<K, usize> = HashMap::new();
    for item in items {
        let Some(crew) = crew_of(&item) else {
            match out.last_mut() {
                Some(last) if last.crew.is_none() => last.items.push(item),
                _ => out.push(CrewGroup { crew: None, items: vec![item] }),
            }
            continue;
        };
        match by_crew.get(&crew) {
            Some(&i) => out[i].items.push(item),
            None => {
                by_crew.insert(crew.clone(), out.len());
                out.push(CrewGroup { crew: Some(crew), items: vec![item] });
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::PaneNodeRole;

    fn crew(id: &str, handle: &str, lead: bool) -> PaneNodeCrew {
        PaneNodeCrew { id: id.into(), handle: handle.into(), lead, strip_collapsed: false }
    }

    fn role(id: &str, squad_dir: &str) -> PaneNodeRole {
        PaneNodeRole { id: id.into(), squad_dir: squad_dir.into() }
    }

    // carry_node_meta

    // The bug it was written for: a layout preset dropped every squad role.
    #[test]
    fn carry_carries_the_role_across_a_reshape_along_with_the_title_and_folder() {
        let before = PaneNode {
            name: Some("Dev".into()),
            cwd: Some("/repo".into()),
            role: Some(role("developer", "/repo/.squad")),
            ..PaneNode::new("p_a")
        };
        let mut after = PaneNode::new("p_a");
        carry_node_meta(Some(&before), &mut after);
        assert_eq!(after, before);
    }

    // A field added to PaneNode later must not need this function updated. In
    // Rust that is enforced by the compiler (the destructure in
    // carry_node_meta has no `..`); this checks every field there is today.
    #[test]
    fn carry_carries_fields_it_was_never_told_about() {
        let before = PaneNode {
            id: "p_a".into(),
            name: Some("n".into()),
            cwd: Some("/c".into()),
            role: Some(role("r", "/s")),
            crew: Some(crew("c", "h", true)),
            agent: Some("gemini".into()),
        };
        let mut after = PaneNode::new("p_a");
        assert_eq!(*carry_node_meta(Some(&before), &mut after), before);
    }

    #[test]
    fn carry_keeps_the_new_node_its_own_id() {
        let old = PaneNode { cwd: Some("/x".into()), ..PaneNode::new("p_old") };
        let mut new = PaneNode::new("p_new");
        carry_node_meta(Some(&old), &mut new);
        assert_eq!(new, PaneNode { cwd: Some("/x".into()), ..PaneNode::new("p_new") });
    }

    #[test]
    fn carry_leaves_a_fresh_pane_alone_when_there_was_nothing_before_it() {
        let mut fresh = PaneNode::new("p_new");
        carry_node_meta(None, &mut fresh);
        assert_eq!(fresh, PaneNode::new("p_new"));
    }

    #[test]
    fn carry_does_not_touch_the_node_it_copies_from() {
        let before = PaneNode { name: Some("Dev".into()), ..PaneNode::new("p_a") };
        let mut b = PaneNode::new("p_b");
        carry_node_meta(Some(&before), &mut b);
        assert_eq!(before, PaneNode { name: Some("Dev".into()), ..PaneNode::new("p_a") });
    }

    #[test]
    fn carry_carries_crew_and_agent_across_a_reshape() {
        let before = PaneNode { crew: Some(crew("c", "dev", false)), agent: Some("claude".into()), ..PaneNode::new("p_a") };
        let mut after = PaneNode::new("p_a");
        assert_eq!(*carry_node_meta(Some(&before), &mut after), before);
    }

    // One window, two orchestras and a plain pane, the shape every test below uses.
    fn window() -> Vec<CrewPane> {
        let p = |pane: &str, c: Option<PaneNodeCrew>, role: Option<&str>| CrewPane {
            pane: pane.into(),
            crew: c,
            role: role.map(String::from),
        };
        vec![
            p("p_lead", Some(crew("c_a", "orchestrator", true)), Some("orchestrator")),
            p("p_dev", Some(crew("c_a", "developer", false)), Some("developer")),
            p("p_sec", Some(crew("c_a", "audit", false)), Some("security")),
            p("p_lead2", Some(crew("c_b", "lead", true)), None),
            p("p_dev2", Some(crew("c_b", "developer", false)), None),
            p("p_plain", None, None),
        ]
    }

    fn panes(v: &[&str]) -> Result<Vec<String>, String> {
        Ok(v.iter().map(|s| s.to_string()).collect())
    }

    // resolve_target

    #[test]
    fn resolve_passes_a_pane_id_through_untouched() {
        assert_eq!(resolve_target("p_whatever", Some("p_lead"), &window()), panes(&["p_whatever"]));
    }

    #[test]
    fn resolve_finds_a_handle_inside_the_callers_own_crew_first() {
        // Both orchestras have a developer; each lead means its own.
        assert_eq!(resolve_target("@developer", Some("p_lead"), &window()), panes(&["p_dev"]));
        assert_eq!(resolve_target("@developer", Some("p_lead2"), &window()), panes(&["p_dev2"]));
    }

    #[test]
    fn resolve_falls_back_to_the_role_when_no_handle_matches() {
        assert_eq!(resolve_target("@security", Some("p_lead"), &window()), panes(&["p_sec"]));
    }

    #[test]
    fn resolve_reads_handles_without_caring_about_case() {
        assert_eq!(resolve_target("@Developer", Some("p_lead"), &window()), panes(&["p_dev"]));
    }

    #[test]
    fn resolve_resolves_lead_to_the_callers_own_lead() {
        assert_eq!(resolve_target("@lead", Some("p_dev"), &window()), panes(&["p_lead"]));
        assert_eq!(resolve_target("@lead", Some("p_dev2"), &window()), panes(&["p_lead2"]));
    }

    #[test]
    fn resolve_resolves_star_to_the_rest_of_the_crew_never_the_caller() {
        assert_eq!(resolve_target("@*", Some("p_lead"), &window()), panes(&["p_dev", "p_sec"]));
    }

    #[test]
    fn resolve_refuses_star_from_a_pane_in_no_crew() {
        assert!(resolve_target("@*", Some("p_plain"), &window()).is_err());
    }

    #[test]
    fn resolve_refuses_a_name_nobody_answers_to_and_says_where_to_look() {
        assert!(resolve_target("@nobody", Some("p_lead"), &window()).unwrap_err().contains("lc ls --crew"));
    }

    // Sending to the wrong one of two developers is worse than being asked.
    #[test]
    fn resolve_refuses_an_ambiguous_name_rather_than_guessing() {
        assert!(resolve_target("@developer", Some("p_plain"), &window()).unwrap_err().contains("p_dev or p_dev2"));
        assert!(resolve_target("@lead", Some("p_plain"), &window()).is_err());
    }

    #[test]
    fn resolve_looks_outside_the_crew_when_the_crew_has_nobody_by_that_name() {
        // can_drive is what warns about it; resolution only finds it.
        assert_eq!(resolve_target("@audit", Some("p_lead2"), &window()), panes(&["p_sec"]));
    }

    #[test]
    fn resolve_resolves_a_unique_name_for_a_caller_in_no_crew_or_with_no_pane_at_all() {
        assert_eq!(resolve_target("@audit", Some("p_plain"), &window()), panes(&["p_sec"]));
        assert_eq!(resolve_target("@audit", None, &window()), panes(&["p_sec"]));
    }

    #[test]
    fn resolve_refuses_a_bare_at() {
        assert!(resolve_target("@", Some("p_lead"), &window()).is_err());
    }

    // can_drive

    fn lead_crew() -> PaneNodeCrew {
        crew("c_a", "orchestrator", true)
    }
    fn dev_crew() -> PaneNodeCrew {
        crew("c_a", "developer", false)
    }
    fn other_crew() -> PaneNodeCrew {
        crew("c_b", "developer", false)
    }
    fn check(from_crew: Option<&PaneNodeCrew>, target_crew: Option<&PaneNodeCrew>, strict: bool) -> DriveVerdict {
        can_drive(&DriveRequest { from: Some("p_from"), from_crew, target: "p_to", target_crew, strict, unverified: false })
    }
    fn warning(v: &DriveVerdict) -> String {
        match v {
            DriveVerdict::Allow { warning: Some(w) } => w.clone(),
            other => panic!("expected an allow with a warning, got {other:?}"),
        }
    }
    fn refusal(v: &DriveVerdict) -> String {
        match v {
            DriveVerdict::Refuse { error } => error.clone(),
            other => panic!("expected a refusal, got {other:?}"),
        }
    }

    // The optional-feature rule: lc between plain panes behaves exactly as before.
    #[test]
    fn drive_says_nothing_at_all_about_panes_outside_every_crew() {
        assert_eq!(check(None, None, false), DriveVerdict::ok());
        assert_eq!(check(None, None, true), DriveVerdict::ok());
    }

    #[test]
    fn drive_lets_a_lead_drive_its_own_workers_without_comment() {
        assert_eq!(check(Some(&lead_crew()), Some(&dev_crew()), false), DriveVerdict::ok());
    }

    #[test]
    fn drive_lets_workers_drive_each_other_without_comment() {
        assert_eq!(check(Some(&dev_crew()), Some(&crew("c_a", "audit", false)), false), DriveVerdict::ok());
    }

    #[test]
    fn drive_warns_and_still_allows_a_worker_driving_its_lead() {
        assert!(warning(&check(Some(&dev_crew()), Some(&lead_crew()), false)).contains("your lead"));
    }

    #[test]
    fn drive_warns_and_still_allows_driving_another_orchestra() {
        assert!(warning(&check(Some(&lead_crew()), Some(&other_crew()), false)).contains("another orchestra"));
    }

    #[test]
    fn drive_warns_about_a_crew_member_driving_a_plain_pane_and_the_other_way_round() {
        assert!(warning(&check(Some(&lead_crew()), None, false)).contains("outside"));
        assert!(warning(&check(None, Some(&dev_crew()), false)).contains("not part of"));
    }

    #[test]
    fn drive_turns_every_warning_into_a_refusal_when_strict() {
        assert!(refusal(&check(Some(&dev_crew()), Some(&lead_crew()), true)).contains("strict"));
        assert!(!check(Some(&lead_crew()), Some(&other_crew()), true).allowed());
        assert!(!check(None, Some(&dev_crew()), true).allowed());
    }

    #[test]
    fn drive_does_not_refuse_what_it_would_not_have_warned_about_even_when_strict() {
        assert_eq!(check(Some(&lead_crew()), Some(&dev_crew()), true), DriveVerdict::ok());
    }

    #[test]
    fn drive_has_nothing_to_judge_when_nobody_can_say_who_is_asking() {
        let dev = dev_crew();
        let v = can_drive(&DriveRequest { from: None, from_crew: None, target: "p", target_crew: Some(&dev), strict: false, unverified: false });
        assert_eq!(v, DriveVerdict::ok());
    }

    #[test]
    fn drive_refuses_a_caller_nobody_can_name_when_the_crew_is_strict() {
        let dev = dev_crew();
        let v = can_drive(&DriveRequest { from: None, from_crew: None, target: "p", target_crew: Some(&dev), strict: true, unverified: false });
        assert!(!v.allowed());
    }

    #[test]
    fn drive_refuses_a_caller_without_the_token_when_strict_even_one_claiming_to_be_the_lead() {
        let (lead, dev) = (lead_crew(), dev_crew());
        let v = can_drive(&DriveRequest {
            from: Some("p_lead"),
            from_crew: Some(&lead),
            target: "p",
            target_crew: Some(&dev),
            strict: true,
            unverified: true,
        });
        assert!(!v.allowed());
    }

    #[test]
    fn drive_takes_an_unverified_caller_at_its_word_when_nothing_is_strict_as_before() {
        let (lead, dev) = (lead_crew(), dev_crew());
        let v = can_drive(&DriveRequest {
            from: Some("p_lead"),
            from_crew: Some(&lead),
            target: "p",
            target_crew: Some(&dev),
            strict: false,
            unverified: true,
        });
        assert_eq!(v, DriveVerdict::ok());
    }

    // next_handle

    const NONE: [&str; 0] = [];

    #[test]
    fn next_handle_uses_the_name_as_given_when_it_is_free() {
        assert_eq!(next_handle("developer", NONE, false), "developer");
    }

    #[test]
    fn next_handle_numbers_a_second_one_rather_than_refusing_it() {
        assert_eq!(next_handle("developer", ["developer"], false), "developer-2");
        assert_eq!(next_handle("developer", ["developer", "developer-2"], false), "developer-3");
    }

    #[test]
    fn next_handle_folds_whatever_was_typed_into_something_you_can_put_after_an_at() {
        assert_eq!(next_handle("UI / UX", NONE, false), "ui-ux");
        assert_eq!(next_handle("  ", NONE, false), "worker");
    }

    #[test]
    fn next_handle_compares_without_caring_about_case() {
        assert_eq!(next_handle("dev", ["DEV"], false), "dev-2");
    }

    #[test]
    fn next_handle_keeps_lead_for_the_lead() {
        // @lead on a worker would reach the lead instead.
        assert_eq!(next_handle("lead", NONE, false), "lead-2");
        assert_eq!(next_handle("Lead", NONE, true), "lead");
    }

    // handle_error

    #[test]
    fn handle_error_accepts_a_plain_handle_and_refuses_one_already_taken() {
        assert_eq!(handle_error("dev-2", ["dev"], false), None);
        assert!(handle_error("dev", ["dev"], false).unwrap().contains("already"));
    }

    #[test]
    fn handle_error_refuses_what_a_shell_would_mangle() {
        for bad in ["Dev", "-dev", "a b", "", "*"] {
            assert!(handle_error(bad, NONE, false).is_some(), "{bad:?}");
        }
    }

    #[test]
    fn handle_error_refuses_lead_for_a_worker_but_not_for_the_lead() {
        assert!(handle_error("lead", NONE, false).unwrap().contains("@lead"));
        assert_eq!(handle_error("lead", NONE, true), None);
        assert_eq!(handle_error("lead-2", NONE, false), None);
    }

    // normalise_crews

    fn node(id: &str, c: Option<PaneNodeCrew>) -> PaneNode {
        PaneNode { crew: c, ..PaneNode::new(id) }
    }
    fn handles(nodes: &[PaneNode]) -> Vec<String> {
        nodes.iter().map(|n| n.crew.as_ref().unwrap().handle.clone()).collect()
    }

    #[test]
    fn normalise_leaves_a_well_formed_crew_alone() {
        let mut nodes = vec![node("a", Some(crew("c", "lead", true))), node("b", Some(crew("c", "dev", false)))];
        let before = nodes.clone();
        assert_eq!(normalise_crews(&mut nodes), 0);
        assert_eq!(nodes, before);
    }

    #[test]
    fn normalise_keeps_the_first_lead_in_reading_order_and_demotes_the_rest() {
        let mut nodes = vec![node("a", Some(crew("c", "one", true))), node("b", Some(crew("c", "two", true)))];
        normalise_crews(&mut nodes);
        assert!(nodes[0].crew.as_ref().unwrap().lead);
        assert!(!nodes[1].crew.as_ref().unwrap().lead);
    }

    #[test]
    fn normalise_renames_a_handle_used_twice_on_its_second_holder() {
        let mut nodes = vec![
            node("a", Some(crew("c", "lead", true))),
            node("b", Some(crew("c", "dev", false))),
            node("d", Some(crew("c", "dev", false))),
        ];
        normalise_crews(&mut nodes);
        assert_eq!(handles(&nodes), ["lead", "dev", "dev-2"]);
    }

    #[test]
    fn normalise_renames_a_worker_called_lead_including_a_lead_it_just_demoted() {
        let mut nodes = vec![
            node("a", Some(crew("c", "boss", true))),
            node("b", Some(crew("c", "lead-2", false))),
            node("d", Some(crew("c", "lead", true))),
        ];
        normalise_crews(&mut nodes);
        assert_eq!(handles(&nodes), ["boss", "lead-2", "lead-3"]);
    }

    #[test]
    fn normalise_gives_a_member_with_no_usable_handle_one_from_its_role_when_it_has_one() {
        let mut nodes = vec![
            node("a", Some(crew("c", "lead", true))),
            PaneNode { role: Some(role("security", "/s")), ..node("b", Some(crew("c", "", false))) },
            node("d", Some(crew("c", "Not Valid!", false))),
        ];
        normalise_crews(&mut nodes);
        assert_eq!(nodes[1].crew.as_ref().unwrap().handle, "security");
        assert_eq!(nodes[2].crew.as_ref().unwrap().handle, "worker");
    }

    #[test]
    fn normalise_unlinks_a_lone_worker_and_keeps_a_lone_lead() {
        let mut nodes = vec![node("a", Some(crew("c1", "dev", false))), node("b", Some(crew("c2", "lead", true)))];
        normalise_crews(&mut nodes);
        assert_eq!(nodes[0].crew, None);
        assert_eq!(nodes[1].crew, Some(crew("c2", "lead", true)));
    }

    #[test]
    fn normalise_keeps_a_crew_whose_lead_has_gone_while_it_still_has_workers() {
        let mut nodes = vec![node("a", Some(crew("c", "dev", false))), node("b", Some(crew("c", "qa", false)))];
        assert_eq!(normalise_crews(&mut nodes), 0);
    }

    #[test]
    fn normalise_drops_a_crew_field_that_is_not_a_crew() {
        // TS: `{ handle: 'x' }` and `'nonsense'`. A non-object cannot get past
        // serde, so both arrive here as a crew with no id.
        let mut nodes = vec![node("a", Some(crew("", "x", false))), node("b", Some(crew("", "", false)))];
        normalise_crews(&mut nodes);
        assert!(nodes.iter().all(|n| n.crew.is_none()));
    }

    #[test]
    fn normalise_never_touches_a_plain_pane() {
        let plain = PaneNode { name: Some("x".into()), cwd: Some("/r".into()), ..PaneNode::new("a") };
        let mut nodes = vec![plain.clone()];
        assert_eq!(normalise_crews(&mut nodes), 0);
        assert_eq!(nodes[0], plain);
    }

    // adopt_legacy_squads

    fn squad(id: &str, role_id: &str, squad_dir: &str) -> PaneNode {
        PaneNode { role: Some(role(role_id, squad_dir)), ..PaneNode::new(id) }
    }

    #[test]
    fn adopt_turns_two_squads_in_one_tab_into_two_crews_each_led_by_its_orchestrator() {
        let mut nodes = vec![
            squad("a", "orchestrator", "/repo/.squads/auth"),
            squad("b", "developer", "/repo/.squads/auth"),
            squad("c", "orchestrator", "/repo/.squads/billing"),
            squad("d", "security", "/repo/.squads/billing"),
            PaneNode::new("e"),
        ];
        assert_eq!(adopt_legacy_squads(&mut nodes), 4);
        let auth = crew_id_for("/repo/.squads/auth");
        assert_eq!(nodes[0].crew, Some(crew(&auth, "orchestrator", true)));
        assert_eq!(nodes[1].crew, Some(crew(&auth, "developer", false)));
        let c = nodes[2].crew.clone().unwrap();
        assert_eq!(c.id, crew_id_for("/repo/.squads/billing"));
        assert_ne!(c.id, auth);
        assert_eq!(nodes[3].crew, Some(crew(&c.id, "security", false)));
        assert_eq!(nodes[4].crew, None);
    }

    #[test]
    fn adopt_joins_a_pane_to_the_crew_its_squad_already_formed() {
        let dir = "/repo/.squads/auth";
        let id = crew_id_for(dir);
        let mut nodes = vec![
            PaneNode { role: Some(role("orchestrator", dir)), ..node("a", Some(crew(&id, "orchestrator", true))) },
            PaneNode { role: Some(role("developer", dir)), ..node("b", Some(crew(&id, "developer", false))) },
            squad("c", "developer", dir),
        ];
        assert_eq!(adopt_legacy_squads(&mut nodes), 1);
        assert_eq!(nodes[2].crew, Some(crew(&id, "developer-2", false)));
    }

    #[test]
    fn adopt_does_not_hand_a_second_lead_to_a_crew_that_has_one() {
        let mut nodes = vec![squad("a", "orchestrator", "/s"), squad("b", "orchestrator", "/s")];
        adopt_legacy_squads(&mut nodes);
        assert_eq!(nodes.iter().filter(|n| n.crew.as_ref().is_some_and(|c| c.lead)).count(), 1);
    }

    #[test]
    fn adopt_names_the_same_crew_for_the_same_folder_whichever_way_its_slashes_lean() {
        assert_eq!(crew_id_for("C:\\repo\\.squads\\x"), crew_id_for("C:/repo/.squads/x"));
    }

    // Not in the TS tests: the ids are saved in state.json, so they must be the
    // very ones the Electron app derived (values computed with crew.ts's hash).
    #[test]
    fn crew_ids_and_hues_match_the_electron_app() {
        assert_eq!(crew_id_for("/repo/.squads/auth"), "c_1590gsb");
        assert_eq!(crew_id_for("C:\\repo\\.squads\\x"), "c_1y0oa5o");
        assert_eq!(crew_id_for("é/ü"), "c_16i66t3");
        assert_eq!(crew_hue("c_abc"), 25);
        assert_eq!(crew_hue(""), 61);
    }

    // crew_hue

    #[test]
    fn crew_hue_is_a_hue_and_the_same_one_every_time_for_the_same_crew() {
        let h = crew_hue("c_abc");
        assert!(h < 360);
        assert_eq!(crew_hue("c_abc"), h);
    }

    // crew_status

    #[test]
    fn crew_status_shows_the_neediest_member() {
        use PaneStatus::*;
        assert_eq!(crew_status([Some(Working), Some(WaitingApproval), Some(Idle)]), WaitingApproval);
        assert_eq!(crew_status([Some(Working), Some(WaitingInput)]), WaitingInput);
        assert_eq!(crew_status([None, Some(Working)]), Working);
    }

    #[test]
    fn crew_status_is_idle_with_nobody_or_nobody_reporting() {
        assert_eq!(crew_status([]), PaneStatus::Idle);
        assert_eq!(crew_status([None]), PaneStatus::Idle);
    }

    // link_segments

    fn rect(id: &str, x: f64, y: f64, w: f64, h: f64) -> CrewRect {
        CrewRect { id: id.into(), x, y, w, h }
    }
    fn member(pane: &str, lead: bool) -> LinkMember {
        LinkMember { pane: pane.into(), lead }
    }
    fn link_rects() -> Vec<CrewRect> {
        vec![rect("lead", 0.0, 0.0, 0.5, 1.0), rect("w1", 0.5, 0.0, 0.5, 0.5), rect("w2", 0.5, 0.5, 0.5, 0.5)]
    }

    #[test]
    fn links_run_a_line_from_the_leads_centre_to_each_workers() {
        let segs = link_segments(&link_rects(), &[member("lead", true), member("w1", false), member("w2", false)]);
        assert_eq!(
            segs,
            vec![
                LinkSegment { pane: "w1".into(), x1: 0.25, y1: 0.5, x2: 0.75, y2: 0.25 },
                LinkSegment { pane: "w2".into(), x1: 0.25, y1: 0.5, x2: 0.75, y2: 0.75 },
            ]
        );
    }

    #[test]
    fn links_skip_a_worker_that_is_not_on_this_screen() {
        assert_eq!(link_segments(&link_rects(), &[member("lead", true), member("elsewhere", false)]), vec![]);
    }

    #[test]
    fn links_draw_nothing_without_a_lead_on_screen() {
        assert_eq!(link_segments(&link_rects(), &[member("w1", false), member("w2", false)]), vec![]);
        assert_eq!(link_segments(&link_rects(), &[member("gone", true), member("w1", false)]), vec![]);
    }

    // worker_slot

    #[test]
    fn worker_slot_opens_the_first_worker_to_the_right_of_the_lead() {
        assert_eq!(
            worker_slot(&[rect("lead", 0.0, 0.0, 1.0, 1.0)], "lead", &NONE),
            WorkerSlot { target: "lead".into(), orientation: Orientation::Row }
        );
    }

    #[test]
    fn worker_slot_splits_the_largest_worker_across_its_longer_side() {
        let rects = [rect("lead", 0.0, 0.0, 0.5, 1.0), rect("w1", 0.5, 0.0, 0.5, 0.75), rect("w2", 0.5, 0.75, 0.5, 0.25)];
        assert_eq!(
            worker_slot(&rects, "lead", &["w1", "w2"]),
            WorkerSlot { target: "w1".into(), orientation: Orientation::Column }
        );
        assert_eq!(worker_slot(&rects, "lead", &["w2"]), WorkerSlot { target: "w2".into(), orientation: Orientation::Row });
    }

    // group_by_crew

    fn crew_of(s: &&str) -> Option<String> {
        s.split_once(':').map(|(c, _)| c.to_string())
    }
    fn group(crew: Option<&str>, items: &[&'static str]) -> CrewGroup<&'static str> {
        CrewGroup { crew: crew.map(String::from), items: items.to_vec() }
    }

    // Mission Control for somebody with no orchestra must not change at all.
    #[test]
    fn group_gives_a_list_with_no_crew_back_as_one_plain_group_in_order() {
        assert_eq!(group_by_crew(["a", "b", "c"], crew_of), vec![group(None, &["a", "b", "c"])]);
    }

    #[test]
    fn group_pulls_each_crew_together_where_its_first_member_was() {
        assert_eq!(
            group_by_crew(["x:lead", "a", "x:dev", "y:lead", "b", "y:qa"], crew_of),
            vec![
                group(Some("x"), &["x:lead", "x:dev"]),
                group(None, &["a"]),
                group(Some("y"), &["y:lead", "y:qa"]),
                group(None, &["b"]),
            ]
        );
    }

    #[test]
    fn group_returns_nothing_for_nothing() {
        assert_eq!(group_by_crew(Vec::<&str>::new(), crew_of), vec![]);
    }
}
