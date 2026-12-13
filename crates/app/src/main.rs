//! Light Code, native: one window of tabs and split terminals, with the
//! agent features on top. Wires core (ptys, hooks, usage) to the views.

mod lc_install;
mod migrate;

use std::sync::Arc;

use core_lc::agent_hooks::{self, HookWatcher};
use core_lc::pty::PtyManager;
use core_lc::shell::ShellIntegration;
use core_lc::usage::UsageWatcher;
use gpui::prelude::*;
use gpui::{App, Bounds, Point, TitlebarOptions, WindowBounds, WindowOptions, px, size};
use gpui_platform::application;
use ui::bridge::Bridge;
use ui::workspace::Workspace;

fn main() {
    let data_dir = migrate::data_dir();
    let _ = std::fs::create_dir_all(&data_dir);
    if std::env::var_os("LIGHTCODE_DATA_DIR").is_none()
        && let Some(old) = migrate::electron_dir()
    {
        migrate::migrate_from(&old, &data_dir);
    }

    // Agent hooks, before the first pane spawns: the shell integration
    // carries the `claude` wrapper only once the reporter is installed.
    // Failure is not fatal: the status dot falls back to transcripts alone.
    agent_hooks::sweep_dead_hook_dirs(&agent_hooks::hook_root(&data_dir));
    let hooks = agent_hooks::hook_paths(&data_dir, std::process::id());
    let status_line = core_lc::plan_limits::install_status_line(&data_dir, &hooks.dir);
    let hooks_ok = agent_hooks::install_hook_assets(&hooks, status_line).is_some();

    let (bridge, ui_rx) = Bridge::new();
    let home = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")).map(std::path::PathBuf::from).unwrap_or_default();
    let usage = UsageWatcher::start(home.join(".claude"), bridge.clone());
    let shell = ShellIntegration {
        data_dir: data_dir.clone(),
        hook_settings: hooks_ok.then(|| hooks.settings.clone()),
        hook_spool: hooks_ok.then(|| hooks.spool.clone()),
        lc_bin_dir: lc_install::install(&data_dir),
    };
    let ptys = PtyManager::new(shell, bridge.clone(), usage.clone());
    let hook_usage = usage.clone();
    let _watcher = hooks_ok.then(|| HookWatcher::start(hooks.spool.clone(), move |ev| hook_usage.apply_hook(&ev)));

    application().run(move |cx: &mut App| {
        ui::text_input::bind_keys(cx);
        let bounds = Bounds::centered(None, size(px(1280.), px(800.)), cx);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: Some(TitlebarOptions {
                title: Some("Light Code".into()),
                appears_transparent: true,
                traffic_light_position: Some(Point { x: px(12.), y: px(12.) }),
            }),
            window_min_size: Some(size(px(480.), px(320.))),
            ..Default::default()
        };
        let (ptys, bridge, data_dir) = (ptys.clone(), bridge.clone(), data_dir.clone());
        let ui_rx = std::sync::Mutex::new(Some(ui_rx));
        cx.open_window(options, move |window, cx| {
            let rx = ui_rx.lock().unwrap().take().expect("one window");
            let ws = cx.new(|cx| Workspace::new(ptys.clone(), bridge.clone(), rx, &data_dir, window, cx));
            let wsq = ws.clone();
            window.on_window_should_close(cx, move |_, cx| {
                wsq.update(cx, |w, _| w.flush());
                true
            });
            ws
        })
        .detach_and_log_err(cx);
        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();
        cx.activate(true);
    });
    let _ = Arc::strong_count(&usage);
}
