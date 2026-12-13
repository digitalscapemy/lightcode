//! Plan limits per Claude account: the 5-hour session and the week, as used
//! percentages with their reset times. Ported from usageView.ts.
//!
//! The same numbers as Claude Code's /usage, saved by Light Code's status line
//! on every refresh (see core_lc::plan_limits), and re-read every few seconds
//! while this is open. The read runs off the UI thread (one small file per
//! account plus the shortcuts file) and stops when the dialog closes.
//!
//! Public entry point: [`open_usage`]`(ws, window, cx)`, for the usage button
//! and the palette's "Usage limits" command.

use std::path::PathBuf;
use std::time::Duration;

use core_lc::plan_limits::{AccountLimits, LimitWindow, plan_limits};
use core_lc::pty::now_ms;
use gpui::{
    App, Context, DismissEvent, EventEmitter, FocusHandle, Focusable, FontWeight, Hsla, KeyDownEvent, SharedString, Task,
    Window, div, prelude::*, px, relative,
};

use crate::components::{ButtonKind, ModalParts, button, modal};
use crate::theme;
use crate::workspace::Workspace;

const POLL: Duration = Duration::from_secs(5);

// ---------- local time, without a date crate ----------

/// A wall-clock moment, broken down.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LocalTime {
    pub year: i64,
    /// 1 to 12.
    pub month: u32,
    pub day: u32,
    /// 0 is Sunday.
    pub weekday: u32,
    pub hour: u32,
    pub minute: u32,
    pub second: u32,
}

/// Days since 1970-01-01 to a civil date (Howard Hinnant's algorithm).
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = yoe + era * 400 + i64::from(m <= 2);
    (y, m, d)
}

/// The moment in UTC.
pub fn utc_time(ms: f64) -> LocalTime {
    let secs = (ms / 1000.0).floor() as i64;
    let days = secs.div_euclid(86_400);
    let sod = secs.rem_euclid(86_400) as u32;
    let (year, month, day) = civil_from_days(days);
    LocalTime { year, month, day, weekday: (days + 4).rem_euclid(7) as u32, hour: sod / 3600, minute: sod / 60 % 60, second: sod % 60 }
}

/// The moment on this computer's clock, daylight saving included; UTC if the
/// system will not say.
pub fn local_time(ms: f64) -> LocalTime {
    os::local(ms).unwrap_or_else(|| utc_time(ms))
}

#[cfg(windows)]
mod os {
    use super::{LocalTime, utc_time};

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct SystemTime {
        year: u16,
        month: u16,
        day_of_week: u16,
        day: u16,
        hour: u16,
        minute: u16,
        second: u16,
        millis: u16,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn SystemTimeToTzSpecificLocalTime(tz: *const core::ffi::c_void, utc: *const SystemTime, local: *mut SystemTime) -> i32;
    }

    pub fn local(ms: f64) -> Option<LocalTime> {
        let u = utc_time(ms);
        let utc = SystemTime {
            year: u16::try_from(u.year).ok()?,
            month: u.month as u16,
            day_of_week: u.weekday as u16,
            day: u.day as u16,
            hour: u.hour as u16,
            minute: u.minute as u16,
            second: u.second as u16,
            millis: 0,
        };
        let mut out = SystemTime::default();
        // SAFETY: both pointers are to live, properly laid out SYSTEMTIMEs;
        // a null zone means the computer's current time zone.
        let ok = unsafe { SystemTimeToTzSpecificLocalTime(core::ptr::null(), &utc, &mut out) };
        (ok != 0).then(|| LocalTime {
            year: i64::from(out.year),
            month: u32::from(out.month),
            day: u32::from(out.day),
            weekday: u32::from(out.day_of_week),
            hour: u32::from(out.hour),
            minute: u32::from(out.minute),
            second: u32::from(out.second),
        })
    }
}

#[cfg(unix)]
mod os {
    use super::LocalTime;
    use core::ffi::{c_char, c_int, c_long};

    #[repr(C)]
    struct Tm {
        sec: c_int,
        min: c_int,
        hour: c_int,
        mday: c_int,
        mon: c_int,
        year: c_int,
        wday: c_int,
        yday: c_int,
        isdst: c_int,
        gmtoff: c_long,
        zone: *const c_char,
    }

    unsafe extern "C" {
        fn localtime_r(t: *const i64, out: *mut Tm) -> *mut Tm;
    }

