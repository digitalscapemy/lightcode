//! Moving focus between panes: by direction, by cycling, by attention (was paneNav.ts).

use core_lc::types::PaneStatus;

use crate::types::LayoutNode;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Direction {
    Left,
    Right,
    Up,
    Down,
}

/// One pane as attention-jumping sees it: an id and what Claude is doing in it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PaneAttention {
    pub id: String,
    pub status: Option<PaneStatus>,
}

/// The next pane worth going to, or None when nothing is waiting.
///
/// A permission prompt outranks a finished turn, because nothing happens in that
/// pane at all until a human answers, where a finished turn is merely awaiting
/// the next instruction. Order within a group is the caller's: reading order,
/// tab by tab, and the search starts *after* the pane in hand so that repeated
/// presses advance instead of standing still.
///
/// Panes given in `panes` may span several tabs; this function neither knows nor
/// cares, which is what keeps it testable without a UI.
pub fn next_attention_pane<'a>(panes: &'a [PaneAttention], focused: Option<&str>) -> Option<&'a str> {
    let with = |s: PaneStatus| panes.iter().filter(move |p| p.status == Some(s));
    let queue: Vec<&str> = with(PaneStatus::WaitingApproval)
        .chain(with(PaneStatus::WaitingInput))
        .map(|p| p.id.as_str())
        .collect();
    if queue.is_empty() {
        return None;
    }
    // Not found counts as "before the front", like indexOf's -1.
    let next = match focused.and_then(|f| queue.iter().position(|id| *id == f)) {
        Some(at) => (at + 1) % queue.len(),
        None => 0,
    };
    Some(queue[next])
}

/// Where a pane sits, as fractions of the tab.
#[derive(Clone, Debug, PartialEq)]
pub struct PaneRect {
    pub id: String,
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

/// Fractions are floats; compare edges with a tolerance rather than exactly.
const EPS: f64 = 1e-6;

/// Where each pane sits, as fractions of the tab in a 0..1 box.
///
/// Derived from the tree's `sizes` rather than from measured widget bounds,
/// because the UI lies in two states this app actually has: panes in background
/// tabs are not laid out, and maximize detaches every other pane; both report a
/// zero rect. The fractions are always available and do not depend on when a
/// render happened.
pub fn pane_rects(node: &LayoutNode) -> Vec<PaneRect> {
    let mut out = Vec::new();
    pane_rects_in(node, 0.0, 0.0, 1.0, 1.0, &mut out);
    out
}

/// pane_rects within a given box, appending to `out`.
pub fn pane_rects_in(node: &LayoutNode, x: f64, y: f64, w: f64, h: f64, out: &mut Vec<PaneRect>) {
    let split = match node {
        LayoutNode::Pane(p) => {
            out.push(PaneRect { id: p.id.clone(), x, y, w, h });
            return;
        }
        LayoutNode::Split(s) => s,
    };
    let n = split.children.len();
    let mut offset = 0.0;
    for (i, child) in split.children.iter().enumerate() {
        // Fall back to an even share if sizes ever gets out of step with children.
        let frac = split.sizes.get(i).copied().unwrap_or(1.0 / n as f64);
        match split.orientation {
            crate::types::Orientation::Row => pane_rects_in(child, x + w * offset, y, w * frac, h, out),
            crate::types::Orientation::Column => pane_rects_in(child, x, y + h * offset, w, h * frac, out),
        }
        offset += frac;
    }
}

/// The pane a directional move should land on, or None at the edge.
///
/// Candidates must be strictly past the source edge AND share some of its
/// perpendicular span: a pane sitting only diagonally is not "to the right".
/// Nearest wins; ties go to the one overlapping most, which is what makes
/// a right move from a full-height pane land on the neighbour it actually faces.
///
/// Deliberately does not wrap: sliding off the right edge back to the far left
/// loses you rather than helping.
pub fn neighbour<'a>(rects: &'a [PaneRect], from_id: &str, dir: Direction) -> Option<&'a str> {
    let from = rects.iter().find(|r| r.id == from_id)?;

    let gap_to = |r: &PaneRect| -> Option<f64> {
        match dir {
            Direction::Right => (r.x + EPS >= from.x + from.w).then_some(r.x - (from.x + from.w)),
            Direction::Left => (r.x + r.w <= from.x + EPS).then_some(from.x - (r.x + r.w)),
            Direction::Down => (r.y + EPS >= from.y + from.h).then_some(r.y - (from.y + from.h)),
            Direction::Up => (r.y + r.h <= from.y + EPS).then_some(from.y - (r.y + r.h)),
        }
    };

    let overlap_with = |r: &PaneRect| -> f64 {
        let horizontal = matches!(dir, Direction::Left | Direction::Right);
        let (a0, a1, b0, b1) = if horizontal {
            (from.y, from.y + from.h, r.y, r.y + r.h)
        } else {
            (from.x, from.x + from.w, r.x, r.x + r.w)
        };
        a1.min(b1) - a0.max(b0)
    };

    // (id, gap, overlap)
    let mut best: Option<(&'a str, f64, f64)> = None;
    for r in rects {
        if r.id == from_id {
            continue;
        }
        let Some(gap) = gap_to(r) else { continue };
        let overlap = overlap_with(r);
        if overlap <= EPS {
            continue;
        }
        let better = match best {
            None => true,
            Some((_, best_gap, best_overlap)) => {
                let closer = gap < best_gap - EPS;
                let tied_but_wider = (gap - best_gap).abs() <= EPS && overlap > best_overlap;
                closer || tied_but_wider
            }
        };
        if better {
            best = Some((r.id.as_str(), gap, overlap));
        }
    }
    best.map(|(id, _, _)| id)
}

