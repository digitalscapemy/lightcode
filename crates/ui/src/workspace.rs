//! The window's content: the tab bar, the active tab's split layout of panes,
//! and everything that changes them (tabs, splits, focus, font size), with the
//! layout saved to state.json the way v1.0.3 saved it.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use core_lc::pty::{CrewEnv, PtyManager, RoleEnv, SpawnOptions, now_ms};
use core_lc::state_store::StateStore;
use core_lc::types::PaneStatus;
use futures::StreamExt;
use futures::channel::mpsc;
use gpui::{
    AnyElement, App, Bounds, Context, Entity, FocusHandle, Focusable, KeyDownEvent, MouseButton, MouseMoveEvent,
    MouseUpEvent, Pixels, Point, SharedString, Subscription, Window, WindowControlArea, canvas, div, prelude::*, px,
    relative,
};
use model::keys::{self, KeyEvent, ShortcutAction};
use model::pane_nav::{self, Direction, PaneAttention};
use model::split_tree;
use model::store::{self, Store};
use model::types::{LayoutNode, Orientation, PaneNode, PersistedState, TabState};
use term::{TermSession, wake_channel};

use crate::bridge::{Bridge, UiMsg};
use crate::pane::{PaneEvent, PaneView};
use crate::text_input::{InputEvent, TextInput};
use crate::theme;
use crate::toast::{self, Tone, Toast};

/// The smallest share of a split a pane may be dragged down to.
const MIN_SIZE: f64 = 0.1;

/// Things drawn over the workspace (palette, dialogs) are views of their own;
/// the workspace only knows one is open and where its focus should return.
pub trait Overlay: Render {}

/// Each split's last drawn bounds, keyed by tab and path: a divider drag
/// divides by the split's size.
type SplitBounds = Rc<RefCell<HashMap<(String, Vec<usize>), Bounds<Pixels>>>>;
pub type ShortcutHook = Box<dyn Fn(ShortcutAction, &mut Window, &mut Context<Workspace>)>;

pub(crate) struct GutterDrag {
    tab: String,
    path: Vec<usize>,
    index: usize,
    start: Point<Pixels>,
    s0: f64,
    s1: f64,
    total: f32,
    horizontal: bool,
}

/// Commands from outside the view (the palette, menus, lc) run through here.
#[derive(Clone, Debug, PartialEq)]
pub enum WorkspaceCommand {
    Shortcut(ShortcutAction),
    NewTab,
    CloseTab(String),
    ActivateTab(String),
    FocusPane(String),
}

pub struct Workspace {
    pub store: Store,
    pub(crate) ptys: Arc<PtyManager>,
    pub(crate) bridge: Arc<Bridge>,
    pub(crate) panes: HashMap<String, Entity<PaneView>>,
    /// Tabs whose panes are not built yet (see materialize_tab).
    pub(crate) deferred: Vec<String>,
    pub(crate) last_focused: HashMap<String, String>,
    pub(crate) maximized: HashMap<String, String>,
    pub(crate) focused_pane: Option<String>,
    pub(crate) drag: Option<GutterDrag>,
    pub(crate) split_bounds: SplitBounds,
    pub(crate) focus: FocusHandle,
    pub(crate) tab_rename: Option<(String, Entity<TextInput>)>,
    pub(crate) default_cwd: String,
    pub(crate) state_store: StateStore,
    pub(crate) data_dir: PathBuf,
    /// Called with every shortcut the workspace does not handle itself (the
    /// app's panels: palette, fan-out, git tree...).
    pub on_unhandled: Option<ShortcutHook>,
    /// The overlay drawn over everything, if any.
    pub overlay: Option<gpui::AnyView>,
    pub(crate) overlay_sub: Option<Subscription>,
    /// The window's size, place and maximized state, saved with the layout.
    pub(crate) window_state: Option<model::types::WindowState>,
    pub(crate) babysitter_ticking: bool,
    /// The worker strip under each orchestra lead's header.
    pub(crate) strips: HashMap<String, Entity<crate::crew_strip::CrewStrip>>,
    pub(crate) toasts: Vec<Toast>,
    pub(crate) next_toast: u64,
    pub(crate) subs: HashMap<String, Subscription>,
    pub(crate) _tasks: Vec<gpui::Task<()>>,
}

pub fn basename(p: &str) -> String {
    p.split(['\\', '/']).rfind(|s| !s.is_empty()).unwrap_or(p).to_string()
}

