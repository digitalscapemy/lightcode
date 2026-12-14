//! Walking and reshaping a tab's split tree (was splitTree.ts).

use crate::types::{LayoutNode, Orientation, PaneNode, SplitNode};

/// Every pane id, in reading order.
pub fn pane_ids(node: &LayoutNode) -> Vec<String> {
    pane_nodes(node).into_iter().map(|p| p.id.clone()).collect()
}

/// Every pane node, in reading order.
pub fn pane_nodes(node: &LayoutNode) -> Vec<&PaneNode> {
    match node {
        LayoutNode::Pane(p) => vec![p],
        LayoutNode::Split(s) => s.children.iter().flat_map(pane_nodes).collect(),
    }
}

/// Every pane node, in reading order, for editing in place.
pub fn pane_nodes_mut(node: &mut LayoutNode) -> Vec<&mut PaneNode> {
    match node {
        LayoutNode::Pane(p) => vec![p],
        LayoutNode::Split(s) => s.children.iter_mut().flat_map(pane_nodes_mut).collect(),
    }
}

/// The first pane in reading order.
///
/// Panics on a split with no children, which no operation here produces.
pub fn first_pane_id(node: &LayoutNode) -> &str {
    match node {
        LayoutNode::Pane(p) => &p.id,
        LayoutNode::Split(s) => first_pane_id(&s.children[0]),
    }
}

fn even_sizes(n: usize) -> Vec<f64> {
    vec![1.0 / n as f64; n]
}

/// Equalize every split so all siblings share space evenly.
pub fn balance(node: &mut LayoutNode) {
    if let LayoutNode::Split(s) = node {
        s.children.iter_mut().for_each(balance);
        s.sizes = even_sizes(s.children.len());
    }
}

/// Split `target_id` in the given orientation, adding `new_pane_id` after it
/// (or before it when `before` is set).
///
/// If the target's parent split already has that orientation, the new pane is
/// inserted as a sibling (a row of 2 becomes a row of 3, not nested rows).
/// The whole tree is rebalanced afterwards. Returns whether the target was found;
/// a tree without it is left as it was, apart from the rebalance.
pub fn split_pane(
    root: &mut LayoutNode,
    target_id: &str,
    orientation: Orientation,
    new_pane_id: &str,
    before: bool,
) -> bool {
    fn walk(node: &mut LayoutNode, target_id: &str, orientation: Orientation, new_id: &str, before: bool) -> bool {
        match node {
            LayoutNode::Pane(p) => {
                if p.id != target_id {
                    return false;
                }
                let old = std::mem::replace(node, LayoutNode::pane(String::new()));
                let fresh = LayoutNode::pane(new_id);
                let children = if before { vec![fresh, old] } else { vec![old, fresh] };
                *node = LayoutNode::Split(SplitNode { orientation, children, sizes: vec![0.5, 0.5] });
                true
            }
            LayoutNode::Split(s) => {
                if s.orientation == orientation {
                    let idx = s
                        .children
                        .iter()
                        .position(|c| matches!(c, LayoutNode::Pane(p) if p.id == target_id));
                    if let Some(idx) = idx {
                        s.children.insert(if before { idx } else { idx + 1 }, LayoutNode::pane(new_id));
                        s.sizes = even_sizes(s.children.len());
                        return true;
                    }
                }
                s.children.iter_mut().any(|c| walk(c, target_id, orientation, new_id, before))
            }
        }
    }
    let found = walk(root, target_id, orientation, new_pane_id, before);
    balance(root);
    found
}

