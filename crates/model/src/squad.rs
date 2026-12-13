//! Shaping a squad: who gets a worktree, and where the panes go (was
//! src/renderer/src/squad.ts).
//!
//! Pure, so the rules that decide what a squad costs (how many branches, how
//! many panes, which one is in charge) can be checked without a repository or
//! a window. The UI half lives with the views, exactly as fan_out and its UI
//! divide.

use crate::crew::{crew_id_for, next_handle};
use crate::types::{PaneNode, PaneNodeCrew, PaneNodeRole};
use core_lc::agents::{DEFAULT_AGENT, LaunchOptions, RolePromptVia, agent, agent_for};
use core_lc::roles::{Role, role_prompt};
use std::collections::HashMap;

/// A layout shape: a pane, or a row or column of shapes.
///
/// TODO(unify): a local copy of layouts.ts's LayoutSpec, ported in parallel in
/// crate::layouts. Once that lands, delete this and use crate::layouts::LayoutSpec.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LayoutSpec {
    /// `'p'` in the TS.
    Pane,
    Row(Vec<LayoutSpec>),
    Col(Vec<LayoutSpec>),
}

/// What a squad was asked to do.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SquadRequest {
    pub task: String,
    /// Roles to open, in the order they were offered.
    pub role_ids: Vec<String>,
    /// The brief. Goes to the orchestrator; it decides who does what.
    pub prompt: String,
    /// The agent each role is played by, by role id, where the dialog changed it.
    /// A role missing here is played by its own default (role_agent).
    pub agents: Option<HashMap<String, String>>,
}

/// The agent a role is played by: the dialog's choice, then the role's own
/// default from roles.json, then Claude Code. An id nobody knows counts as
/// no choice at all.
pub fn role_agent(role: &Role, chosen: Option<&HashMap<String, String>>) -> &'static str {
    let known = |id: Option<&String>| id.and_then(|id| agent(id)).map(|a| a.id);
    known(chosen.and_then(|c| c.get(&role.id)))
        .or_else(|| known(role.agent.as_ref()))
        .unwrap_or(DEFAULT_AGENT)
}

/// The roles a request names, in a fixed order: orchestrator first, then the
/// rest as defined.
///
/// Order is not cosmetic. It decides which pane lands in the large slot, and the
/// orchestrator has to be that one: it is the pane a person actually talks to,
/// and the one whose output is prose rather than a build log.
pub fn roles_for<S: AsRef<str>>(all: &[Role], role_ids: &[S]) -> Vec<Role> {
    let chosen = all.iter().filter(|r| role_ids.iter().any(|id| id.as_ref() == r.id));
    let (lead, rest): (Vec<&Role>, Vec<&Role>) = chosen.partition(|r| r.is_orchestrator());
    lead.into_iter().chain(rest).cloned().collect()
}

/// The layout: the orchestrator large on the left, the workers beside it.
///
/// Built rather than picked from LAYOUT_PRESETS because the count is not ours to
/// choose: a repository's roles.json may define three roles or nine, and a
/// preset table would have to guess at every number. The presets stay what they
/// are for: shapes a person picks deliberately.
///
/// Workers stack in one column up to four, then split into two, which is where
/// a single column stops being readable at ordinary window heights.
pub fn squad_layout_spec(worker_count: usize) -> LayoutSpec {
    use LayoutSpec::{Col, Pane, Row};
    if worker_count == 0 {
        return Pane;
    }
    let workers = vec![Pane; worker_count];
    if worker_count <= 4 {
        return Row(vec![Pane, Col(workers)]);
    }
    let half = worker_count.div_ceil(2);
    Row(vec![Pane, Row(vec![Col(workers[..half].to_vec()), Col(workers[half..].to_vec())])])
}

/// Where squad_nodes puts things.
#[derive(Clone, Copy, Debug)]
pub struct SquadNodeOptions<'a> {
    /// The repository: where a role that does not write sits.
    pub cwd: &'a str,
    pub squad_dir: &'a str,
    /// The worktree of each writing role, by role id.
    pub worktree_for: &'a HashMap<String, String>,
    /// Overrides the crew id derived from squad_dir.
    pub crew_id: Option<&'a str>,
    /// The dialog's agent choices, by role id (role_agent).
    pub agents: Option<&'a HashMap<String, String>>,
}