impl Workspace {
    pub fn new(
        ptys: Arc<PtyManager>,
        bridge: Arc<Bridge>,
        mut ui_rx: mpsc::UnboundedReceiver<UiMsg>,
        data_dir: &Path,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let home = std::env::var("USERPROFILE").or_else(|_| std::env::var("HOME")).unwrap_or_default();
        let mut state_store = StateStore::new(data_dir);
        state_store.claim();
        let events = cx.spawn_in(window, async move |this, cx| {
            while let Some(msg) = ui_rx.next().await {
                let mut batch = vec![msg];
                while let Ok(m) = ui_rx.try_recv() {
                    batch.push(m);
                }
                if this.update_in(cx, |w, window, cx| batch.into_iter().for_each(|m| w.on_msg(m, window, cx))).is_err() {
                    break;
                }
            }
        });
        // Debounced saves: the store says when one is due.
        let saver = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(250)).await;
                let alive = this
                    .update(cx, |w, _| {
                        if let Some(state) = w.store.take_due_save(now_ms()) {
                            w.save(&state);
                        }
                        // Crew cards say how long since a worker last printed.
                        for (id, at) in w.bridge.last_outputs() {
                            if w.is_crew_member(&id) {
                                w.store.last_output_at.insert(id, at);
                            }
                        }
                    })
                    .is_ok();
                if !alive {
                    break;
                }
            }
        });
        let mut ws = Workspace {
            store: Store::new(),
            ptys,
            bridge,
            panes: HashMap::new(),
            deferred: Vec::new(),
            last_focused: HashMap::new(),
            maximized: HashMap::new(),
            focused_pane: None,
            drag: None,
            split_bounds: Rc::default(),
            focus: cx.focus_handle(),
            tab_rename: None,
            default_cwd: home,
            state_store,
            data_dir: data_dir.to_path_buf(),
            on_unhandled: None,
            overlay: None,
            overlay_sub: None,
            window_state: None,
            babysitter_ticking: false,
            strips: HashMap::new(),
            toasts: Vec::new(),
            next_toast: 0,
            subs: HashMap::new(),
            _tasks: vec![events, saver],
        };
        // Where the window is, kept current for the next launch.
        let bounds_sub = cx.observe_window_bounds(window, |w, window, _| {
            w.window_state = Some(window_state_of(window));
            w.persist();
        });
        ws.subs.insert("window-bounds".into(), bounds_sub);
        ws.window_state = Some(window_state_of(window));
        let restored = ws.state_store.load().and_then(|v| serde_json::from_value::<PersistedState>(v).ok());
        match restored {
            Some(p) if !p.tabs.is_empty() => ws.restore(p, window, cx),
            _ => ws.new_tab(None, window, cx),
        }
        ws
    }

    pub(crate) fn save(&self, state: &PersistedState) {
        let mut state = state.clone();
        state.window = self.window_state.clone();
        if let Ok(v) = serde_json::to_value(&state) {
            self.state_store.save(&v);
        }
    }

    /// Write the state now (quitting).
    pub fn flush(&mut self) {
        let s = self.store.flush_persist();
        self.save(&s);
    }

    pub(crate) fn persist(&mut self) {
        self.store.persist(now_ms());
    }

    pub fn font_size(&self) -> f32 {
        self.store.state.font_size as f32
    }

    // ---------- restore ----------

    fn restore(&mut self, p: PersistedState, window: &mut Window, cx: &mut Context<Self>) {
        self.store.restore_settings(&p);
        let mut tabs = p.tabs.clone();
        // Pane ids are minted afresh on every launch; links between panes go
        // by crew id and handle, which come back with the nodes.
        for tab in &mut tabs {
            for node in split_tree::pane_nodes_mut(&mut tab.layout) {
                node.id = store::new_id("p");
            }
        }
        // Squads from before crews existed become crews; anything a crew's
        // last session left bent is straightened. Plain panes are untouched.
        let mut nodes: Vec<PaneNode> = tabs.iter().flat_map(|t| split_tree::pane_nodes(&t.layout).into_iter().cloned()).collect();
        model::crew::adopt_legacy_squads(&mut nodes);
        model::crew::normalise_crews(&mut nodes);
        let fixed: HashMap<String, PaneNode> = nodes.into_iter().map(|n| (n.id.clone(), n)).collect();
        for tab in &mut tabs {
            for node in split_tree::pane_nodes_mut(&mut tab.layout) {
                if let Some(f) = fixed.get(&node.id) {
                    *node = f.clone();
                    if node.crew.is_some() {
                        self.store.restored_quiet.insert(node.id.clone());
                    }
                }
            }
        }
        let shown = p
            .active_tab_id
            .clone()
            .filter(|id| tabs.iter().any(|t| &t.id == id))
            .or_else(|| tabs.first().map(|t| t.id.clone()));
        for tab in tabs {
            self.deferred.push(tab.id.clone());
            self.store.state.tabs.push(tab);
        }
        if let Some(id) = shown {
            self.activate_tab(&id, window, cx);
        }
        self.warm_up(window, cx);
    }

    /// Build the remaining deferred tabs one at a time, a beat apart:
    /// restoring sixty terminals at once used to leave the window black while
    /// sixty shells loaded their profiles.
    fn warm_up(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let task = cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(600)).await;
            loop {
                let more = this
                    .update_in(cx, |w, window, cx| {
                        let Some(id) = w.deferred.first().cloned() else { return false };
                        w.materialize_tab(&id, window, cx);
                        true
                    })
                    .unwrap_or(false);
                if !more {
                    break;
                }
                cx.background_executor().timer(Duration::from_millis(350)).await;
            }
        });
        self._tasks.push(task);
    }

    /// Build a deferred tab's panes and start its shells. Safe to call twice.
    pub(crate) fn materialize_tab(&mut self, tab_id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(pos) = self.deferred.iter().position(|t| t == tab_id) else { return };
        self.deferred.remove(pos);
        let Some(tab) = self.store.state.tabs.iter().find(|t| t.id == tab_id).cloned() else { return };
        for node in split_tree::pane_nodes(&tab.layout) {
            let cwd = node.cwd.clone().unwrap_or_else(|| tab.project_path.clone());
            self.build_pane(node, &cwd, window, cx);
        }
        // Shells start a few dozen milliseconds apart: each spawn is
        // synchronous ConPTY work, and six back to back held the UI for a
        // third of a second.
        let ids = split_tree::pane_ids(&tab.layout);
        let task = cx.spawn(async move |this, cx| {
            for id in ids {
                if this.update(cx, |w, _| w.spawn_pane(&id)).is_err() {
                    break;
                }
                cx.background_executor().timer(Duration::from_millis(45)).await;
            }
        });
        self._tasks.push(task);
    }

    // ---------- panes ----------

    pub(crate) fn build_pane(&mut self, node: &PaneNode, cwd: &str, window: &mut Window, cx: &mut Context<Self>) -> Entity<PaneView> {
        let id = node.id.clone();
        let (wake, wakes) = wake_channel();
        let mgr: Arc<OnceLock<Arc<PtyManager>>> = Arc::new(OnceLock::new());
        let _ = mgr.set(self.ptys.clone());
        let sink_id = id.clone();
        let session = TermSession::new(
            100,
            30,
            Arc::new(move |b: &[u8]| {
                if let Some(m) = mgr.get() {
                    m.write(&sink_id, b);
                }
            }),
            wake,
        );
        self.bridge.register(&id, session.clone());
        let font = self.font_size();
        let ptys = self.ptys.clone();
        let pane = cx.new(|cx| {
            let mut p = PaneView::new(id.clone(), cwd.to_string(), session, wakes, window, cx);
            let pid = id.clone();
            p.term.update(cx, |t, cx| {
                t.set_font_size(font, cx);
                t.on_resize(Arc::new(move |c, r| ptys.resize(&pid, c, r)));
            });
            if let Some(name) = &node.name {
                p.set_custom_name(Some(name.clone()), cx);
            }
            p.set_agent(node.agent.clone(), cx);
            p.set_crew(node.crew.clone(), cx);
            p
        });
        let sub = cx.subscribe_in(&pane, window, |w, pane, e: &PaneEvent, window, cx| {
            let id = pane.read(cx).id.clone();
            w.on_pane_event(&id, e, window, cx);
        });
        self.subs.insert(id.clone(), sub);
        self.panes.insert(id, pane.clone());
        pane
    }

    pub(crate) fn spawn_pane(&mut self, pane_id: &str) {
        let Some(tab) = self.store.tab_of_pane(pane_id) else { return };
        let node = split_tree::pane_nodes(&tab.layout).into_iter().find(|n| n.id == pane_id).cloned();
        let Some(node) = node else { return };
        let cwd = node.cwd.clone().unwrap_or_else(|| tab.project_path.clone());
        let opts = SpawnOptions {
            pane_id: pane_id.to_string(),
            cwd: (!cwd.is_empty()).then_some(cwd),
            cols: 100,
            rows: 30,
            role: node.role.as_ref().map(|r| RoleEnv { id: r.id.clone(), prompt: String::new(), squad_dir: r.squad_dir.clone() }),
            crew: node.crew.as_ref().map(|c| CrewEnv { id: c.id.clone(), handle: c.handle.clone(), lead: c.lead }),
            agent: node.agent.clone(),
        };
        match self.ptys.spawn(opts) {
            Ok(r) if r.cwd_fallback => {
                if let Some(s) = self.bridge.session(pane_id) {
                    s.feed(format!("\x1b[33mProject folder not found, opened in {}\x1b[0m\r\n", r.cwd).as_bytes());
                }
            }
            Ok(_) => {}
            Err(e) => {
                if let Some(s) = self.bridge.session(pane_id) {
                    s.feed(format!("\x1b[31mFailed to start terminal: {e}\x1b[0m\r\n").as_bytes());
                }
            }
        }
    }

    pub(crate) fn on_msg(&mut self, msg: UiMsg, window: &mut Window, cx: &mut Context<Self>) {
        match msg {
            UiMsg::FirstOutput(id) => {
                if let Some(p) = self.panes.get(&id) {
                    p.update(cx, |p, cx| p.note_output(cx));
                }
            }
            UiMsg::Exit(id, code) => {
                if let Some(p) = self.panes.get(&id) {
                    p.update(cx, |p, cx| p.show_exit(code, cx));
                }
                self.crew_event(&id, model::crew::CrewEventKind::Exited, Default::default(), cx);
                self.store.forget_crew_signals(&id);
            }
            UiMsg::Cwd(id, cwd) => {
                // The shell drew its prompt: a command queued for this pane
                // (fan-out, squad) can be typed now, as v1.0.3 did.
                self.flush_pending_command(&id);
                self.set_pane_cwd(&id, &cwd, cx);
                crate::git_tree::refresh_git_panel(self, cx);
            }
            UiMsg::Usage(u) => {
                let id = u.pane_id.clone();
                let text = crate::usage_badge::badge(&u);
                self.store.pane_usage.insert(id.clone(), u);
                if let Some(p) = self.panes.get(&id) {
                    p.update(cx, |p, cx| p.set_usage(text, cx));
                }
            }
            UiMsg::Status(u) => {
                let id = u.pane_id.clone();
                let estimated = u.source == Some(core_lc::types::StatusSource::Heuristic);
                let (status, tool) = (u.status, u.last_tool.clone());
                let update = u.clone();
                let prev = self.store.note_status(u);
                self.maybe_notify(prev, &update, window, cx);
                if prev != Some(status) {
                    let detail = (status == PaneStatus::WaitingApproval).then(|| tool.clone()).flatten();
                    let extra = crate::orch_panel::EventExtra {
                        state: Some(model::crew_events::status_word(status).to_string()),
                        detail,
                        ..Default::default()
                    };
                    self.crew_event(&id, model::crew::CrewEventKind::Status, extra, cx);
                }
                // The babysitter types into a pane on its own: only on the
                // agent's word that a turn ended, never on a guess.
                self.babysitter_status(&id, status, estimated, cx);
                if let Some(p) = self.panes.get(&id) {
                    p.update(cx, |p, cx| p.set_status(Some(status), tool, estimated, cx));
                }
                cx.notify();
            }
        }
    }

    pub(crate) fn set_pane_cwd(&mut self, pane_id: &str, cwd: &str, cx: &mut Context<Self>) {
        if let Some(tab) = self.store.tab_of_pane_mut(pane_id) {
            for n in split_tree::pane_nodes_mut(&mut tab.layout) {
                if n.id == pane_id {
                    n.cwd = Some(cwd.to_string());
                }
            }
        }
        self.persist();
        let Some(pane) = self.panes.get(pane_id).cloned() else { return };
        pane.update(cx, |p, _| p.cwd = cwd.to_string());
        // The branch badge: read off the UI thread, since git can be slow on a
        // big repository or a network drive.
        let dir = PathBuf::from(cwd);
        let task = cx.spawn(async move |_, cx| {
            let info = cx.background_executor().spawn(async move { core_lc::git::git_info(&dir) }).await;
            pane.update(cx, |p, cx| p.set_git_branch(info.branch, cx));
        });
        task.detach();
    }

    pub(crate) fn on_pane_event(&mut self, id: &str, e: &PaneEvent, window: &mut Window, cx: &mut Context<Self>) {
        match e {
            PaneEvent::Focused => self.note_focus(id, cx),
            PaneEvent::CloseRequested => self.close_pane(id, window, cx),
            PaneEvent::Split { orientation, before } => self.split(id, *orientation, *before, window, cx),
            PaneEvent::ToggleMaximize => self.toggle_maximize(id, window, cx),
            PaneEvent::Renamed(name) => {
                if let Some(tab) = self.store.tab_of_pane_mut(id) {
                    for n in split_tree::pane_nodes_mut(&mut tab.layout) {
                        if n.id == id {
                            n.name = name.clone();
                        }
                    }
                }
                self.persist();
            }
            PaneEvent::Paste => self.paste_into(id, window, cx),
            PaneEvent::FilesDropped(paths) => {
                let paths: Vec<String> = paths.iter().map(|p| p.to_string_lossy().into_owned()).collect();
                let args = model::paths::shell_args(&paths, cfg!(windows));
                if !args.is_empty()
                    && let Some(p) = self.panes.get(id)
                {
                    // Trailing space: the dropped path is a finished argument,
                    // so `cd ` + drop + Enter works and a second drop lands as
                    // its own argument.
                    let text = format!("{args} ");
                    let term = p.read(cx).term.clone();
                    term.update(cx, |t, cx| t.paste(&text, window, cx));
                }
            }
            PaneEvent::OpenLink(url) => {
                if model::external_url::is_safe_external_url(url) {
                    cx.open_url(url);
                }
            }
            PaneEvent::ManualInput => self.babysitter_manual_input(id, cx),
            PaneEvent::MenuRequested(at) => crate::pane_menu::open_pane_menu(self, id, *at, window, cx),
        }
    }

    /// Ctrl/Cmd+V: text as text; copied files as quoted paths; an image is
    /// saved to a temp file and its quoted path pasted, which is how an agent
    /// is handed a screenshot.
    pub(crate) fn paste_into(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(p) = self.panes.get(id) else { return };
        let term = p.read(cx).term.clone();
        let Some(item) = cx.read_from_clipboard() else { return };
        let mut text = None;
        if let Some(entry) = item.entries().first() {
            match entry {
                gpui::ClipboardEntry::String(s) => {
                    text = Some(s.text().to_string());
                }
                gpui::ClipboardEntry::ExternalPaths(paths) => {
                    let list: Vec<String> = paths.paths().iter().map(|p| p.to_string_lossy().into_owned()).collect();
                    let args = model::paths::shell_args(&list, cfg!(windows));
                    if !args.is_empty() {
                        text = Some(args);
                    }
                }
                gpui::ClipboardEntry::Image(img) => {
                    let ext = match img.format {
                        gpui::ImageFormat::Png => "png",
                        gpui::ImageFormat::Jpeg => "jpg",
                        gpui::ImageFormat::Gif => "gif",
                        gpui::ImageFormat::Webp => "webp",
                        gpui::ImageFormat::Bmp => "bmp",
                        _ => "png",
                    };
                    // In the app's own data folder, never a shared temp dir: a
                    // path someone else can predict there could already be a
                    // symlink. create_new refuses to follow or reuse one.
                    let dir = self.data_dir.join("pastes");
                    let _ = std::fs::create_dir_all(&dir);
                    let mut nonce = [0u8; 6];
                    let _ = getrandom::fill(&mut nonce);
                    let tag: String = nonce.iter().map(|b| format!("{b:02x}")).collect();
                    let file = dir.join(format!("paste-{}-{tag}.{ext}", now_ms()));
                    let written = std::fs::OpenOptions::new()
                        .write(true)
                        .create_new(true)
                        .open(&file)
                        .and_then(|mut f| std::io::Write::write_all(&mut f, &img.bytes));
                    if written.is_ok() {
                        text = model::paths::shell_arg(&file.to_string_lossy(), cfg!(windows));
                    }
                }
            }
        }
        if let Some(t) = text {
            term.update(cx, |v, cx| v.paste(&t, window, cx));
        }
    }

    pub(crate) fn note_focus(&mut self, id: &str, cx: &mut Context<Self>) {
        if self.focused_pane.as_deref() == Some(id) {
            return;
        }
        self.focused_pane = Some(id.to_string());
        if let Some(tab) = self.store.tab_of_pane(id) {
            self.last_focused.insert(tab.id.clone(), id.to_string());
        }
        self.store.state.focused_pane_id = Some(id.to_string());
        cx.notify();
    }

    pub fn focus_pane(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(tab) = self.store.tab_of_pane(id).map(|t| t.id.clone())
            && self.store.state.active_tab_id.as_deref() != Some(tab.as_str())
        {
            self.activate_tab(&tab, window, cx);
        }
        if let Some(p) = self.panes.get(id) {
            focus_view(p, window, cx);
        }
        self.note_focus(id, cx);
    }

    // ---------- tabs ----------

    pub fn new_tab(&mut self, project: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        let path = project.unwrap_or_else(|| self.default_cwd.clone());
        let name = if path == self.default_cwd { "Terminal".to_string() } else { basename(&path) };
        let tab = TabState { id: store::new_id("t"), name, project_path: path, layout: LayoutNode::pane(store::new_id("p")) };
        self.open_tab(tab, window, cx);
    }

    pub fn open_tab(&mut self, tab: TabState, window: &mut Window, cx: &mut Context<Self>) {
        let id = tab.id.clone();
        if !tab.project_path.is_empty() && tab.project_path != self.default_cwd {
            crate::welcome::note_recent_project(self, &tab.project_path, cx);
        }
        self.store.state.tabs.push(tab);
        self.deferred.push(id.clone());
        self.activate_tab(&id, window, cx);
        self.persist();
    }

    pub fn activate_tab(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.materialize_tab(id, window, cx);
        self.store.state.active_tab_id = Some(id.to_string());
        if let Some(tab) = self.store.active_tab() {
            window.set_window_title(&format!("Light Code \u{00b7} {}", tab.name));
            let target = self
                .last_focused
                .get(id)
                .filter(|p| self.panes.contains_key(*p))
                .cloned()
                .unwrap_or_else(|| split_tree::first_pane_id(&tab.layout).to_string());
            if let Some(p) = self.panes.get(&target) {
                focus_view(p, window, cx);
            }
            self.note_focus(&target, cx);
        }
        self.persist();
        cx.notify();
    }

    pub fn close_tab(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(pos) = self.store.state.tabs.iter().position(|t| t.id == id) else { return };
        for pid in split_tree::pane_ids(&self.store.state.tabs[pos].layout) {
            // While its node still says which crew it was in.
            self.crew_event(&pid, model::crew::CrewEventKind::Closed, Default::default(), cx);
            self.babysitter_forget(&pid, cx);
        }
        let tab = self.store.state.tabs.remove(pos);
        for pid in split_tree::pane_ids(&tab.layout) {
            self.drop_pane(&pid);
        }
        self.settle_crews(cx);
        self.deferred.retain(|t| t != id);
        self.last_focused.remove(id);
        self.maximized.remove(id);
        if self.store.state.active_tab_id.as_deref() == Some(id) {
            self.store.state.active_tab_id = None;
            let next = self.store.state.tabs.get(pos.min(self.store.state.tabs.len().saturating_sub(1))).map(|t| t.id.clone());
            if let Some(n) = next {
                self.activate_tab(&n, window, cx);
            } else {
                window.set_window_title("Light Code");
                window.focus(&self.focus, cx);
            }
        }
        self.persist();
        cx.notify();
    }

    pub(crate) fn drop_pane(&mut self, pid: &str) {
        self.store.forget_crew_signals(pid);
        self.strips.remove(pid);
        self.ptys.kill(pid);
        self.bridge.forget(pid);
        self.panes.remove(pid);
        self.subs.remove(pid);
        self.store.pane_status.remove(pid);
        if self.focused_pane.as_deref() == Some(pid) {
            self.focused_pane = None;
        }
    }

    pub fn rename_tab(&mut self, id: &str, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        let name = name.trim();
        if name.is_empty() {
            return;
        }
        if let Some(t) = self.store.state.tabs.iter_mut().find(|t| t.id == id) {
            t.name = name.to_string();
        }
        if self.store.state.active_tab_id.as_deref() == Some(id) {
            window.set_window_title(&format!("Light Code \u{00b7} {name}"));
        }
        self.persist();
        cx.notify();
    }

    pub(crate) fn begin_tab_rename(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(name) = self.store.state.tabs.iter().find(|t| t.id == id).map(|t| t.name.clone()) else { return };
        let input = cx.new(|cx| {
            let mut i = TextInput::new("Tab name", cx);
            i.set_text(&name, cx);
            i
        });
        let tab = id.to_string();
        let sub = cx.subscribe_in(&input, window, move |w, _, e: &InputEvent, window, cx| match e {
            InputEvent::Submit(text) => {
                w.tab_rename = None;
                w.rename_tab(&tab, text, window, cx);
                w.refocus(window, cx);
            }
            InputEvent::Cancel => {
                w.tab_rename = None;
                w.refocus(window, cx);
                cx.notify();
            }
            InputEvent::Changed(_) => {}
        });
        self.subs.insert(format!("rename:{id}"), sub);
        let h = input.read(cx).focus_handle(cx);
        window.focus(&h, cx);
        self.tab_rename = Some((id.to_string(), input));
        cx.notify();
    }

    /// Focus back where the person was working.
    pub fn refocus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(p) = self.focused_pane.as_ref().and_then(|id| self.panes.get(id)) {
            focus_view(p, window, cx);
        } else {
            window.focus(&self.focus, cx);
        }
    }

    // ---------- splits ----------

    pub fn split(&mut self, pane_id: &str, orientation: Orientation, before: bool, window: &mut Window, cx: &mut Context<Self>) {
        let cwd = self.panes.get(pane_id).map(|p| p.read(cx).cwd.clone()).unwrap_or_default();
        self.split_into(pane_id, orientation, before, &cwd, window, cx);
    }

    /// Split beside a pane, opening the new shell in `cwd`.
    pub fn split_into(&mut self, pane_id: &str, orientation: Orientation, before: bool, cwd: &str, window: &mut Window, cx: &mut Context<Self>) {
        let new_id = store::new_id("p");
        let Some(tab) = self.store.tab_of_pane_mut(pane_id) else { return };
        if !split_tree::split_pane(&mut tab.layout, pane_id, orientation, &new_id, before) {
            return;
        }
        let tab_id = tab.id.clone();
        for n in split_tree::pane_nodes_mut(&mut tab.layout) {
            if n.id == new_id && !cwd.is_empty() {
                n.cwd = Some(cwd.to_string());
            }
        }
        self.maximized.remove(&tab_id);
        let mut node = PaneNode::new(new_id.clone());
        node.cwd = (!cwd.is_empty()).then(|| cwd.to_string());
        let pane = self.build_pane(&node, cwd, window, cx);
        self.spawn_pane(&new_id);
        focus_view(&pane, window, cx);
        self.note_focus(&new_id, cx);
        self.persist();
        cx.notify();
    }

    pub fn close_pane(&mut self, pane_id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab_id) = self.store.tab_of_pane(pane_id).map(|t| t.id.clone()) else { return };
        let Some(pos) = self.store.state.tabs.iter().position(|t| t.id == tab_id) else { return };
        let layout = self.store.state.tabs[pos].layout.clone();
        let order = split_tree::pane_ids(&layout);
        self.crew_event(pane_id, model::crew::CrewEventKind::Closed, Default::default(), cx);
        self.babysitter_forget(pane_id, cx);
        match split_tree::remove_pane(layout, pane_id) {
            None => {
                // The last pane: the tab goes with it.
                self.close_tab(&tab_id, window, cx);
                return;
            }
            Some(rest) => self.store.state.tabs[pos].layout = rest,
        }
        if self.maximized.get(&tab_id).map(String::as_str) == Some(pane_id) {
            self.maximized.remove(&tab_id);
        }
        self.drop_pane(pane_id);
        self.settle_crews(cx);
        // Focus the pane that took its place: the one before it, else after.
        let idx = order.iter().position(|p| p == pane_id).unwrap_or(0);
        let next = order.iter().take(idx).rev().chain(order.iter().skip(idx + 1)).find(|p| self.panes.contains_key(*p)).cloned();
        if let Some(n) = next {
            self.focus_pane(&n, window, cx);
        }
        self.persist();
        cx.notify();
    }

    pub fn toggle_maximize(&mut self, pane_id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.store.tab_of_pane(pane_id).map(|t| t.id.clone()) else { return };
        if self.maximized.get(&tab).map(String::as_str) == Some(pane_id) {
            self.maximized.remove(&tab);
        } else {
            self.maximized.insert(tab, pane_id.to_string());
        }
        self.focus_pane(pane_id, window, cx);
        cx.notify();
    }

    // ---------- shortcuts ----------

    pub(crate) fn nav(&mut self, f: impl FnOnce(&TabState, &str) -> Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.store.active_tab().cloned() else { return };
        let from = self.focused_pane.clone().unwrap_or_else(|| split_tree::first_pane_id(&tab.layout).to_string());
        if let Some(to) = f(&tab, &from) {
            if self.maximized.contains_key(&tab.id) {
                self.maximized.insert(tab.id.clone(), to.clone());
            }
            self.focus_pane(&to, window, cx);
        }
    }

    pub fn run_shortcut(&mut self, action: ShortcutAction, window: &mut Window, cx: &mut Context<Self>) -> bool {
        use ShortcutAction as A;
        let focused = self.focused_pane.clone();
        match action {
            A::NewTab => self.new_tab(None, window, cx),
            A::SplitRight | A::SplitDown => {
                let o = if action == A::SplitRight { Orientation::Row } else { Orientation::Column };
                if let Some(p) = focused {
                    self.split(&p, o, false, window, cx);
                }
            }
            A::ClosePane => {
                if let Some(p) = focused {
                    self.close_pane(&p, window, cx);
                }
            }
            A::PaneMaximize => {
                if let Some(p) = focused {
                    self.toggle_maximize(&p, window, cx);
                }
            }
            A::PaneNext | A::PanePrev => {
                let delta = if action == A::PaneNext { 1 } else { -1 };
                self.nav(|tab, from| pane_nav::step(&split_tree::pane_ids(&tab.layout), from, delta).map(str::to_string), window, cx);
            }
            A::PaneLeft | A::PaneRight | A::PaneUp | A::PaneDown => {
                let dir = match action {
                    A::PaneLeft => Direction::Left,
                    A::PaneRight => Direction::Right,
                    A::PaneUp => Direction::Up,
                    _ => Direction::Down,
                };
                self.nav(|tab, from| pane_nav::neighbour(&pane_nav::pane_rects(&tab.layout), from, dir).map(str::to_string), window, cx);
            }
            A::PaneAttention => {
                let panes: Vec<PaneAttention> = self
                    .store
                    .state
                    .tabs
                    .iter()
                    .flat_map(|t| split_tree::pane_ids(&t.layout))
                    .map(|id| PaneAttention { status: self.store.pane_status.get(&id).map(|s| s.status), id })
                    .collect();
                if let Some(to) = pane_nav::next_attention_pane(&panes, focused.as_deref()).map(str::to_string) {
                    self.focus_pane(&to, window, cx);
                }
            }
            A::FontLarger | A::FontSmaller | A::FontReset => {
                let now = self.store.state.font_size as f64;
                let next = match action {
                    A::FontLarger => now + 1.0,
                    A::FontSmaller => now - 1.0,
                    _ => store::FONT_SIZE_DEFAULT as f64,
                };
                self.store.state.font_size = store::clamp_font_size(next);
                let size = self.font_size();
                for p in self.panes.values() {
                    let term = p.read(cx).term.clone();
                    term.update(cx, |t, cx| t.set_font_size(size, cx));
                }
                self.persist();
            }
            _ => {
                if crate::wiring::route_shortcut(self, action, window, cx) {
                    cx.notify();
                    return true;
                }
                if let Some(f) = self.on_unhandled.take() {
                    f(action, window, cx);
                    self.on_unhandled = Some(f);
                    return true;
                }
                return false;
            }
        }
        cx.notify();
        true
    }

    pub fn run(&mut self, cmd: WorkspaceCommand, window: &mut Window, cx: &mut Context<Self>) {
        match cmd {
            WorkspaceCommand::Shortcut(a) => {
                self.run_shortcut(a, window, cx);
            }
            WorkspaceCommand::NewTab => self.new_tab(None, window, cx),
            WorkspaceCommand::CloseTab(id) => self.close_tab(&id, window, cx),
            WorkspaceCommand::ActivateTab(id) => self.activate_tab(&id, window, cx),
            WorkspaceCommand::FocusPane(id) => self.focus_pane(&id, window, cx),
        }
    }

    fn on_key_capture(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        // Enter on the welcome page (nothing else has focus there).
        if crate::welcome::welcome_enter_key(self, ev, window, cx) {
            cx.stop_propagation();
            return;
        }
        // A real text field (a rename box, the palette's search) gets its
        // keystrokes before the app's shortcuts.
        if self.tab_rename.is_some() || self.overlay.is_some() {
            return;
        }
        let Some(e) = key_event(&ev.keystroke) else { return };
        if let Some(action) = keys::match_shortcut(&e, keys::IS_MAC)
            && self.run_shortcut(action, window, cx)
        {
            cx.stop_propagation();
        }
    }

    // ---------- gutters ----------

    fn on_drag_move(&mut self, ev: &MouseMoveEvent, _w: &mut Window, cx: &mut Context<Self>) {
        let Some(d) = self.drag.as_ref() else { return };
        if ev.pressed_button != Some(MouseButton::Left) {
            self.drag = None;
            self.persist();
            return;
        }
        if d.total <= 0.0 {
            return;
        }
        let moved = if d.horizontal { ev.position.x - d.start.x } else { ev.position.y - d.start.y };
        let delta = (f32::from(moved) / d.total) as f64;
        let (mut a, mut b) = (d.s0 + delta, d.s1 - delta);
        if a < MIN_SIZE {
            b -= MIN_SIZE - a;
            a = MIN_SIZE;
        }
        if b < MIN_SIZE {
            a -= MIN_SIZE - b;
            b = MIN_SIZE;
        }
        let (tab_id, path, index) = (d.tab.clone(), d.path.clone(), d.index);
        if let Some(tab) = self.store.state.tabs.iter_mut().find(|t| t.id == tab_id)
            && let Some(LayoutNode::Split(s)) = node_at_mut(&mut tab.layout, &path)
        {
            s.sizes[index] = a;
            s.sizes[index + 1] = b;
            cx.notify();
        }
    }

    fn on_drag_end(&mut self, _: &MouseUpEvent, _w: &mut Window, _cx: &mut Context<Self>) {
        if self.drag.take().is_some() {
            self.persist();
        }
    }

    // ---------- rendering ----------

    fn render_node(&self, tab_id: &str, node: &LayoutNode, path: Vec<usize>, cx: &mut Context<Self>) -> AnyElement {
        match node {
            LayoutNode::Pane(p) => match self.panes.get(&p.id) {
                Some(view) => div().size_full().child(view.clone()).into_any_element(),
                None => div().size_full().bg(theme::term_bg()).into_any_element(),
            },
            LayoutNode::Split(split) => {
                let horizontal = split.orientation == Orientation::Row;
                let bounds_map = self.split_bounds.clone();
                let key = (tab_id.to_string(), path.clone());
                let mut el = div().relative().size_full().flex().min_w_0().min_h_0();
                el = if horizontal { el.flex_row() } else { el.flex_col() };
                // Records this split's size, which a divider drag divides by.
                el = el.child(
                    canvas(
                        move |bounds, _, _| {
                            bounds_map.borrow_mut().insert(key.clone(), bounds);
                        },
                        |_, _, _, _| {},
                    )
                    .absolute()
                    .size_full(),
                );
                let n = split.children.len();
                for (i, child) in split.children.iter().enumerate() {
                    let mut p = path.clone();
                    p.push(i);
                    let frac = split.sizes.get(i).copied().unwrap_or(1.0 / n as f64) as f32;
                    let mut wrap = div().flex_shrink(1.).min_w_0().min_h_0().overflow_hidden();
                    wrap = if horizontal { wrap.h_full().w(relative(frac)) } else { wrap.w_full().h(relative(frac)) };
                    el = el.child(wrap.child(self.render_node(tab_id, child, p, cx)));
                    if i + 1 < n {
                        let (tab, gpath) = (tab_id.to_string(), path.clone());
                        let (s0, s1) = (split.sizes[i], split.sizes[i + 1]);
                        let bmap = self.split_bounds.clone();
                        let mut gutter = div()
                            .id(SharedString::from(format!("gutter-{tab_id}-{path:?}-{i}")))
                            .flex_none()
                            .bg(theme::border());
                        gutter = if horizontal {
                            gutter.w(theme::GUTTER).h_full().cursor_col_resize()
                        } else {
                            gutter.h(theme::GUTTER).w_full().cursor_row_resize()
                        };
                        gutter = gutter.on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |w, e: &gpui::MouseDownEvent, _, cx| {
                                let b = bmap.borrow().get(&(tab.clone(), gpath.clone())).copied();
                                let total = b.map(|b| if horizontal { f32::from(b.size.width) } else { f32::from(b.size.height) }).unwrap_or(0.0);
                                w.drag = Some(GutterDrag {
                                    tab: tab.clone(),
                                    path: gpath.clone(),
                                    index: i,
                                    start: e.position,
                                    s0,
                                    s1,
                                    total,
                                    horizontal,
                                });
                                cx.stop_propagation();
                            }),
                        );
                        el = el.child(gutter);
                    }
                }
                el.into_any_element()
            }
        }
    }

    fn render_tabbar(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let active = self.store.state.active_tab_id.clone();
        let mut tabs = div().flex().h_full().overflow_x_hidden();
        for tab in &self.store.state.tabs {
            let id = tab.id.clone();
            let is_active = active.as_deref() == Some(id.as_str());
            let status = self.store.tab_status(tab);
            let mut el = div()
                .id(SharedString::from(format!("tab-{id}")))
                .flex()
                .flex_none()
                .items_center()
                .gap(px(6.))
                .pl(px(12.))
                .pr(px(6.))
                .h_full()
                .border_r_1()
                .border_color(theme::border())
                .whitespace_nowrap()
                .text_color(if is_active { theme::fg() } else { theme::fg_muted() })
                .when(is_active, |d| d.bg(theme::term_bg()))
                .when(!is_active, |d| d.hover(|s| s.bg(theme::bg_hover())));
            if let Some(color) = theme::status(status) {
                el = el.child(div().flex_none().w(px(7.)).h(px(7.)).rounded_full().bg(color));
            }
            let renaming = self.tab_rename.as_ref().filter(|(t, _)| t == &id).map(|(_, i)| i.clone());
            el = match renaming {
                Some(input) => el.child(div().w(px(140.)).child(input)),
                None => el.child(tab.name.clone()),
            };
            let close_id = id.clone();
            el = el.child(
                div()
                    .id(SharedString::from(format!("tab-close-{id}")))
                    .flex()
                    .items_center()
                    .justify_center()
                    .w(px(18.))
                    .h(px(18.))
                    .rounded(theme::RADIUS_SM)
                    .hover(|s| s.bg(theme::border()))
                    .child(crate::icons::icon_c("close", 12., if is_active { theme::fg() } else { theme::fg_muted() }))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(move |w, _, window, cx| {
                        cx.stop_propagation();
                        w.close_tab_with_worktrees(&close_id, window, cx)
                    })),
            );
            // Drag a tab onto another to put it there.
            let drag_name: SharedString = tab.name.clone().into();
            let drop_id = id.clone();
            el = el
                .on_drag(DraggedTab { id: id.clone(), name: drag_name }, |t, _, _, cx| cx.new(|_| t.clone()))
                .drag_over::<DraggedTab>(|s, _, _, _| s.bg(theme::bg_active()))
                .on_drop(cx.listener(move |w, t: &DraggedTab, _, cx| w.move_tab(&t.id, &drop_id, cx)));
            let click_id = id.clone();
            el = el.on_click(cx.listener(move |w, e: &gpui::ClickEvent, window, cx| {
                if e.click_count() >= 2 {
                    w.begin_tab_rename(&click_id, window, cx);
                } else {
                    w.activate_tab(&click_id, window, cx);
                }
            }));
            tabs = tabs.child(el);
        }
        let add = div()
            .id("add-tab")
            .group("add-tab")
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .self_center()
            .w(px(26.))
            .h(px(26.))
            .ml(px(6.))
            .rounded(theme::RADIUS_MD)
            .text_color(theme::fg_muted())
            .hover(|s| s.bg(theme::bg_hover()).text_color(theme::fg()))
            .child(crate::icons::icon_in("plus", 16., theme::fg_muted(), "add-tab", theme::fg()))
            .on_click(cx.listener(|w, _, window, cx| w.new_tab(None, window, cx)));

        let mod_label = keys::mod_label(keys::IS_MAC);
        let search = div()
            .id("search-pill")
            .flex()
            .flex_none()
            .items_center()
            .gap(theme::SPACE_2)
            .h(theme::BUTTON_H)
            .w(px(260.))
            .ml(theme::SPACE_3)
            .pl(theme::SPACE_2)
            .pr(theme::SPACE_1)
            .border_1()
            .border_color(theme::border_strong())
            .rounded(theme::RADIUS_MD)
            .bg(theme::bg())
            .text_color(theme::fg_subtle())
            .text_size(theme::FS_SM)
            .child(crate::icons::icon_c("search", 14., theme::fg_subtle()))
            .child(div().flex_1().child("Search or run a command"))
            .child(
                div()
                    .px(px(5.))
                    .rounded(theme::RADIUS_SM)
                    .border_1()
                    .border_color(theme::border_strong())
                    .text_size(theme::FS_XS)
                    .child(format!("{mod_label}+Shift+P")),
            )
            .on_click(cx.listener(|w, _, window, cx| {
                w.run_shortcut(ShortcutAction::CommandPalette, window, cx);
            }));

        let win_btn = |id: &'static str, glyph: &'static str, area: WindowControlArea, close: bool| {
            let glyph = crate::icons::icon_in(glyph, 10., theme::fg_muted(), id, if close { theme::on_accent() } else { theme::fg() });
            div()
                .id(id)
                .group(id)
                .flex()
                .items_center()
                .justify_center()
                .w(px(44.))
                .h_full()
                .text_color(theme::fg_muted())
                .window_control_area(area)
                .hover(move |s| if close { s.bg(theme::win_close()).text_color(theme::on_accent()) } else { s.bg(theme::bg_hover()) })
                .child(glyph)
        };
        let maximized = window.is_maximized();
        let controls = div()
            .flex()
            .h_full()
            .child(win_btn("win-min", "win-min", WindowControlArea::Min, false).on_click(|_, w, _| w.minimize_window()))
            .child(
                win_btn("win-max", if maximized { "win-restore" } else { "win-max" }, WindowControlArea::Max, false)
                    .on_click(|_, w, _| w.zoom_window()),
            )
            .child(win_btn("win-close", "win-close", WindowControlArea::Close, true).on_click(|_, w, _| w.remove_window()));

        div()
            .id("tabbar")
            .flex()
            .flex_none()
            .items_stretch()
            .h(theme::TABBAR_H)
            .bg(theme::bg_panel())
            .border_b_1()
            .border_color(theme::border())
            .text_size(theme::FS_SM)
            .when(cfg!(target_os = "macos"), |d| d.pl(px(78.)))
            .child(tabs)
            .child(add)
            // The empty stretch of the tab bar drags the window.
            .child(div().flex_1().h_full().window_control_area(WindowControlArea::Drag))
            .child(div().flex().items_center().child(search))
            .child(self.render_toolbar(cx))
            .child(div().w(theme::SPACE_2))
            .when(!cfg!(target_os = "macos"), |d| d.child(controls))
            .into_any_element()
    }
}

