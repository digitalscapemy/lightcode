// A window app, not a console one: without this Windows opens a terminal next
// to Light Code and closing it closes the app. Debug builds keep the console
// for their logs. Every helper it starts goes through core::proc::hidden.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
//! Light Code, native: one window of tabs and split terminals, with the
//! agent features on top. Wires core (ptys, hooks, usage) to the views.

mod lc_install;
mod migrate;
mod update;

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

/// Look for a newer release once the app is idle, then every few hours, and
/// say so with a toast whose button opens this machine's installer.
fn schedule_update_check(ws: gpui::WeakEntity<Workspace>, window: &mut gpui::Window, cx: &mut App) {
    // A dev build has nothing to update from.
    if cfg!(debug_assertions) {
        return;
    }
    window
        .spawn(cx, async move |cx| {
            let mut wait = update::FIRST_CHECK;
            let mut announced: Option<String> = None;
            loop {
                cx.background_executor().timer(wait).await;
                wait = update::EVERY;
                let Some(rel) = cx.background_executor().spawn(async { update::fetch_latest() }).await else { continue };
                if !update::is_newer(&rel.tag_name, env!("CARGO_PKG_VERSION")) || announced.as_deref() == Some(rel.tag_name.as_str()) {
                    continue;
                }
                announced = Some(rel.tag_name.clone());
                let url = update::installer_for(&rel)
                    .map(|a| a.browser_download_url.clone())
                    .or(rel.html_url.clone())
                    .unwrap_or_else(|| update::RELEASES_PAGE.to_string());
                let notes = update::notes(&rel);
                let detail = (!notes.is_empty()).then(|| notes.iter().take(4).map(|n| format!("\u{2022} {n}")).collect::<Vec<_>>().join("\n"));
                let title = format!("Update available: {}", rel.tag_name);
                let open: ui::toast::ToastAction = std::rc::Rc::new(move |_, cx: &mut App| cx.open_url(&url));
                if ws.update(cx, |w, cx| w.toast_with(ui::toast::Tone::Info, title, detail, Some(("Download".into(), open)), cx)).is_err() {
                    break;
                }
            }
        })
        .detach();
}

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
    // The agent CLI: one socket per running app, answered on the UI thread.
    let (lc_handler, lc_rx) = ui::lc_handlers::lc_bridge();
    let lc_server = core_lc::lc_server::LcServer::new(data_dir.clone(), lc_handler);
    ptys.set_lc_socket(Some(lc_server.path().to_string_lossy().into_owned()));
    ptys.set_lc_tokens(lc_server.clone());
    if core_lc::lc_server::load_lc_enabled(&data_dir) {
        let _ = lc_server.set_enabled(true);
    }
    let lc_rx = std::sync::Mutex::new(Some(lc_rx));
    let _watcher = hooks_ok.then(|| HookWatcher::start(hooks.spool.clone(), move |ev| hook_usage.apply_hook(&ev)));

    let usage_keep = usage.clone();
    application().with_assets(ui::icons::Assets).run(move |cx: &mut App| {
        ui::text_input::bind_keys(cx);
        let usage_t = usage.clone();
        ui::lc_handlers::set_lc_transcripts(cx, Arc::new(move |p: &str| usage_t.transcript_for(p)));
        let (lc_a, lc_b, lc_dir) = (lc_server.clone(), lc_server.clone(), data_dir.clone());
        ui::wiring::install(
            cx,
            Some(ui::settings::SettingsHooks {
                lc_is_enabled: Some(std::rc::Rc::new(move |_| lc_a.is_enabled())),
                // Remember whether it is actually listening, not what was asked:
                // a failed bind must not come back looking like one that worked.
                lc_set_enabled: Some(std::rc::Rc::new(move |on, _| {
                    let _ = lc_b.set_enabled(on);
                    let now = lc_b.is_enabled();
                    core_lc::lc_server::save_lc_enabled(&lc_dir, now);
                    now
                })),
                open_usage: None,
                open_whats_new: None,
                check_updates: Some(std::rc::Rc::new(|cx: &mut App| {
                    cx.background_executor().spawn(async {
                        if cfg!(debug_assertions) {
                            return ui::settings::UpdateCheck::Dev;
                        }
                        match update::fetch_latest() {
                            None => ui::settings::UpdateCheck::Failed("Could not reach GitHub.".into()),
                            Some(r) if update::is_newer(&r.tag_name, env!("CARGO_PKG_VERSION")) => {
                                ui::settings::UpdateCheck::Available(r.tag_name.trim_start_matches('v').to_string())
                            }
                            Some(_) => ui::settings::UpdateCheck::Latest,
                        }
                    })
                })),
            }),
        );
        // Where it was last time; centred on first launch.
        let bounds = ui::workspace::saved_window_bounds(&data_dir)
            .unwrap_or_else(|| WindowBounds::Windowed(Bounds::centered(None, size(px(1280.), px(800.)), cx)));
        let options = WindowOptions {
            window_bounds: Some(bounds),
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
        let lc_rx = std::sync::Mutex::new(lc_rx.lock().unwrap().take());
        let lc_stop = lc_server.clone();
        cx.open_window(options, move |window, cx| {
            let rx = ui_rx.lock().unwrap().take().expect("one window");
            let ws = cx.new(|cx| {
                let mut ws = Workspace::new(ptys.clone(), bridge.clone(), rx, &data_dir, window, cx);
                ui::wiring::restore_panels(&mut ws, window, cx);
                if let Some(rx) = lc_rx.lock().unwrap().take() {
                    ui::lc_handlers::start_lc(&mut ws, rx, window, cx);
                }
                ws
            });
            schedule_update_check(ws.downgrade(), window, cx);
            let wsq = ws.clone();
            window.on_window_should_close(cx, move |_, cx| {
                wsq.update(cx, |w, _| w.flush());
                lc_stop.stop();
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
    // The watchers live as long as the app.
    drop(usage_keep);
}
