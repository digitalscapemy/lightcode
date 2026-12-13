//! The pane layout picker: a grid of preset shapes grouped by pane count, and
//! reshaping the active tab to the one picked. Port of v1.0.3's
//! `layoutPicker.ts` and app.ts's `applyLayout` / `activeLayoutId`.
//!
//! Entry points:
//! - [`toggle_layout_picker`] / [`open_layout_picker`]: `ShortcutAction::LayoutPicker`
//!   (Mod+Shift+L), the palette's "Choose pane layout" (which runs that
//!   shortcut) and the tab bar's layout button. `anchor` is the button's
//!   bottom-left corner; None places the menu under the tab bar on the right.
//! - [`Workspace::apply_layout`]: reshape the active tab to a preset by id.
//! - [`Workspace::active_layout_id`]: the preset the active tab already has.

use gpui::{
    App, Context, EventEmitter, FocusHandle, Focusable, KeyDownEvent, MouseButton, Pixels, Point, SharedString, WeakEntity,
    Window, div, point, prelude::*, px,
};
use model::layouts::{self, LAYOUT_PRESETS, LayoutPreset, THUMBNAIL_SIZE};
use model::split_tree;
use model::store;
use model::types::{LayoutNode, Orientation, PaneNode};

use crate::components::{self, ButtonKind, ModalParts};
use crate::theme;
use crate::workspace::{Workspace, focus_view};

// ---------- pure parts ----------

/// A layout's shape with the ids left out: "p" for a pane, "r(..)" / "c(..)"
/// for a split. Two trees with the same shape are the same arrangement.
pub fn shape(node: &LayoutNode) -> String {
    match node {
        LayoutNode::Pane(_) => "p".into(),
        LayoutNode::Split(s) => {
            let o = if s.orientation == Orientation::Row { 'r' } else { 'c' };
            format!("{o}({})", s.children.iter().map(shape).collect::<Vec<_>>().join(","))
        }
    }
}

/// The preset whose shape this layout has, if any.
pub fn preset_for(layout: &LayoutNode) -> Option<&'static str> {
    let current = shape(layout);
    LAYOUT_PRESETS
        .iter()
        .find(|p| {
            let mut n = 0;
            shape(&layouts::build_layout(&p.spec, &mut || {
                n += 1;
                format!("d{n}")
            })) == current
        })
        .map(|p| p.id)
}