impl Workspace {
    /// The tab bar's buttons, in v1.0.3's groups, then the version.
    fn render_toolbar(&self, cx: &mut Context<Self>) -> gpui::Div {
        use crate::wiring::Tool;
        // v1.0.3's .tb-group: buttons 2px apart, groups 8px apart, no rules.
        let mut bar = div().flex().items_center();
        for group in Tool::GROUPS.iter() {
            let mut g = div().flex().items_center().gap(px(2.)).ml(theme::SPACE_2);
            for &tool in group.iter() {
                let on = tool.is_on(self);
                let mut b = div()
                    .id(tool.id())
                    .group(tool.id())
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .h(theme::BUTTON_H)
                    .min_w(theme::BUTTON_H)
                    .px(px(6.))
                    .justify_center()
                    .rounded(theme::RADIUS_MD)
                    .text_color(if on { theme::accent_hover() } else { theme::fg_muted() })
                    .when(on, |d| d.bg(theme::accent_soft()))
                    .when(!on, |d| d.hover(|s| s.bg(theme::bg_hover()).text_color(theme::fg())))
                    .child(crate::icons::icon_in(
                        crate::icons::tool_icon(tool.id()),
                        16.,
                        if on { theme::accent_hover() } else { theme::fg_muted() },
                        tool.id(),
                        if on { theme::accent_hover() } else { theme::fg() },
                    ));
                if let Some(label) = tool.label() {
                    b = b.child(label);
                }
                b = b.on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |w, e: &gpui::MouseDownEvent, window, cx| {
                        cx.stop_propagation();
                        let at = gpui::point(e.position.x, theme::TABBAR_H);
                        tool.run(w, Some(at), window, cx);
                    }),
                );
                g = g.child(b);
            }
            bar = bar.child(g);
        }
        bar.child(
            div()
                .id("version-btn")
                .ml(theme::SPACE_2)
                .px(px(6.))
                .h(theme::BUTTON_H)
                .flex()
                .items_center()
                .rounded(theme::RADIUS_MD)
                .text_size(theme::FS_SM)
                .text_color(theme::fg_subtle())
                .hover(|s| s.bg(theme::bg_hover()).text_color(theme::fg()))
                .child(format!("v{}", env!("CARGO_PKG_VERSION")))
                .on_click(cx.listener(|w, _, window, cx| crate::about::open_about(w, window, cx))),
        )
    }
}