    pub fn local(ms: f64) -> Option<LocalTime> {
        let t = (ms / 1000.0).floor() as i64;
        let mut tm = Tm { sec: 0, min: 0, hour: 0, mday: 0, mon: 0, year: 0, wday: 0, yday: 0, isdst: 0, gmtoff: 0, zone: core::ptr::null() };
        // SAFETY: `t` and `tm` live for the call; localtime_r is reentrant.
        let r = unsafe { localtime_r(&t, &mut tm) };
        (!r.is_null()).then(|| LocalTime {
            year: i64::from(tm.year) + 1900,
            month: (tm.mon + 1) as u32,
            day: tm.mday as u32,
            weekday: tm.wday as u32,
            hour: tm.hour as u32,
            minute: tm.min as u32,
            second: tm.sec as u32,
        })
    }
}

#[cfg(not(any(windows, unix)))]
mod os {
    pub fn local(_: f64) -> Option<super::LocalTime> {
        None
    }
}

const WEEKDAYS: [&str; 7] = ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"];
const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];

fn hour12(h: u32) -> (u32, &'static str) {
    (if h.is_multiple_of(12) { 12 } else { h % 12 }, if h < 12 { "AM" } else { "PM" })
}

/// "3:00 PM".
fn clock(t: LocalTime) -> String {
    let (h, ap) = hour12(t.hour);
    format!("{h}:{:02} {ap}", t.minute)
}

/// "3:04:05 PM".
fn clock_secs(t: LocalTime) -> String {
    let (h, ap) = hour12(t.hour);
    format!("{h}:{:02}:{:02} {ap}", t.minute, t.second)
}

/// "Resets 3:00 PM" today, "Resets Saturday 10:00 AM" within the week, a date
/// beyond.
pub fn reset_label(resets_ms: f64, now_ms: f64, local: impl Fn(f64) -> LocalTime) -> String {
    let (d, now) = (local(resets_ms), local(now_ms));
    if (d.year, d.month, d.day) == (now.year, now.month, now.day) {
        return format!("Resets {}", clock(d));
    }
    if resets_ms - now_ms < 6.5 * 86_400_000.0 {
        return format!("Resets {} {}", WEEKDAYS[d.weekday as usize % 7], clock(d));
    }
    format!("Resets {} {} {}", MONTHS[(d.month as usize + 11) % 12], d.day, clock(d))
}

