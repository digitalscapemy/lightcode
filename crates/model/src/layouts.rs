//! Layout presets: shapes the layout picker offers (was layouts.ts).

use std::sync::LazyLock;

use crate::types::{LayoutNode, Orientation, SplitNode};

/// A layout shape, independent of pane identity.
///
/// `P` is one pane; `Row` splits left-to-right; `Col` stacks top-to-bottom.
/// The same spec drives both the real LayoutNode and the menu thumbnail, so a
/// preview can never drift from what picking it actually builds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LayoutSpec {
    P,
    Row(Vec<LayoutSpec>),
    Col(Vec<LayoutSpec>),
}

impl LayoutSpec {
    /// The children of a split spec; empty for a single pane.
    fn parts(&self) -> &[LayoutSpec] {
        match self {
            LayoutSpec::P => &[],
            LayoutSpec::Row(c) | LayoutSpec::Col(c) => c,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct LayoutPreset {
    /// Stable key, also used to mark the active preset in the picker.
    pub id: &'static str,
    /// How many panes the shape holds.
    pub count: usize,
    pub spec: LayoutSpec,
}

pub fn pane_count(spec: &LayoutSpec) -> usize {
    match spec {
        LayoutSpec::P => 1,
        _ => spec.parts().iter().map(pane_count).sum(),
    }
}

fn row_of(n: usize) -> LayoutSpec {
    LayoutSpec::Row(vec![LayoutSpec::P; n])
}

fn col_of(n: usize) -> LayoutSpec {
    LayoutSpec::Col(vec![LayoutSpec::P; n])
}

/// Grid of offered shapes, grouped by pane count in the picker.
///
/// Deliberately a curated subset rather than every arrangement that exists:
/// past ~4 panes the distinct-looking options collapse into near-duplicates,
/// and a wall of them costs more to scan than it saves.
pub static LAYOUT_PRESETS: LazyLock<Vec<LayoutPreset>> = LazyLock::new(|| {
    use LayoutSpec::{Col, Row, P};
    let shapes: Vec<(&'static str, LayoutSpec)> = vec![
        ("1", P),
        ("2-cols", row_of(2)),
        ("2-rows", col_of(2)),
        ("3-cols", row_of(3)),
        ("3-rows", col_of(3)),
        ("3-left", Row(vec![P, col_of(2)])),
        ("3-top", Col(vec![P, row_of(2)])),
        ("4-grid", Row(vec![col_of(2), col_of(2)])),
        ("4-cols", row_of(4)),
        ("4-rows", col_of(4)),
        ("4-left", Row(vec![P, col_of(3)])),
        ("6-grid", Col(vec![row_of(3), row_of(3)])),
        ("6-tall", Row(vec![col_of(3), col_of(3)])),
        ("8-grid", Col(vec![row_of(4), row_of(4)])),
        ("9-grid", Col(vec![row_of(3); 3])),
        ("12-grid", Col(vec![row_of(4); 3])),
        ("16-grid", Col(vec![row_of(4); 4])),
    ];
    shapes
        .into_iter()
        .map(|(id, spec)| LayoutPreset { id, count: pane_count(&spec), spec })
        .collect()
});

/// Find a preset by its id.
pub fn preset(id: &str) -> Option<&'static LayoutPreset> {
    LAYOUT_PRESETS.iter().find(|p| p.id == id)
}

/// Turn a spec into a real layout tree, consuming ids in reading order so the
/// caller controls which existing pane lands in which slot.
pub fn build_layout(spec: &LayoutSpec, next_id: &mut dyn FnMut() -> String) -> LayoutNode {
    let orientation = match spec {
        LayoutSpec::P => return LayoutNode::pane(next_id()),
        LayoutSpec::Row(_) => Orientation::Row,
        LayoutSpec::Col(_) => Orientation::Column,
    };
    let children: Vec<LayoutNode> = spec.parts().iter().map(|c| build_layout(c, next_id)).collect();
    let n = children.len();
    LayoutNode::Split(SplitNode { orientation, children, sizes: vec![1.0 / n as f64; n] })
}

/// A box in thumbnail (or unit) coordinates.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

/// Flatten a spec into unit-box rectangles, in the same order build_layout fills.
fn spec_rects(spec: &LayoutSpec, x: f64, y: f64, w: f64, h: f64, out: &mut Vec<Rect>) {
    let children = spec.parts();
    let n = children.len() as f64;
    match spec {
        LayoutSpec::P => out.push(Rect { x, y, w, h }),
        LayoutSpec::Row(_) => {
            for (i, child) in children.iter().enumerate() {
                spec_rects(child, x + (w / n) * i as f64, y, w / n, h, out);
            }
        }
        LayoutSpec::Col(_) => {
            for (i, child) in children.iter().enumerate() {
                spec_rects(child, x, y + (h / n) * i as f64, w, h / n, out);
            }
        }
    }
}

/// The cells of a menu thumbnail `size` units square, drawn from the same
/// spec that builds the layout. A native renderer draws these directly;
/// layout_thumbnail_svg wraps them in an SVG document.
pub fn thumbnail_rects(spec: &LayoutSpec, size: f64) -> Vec<Rect> {
    // Inset by half a stroke so the outer edges aren't clipped by the viewBox.
    let pad = 0.5;
    let gap = 1.5;
    let mut cells = Vec::new();
    spec_rects(spec, pad, pad, size - pad * 2.0, size - pad * 2.0, &mut cells);
    cells
        .into_iter()
        .map(|r| {
            // Shrink each cell by half a gap per side; clamp so dense grids (4x4)
            // keep a visible body instead of collapsing to a hairline.
            let w = (r.w - gap).max(1.0);
            let h = (r.h - gap).max(1.0);
            Rect { x: r.x + (r.w - w) / 2.0, y: r.y + (r.h - h) / 2.0, w, h }
        })
        .collect()
}

/// The size the picker draws thumbnails at.
pub const THUMBNAIL_SIZE: f64 = 22.0;

/// Menu thumbnail as SVG markup, drawn from the same spec that builds the layout.
pub fn layout_thumbnail_svg(spec: &LayoutSpec, size: f64) -> String {
    let mut svg = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {size} {size}" width="{size}" height="{size}">"#
    );
    for r in thumbnail_rects(spec, size) {
        svg.push_str(&format!(
            r#"<rect x="{}" y="{}" width="{}" height="{}" rx="1"/>"#,
            r.x, r.y, r.w, r.h
        ));
    }
    svg.push_str("</svg>");
    svg
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids(node: &LayoutNode) -> Vec<String> {
        match node {
            LayoutNode::Pane(p) => vec![p.id.clone()],
            LayoutNode::Split(s) => s.children.iter().flat_map(ids).collect(),
        }
    }

    fn splits(node: &LayoutNode) -> Vec<&SplitNode> {
        match node {
            LayoutNode::Pane(_) => vec![],
            LayoutNode::Split(s) => {
                let mut out = vec![s];
                out.extend(s.children.iter().flat_map(splits));
                out
            }
        }
    }

    fn build_numbered(spec: &LayoutSpec) -> (LayoutNode, usize) {
        let mut n = 0;
        let tree = build_layout(spec, &mut || {
            let id = format!("p{n}");
            n += 1;
            id
        });
        (tree, n)
    }

    // layout presets

    #[test]
    fn presets_declare_a_count_matching_their_actual_shape() {
        for preset in LAYOUT_PRESETS.iter() {
            assert_eq!(pane_count(&preset.spec), preset.count, "{}", preset.id);
        }
    }

    #[test]
    fn presets_have_unique_ids() {
        let seen: Vec<&str> = LAYOUT_PRESETS.iter().map(|p| p.id).collect();
        let unique: std::collections::HashSet<&str> = seen.iter().copied().collect();
        assert_eq!(unique.len(), seen.len());
    }

    #[test]
    fn presets_offer_the_counts_the_picker_advertises() {
        let mut counts: Vec<usize> = Vec::new();
        for p in LAYOUT_PRESETS.iter() {
            if !counts.contains(&p.count) {
                counts.push(p.count);
            }
        }
        assert_eq!(counts, vec![1, 2, 3, 4, 6, 8, 9, 12, 16]);
    }

    // build_layout

    #[test]
    fn build_layout_consumes_exactly_count_ids_in_reading_order() {
        for preset in LAYOUT_PRESETS.iter() {
            let (tree, n) = build_numbered(&preset.spec);
            assert_eq!(n, preset.count, "{}", preset.id);
            // Reading order matters: applyLayout maps surviving panes onto slots by
            // position, so slot k must always be the k-th id handed out.
            let expected: Vec<String> = (0..preset.count).map(|i| format!("p{i}")).collect();
            assert_eq!(ids(&tree), expected, "{}", preset.id);
        }
    }

    #[test]
    fn build_layout_gives_every_split_sizes_that_match_its_children_and_sum_to_1() {
        for preset in LAYOUT_PRESETS.iter() {
            let (tree, _) = build_numbered(&preset.spec);
            for split in splits(&tree) {
                assert_eq!(split.sizes.len(), split.children.len(), "{}", preset.id);
                let sum: f64 = split.sizes.iter().sum();
                assert!((sum - 1.0).abs() < 0.005, "{}", preset.id);
            }
        }
    }

    #[test]
    fn build_layout_never_emits_a_split_with_fewer_than_two_children() {
        // A one-child split would render a gutter with nothing to resize against.
        for preset in LAYOUT_PRESETS.iter() {
            let (tree, _) = build_numbered(&preset.spec);
            for split in splits(&tree) {
                assert!(split.children.len() > 1, "{}", preset.id);
            }
        }
    }

    // thumbnails (no TS test; the DOM version had none)

    #[test]
    fn thumbnail_has_one_cell_per_pane_inside_the_box() {
        for preset in LAYOUT_PRESETS.iter() {
            let cells = thumbnail_rects(&preset.spec, THUMBNAIL_SIZE);
            assert_eq!(cells.len(), preset.count, "{}", preset.id);
            for r in cells {
                assert!(r.w >= 1.0 && r.h >= 1.0, "{}", preset.id);
                assert!(r.x >= 0.0 && r.y >= 0.0, "{}", preset.id);
                assert!(r.x + r.w <= THUMBNAIL_SIZE && r.y + r.h <= THUMBNAIL_SIZE, "{}", preset.id);
            }
        }
    }

    #[test]
    fn thumbnail_svg_for_a_single_pane() {
        let svg = layout_thumbnail_svg(&LayoutSpec::P, 22.0);
        assert!(svg.starts_with(r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 22 22" width="22" height="22">"#));
        assert!(svg.contains(r#"<rect x="1.25" y="1.25" width="19.5" height="19.5" rx="1"/>"#), "{svg}");
        assert_eq!(svg.matches("<rect").count(), 1);
    }

    #[test]
    fn preset_lookup() {
        assert_eq!(preset("4-grid").map(|p| p.count), Some(4));
        assert!(preset("nope").is_none());
    }
}