/// A tab being dragged, and what the pointer carries while it is.
#[derive(Clone)]
pub struct DraggedTab {
    pub id: String,
    pub name: SharedString,
}

impl Render for DraggedTab {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .px(px(12.))
            .h(px(28.))
            .flex()
            .items_center()
            .bg(theme::bg_raised())
            .border_1()
            .border_color(theme::border_strong())
            .rounded(theme::RADIUS_MD)
            .text_size(theme::FS_SM)
            .text_color(theme::fg())
            .child(self.name.clone())
    }
}

impl Workspace {
    /// Put the dragged tab where the target tab is.
    pub fn move_tab(&mut self, from: &str, to: &str, cx: &mut Context<Self>) {
        let tabs = &mut self.store.state.tabs;
        let (Some(a), Some(b)) = (tabs.iter().position(|t| t.id == from), tabs.iter().position(|t| t.id == to)) else { return };
        if a == b {
            return;
        }
        let t = tabs.remove(a);
        tabs.insert(b, t);
        self.persist();
        cx.notify();
    }
}

/// The window as state.json records it: the restore size even when maximized.
pub fn window_state_of(window: &Window) -> model::types::WindowState {
    let (b, maximized) = match window.window_bounds() {
        gpui::WindowBounds::Windowed(b) => (b, false),
        gpui::WindowBounds::Maximized(b) | gpui::WindowBounds::Fullscreen(b) => (b, true),
    };
    model::types::WindowState {
        width: f32::from(b.size.width).round() as f64,
        height: f32::from(b.size.height).round() as f64,
        x: Some(f32::from(b.origin.x).round() as f64),
        y: Some(f32::from(b.origin.y).round() as f64),
        maximized,
    }
}