/// Remove a pane; single-child splits collapse into the child.
/// Returns None when the last pane was removed.
pub fn remove_pane(root: LayoutNode, target_id: &str) -> Option<LayoutNode> {
    fn walk(node: LayoutNode, target_id: &str) -> Option<LayoutNode> {
        match node {
            LayoutNode::Pane(p) => (p.id != target_id).then_some(LayoutNode::Pane(p)),
            LayoutNode::Split(mut s) => {
                let children: Vec<LayoutNode> =
                    std::mem::take(&mut s.children).into_iter().filter_map(|c| walk(c, target_id)).collect();
                match children.len() {
                    0 => None,
                    1 => children.into_iter().next(),
                    n => {
                        s.children = children;
                        s.sizes = even_sizes(n);
                        Some(LayoutNode::Split(s))
                    }
                }
            }
        }
    }
    let mut result = walk(root, target_id)?;
    balance(&mut result);
    Some(result)
}

/// Carry what an old pane node remembered onto the node replacing it.
///
/// Reshaping a tab builds a fresh tree from a preset, and the preset knows only
/// pane ids. Everything else on the old node (its title, its folder, its agent)
/// has to be carried across by hand, and a hand-written version that copied
/// `cwd` and `name` and nothing more once lost a field on every reshape.
///
/// Everything except identity is carried, rather than a list of known fields:
/// the destructure below names every field with no `..`, so a field added to
/// PaneNode is a compile error until it is carried. `id` belongs to the new node.
///
/// A field the old node does not have leaves the new node's value alone.
/// Mutates and returns `to`; `from` is left alone.
pub fn carry_node_meta<'a>(from: Option<&PaneNode>, to: &'a mut PaneNode) -> &'a mut PaneNode {
    let Some(from) = from else { return to };
    let PaneNode { id: _, name, cwd, agent, chat } = from;
    if name.is_some() {
        to.name = name.clone();
    }
    if cwd.is_some() {
        to.cwd = cwd.clone();
    }
    if agent.is_some() {
        to.agent = agent.clone();
    }
    if chat.is_some() {
        to.chat = chat.clone();
    }
    to
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn carry_carries_every_field_across_a_reshape() {
        let before = PaneNode { id: "p_a".into(), name: Some("n".into()), cwd: Some("/c".into()), agent: Some("gemini".into()), chat: None };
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

    fn row(children: Vec<LayoutNode>) -> LayoutNode {
        let n = children.len();
        LayoutNode::Split(SplitNode { orientation: Orientation::Row, children, sizes: even_sizes(n) })
    }

    fn col(children: Vec<LayoutNode>) -> LayoutNode {
        let n = children.len();
        LayoutNode::Split(SplitNode { orientation: Orientation::Column, children, sizes: even_sizes(n) })
    }

    fn p(id: &str) -> LayoutNode {
        LayoutNode::pane(id)
    }

    fn split(node: &LayoutNode) -> &SplitNode {
        match node {
            LayoutNode::Split(s) => s,
            LayoutNode::Pane(_) => panic!("expected a split"),
        }
    }

    #[test]
    fn ids_and_nodes_in_reading_order() {
        let tree = row(vec![p("a"), col(vec![p("b"), p("c")]), p("d")]);
        assert_eq!(pane_ids(&tree), vec!["a", "b", "c", "d"]);
        assert_eq!(pane_nodes(&tree).len(), 4);
        assert_eq!(first_pane_id(&tree), "a");
        assert_eq!(first_pane_id(&col(vec![row(vec![p("x"), p("y")]), p("z")])), "x");
    }

    #[test]
    fn pane_nodes_mut_edits_in_place() {
        let mut tree = row(vec![p("a"), p("b")]);
        for node in pane_nodes_mut(&mut tree) {
            node.name = Some(format!("n-{}", node.id));
        }
        assert_eq!(pane_nodes(&tree)[1].name.as_deref(), Some("n-b"));
    }

    #[test]
    fn balance_evens_every_split() {
        let inner = LayoutNode::Split(SplitNode {
            orientation: Orientation::Column,
            children: vec![p("b"), p("c"), p("d")],
            sizes: vec![0.1, 0.1, 0.8],
        });
        let mut tree = LayoutNode::Split(SplitNode {
            orientation: Orientation::Row,
            children: vec![p("a"), inner],
            sizes: vec![0.8, 0.2],
        });
        balance(&mut tree);
        assert_eq!(split(&tree).sizes, vec![0.5, 0.5]);
        assert_eq!(split(&split(&tree).children[1]).sizes, vec![1.0 / 3.0; 3]);
    }

    #[test]
    fn splitting_a_lone_pane_makes_a_pair() {
        let mut tree = p("a");
        assert!(split_pane(&mut tree, "a", Orientation::Row, "b", false));
        assert_eq!(tree, row(vec![p("a"), p("b")]));

        let mut tree = p("a");
        assert!(split_pane(&mut tree, "a", Orientation::Column, "b", true));
        assert_eq!(tree, col(vec![p("b"), p("a")]));
    }

    #[test]
    fn same_orientation_adds_a_sibling_instead_of_nesting() {
        // A row of 2 becomes a row of 3, not nested rows.
        let mut tree = row(vec![p("a"), p("b")]);
        split_pane(&mut tree, "a", Orientation::Row, "n", false);
        assert_eq!(tree, row(vec![p("a"), p("n"), p("b")]));
        assert_eq!(split(&tree).sizes, vec![1.0 / 3.0; 3]);

        let mut tree = row(vec![p("a"), p("b")]);
        split_pane(&mut tree, "b", Orientation::Row, "n", true);
        assert_eq!(pane_ids(&tree), vec!["a", "n", "b"]);
    }

    #[test]
    fn other_orientation_nests_and_rebalances() {
        let mut tree = row(vec![p("a"), p("b")]);
        split_pane(&mut tree, "b", Orientation::Column, "n", false);
        assert_eq!(tree, row(vec![p("a"), col(vec![p("b"), p("n")])]));
    }

    #[test]
    fn splitting_deep_in_the_tree() {
        let mut tree = row(vec![p("a"), col(vec![p("b"), p("c")])]);
        split_pane(&mut tree, "c", Orientation::Column, "n", false);
        assert_eq!(tree, row(vec![p("a"), col(vec![p("b"), p("c"), p("n")])]));
    }

    #[test]
    fn splitting_an_unknown_pane_only_rebalances() {
        let mut tree = LayoutNode::Split(SplitNode {
            orientation: Orientation::Row,
            children: vec![p("a"), p("b")],
            sizes: vec![0.7, 0.3],
        });
        assert!(!split_pane(&mut tree, "zzz", Orientation::Row, "n", false));
        assert_eq!(tree, row(vec![p("a"), p("b")]));
    }

    #[test]
    fn removing_collapses_single_child_splits() {
        let tree = row(vec![p("a"), col(vec![p("b"), p("c")])]);
        let out = remove_pane(tree, "c").unwrap();
        assert_eq!(out, row(vec![p("a"), p("b")]));

        let tree = row(vec![p("a"), p("b")]);
        assert_eq!(remove_pane(tree, "a").unwrap(), p("b"));
    }

    #[test]
    fn removing_rebalances_the_survivors() {
        let tree = row(vec![p("a"), p("b"), p("c")]);
        let out = remove_pane(tree, "b").unwrap();
        assert_eq!(out, row(vec![p("a"), p("c")]));
        assert_eq!(split(&out).sizes, vec![0.5, 0.5]);
    }

    #[test]
    fn removing_the_last_pane_yields_none() {
        assert_eq!(remove_pane(p("a"), "a"), None);
        assert_eq!(remove_pane(p("a"), "other"), Some(p("a")));
    }

    #[test]
    fn removing_keeps_pane_details() {
        let mut keep = PaneNode::new("b");
        keep.name = Some("server".into());
        let tree = row(vec![p("a"), LayoutNode::Pane(keep.clone())]);
        assert_eq!(remove_pane(tree, "a"), Some(LayoutNode::Pane(keep)));
    }
}