/// "updated just now", "updated 4 min ago", ...
pub fn ago(now_ms: f64, ms: f64) -> String {
    let s = ((now_ms - ms) / 1000.0).round().max(0.0);
    if s < 60.0 {
        "updated just now".to_string()
    } else if s < 3600.0 {
        format!("updated {} min ago", (s / 60.0).round())
    } else if s < 86_400.0 {
        format!("updated {} h ago", (s / 3600.0).round())
    } else {
        format!("updated {} d ago", (s / 86_400.0).round())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    Normal,
    Mid,
    High,
}

/// One limit row, ready to draw.
#[derive(Clone, Debug, PartialEq)]
pub struct LimitDisplay {
    pub sub: String,
    pub pct: String,
    /// 0 to 100; None draws an empty, dimmed track.
    pub used: Option<u32>,
    pub level: Level,
}

pub fn limit_display(w: Option<LimitWindow>, now_ms: f64, local: impl Fn(f64) -> LocalTime) -> LimitDisplay {
    match w {
        None => LimitDisplay { sub: "Not reported yet".into(), pct: String::new(), used: None, level: Level::Normal },
        // Seen before its reset; the new window shows after the next reply.
        Some(w) if w.resets_at <= now_ms => {
            LimitDisplay { sub: "Reset since, updates after the next reply".into(), pct: "0% used".into(), used: Some(0), level: Level::Normal }
        }
        Some(w) => {
            let used = w.used_percent.round().clamp(0.0, 100.0) as u32;
            let level = if used >= 90 {
                Level::High
            } else if used >= 75 {
                Level::Mid
            } else {
                Level::Normal
            };
            LimitDisplay { sub: reset_label(w.resets_at, now_ms, local), pct: format!("{used}% used"), used: Some(used), level }
        }
    }
}

// ---------- the view ----------

pub struct UsageView {
    focus: FocusHandle,
    /// None until the first read.
    data: Option<Vec<AccountLimits>>,
    checked_at: Option<f64>,
    _poll: Task<()>,
}

impl EventEmitter<DismissEvent> for UsageView {}

impl Focusable for UsageView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl UsageView {
    fn new(data_dir: PathBuf, home: PathBuf, cx: &mut Context<Self>) -> Self {
        // Re-read every few seconds; the task ends when the view is dropped.
        let poll = cx.spawn(async move |this, cx| {
            loop {
                let (dir, home) = (data_dir.clone(), home.clone());
                let data = cx
                    .background_executor()
                    .spawn(async move {
                        let cfg = core_lc::shortcuts::load_shortcuts(&dir);
                        plan_limits(&dir, &cfg, &home)
                    })
                    .await;
                let alive = this
                    .update(cx, |v, cx| {
                        v.data = Some(data);
                        v.checked_at = Some(now_ms() as f64);
                        cx.notify();
                    })
                    .is_ok();
                if !alive {
                    break;
                }
                cx.background_executor().timer(POLL).await;
            }
        });
        UsageView { focus: cx.focus_handle(), data: None, checked_at: None, _poll: poll }
    }
}

fn bar_color(l: Level) -> Hsla {
    match l {
        Level::Normal => theme::accent(),
        Level::Mid => theme::warning(),
        Level::High => theme::danger(),
    }
}

fn limit_row(title: &'static str, d: LimitDisplay) -> impl IntoElement {
    let track = div()
        .flex_1()
        .min_w_0()
        .h(px(6.))
        .rounded(px(3.))
        .bg(theme::bg_active())
        .overflow_hidden()
        .when(d.used.is_none(), |t| t.opacity(0.5))
        .child(div().h_full().rounded(px(3.)).bg(bar_color(d.level)).w(relative(d.used.unwrap_or(0) as f32 / 100.0)));
    div()
        .flex()
        .items_center()
        .gap(theme::SPACE_4)
        .child(
            div()
                .flex_none()
                .w(px(200.))
                .min_w_0()
                .child(div().text_size(theme::FS_MD).text_color(theme::fg()).child(title))
                .child(div().mt(px(2.)).text_size(theme::FS_SM).text_color(theme::fg_muted()).child(d.sub)),
        )
        .child(track)
        .child(div().flex_none().w(px(84.)).flex().justify_end().whitespace_nowrap().text_size(theme::FS_SM).text_color(theme::fg_muted()).child(d.pct))
}

fn card(a: &AccountLimits, now: f64) -> impl IntoElement {
    let when = a.updated_at.map_or_else(|| "not seen yet".to_string(), |t| ago(now, t));
    let head = div()
        .flex()
        .items_start()
        .justify_between()
        .gap(theme::SPACE_3)
        .child(
            div()
                .flex()
                .flex_col()
                .min_w_0()
                .child(div().font_weight(FontWeight::SEMIBOLD).text_color(theme::fg()).child(a.label.clone()))
                .child(div().truncate().text_size(theme::FS_XS).text_color(theme::fg_subtle()).child(a.config_dir.clone())),
        )
        .child(div().flex_none().text_size(theme::FS_SM).text_color(theme::fg_subtle()).child(when));
    let mut c = div()
        .flex()
        .flex_col()
        .gap(theme::SPACE_3)
        .p(theme::SPACE_4)
        .border_1()
        .border_color(theme::border())
        .rounded(theme::RADIUS_LG)
        .bg(theme::bg())
        .child(head);
    if a.updated_at.is_none() {
        return c.child(
            div()
                .text_size(theme::FS_SM)
                .text_color(theme::fg_muted())
                .child("Start Claude with this account in a Light Code pane. Its limits show here after the first reply."),
        );
    }
    c = c
        .child(limit_row("Current session", limit_display(a.five_hour, now, local_time)))
        .child(limit_row("This week", limit_display(a.seven_day, now, local_time)));
    c
}

impl Render for UsageView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let now = now_ms() as f64;
        let mut list = div().flex().flex_col().gap(theme::SPACE_3);
        match &self.data {
            None => {
                list = list.child(div().p(theme::SPACE_5).flex().justify_center().text_color(theme::fg_muted()).child("Loading\u{2026}"));
            }
            Some(accounts) => {
                for a in accounts {
                    list = list.child(card(a, now));
                }
            }
        }
        let note = div().text_size(theme::FS_SM).text_color(theme::fg_subtle()).child(
            "The same numbers as /usage in Claude Code. They refresh with every reply in a Light Code pane, so an account \
             that has not been used here for a while shows when it was last seen. Add accounts under Accounts.",
        );
        let body = div().flex().flex_col().gap(theme::SPACE_3).child(list).child(note);

        let updated = self.checked_at.map(|t| format!("Live \u{00b7} checked {}", clock_secs(local_time(t)))).unwrap_or_default();
        let footer = div()
            .flex()
            .flex_1()
            .items_center()
            .child(div().text_size(theme::FS_SM).text_color(theme::fg_subtle()).child(updated))
            .child(div().flex_1())
            .child(button("usage-done", "Done", ButtonKind::Primary).on_click(cx.listener(|_, _, _, cx| cx.emit(DismissEvent))));

        let me = cx.entity().downgrade();
        modal(
            "usage",
            ModalParts {
                title: Some(SharedString::from("Usage limits")),
                subtitle: Some(SharedString::from("Your Claude plan limits per account, live from Claude Code.")),
                body: body.into_any_element(),
                footer: Some(footer.into_any_element()),
                width: px(680.),
            },
            move |_, cx| {
                let _ = me.update(cx, |_, cx| cx.emit(DismissEvent));
            },
        )
        .track_focus(&self.focus)
        .on_key_down(cx.listener(|_, ev: &KeyDownEvent, _, cx| {
            if ev.keystroke.key == "escape" {
                cx.stop_propagation();
                cx.emit(DismissEvent);
            }
        }))
    }
}