/// The saved window, if state.json has one, as gpui opens it.
pub fn saved_window_bounds(data_dir: &Path) -> Option<gpui::WindowBounds> {
    let v = StateStore::new(data_dir).load()?;
    let w: model::types::WindowState = serde_json::from_value(v.get("window")?.clone()).ok()?;
    if w.width < 200.0 || w.height < 150.0 {
        return None;
    }
    let origin = gpui::point(px(w.x.unwrap_or(100.0) as f32), px(w.y.unwrap_or(100.0) as f32));
    let b = Bounds::new(origin, gpui::size(px(w.width as f32), px(w.height as f32)));
    Some(if w.maximized { gpui::WindowBounds::Maximized(b) } else { gpui::WindowBounds::Windowed(b) })
}

/// gpui's keystroke as the shortcut matcher's DOM-style key event.
pub fn key_event(ks: &gpui::Keystroke) -> Option<KeyEvent> {
    let k = ks.key.as_str();
    let code = match k {
        "enter" => "Enter".to_string(),
        "tab" => "Tab".to_string(),
        "left" => "ArrowLeft".to_string(),
        "right" => "ArrowRight".to_string(),
        "up" => "ArrowUp".to_string(),
        "down" => "ArrowDown".to_string(),
        "=" | "+" => "Equal".to_string(),
        "-" | "_" => "Minus".to_string(),
        "/" | "?" => "Slash".to_string(),
        k if k.len() == 1 && k.as_bytes()[0].is_ascii_alphabetic() => format!("Key{}", k.to_ascii_uppercase()),
        k if k.len() == 1 && k.as_bytes()[0].is_ascii_digit() => format!("Digit{k}"),
        _ => return None,
    };
    let m = &ks.modifiers;
    Some(KeyEvent { key: ks.key_char.clone().unwrap_or_default(), code, ctrl: m.control, shift: m.shift, alt: m.alt, meta: m.platform })
}