/// The presets grouped by pane count, in the order they are declared.
pub fn group_by_count() -> Vec<(usize, Vec<&'static LayoutPreset>)> {
    let mut groups: Vec<(usize, Vec<&'static LayoutPreset>)> = Vec::new();
    for p in LAYOUT_PRESETS.iter() {
        match groups.iter_mut().find(|(c, _)| *c == p.count) {
            Some((_, row)) => row.push(p),
            None => groups.push((p.count, vec![p])),
        }
    }
    groups
}

/// What the overflow question says. The panes past the preset's count are the
/// ones that go; if an orchestra lead is among them its workers are left with
/// nobody directing them, which is worth a sentence before rather than a
/// surprise after.
pub fn overflow_message(count: usize, overflow: usize, loses_lead: bool) -> (String, &'static str) {
    let one = overflow == 1;
    let mut msg = format!(
        "This layout has {count} panes, so {overflow} open {} will be closed and {} shell{} ended.",
        if one { "pane" } else { "panes" },
        if one { "its" } else { "their" },
        if one { "" } else { "s" },
    );
    if loses_lead {
        msg.push_str(" One of them conducts an orchestra; its workers will be left without a lead.");
    }
    (msg, if one { "Close pane" } else { "Close panes" })
}

/// The menu's left edge: under the anchor, pulled back inside the window. The
/// button sits near the right edge, where Windows also parks its caption
/// buttons, so clamping is what keeps the menu on screen.
pub fn menu_left(anchor_x: f32, menu_w: f32, viewport_w: f32) -> f32 {
    if anchor_x + menu_w > viewport_w - 8.0 { (viewport_w - 8.0 - menu_w).max(8.0) } else { anchor_x }
}

/// The new layout for a reshape: kept panes take the first slots in reading
/// order and carry everything their node remembered (name, folder, role, crew,
/// agent); fresh slots get new ids and open in `fresh_cwd`. Returns the layout
/// and the fresh ids.
pub fn reshape(old: &LayoutNode, preset: &LayoutPreset, fresh_cwd: Option<&str>, mut new_id: impl FnMut() -> String) -> (LayoutNode, Vec<String>) {
    let existing = split_tree::pane_ids(old);
    let mut queue: Vec<String> = existing.into_iter().take(preset.count).collect();
    let reused = queue.len();
    while queue.len() < preset.count {
        queue.push(new_id());
    }
    let fresh: Vec<String> = queue[reused..].to_vec();
    let prev: Vec<PaneNode> = split_tree::pane_nodes(old).into_iter().cloned().collect();
    let mut i = 0;
    let mut layout = layouts::build_layout(&preset.spec, &mut || {
        let id = queue[i].clone();
        i += 1;
        id
    });
    for node in split_tree::pane_nodes_mut(&mut layout) {
        model::crew::carry_node_meta(prev.iter().find(|p| p.id == node.id), node);
        if fresh.contains(&node.id) && node.cwd.is_none() {
            node.cwd = fresh_cwd.filter(|c| !c.is_empty()).map(str::to_string);
        }
    }
    (layout, fresh)
}

// ---------- the workspace side ----------

impl Workspace {
    /// The preset the active tab currently has, if any.
    pub fn active_layout_id(&self) -> Option<&'static str> {
        self.store.active_tab().and_then(|t| preset_for(&t.layout))
    }

    /// Reshape the active tab to a preset layout.
    ///
    /// Existing panes keep their slot in reading order and their views are
    /// reused, so a reshape never restarts a running shell. Slots beyond the
    /// preset's count are closed, which kills those shells, so it asks first.
    pub fn apply_layout(&mut self, preset_id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(preset) = layouts::preset(preset_id) else { return };
        let Some(tab) = self.store.active_tab() else { return };
        let overflow = split_tree::pane_ids(&tab.layout).len().saturating_sub(preset.count);
        if overflow == 0 {
            self.apply_layout_now(preset, window, cx);
            return;
        }
        let loses_lead = split_tree::pane_nodes(&tab.layout).iter().skip(preset.count).any(|n| n.crew.as_ref().is_some_and(|c| c.lead));
        let (message, confirm) = overflow_message(preset.count, overflow, loses_lead);
        let tab_id = tab.id.clone();
        let weak = cx.entity().downgrade();
        let view = cx.new(|cx| LayoutConfirm { ws: weak, tab_id, preset_id: preset.id, message: message.into(), confirm, focus: cx.focus_handle() });
        self.open_overlay(view, window, cx);
    }

    fn apply_layout_now(&mut self, preset: &'static LayoutPreset, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.store.active_tab().cloned() else { return };
        let existing = split_tree::pane_ids(&tab.layout);
        let dropped: Vec<String> = existing.iter().skip(preset.count).cloned().collect();
        // A reshape always restores the grid.
        self.maximized.remove(&tab.id);
        // New panes open where the first surviving pane is, matching a split.
        let src_cwd = split_tree::pane_nodes(&tab.layout).first().and_then(|n| n.cwd.clone()).unwrap_or_else(|| tab.project_path.clone());
        let (layout, fresh) = reshape(&tab.layout, preset, Some(&src_cwd), || store::new_id("p"));

        for pid in &dropped {
            // TODO(crew): v1.0.3 also sent the crew a 'closed' event here
            // (crewEvent) and forgot the babysitter and coexist state; those
            // live in modules not ported yet.
            self.store.forget_crew_signals(pid);
            self.store.pane_usage.remove(pid);
            self.drop_pane(pid);
        }
        if let Some(t) = self.store.state.tabs.iter_mut().find(|t| t.id == tab.id) {
            t.layout = layout.clone();
        }
        if !dropped.is_empty() {
            self.settle_crews(cx);
        }
        for node in split_tree::pane_nodes(&layout) {
            if fresh.contains(&node.id) {
                let cwd = node.cwd.clone().unwrap_or_else(|| tab.project_path.clone());
                self.build_pane(node, &cwd, window, cx);
            }
        }
        for pid in &fresh {
            self.spawn_pane(pid);
        }
        // Hand the cursor back to the pane the person was already in, not
        // whichever one lands first: a reshape they asked for shouldn't also
        // move them somewhere.
        let ids = split_tree::pane_ids(&layout);
        let target = self
            .focused_pane
            .clone()
            .filter(|p| ids.contains(p))
            .unwrap_or_else(|| split_tree::first_pane_id(&layout).to_string());
        if let Some(p) = self.panes.get(&target).cloned() {
            focus_view(&p, window, cx);
        }
        self.note_focus(&target, cx);
        self.persist();
        cx.notify();
    }

    /// Straighten every crew after panes left (a lead gone leaves its workers
    /// unled), and show each pane its crew as it now stands.
    fn settle_crews(&mut self, cx: &mut Context<Self>) {
        let mut nodes: Vec<PaneNode> = self.store.state.tabs.iter().flat_map(|t| split_tree::pane_nodes(&t.layout).into_iter().cloned()).collect();
        if model::crew::normalise_crews(&mut nodes) == 0 {
            return;
        }
        for tab in &mut self.store.state.tabs {
            for node in split_tree::pane_nodes_mut(&mut tab.layout) {
                if let Some(fixed) = nodes.iter().find(|n| n.id == node.id)
                    && fixed.crew != node.crew
                {
                    node.crew = fixed.crew.clone();
                    if let Some(p) = self.panes.get(&node.id) {
                        let crew = node.crew.clone();
                        p.update(cx, |p, cx| p.set_crew(crew, cx));
                    }
                }
            }
        }
    }
}

