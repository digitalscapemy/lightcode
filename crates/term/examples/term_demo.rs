//! One window, one terminal, driven by core's real PtyManager: the stage-3
//! check that crates/term carries a pane on its own.
//!
//! `cargo run -p lightcode-term --example term_demo`

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use core_lc::pty::{NoSessions, PtyEvents, PtyManager, SpawnOptions};
use core_lc::shell::ShellIntegration;
use core_lc::types::StatusUpdate;
use gpui::prelude::*;
use gpui::{App, Bounds, Context, Entity, Focusable, Window, WindowBounds, WindowOptions, px, size};
use gpui_platform::application;
use term::{TermSession, TermViewEvent, TerminalView, wake_channel};

#[derive(Default)]
struct Events {
    sessions: Mutex<HashMap<String, Arc<TermSession>>>,
}

impl PtyEvents for Events {
    fn data(&self, pane_id: &str, bytes: &[u8]) {
        let s = self.sessions.lock().unwrap().get(pane_id).cloned();
        if let Some(s) = s {
            s.feed(bytes);
        }
    }
    fn exit(&self, pane_id: &str, code: u32) {
        eprintln!("{pane_id} exited with {code}");
    }
    fn cwd(&self, _: &str, cwd: &str) {
        eprintln!("cwd {cwd}");
    }
    fn status(&self, _: StatusUpdate) {}
}

fn main() {
    let data_dir = std::env::temp_dir().join("lightcode-term-demo");
    let _ = std::fs::create_dir_all(&data_dir);
    let events = Arc::new(Events::default());
    let shell = ShellIntegration { data_dir, hook_settings: None, hook_spool: None, lc_bin_dir: None };
    let ptys = PtyManager::new(shell, events.clone(), Arc::new(NoSessions));

    application().run(move |cx: &mut App| {
        let bounds = Bounds::centered(None, size(px(1000.), px(640.)), cx);
        let ptys = ptys.clone();
        let events = events.clone();
        cx.open_window(WindowOptions { window_bounds: Some(WindowBounds::Windowed(bounds)), ..Default::default() }, move |window, cx| {
            let pane = "p1".to_string();
            let mgr: Arc<OnceLock<Arc<PtyManager>>> = Arc::new(OnceLock::new());
            let (wake, wakes) = wake_channel();
            let sink_mgr = mgr.clone();
            let sink_pane = pane.clone();
            let session = TermSession::new(
                100,
                30,
                Arc::new(move |b: &[u8]| {
                    if let Some(m) = sink_mgr.get() {
                        m.write(&sink_pane, b);
                    }
                }),
                wake,
            );
            events.sessions.lock().unwrap().insert(pane.clone(), session.clone());
            let _ = mgr.set(ptys.clone());
            ptys.spawn(SpawnOptions { pane_id: pane.clone(), cols: 100, rows: 30, ..Default::default() }).expect("spawn");
            cx.new(|cx| Root::new(session, wakes, ptys.clone(), pane, window, cx))
        })
        .detach_and_log_err(cx);
        cx.activate(true);
    });
}

struct Root {
    term: Entity<TerminalView>,
}

impl Root {
    fn new(
        session: Arc<TermSession>,
        wakes: futures::channel::mpsc::UnboundedReceiver<()>,
        ptys: Arc<PtyManager>,
        pane: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let term = cx.new(|cx| {
            let mut v = TerminalView::new(session, wakes, window, cx);
            v.on_resize(Arc::new(move |c, r| ptys.resize(&pane, c, r)));
            v
        });
        cx.subscribe_in(&term, window, |_, view, e: &TermViewEvent, window, cx| match e {
            TermViewEvent::PasteRequested => view.update(cx, |v, cx| v.paste_text_from_clipboard(window, cx)),
            TermViewEvent::Title(t) => window.set_window_title(t),
            TermViewEvent::OpenLink(u) => cx.open_url(u),
            _ => {}
        })
        .detach();
        let fh = term.read(cx).focus_handle(cx);
        window.focus(&fh, cx);
        Root { term }
    }
}

impl Render for Root {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        self.term.clone()
    }
}