/// Give a pane's terminal the keyboard.
pub fn focus_view(p: &Entity<PaneView>, window: &mut Window, cx: &mut App) {
    let h = p.read(cx).focus_handle(cx);
    window.focus(&h, cx);
}

fn node_at_mut<'a>(node: &'a mut LayoutNode, path: &[usize]) -> Option<&'a mut LayoutNode> {
    let mut cur = node;
    for &i in path {
        match cur {
            LayoutNode::Split(s) => cur = s.children.get_mut(i)?,
            LayoutNode::Pane(_) => return None,
        }
    }
    Some(cur)
}

impl Focusable for Workspace {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for Workspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // The focus outline follows the focused pane.
        for (id, p) in &self.panes {
            let want = self.focused_pane.as_deref() == Some(id.as_str());
            if p.read(cx).focused != want {
                p.update(cx, |p, cx| {
                    p.focused = want;
                    cx.notify();
                });
            }
        }
        self.sync_strips(cx);
        let tabbar = self.render_tabbar(window, cx);
        let content = match self.store.active_tab().cloned() {
            Some(tab) => match self.maximized.get(&tab.id).and_then(|p| self.panes.get(p)) {
                Some(p) => div().size_full().child(p.clone()).into_any_element(),
                None => self.render_node(&tab.id, &tab.layout, Vec::new(), cx),
            },
            None => crate::welcome::welcome_empty_state(self, cx),
        };
        // An orchestra's link lines, drawn over the tab's panes.
        let links = crate::crew_strip::crew_links_overlay(self, None, cx);
        let mut main = div().relative().flex_1().min_w_0().h_full().child(content);
        if let Some(l) = links {
            main = main.child(l);
        }
        // The docked panels: real columns beside the panes, never covering them.
        let mut row = div().flex_1().min_h_0().flex().flex_row().child(main);
        if self.store.state.git_panel_open {
            let panel = crate::git_tree::git_panel_view(self, cx);
            row = row.child(div().flex_none().h_full().w(crate::git_tree::PANEL_W).border_l_1().border_color(theme::border()).child(panel));
        }
        if self.store.state.orch_panel_open {
            let panel = crate::orch_panel::orch_panel_view(self, cx);
            row = row.child(div().flex_none().h_full().w(px(crate::orch_panel::ORCH_PANEL_W)).border_l_1().border_color(theme::border()).child(panel));
        }
        let mut root = div()
            .id("workspace")
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .bg(theme::bg())
            .font_family(theme::FONT_UI)
            .text_size(theme::FS_MD)
            .text_color(theme::fg())
            .track_focus(&self.focus)
            .capture_key_down(cx.listener(Self::on_key_capture))
            .on_mouse_move(cx.listener(Self::on_drag_move))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_drag_end))
            .child(tabbar)
            .child(row);
        if let Some(o) = self.overlay.clone() {
            root = root.child(div().absolute().inset_0().child(o));
        }
        if !self.toasts.is_empty() {
            let me = cx.entity().downgrade();
            root = root.child(toast::render_stack(&self.toasts, move |id, _, cx| {
                let _ = me.update(cx, |w, cx| w.dismiss_toast(id, cx));
            }));
        }
        root
    }
}