// ---------- the overflow question ----------

pub struct LayoutConfirm {
    ws: WeakEntity<Workspace>,
    tab_id: String,
    preset_id: &'static str,
    message: SharedString,
    confirm: &'static str,
    focus: FocusHandle,
}

impl EventEmitter<gpui::DismissEvent> for LayoutConfirm {}

impl Focusable for LayoutConfirm {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl LayoutConfirm {
    fn accept(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (tab_id, preset_id) = (self.tab_id.clone(), self.preset_id);
        let _ = self.ws.update(cx, |w, cx| {
            w.close_overlay(window, cx);
            // The question waited: the person may have switched tabs since.
            if w.store.state.active_tab_id.as_deref() != Some(tab_id.as_str()) {
                return;
            }
            if let Some(p) = layouts::preset(preset_id) {
                w.apply_layout_now(p, window, cx);
            }
        });
    }
}

impl Render for LayoutConfirm {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let me = cx.entity().downgrade();
        let cancel_me = me.clone();
        let accept_me = me.clone();
        let footer = div()
            .flex()
            .gap(theme::SPACE_2)
            .child(components::button("layout-cancel", "Cancel", ButtonKind::Default).on_click(move |_, _, cx| {
                let _ = cancel_me.update(cx, |_, cx| cx.emit(gpui::DismissEvent));
            }))
            .child(components::button("layout-accept", self.confirm, ButtonKind::Primary).on_click(move |_, window, cx| {
                let _ = accept_me.update(cx, |c, cx| c.accept(window, cx));
            }));
        let parts = ModalParts {
            title: None,
            subtitle: None,
            body: div().pt(theme::SPACE_4).text_color(theme::fg()).child(self.message.clone()).into_any_element(),
            footer: Some(footer.into_any_element()),
            width: px(440.),
        };
        // Clicking off the dialog is a "no": the destructive answer is never
        // the one you get by dismissing something.
        div()
            .absolute()
            .inset_0()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|c, e: &KeyDownEvent, window, cx| match e.keystroke.key.as_str() {
                "escape" => {
                    cx.emit(gpui::DismissEvent);
                    cx.stop_propagation();
                }
                "enter" => {
                    c.accept(window, cx);
                    cx.stop_propagation();
                }
                _ => {}
            }))
            .child(components::modal("layout-confirm", parts, move |_, cx| {
                let _ = me.update(cx, |_, cx| cx.emit(gpui::DismissEvent));
            }))
    }
}

// ---------- the picker ----------

/// One option button: 4px padding and a 1px border around the thumbnail.
const OPT_W: f32 = THUMBNAIL_SIZE as f32 + 10.;
const COUNT_W: f32 = 18.;
const GAP: f32 = 4.;

fn menu_width() -> f32 {
    let widest = group_by_count().iter().map(|(_, r)| r.len()).max().unwrap_or(1) as f32;
    // Card padding and border, row padding, the count label, the options.
    2. * 4. + 2. + 2. * 4. + COUNT_W + widest * (OPT_W + GAP)
}

pub struct LayoutPicker {
    ws: WeakEntity<Workspace>,
    anchor: Option<Point<Pixels>>,
    /// Read once: every option compares against it to show which one the tab
    /// is already in.
    active: Option<&'static str>,
    focus: FocusHandle,
}