/// A pane squad_nodes stamped, paired with its role.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StampedPane<'r> {
    /// Index into the nodes given.
    pub index: usize,
    pub pane: String,
    pub role: &'r Role,
}

/// Stamp each pane of a fresh squad layout with what it is: its folder, its
/// role, and its place in the crew.
///
/// `nodes` are the layout's panes in reading order and `roles` come from
/// roles_for, so they pair up one to one and the orchestrator lands in the large
/// first slot. The orchestrator leads the crew; every handle is the role id, so
/// the lead addresses `@developer` by the name it was told the role has.
///
/// The crew id comes from the squad folder (crew_id_for), the same id a squad
/// opened before crews existed is given when it is adopted on restore: one
/// squad, one crew, whichever way it arrived. `crew_id` overrides it for the one
/// case where that would merge two crews: the same task opened twice while the
/// first squad is still on screen, both pointing at one folder.
///
/// A writing role works in its own worktree; everyone else sits in the
/// repository, since a reviewer's checkout of its own would be a copy nobody
/// edits. A pane whose role is played by another agent than Claude records it
/// (role_agent).
/// Mutates the nodes; returns the ones it stamped, paired with roles.
pub fn squad_nodes<'r>(nodes: &mut [PaneNode], roles: &'r [Role], o: &SquadNodeOptions) -> Vec<StampedPane<'r>> {
    let crew_id = o.crew_id.map_or_else(|| crew_id_for(o.squad_dir), String::from);
    let mut taken: Vec<String> = Vec::new();
    let mut out = Vec::new();
    for (index, (node, role)) in nodes.iter_mut().zip(roles).enumerate() {
        node.cwd = Some(o.worktree_for.get(&role.id).cloned().unwrap_or_else(|| o.cwd.to_string()));
        node.role = Some(PaneNodeRole { id: role.id.clone(), squad_dir: o.squad_dir.to_string() });
        let lead = role.is_orchestrator();
        let handle = next_handle(&role.id, &taken, lead);
        taken.push(handle.clone());
        node.crew = Some(PaneNodeCrew { id: crew_id.clone(), handle, lead, strip_collapsed: false });
        // Claude is what a pane that names no agent runs, so a squad played by
        // Claude alone is stamped exactly as it was before agents could be picked.
        let agent = role_agent(role, o.agents);
        if agent != DEFAULT_AGENT {
            node.agent = Some(agent.to_string());
        }
        out.push(StampedPane { index, pane: node.id.clone(), role });
    }
    out
}

/// What each pane is told to run.
///
/// Every pane starts an agent, but only the orchestrator is given the brief:
/// the others are started empty and wait to be delegated to. That is the whole
/// shape of the thing: five agents each independently attacking the same brief
/// is a fan-out, and there is already a button for that.
///
/// For Claude the role's own instructions do not appear here at all. They ride in
/// the pane's environment and are re-applied by the `claude` wrapper at every
/// launch, so a role survives the agent restarting itself. See SpawnOptions.role.
/// An agent with no wrapper is told its role in its first message instead, and
/// a worker of that kind starts on the role alone. A shell is typed nothing:
/// the empty string.
///
/// The TS took a quoting function; the Rust adapters own their quoting
/// (core_lc::agents::quote_prompt), so this takes whether the pane's shell is
/// PowerShell instead. `agent` None means role_agent(role, None).
pub fn command_for(role: &Role, prompt: &str, windows: bool, agent: Option<&str>) -> String {
    let adapter = agent_for(Some(agent.unwrap_or_else(|| role_agent(role, None))));
    let brief = adapter.role_prompt_via == RolePromptVia::FirstMessage;
    let role_text = brief.then(|| role_prompt(role));
    (adapter.launch)(
        role.is_orchestrator().then_some(prompt),
        &LaunchOptions { plan: role.plan == Some(true), windows, role_prompt: role_text.as_deref() },
    )
}