impl Workspace {
    /// Every orchestra lead has its worker strip; nothing else has one.
    fn sync_strips(&mut self, cx: &mut Context<Self>) {
        let leads: Vec<String> = self.panes.keys().filter(|id| self.is_crew_lead(id)).cloned().collect();
        let gone: Vec<String> = self.strips.keys().filter(|id| !leads.contains(id)).cloned().collect();
        for id in gone {
            self.strips.remove(&id);
            if let Some(p) = self.panes.get(&id) {
                p.update(cx, |p, cx| {
                    p.strip = None;
                    cx.notify();
                });
            }
        }
        let me = cx.entity().downgrade();
        for id in leads {
            if self.strips.contains_key(&id) {
                continue;
            }
            let strip = cx.new(|cx| crate::crew_strip::CrewStrip::new(id.clone(), me.clone(), cx));
            if let Some(p) = self.panes.get(&id) {
                let view: gpui::AnyView = strip.clone().into();
                p.update(cx, |p, cx| {
                    p.strip = Some(view);
                    cx.notify();
                });
            }
            self.strips.insert(id, strip);
        }
    }

    /// Show a view over the workspace (palette, dialog, panel). It closes by
    /// emitting gpui's DismissEvent; focus then returns to the pane.
    pub fn open_overlay<V>(&mut self, view: Entity<V>, window: &mut Window, cx: &mut Context<Self>)
    where
        V: Render + Focusable + gpui::EventEmitter<gpui::DismissEvent>,
    {
        let sub = cx.subscribe_in(&view, window, |w, _, _: &gpui::DismissEvent, window, cx| w.close_overlay(window, cx));
        let h = view.read(cx).focus_handle(cx);
        self.overlay = Some(view.into());
        self.overlay_sub = Some(sub);
        window.focus(&h, cx);
        cx.notify();
    }