impl EventEmitter<gpui::DismissEvent> for LayoutPicker {}

impl Focusable for LayoutPicker {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

/// The shortcut and the layout button: open the picker, or close it if open.
pub fn toggle_layout_picker(ws: &mut Workspace, anchor: Option<Point<Pixels>>, window: &mut Window, cx: &mut Context<Workspace>) {
    if ws.overlay.as_ref().is_some_and(|o| o.clone().downcast::<LayoutPicker>().is_ok()) {
        ws.close_overlay(window, cx);
        return;
    }
    open_layout_picker(ws, anchor, window, cx);
}

pub fn open_layout_picker(ws: &mut Workspace, anchor: Option<Point<Pixels>>, window: &mut Window, cx: &mut Context<Workspace>) {
    let active = ws.active_layout_id();
    let weak = cx.entity().downgrade();
    let view = cx.new(|cx| LayoutPicker { ws: weak, anchor, active, focus: cx.focus_handle() });
    ws.open_overlay(view, window, cx);
}

fn thumbnail(preset: &LayoutPreset) -> gpui::Div {
    let mut el = div().relative().flex_none().w(px(THUMBNAIL_SIZE as f32)).h(px(THUMBNAIL_SIZE as f32));
    for r in layouts::thumbnail_rects(&preset.spec, THUMBNAIL_SIZE) {
        el = el.child(
            div()
                .absolute()
                .left(px(r.x as f32))
                .top(px(r.y as f32))
                .w(px(r.w as f32))
                .h(px(r.h as f32))
                .rounded(px(1.))
                .bg(theme::fg_muted())
                .group_hover("layout-opt", |s| s.bg(theme::fg())),
        );
    }
    el
}

impl LayoutPicker {
    fn pick(&mut self, preset_id: &'static str, window: &mut Window, cx: &mut Context<Self>) {
        let _ = self.ws.update(cx, |w, cx| {
            w.close_overlay(window, cx);
            w.apply_layout(preset_id, window, cx);
        });
    }
}

impl Render for LayoutPicker {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let vp = window.viewport_size();
        let w = menu_width();
        let anchor = self.anchor.unwrap_or_else(|| point(vp.width - px(w + 8.), theme::TABBAR_H + px(4.)));
        let left = menu_left(f32::from(anchor.x), w, f32::from(vp.width));