/// Next/previous id in reading order, wrapping at both ends. `delta` is 1 or -1.
///
/// Wrapping is right here where the directional moves refuse it: cycling is an
/// explicit "show me the next one" and running out at the last pane would just
/// look broken.
pub fn step<'a, S: AsRef<str>>(ids: &'a [S], from_id: &str, delta: isize) -> Option<&'a str> {
    if ids.len() < 2 {
        return None;
    }
    let Some(i) = ids.iter().position(|id| id.as_ref() == from_id) else {
        return Some(ids[0].as_ref());
    };
    let next = (i as isize + delta).rem_euclid(ids.len() as isize) as usize;
    Some(ids[next].as_ref())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layouts::{LAYOUT_PRESETS, build_layout, preset};
    use crate::split_tree::pane_ids;

    /// Build a preset by id with predictable ids p0, p1, ... in reading order.
    fn layout_of(preset_id: &str) -> LayoutNode {
        let preset = preset(preset_id).unwrap_or_else(|| panic!("no preset {preset_id}"));
        let mut n = 0;
        build_layout(&preset.spec, &mut || {
            let id = format!("p{n}");
            n += 1;
            id
        })
    }

    fn overlaps(a: &PaneRect, b: &PaneRect) -> bool {
        let dx = (a.x + a.w).min(b.x + b.w) - a.x.max(b.x);
        let dy = (a.y + a.h).min(b.y + b.h) - a.y.max(b.y);
        dx > 1e-9 && dy > 1e-9
    }

    // pane_rects

    #[test]
    fn pane_rects_tiles_the_whole_tab_with_no_gaps_for_every_preset() {
        for preset in LAYOUT_PRESETS.iter() {
            let rects = pane_rects(&layout_of(preset.id));
            let area: f64 = rects.iter().map(|r| r.w * r.h).sum();
            assert!((area - 1.0).abs() < 5e-7, "{}", preset.id);
        }
    }

    #[test]
    fn pane_rects_never_overlaps_two_panes_for_every_preset() {
        for preset in LAYOUT_PRESETS.iter() {
            let rects = pane_rects(&layout_of(preset.id));
            for i in 0..rects.len() {
                for j in i + 1..rects.len() {
                    assert!(
                        !overlaps(&rects[i], &rects[j]),
                        "{}: {}/{}",
                        preset.id,
                        rects[i].id,
                        rects[j].id
                    );
                }
            }
        }
    }

    #[test]
    fn pane_rects_stays_inside_the_unit_box() {
        for preset in LAYOUT_PRESETS.iter() {
            for r in pane_rects(&layout_of(preset.id)) {
                assert!(r.x >= -1e-9, "{}", preset.id);
                assert!(r.y >= -1e-9, "{}", preset.id);
                assert!(r.x + r.w <= 1.0 + 1e-9, "{}", preset.id);
                assert!(r.y + r.h <= 1.0 + 1e-9, "{}", preset.id);
            }
        }
    }

    #[test]
    fn pane_rects_emits_rects_in_the_same_order_as_pane_ids() {
        // go_to_pane maps a cycling index onto a pane, so the two orders must agree
        // or Ctrl+Tab would land somewhere the geometry disagrees about.
        for preset in LAYOUT_PRESETS.iter() {
            let layout = layout_of(preset.id);
            let order: Vec<String> = pane_rects(&layout).into_iter().map(|r| r.id).collect();
            assert_eq!(order, pane_ids(&layout), "{}", preset.id);
        }
    }

    #[test]
    fn pane_rects_falls_back_to_an_even_share_when_sizes_is_short() {
        use crate::types::{Orientation, SplitNode};
        let tree = LayoutNode::Split(SplitNode {
            orientation: Orientation::Row,
            children: vec![LayoutNode::pane("a"), LayoutNode::pane("b")],
            sizes: vec![0.5],
        });
        let rects = pane_rects(&tree);
        assert_eq!(rects[1].x, 0.5);
        assert_eq!(rects[1].w, 0.5);
    }

    // neighbour, 3x3 grid
    // p0 p1 p2
    // p3 p4 p5
    // p6 p7 p8

    fn grid9() -> Vec<PaneRect> {
        pane_rects(&layout_of("9-grid"))
    }

    #[test]
    fn grid_moves_in_all_four_directions_from_the_centre() {
        let rects = grid9();
        assert_eq!(neighbour(&rects, "p4", Direction::Left), Some("p3"));
        assert_eq!(neighbour(&rects, "p4", Direction::Right), Some("p5"));
        assert_eq!(neighbour(&rects, "p4", Direction::Up), Some("p1"));
        assert_eq!(neighbour(&rects, "p4", Direction::Down), Some("p7"));
    }

    #[test]
    fn grid_stops_at_the_edges_instead_of_wrapping() {
        let rects = grid9();
        assert_eq!(neighbour(&rects, "p0", Direction::Left), None);
        assert_eq!(neighbour(&rects, "p0", Direction::Up), None);
        assert_eq!(neighbour(&rects, "p8", Direction::Right), None);
        assert_eq!(neighbour(&rects, "p8", Direction::Down), None);
    }

    #[test]
    fn grid_never_skips_over_the_adjacent_pane() {
        let rects = grid9();
        assert_eq!(neighbour(&rects, "p0", Direction::Right), Some("p1"));
        assert_eq!(neighbour(&rects, "p2", Direction::Left), Some("p1"));
        assert_eq!(neighbour(&rects, "p0", Direction::Down), Some("p3"));
        assert_eq!(neighbour(&rects, "p6", Direction::Up), Some("p3"));
    }

    #[test]
    fn neighbour_of_an_unknown_pane_is_none() {
        assert_eq!(neighbour(&grid9(), "nope", Direction::Right), None);
    }

    // neighbour, layouts with no second row or column

    #[test]
    fn returns_none_vertically_in_a_single_row() {
        let rects = pane_rects(&layout_of("3-cols"));
        assert_eq!(neighbour(&rects, "p1", Direction::Up), None);
        assert_eq!(neighbour(&rects, "p1", Direction::Down), None);
        assert_eq!(neighbour(&rects, "p1", Direction::Right), Some("p2"));
    }

    #[test]
    fn returns_none_horizontally_in_a_single_column() {
        let rects = pane_rects(&layout_of("3-rows"));
        assert_eq!(neighbour(&rects, "p1", Direction::Left), None);
        assert_eq!(neighbour(&rects, "p1", Direction::Right), None);
        assert_eq!(neighbour(&rects, "p1", Direction::Down), Some("p2"));
    }

    // neighbour, uneven layout (one tall pane facing a stack)
    // 3-left is Row[p0, Col[p1, p2]]: p0 is full height on the left, p1 and p2
    // are stacked on the right. Both are equally far from p0, so the tie-break
    // decides, and either stacked pane must find its way back to p0.

    #[test]
    fn uneven_picks_a_facing_pane_when_two_are_equally_close() {
        let rects = pane_rects(&layout_of("3-left"));
        assert_eq!(neighbour(&rects, "p0", Direction::Right), Some("p1"));
    }

    #[test]
    fn uneven_returns_to_the_tall_pane_from_either_stacked_pane() {
        let rects = pane_rects(&layout_of("3-left"));
        assert_eq!(neighbour(&rects, "p1", Direction::Left), Some("p0"));
        assert_eq!(neighbour(&rects, "p2", Direction::Left), Some("p0"));
    }

    #[test]
    fn uneven_moves_within_the_stack() {
        let rects = pane_rects(&layout_of("3-left"));
        assert_eq!(neighbour(&rects, "p1", Direction::Down), Some("p2"));
        assert_eq!(neighbour(&rects, "p2", Direction::Up), Some("p1"));
        assert_eq!(neighbour(&rects, "p1", Direction::Up), None);
    }

    // step

    const IDS: [&str; 3] = ["a", "b", "c"];

    #[test]
    fn step_advances_and_retreats() {
        assert_eq!(step(&IDS, "a", 1), Some("b"));
        assert_eq!(step(&IDS, "b", -1), Some("a"));
    }

    #[test]
    fn step_wraps_at_both_ends() {
        assert_eq!(step(&IDS, "c", 1), Some("a"));
        assert_eq!(step(&IDS, "a", -1), Some("c"));
    }

    #[test]
    fn step_does_nothing_with_a_single_pane() {
        assert_eq!(step(&["only"], "only", 1), None);
        let empty: [&str; 0] = [];
        assert_eq!(step(&empty, "gone", 1), None);
    }

    #[test]
    fn step_falls_back_to_the_first_pane_when_the_origin_is_unknown() {
        assert_eq!(step(&IDS, "vanished", 1), Some("a"));
    }

    #[test]
    fn step_takes_owned_strings_too() {
        let ids: Vec<String> = vec!["x".into(), "y".into()];
        assert_eq!(step(&ids, "y", 1), Some("x"));
    }

    // next_attention_pane

    fn p(id: &str, status: Option<PaneStatus>) -> PaneAttention {
        PaneAttention { id: id.into(), status }
    }

    use PaneStatus::{WaitingApproval, WaitingInput, Working};

    #[test]
    fn attention_finds_nothing_when_nothing_is_waiting() {
        assert_eq!(next_attention_pane(&[p("a", Some(Working)), p("b", None)], Some("a")), None);
        assert_eq!(next_attention_pane(&[], None), None);
    }

    // Nothing at all happens in a pane blocked on a permission prompt until a
    // human answers; a finished turn is merely awaiting the next instruction.
    #[test]
    fn attention_puts_a_permission_prompt_ahead_of_a_finished_turn() {
        let panes = [p("a", Some(WaitingInput)), p("b", Some(Working)), p("c", Some(WaitingApproval))];
        assert_eq!(next_attention_pane(&panes, None), Some("c"));
    }

    #[test]
    fn attention_keeps_the_caller_order_within_a_group() {
        let panes = [p("a", Some(WaitingApproval)), p("b", Some(WaitingApproval))];
        assert_eq!(next_attention_pane(&panes, None), Some("a"));
        assert_eq!(next_attention_pane(&panes, Some("a")), Some("b"));
    }

    // A second press has to move on, or holding the key does nothing at all.
    #[test]
    fn attention_advances_past_the_pane_in_hand_and_wraps() {
        let panes = [p("a", Some(WaitingInput)), p("b", Some(WaitingInput)), p("c", Some(WaitingInput))];
        assert_eq!(next_attention_pane(&panes, Some("a")), Some("b"));
        assert_eq!(next_attention_pane(&panes, Some("c")), Some("a"));
    }

    #[test]
    fn attention_starts_at_the_front_when_the_focused_pane_is_not_itself_waiting() {
        let panes = [p("busy", Some(Working)), p("a", Some(WaitingInput))];
        assert_eq!(next_attention_pane(&panes, Some("busy")), Some("a"));
    }

    #[test]
    fn attention_stays_put_when_the_only_waiting_pane_is_the_one_in_hand() {
        assert_eq!(next_attention_pane(&[p("a", Some(WaitingInput))], Some("a")), Some("a"));
    }

    #[test]
    fn attention_crosses_tabs_since_it_is_given_every_pane_at_once() {
        let panes = [p("tab1pane", Some(WaitingInput)), p("tab2pane", Some(WaitingApproval))];
        assert_eq!(next_attention_pane(&panes, Some("tab1pane")), Some("tab2pane"));
    }
}