    pub fn close_overlay(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.overlay = None;
        self.overlay_sub = None;
        self.refocus(window, cx);
        cx.notify();
    }

    pub fn toast(&mut self, tone: Tone, title: impl Into<SharedString>, detail: Option<String>, cx: &mut Context<Self>) -> u64 {
        self.toast_with(tone, title, detail, None, cx)
    }

    pub fn toast_with(
        &mut self,
        tone: Tone,
        title: impl Into<SharedString>,
        detail: Option<String>,
        action: Option<(SharedString, toast::ToastAction)>,
        cx: &mut Context<Self>,
    ) -> u64 {
        self.next_toast += 1;
        let id = self.next_toast;
        let life = toast::lifetime(tone, None);
        self.toasts.push(Toast { id, tone, title: title.into(), detail: detail.map(Into::into), action, expires_at: life.map(|l| now_ms() + l) });
        if let Some(l) = life {
            let task = cx.spawn(async move |this, cx| {
                cx.background_executor().timer(Duration::from_millis(l)).await;
                let _ = this.update(cx, |w, cx| w.dismiss_toast(id, cx));
            });
            task.detach();
        }
        cx.notify();
        id
    }

    pub fn dismiss_toast(&mut self, id: u64, cx: &mut Context<Self>) {
        self.toasts.retain(|t| t.id != id);
        cx.notify();
    }

    pub fn panes(&self) -> &HashMap<String, Entity<PaneView>> {
        &self.panes
    }

    pub fn focused_pane(&self) -> Option<&str> {
        self.focused_pane.as_deref()
    }

    pub fn ptys(&self) -> &Arc<PtyManager> {
        &self.ptys
    }

    pub fn bridge(&self) -> &Arc<Bridge> {
        &self.bridge
    }

    pub fn pane_status(&self, id: &str) -> Option<PaneStatus> {
        self.store.pane_status.get(id).map(|s| s.status)
    }

    pub fn is_crew_member(&self, pane_id: &str) -> bool {
        self.store
            .tab_of_pane(pane_id)
            .and_then(|t| split_tree::pane_nodes(&t.layout).into_iter().find(|n| n.id == pane_id).map(|n| n.crew.is_some()))
            .unwrap_or(false)
    }

    pub fn set_default_cwd(&mut self, cwd: String) {
        self.default_cwd = cwd;
    }
}