/// Show the usage limits dialog (the usage button, the palette's "Usage
/// limits"). It polls while open and stops when closed.
pub fn open_usage(ws: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    let data_dir = ws.data_dir.clone();
    let home = PathBuf::from(std::env::var("USERPROFILE").or_else(|_| std::env::var("HOME")).unwrap_or_default());
    let view = cx.new(|cx| UsageView::new(data_dir, home, cx));
    ws.open_overlay(view, window, cx);
}

#[cfg(test)]
mod tests {
    use super::*;

    // 2026-12-14 15:00:00 UTC, a Monday.
    const MON_3PM: f64 = 1_797_260_400_000.0;
    const HOUR: f64 = 3_600_000.0;
    const DAY: f64 = 86_400_000.0;

    #[test]
    fn utc_breakdown() {
        let t = utc_time(MON_3PM);
        assert_eq!((t.year, t.month, t.day, t.weekday, t.hour, t.minute), (2026, 12, 14, 1, 15, 0));
        let epoch = utc_time(0.0);
        assert_eq!((epoch.year, epoch.month, epoch.day, epoch.weekday), (1970, 1, 1, 4));
        let leap = utc_time(951_782_400_000.0); // 2000-02-29
        assert_eq!((leap.year, leap.month, leap.day), (2000, 2, 29));
    }

    #[test]
    fn reset_labels() {
        assert_eq!(reset_label(MON_3PM + 2.0 * HOUR, MON_3PM, utc_time), "Resets 5:00 PM");
        assert_eq!(reset_label(MON_3PM + 5.0 * DAY - 15.0 * HOUR, MON_3PM, utc_time), "Resets Saturday 12:00 AM");
        assert_eq!(reset_label(MON_3PM + 8.0 * DAY, MON_3PM, utc_time), "Resets Dec 22 3:00 PM");
    }

    #[test]
    fn ago_labels() {
        assert_eq!(ago(MON_3PM, MON_3PM - 10_000.0), "updated just now");
        assert_eq!(ago(MON_3PM, MON_3PM - 4.0 * 60_000.0), "updated 4 min ago");
        assert_eq!(ago(MON_3PM, MON_3PM - 3.0 * HOUR), "updated 3 h ago");
        assert_eq!(ago(MON_3PM, MON_3PM - 2.0 * DAY), "updated 2 d ago");
        // A clock a little ahead never says "in the future".
        assert_eq!(ago(MON_3PM, MON_3PM + 5000.0), "updated just now");
    }

    #[test]
    fn limit_rows() {
        let none = limit_display(None, MON_3PM, utc_time);
        assert_eq!((none.sub.as_str(), none.used), ("Not reported yet", None));
        let past = limit_display(Some(LimitWindow { used_percent: 80.0, resets_at: MON_3PM - 1.0 }), MON_3PM, utc_time);
        assert_eq!((past.pct.as_str(), past.used), ("0% used", Some(0)));
        let mid = limit_display(Some(LimitWindow { used_percent: 75.4, resets_at: MON_3PM + HOUR }), MON_3PM, utc_time);
        assert_eq!((mid.pct.as_str(), mid.level), ("75% used", Level::Mid));
        let high = limit_display(Some(LimitWindow { used_percent: 130.0, resets_at: MON_3PM + HOUR }), MON_3PM, utc_time);
        assert_eq!((high.used, high.level), (Some(100), Level::High));
        let low = limit_display(Some(LimitWindow { used_percent: 12.0, resets_at: MON_3PM + HOUR }), MON_3PM, utc_time);
        assert_eq!(low.level, Level::Normal);
    }

    #[test]
    fn clocks() {
        let t = utc_time(MON_3PM + 4.0 * 60_000.0 + 5000.0);
        assert_eq!(clock_secs(t), "3:04:05 PM");
        assert_eq!(clock(utc_time(MON_3PM - 15.0 * HOUR)), "12:00 AM");
        assert_eq!(clock(utc_time(MON_3PM - 3.0 * HOUR)), "12:00 PM");
    }

    #[test]
    fn local_time_is_sane() {
        // Whatever the zone, local time is within a day of UTC.
        let l = local_time(MON_3PM);
        assert!((2026..=2026).contains(&l.year) && l.month == 12 && (13..=15).contains(&l.day));
    }
}