/// A one-line account of what pressing the button will do, before it is pressed.
///
/// Branches are the part worth stating plainly: they are the only thing a squad
/// leaves behind that outlives its panes, and "three branches" is a different
/// decision from "five terminals".
pub fn squad_cost(task: &str, roles: &[Role]) -> String {
    let writers: Vec<&Role> = roles.iter().filter(|r| r.writes).collect();
    let readers = roles.iter().filter(|r| !r.writes && !r.is_orchestrator()).count();
    let mut parts = vec![format!("{} panes", roles.len())];
    parts.push(if writers.is_empty() {
        "no new branches".to_string()
    } else {
        format!(
            "{} branch{} ({})",
            writers.len(),
            if writers.len() == 1 { "" } else { "es" },
            writers.iter().map(|r| format!("{task}-{}", r.id)).collect::<Vec<_>>().join(", ")
        )
    });
    if readers > 0 {
        parts.push(format!("{readers} reviewing, which write reports rather than code"));
    }
    parts.join(" · ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crew::normalise_crews;
    use core_lc::roles::builtin_roles;

    /// layouts.ts's paneCount, for the local LayoutSpec (see TODO(unify)).
    fn pane_count(spec: &LayoutSpec) -> usize {
        match spec {
            LayoutSpec::Pane => 1,
            LayoutSpec::Row(parts) | LayoutSpec::Col(parts) => parts.iter().map(pane_count).sum(),
        }
    }

    fn all_ids() -> Vec<String> {
        builtin_roles().into_iter().map(|r| r.id).collect()
    }

    fn by_id(id: &str) -> Role {
        builtin_roles().into_iter().find(|r| r.id == id).unwrap()
    }

    fn ids_of(roles: &[Role]) -> Vec<&str> {
        roles.iter().map(|r| r.id.as_str()).collect()
    }

    // roles_for

    #[test]
    fn roles_for_puts_the_orchestrator_first_whatever_order_it_was_asked_in() {
        // Order decides which pane lands in the large slot, and that has to be
        // the pane a person actually talks to.
        let picked = roles_for(&builtin_roles(), &["security", "orchestrator", "developer"]);
        assert_eq!(picked[0].id, "orchestrator");
        assert_eq!(ids_of(&picked), ["orchestrator", "developer", "security"]);
    }

    #[test]
    fn roles_for_ignores_ids_the_project_does_not_define() {
        assert_eq!(ids_of(&roles_for(&builtin_roles(), &["developer", "nope"])), ["developer"]);
    }

    #[test]
    fn roles_for_returns_nothing_for_an_empty_pick() {
        assert_eq!(roles_for::<&str>(&builtin_roles(), &[]), vec![]);
    }

    // squad_layout_spec

    #[test]
    fn layout_gives_one_pane_per_role_orchestrator_included() {
        for workers in [1, 2, 3, 4, 5, 8] {
            assert_eq!(pane_count(&squad_layout_spec(workers)), workers + 1);
        }
    }

    #[test]
    fn layout_is_a_single_pane_when_there_is_nobody_to_direct() {
        assert_eq!(squad_layout_spec(0), LayoutSpec::Pane);
    }

    #[test]
    fn layout_keeps_the_orchestrator_as_the_first_slot_which_build_layout_fills_first() {
        let LayoutSpec::Row(parts) = squad_layout_spec(4) else { panic!("not a row") };
        assert_eq!(parts[0], LayoutSpec::Pane);
    }

    #[test]
    fn layout_splits_the_workers_into_two_columns_once_one_column_stops_being_readable() {
        let four = squad_layout_spec(4);
        let five = squad_layout_spec(5);
        // Four stack; five do not: the shape genuinely changes rather than the
        // column simply growing.
        assert_ne!(four, five);
        assert_eq!(pane_count(&five), 6);
    }

    // command_for

    /// The TS tests quoted with `'${p}'`; POSIX quoting is that, plus the
    /// escaping of any ' and the flattening of newlines quote_prompt does.
    fn posix(p: &str) -> String {
        format!("'{}'", p.split(['\r', '\n']).filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" ").replace('\'', "'\\''"))
    }

    #[test]
    fn command_gives_the_brief_to_the_orchestrator_only() {
        assert_eq!(command_for(&by_id("orchestrator"), "add rate limiting", false, None), "claude 'add rate limiting'");
    }

    #[test]
    fn command_starts_the_others_empty_waiting_to_be_delegated_to() {
        // Five agents each independently attacking the same brief is a fan-out,
        // and there is already a button for that.
        assert_eq!(command_for(&by_id("developer"), "add rate limiting", false, None), "claude");
    }

    #[test]
    fn command_honours_a_role_that_asks_to_start_in_plan_mode() {
        let planner = Role { plan: Some(true), ..by_id("developer") };
        assert_eq!(command_for(&planner, "x", false, None), "claude --permission-mode plan");
    }

    #[test]
    fn command_never_puts_the_role_brief_on_the_command_line() {
        // It rides in the environment so it survives the agent restarting claude.
        assert!(!command_for(&by_id("developer"), "x", false, None).contains("append-system-prompt"));
    }

    #[test]
    fn command_tells_an_agent_with_no_wrapper_its_role_in_its_first_message() {
        let (dev, lead) = (by_id("developer"), by_id("orchestrator"));
        assert_eq!(
            command_for(&dev, "x", false, Some("codex")),
            format!("codex -a on-request {}", posix(&format!("{}\n\nWait for your first task.", role_prompt(&dev))))
        );
        assert_eq!(
            command_for(&lead, "ship it", false, Some("codex")),
            format!("codex -a on-request {}", posix(&format!("{}\n\nYour task: ship it", role_prompt(&lead))))
        );
    }

    #[test]
    fn command_types_nothing_for_a_role_played_by_a_shell() {
        assert_eq!(command_for(&by_id("developer"), "x", false, Some("shell")), "");
    }

    #[test]
    fn command_plays_a_role_with_the_agent_roles_json_names_for_it() {
        let role = Role { agent: Some("gemini".into()), ..by_id("developer") };
        assert!(command_for(&role, "x", false, None).starts_with("gemini -i "));
    }

    // role_agent

    fn chose(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    #[test]
    fn role_agent_is_claude_unless_something_says_otherwise() {
        assert_eq!(role_agent(&by_id("developer"), None), "claude");
    }

    #[test]
    fn role_agent_takes_the_dialog_over_the_role_and_the_role_over_the_default() {
        let role = Role { agent: Some("gemini".into()), ..by_id("developer") };
        assert_eq!(role_agent(&role, None), "gemini");
        assert_eq!(role_agent(&role, Some(&chose(&[("developer", "codex")]))), "codex");
    }

    #[test]
    fn role_agent_ignores_an_agent_nobody_knows() {
        let role = Role { agent: Some("nope".into()), ..by_id("developer") };
        assert_eq!(role_agent(&role, Some(&chose(&[("developer", "constructor")]))), "claude");
    }

    #[test]
    fn role_agent_lets_the_dialog_choose_claude_for_a_role_roles_json_gives_to_another_agent() {
        let role = Role { agent: Some("codex".into()), ..by_id("developer") };
        let agent = role_agent(&role, Some(&chose(&[("developer", "claude")])));
        assert_eq!(agent, "claude");
        assert_eq!(command_for(&role, "x", false, Some(agent)), "claude");
    }

    // squad_cost

    #[test]
    fn cost_names_the_branches_because_they_outlive_the_panes() {
        let text = squad_cost("auth", &roles_for(&builtin_roles(), &all_ids()));
        assert!(text.contains("5 panes"));
        assert!(text.contains("auth-developer"));
        assert!(text.contains("auth-devops"));
    }

    #[test]
    fn cost_says_plainly_when_nothing_will_be_branched() {
        let text = squad_cost("auth", &roles_for(&builtin_roles(), &["orchestrator", "security"]));
        assert!(text.contains("no new branches"));
    }

    #[test]
    fn cost_counts_the_reviewing_roles_apart_from_the_writing_ones() {
        let text = squad_cost("auth", &roles_for(&builtin_roles(), &all_ids()));
        assert!(text.contains("2 reviewing"));
    }

    // squad_nodes

    fn chosen() -> Vec<Role> {
        roles_for(&builtin_roles(), &["orchestrator", "developer", "security"])
    }

    /// The panes of a fresh squad layout in reading order, ids p_0, p_1, ...
    /// TODO(unify): the TS built these with buildLayout and paneNodes; use
    /// layouts::build_layout and split_tree::pane_nodes once those land.
    fn fresh() -> Vec<PaneNode> {
        (0..pane_count(&squad_layout_spec(chosen().len() - 1))).map(|n| PaneNode::new(format!("p_{n}"))).collect()
    }

    fn worktrees() -> HashMap<String, String> {
        chose(&[("developer", "/repo-auth-developer")])
    }

    fn opts(worktree_for: &HashMap<String, String>) -> SquadNodeOptions<'_> {
        SquadNodeOptions { cwd: "/repo", squad_dir: "/repo/.squads/auth", worktree_for, crew_id: None, agents: None }
    }

    fn crew(id: &str, handle: &str, lead: bool) -> Option<PaneNodeCrew> {
        Some(PaneNodeCrew { id: id.into(), handle: handle.into(), lead, strip_collapsed: false })
    }

    #[test]
    fn nodes_make_the_squad_one_crew_led_by_the_orchestrator_in_the_large_slot() {
        let (wt, roles) = (worktrees(), chosen());
        let mut nodes = fresh();
        squad_nodes(&mut nodes, &roles, &opts(&wt));
        let id = crew_id_for("/repo/.squads/auth");
        assert_eq!(
            nodes.iter().map(|n| n.crew.clone()).collect::<Vec<_>>(),
            [crew(&id, "orchestrator", true), crew(&id, "developer", false), crew(&id, "security", false)]
        );
    }

    #[test]
    fn nodes_keep_the_role_and_the_folder_each_pane_had_before_crews() {
        let (wt, roles) = (worktrees(), chosen());
        let mut nodes = fresh();
        squad_nodes(&mut nodes, &roles, &opts(&wt));
        assert_eq!(
            nodes.iter().map(|n| (n.role.as_ref().unwrap().id.as_str(), n.cwd.as_deref().unwrap())).collect::<Vec<_>>(),
            [("orchestrator", "/repo"), ("developer", "/repo-auth-developer"), ("security", "/repo")]
        );
        assert!(nodes.iter().all(|n| n.role.as_ref().unwrap().squad_dir == "/repo/.squads/auth"));
    }

    #[test]
    fn nodes_pair_each_stamped_node_with_its_role() {
        let (wt, roles) = (worktrees(), chosen());
        let mut nodes = fresh();
        let stamped = squad_nodes(&mut nodes, &roles, &opts(&wt));
        assert_eq!(
            stamped.iter().map(|s| (s.pane.as_str(), s.role.id.as_str())).collect::<Vec<_>>(),
            [("p_0", "orchestrator"), ("p_1", "developer"), ("p_2", "security")]
        );
        assert!(stamped.iter().all(|s| nodes[s.index].id == s.pane));
    }

    #[test]
    fn nodes_take_a_crew_id_of_their_own_when_told_to() {
        let (wt, roles) = (worktrees(), chosen());
        let mut nodes = fresh();
        squad_nodes(&mut nodes, &roles, &SquadNodeOptions { crew_id: Some("c_new"), ..opts(&wt) });
        assert!(nodes.iter().all(|n| n.crew.as_ref().unwrap().id == "c_new"));
    }

    #[test]
    fn nodes_leave_nothing_for_normalise_crews_to_repair() {
        let (wt, roles) = (worktrees(), chosen());
        let mut nodes = fresh();
        squad_nodes(&mut nodes, &roles, &opts(&wt));
        assert_eq!(normalise_crews(&mut nodes), 0);
    }

    #[test]
    fn nodes_name_no_agent_so_a_squad_pane_launches_exactly_as_it_did() {
        let (wt, roles) = (worktrees(), chosen());
        let mut nodes = fresh();
        squad_nodes(&mut nodes, &roles, &opts(&wt));
        assert!(nodes.iter().all(|n| n.agent.is_none()));
    }

    #[test]
    fn nodes_name_the_agent_of_a_role_played_by_another() {
        let (wt, roles) = (worktrees(), chosen());
        let agents = chose(&[("developer", "codex"), ("security", "claude")]);
        let mut nodes = fresh();
        squad_nodes(&mut nodes, &roles, &SquadNodeOptions { agents: Some(&agents), ..opts(&wt) });
        assert_eq!(
            nodes.iter().map(|n| n.agent.as_deref()).collect::<Vec<_>>(),
            [None, Some("codex"), None]
        );
    }
}