        let mut card = div()
            .id("layout-menu")
            .absolute()
            .left(px(left))
            .top(anchor.y)
            .flex()
            .flex_col()
            .max_h(vp.height * 0.7)
            .overflow_y_scroll()
            .p(px(4.))
            .bg(theme::bg_panel())
            .border_1()
            .border_color(theme::border())
            .rounded(px(8.))
            .shadow_md()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());
        for (ri, (count, presets)) in group_by_count().into_iter().enumerate() {
            let mut row = div()
                .flex()
                .items_center()
                .gap(px(GAP))
                .py(px(3.))
                .px(px(4.))
                .when(ri > 0, |d| d.border_t_1().border_color(theme::border()))
                .child(
                    div()
                        .flex_none()
                        .w(px(COUNT_W))
                        .flex()
                        .justify_end()
                        .text_size(px(11.))
                        .text_color(theme::fg_muted())
                        .child(count.to_string()),
                );
            for p in presets {
                let id = p.id;
                let active = self.active == Some(id);
                let mut thumb = thumbnail(p);
                if active {
                    // The active shape is drawn in the accent, hover included.
                    thumb = div().relative().flex_none().w(px(THUMBNAIL_SIZE as f32)).h(px(THUMBNAIL_SIZE as f32)).children(
                        layouts::thumbnail_rects(&p.spec, THUMBNAIL_SIZE).into_iter().map(|r| {
                            div()
                                .absolute()
                                .left(px(r.x as f32))
                                .top(px(r.y as f32))
                                .w(px(r.w as f32))
                                .h(px(r.h as f32))
                                .rounded(px(1.))
                                .bg(theme::accent())
                        }),
                    );
                }
                row = row.child(
                    div()
                        .id(SharedString::from(format!("layout-opt-{id}")))
                        .group("layout-opt")
                        .flex_none()
                        .flex()
                        .p(px(4.))
                        .border_1()
                        .rounded(px(5.))
                        .cursor_pointer()
                        .border_color(if active { theme::accent() } else { gpui::transparent_black() })
                        .hover(|s| s.bg(theme::bg_hover()))
                        .child(thumb)
                        .on_click(cx.listener(move |p, _, window, cx| p.pick(id, window, cx))),
                );
            }
            card = card.child(row);
        }
        div()
            .absolute()
            .inset_0()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|_, e: &KeyDownEvent, _, cx| {
                if e.keystroke.key == "escape" {
                    cx.emit(gpui::DismissEvent);
                    cx.stop_propagation();
                }
            }))
            .on_mouse_down(MouseButton::Left, cx.listener(|_, _, _, cx| cx.emit(gpui::DismissEvent)))
            .child(card)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use model::types::SplitNode;

    fn ids(n: &LayoutNode) -> Vec<String> {
        split_tree::pane_ids(n)
    }

    fn row(children: Vec<LayoutNode>) -> LayoutNode {
        let n = children.len();
        LayoutNode::Split(SplitNode { orientation: Orientation::Row, children, sizes: vec![1.0 / n as f64; n] })
    }

    #[test]
    fn every_preset_recognises_itself() {
        for p in LAYOUT_PRESETS.iter() {
            let mut n = 0;
            let tree = layouts::build_layout(&p.spec, &mut || {
                n += 1;
                format!("x{n}")
            });
            assert_eq!(preset_for(&tree), Some(p.id));
        }
    }

    #[test]
    fn a_hand_made_shape_matches_no_preset() {
        let odd = row(vec![LayoutNode::pane("a"), row(vec![LayoutNode::pane("b"), LayoutNode::pane("c")])]);
        assert_eq!(shape(&odd), "r(p,r(p,p))");
        assert_eq!(preset_for(&odd), None);
        assert_eq!(preset_for(&LayoutNode::pane("a")), Some("1"));
    }

    #[test]
    fn groups_follow_the_declared_counts() {
        let counts: Vec<usize> = group_by_count().iter().map(|(c, _)| *c).collect();
        assert_eq!(counts, [1, 2, 3, 4, 6, 8, 9, 12, 16]);
        assert_eq!(group_by_count()[2].1.len(), 4);
    }

    #[test]
    fn growing_keeps_panes_in_reading_order_and_carries_their_meta() {
        let mut a = PaneNode::new("a");
        a.name = Some("Dev".into());
        a.cwd = Some("/repo".into());
        let old = row(vec![LayoutNode::Pane(a), LayoutNode::pane("b")]);
        let mut n = 0;
        let (tree, fresh) = reshape(&old, layouts::preset("4-grid").unwrap(), Some("/repo"), || {
            n += 1;
            format!("new{n}")
        });
        assert_eq!(ids(&tree), ["a", "b", "new1", "new2"]);
        assert_eq!(fresh, ["new1", "new2"]);
        let nodes = split_tree::pane_nodes(&tree);
        assert_eq!(nodes[0].name.as_deref(), Some("Dev"));
        assert_eq!(nodes[2].cwd.as_deref(), Some("/repo"));
        assert_eq!(nodes[1].cwd, None);
    }

    #[test]
    fn shrinking_keeps_the_first_panes() {
        let old = row(vec![LayoutNode::pane("a"), LayoutNode::pane("b"), LayoutNode::pane("c")]);
        let (tree, fresh) = reshape(&old, layouts::preset("2-rows").unwrap(), None, || unreachable!());
        assert_eq!(ids(&tree), ["a", "b"]);
        assert!(fresh.is_empty());
        assert_eq!(shape(&tree), "c(p,p)");
    }

    #[test]
    fn the_overflow_question() {
        assert_eq!(
            overflow_message(2, 1, false),
            ("This layout has 2 panes, so 1 open pane will be closed and its shell ended.".to_string(), "Close pane")
        );
        let (m, label) = overflow_message(1, 3, true);
        assert_eq!(
            m,
            "This layout has 1 panes, so 3 open panes will be closed and their shells ended. One of them conducts an orchestra; its workers will be left without a lead."
        );
        assert_eq!(label, "Close panes");
    }

    #[test]
    fn the_menu_stays_inside_the_window() {
        assert_eq!(menu_left(100., 180., 1200.), 100.);
        assert_eq!(menu_left(1100., 180., 1200.), 1012.);
        assert_eq!(menu_left(50., 400., 300.), 8.);
    }
}
