//! The app's one icon set, v1.0.3's (ui/icons.ts): a 16px grid, 1.5px strokes,
//! round caps, `currentColor`, so an icon takes the colour of the text
//! around it. Served to gpui as `icons/<name>.svg` from memory.

use std::borrow::Cow;

use gpui::{AssetSource, InteractiveElement, SharedString, Styled, Svg, px, svg};

/// Every icon, by name, as its SVG body.
pub const ICONS: &[(&str, &str)] = &[
    ("close", r#"<path d="M4 4l8 8M12 4l-8 8"/>"#),
    ("more", r#"<circle cx="8" cy="3.5" r=".9" fill="currentColor" stroke="none"/><circle cx="8" cy="8" r=".9" fill="currentColor" stroke="none"/><circle cx="8" cy="12.5" r=".9" fill="currentColor" stroke="none"/>"#),
    ("plus", r#"<path d="M8 3v10M3 8h10"/>"#),
    ("chevronDown", r#"<path d="M4 6l4 4 4-4"/>"#),
    ("chevronRight", r#"<path d="M6 4l4 4-4 4"/>"#),
    ("search", r#"<circle cx="7" cy="7" r="4.25"/><path d="M10.25 10.25L13.5 13.5"/>"#),
    ("command", r#"<path d="M6 6V4.5A1.5 1.5 0 1 0 4.5 6H6zm0 0h4M6 6v4m4-4V4.5A1.5 1.5 0 1 1 11.5 6H10zm0 0v4m0 0h1.5a1.5 1.5 0 1 1-1.5 1.5V10zm0 0H6m0 0v1.5A1.5 1.5 0 1 1 4.5 10H6z"/>"#),
    ("keyboard", r#"<rect x="1.75" y="4" width="12.5" height="8" rx="1.5"/><path d="M4.5 6.75h.01M7 6.75h.01M9.5 6.75h.01M12 6.75h.01M5 9.5h6"/>"#),
    ("layout", r#"<rect x="2.25" y="2.25" width="11.5" height="11.5" rx="1.5"/><path d="M8 2.25v11.5M2.25 8h11.5"/>"#),
    ("fanOut", r#"<circle cx="3" cy="8" r="1.25"/><path d="M4.25 8H7m0 0c2 0 2-4.5 4.5-4.5M7 8h4.5M7 8c2 0 2 4.5 4.5 4.5"/><circle cx="12.75" cy="3.5" r="1.25"/><circle cx="12.75" cy="8" r="1.25"/><circle cx="12.75" cy="12.5" r="1.25"/>"#),
    ("squad", r#"<circle cx="6" cy="5.5" r="2.25"/><path d="M1.75 13c.4-2.3 2.1-3.75 4.25-3.75S9.85 10.7 10.25 13"/><circle cx="11.5" cy="6.25" r="1.75"/><path d="M11.75 9.4c1.6.2 2.6 1.4 2.75 3.1"/>"#),
    ("orchestra", r#"<circle cx="8" cy="3.5" r="1.75"/><circle cx="3.25" cy="12.25" r="1.5"/><circle cx="8" cy="12.25" r="1.5"/><circle cx="12.75" cy="12.25" r="1.5"/><path d="M8 5.25v5.5M7 4.9L3.9 10.8M9 4.9l3.1 5.9"/>"#),
    ("worktrees", r#"<circle cx="4.5" cy="3.5" r="1.5"/><circle cx="4.5" cy="12.5" r="1.5"/><circle cx="11.5" cy="5.5" r="1.5"/><path d="M4.5 5v6M11.5 7c0 2.5-2 3-5.5 4.25"/>"#),
    ("mission", r#"<rect x="2" y="2" width="5" height="5" rx="1"/><rect x="9" y="2" width="5" height="5" rx="1"/><rect x="2" y="9" width="5" height="5" rx="1"/><rect x="9" y="9" width="5" height="5" rx="1"/>"#),
    ("projects", r#"<path d="M2 4.5A1.5 1.5 0 0 1 3.5 3h2.6l1.4 1.5h5A1.5 1.5 0 0 1 14 6v5.5a1.5 1.5 0 0 1-1.5 1.5h-9A1.5 1.5 0 0 1 2 11.5z"/>"#),
    ("folder", r#"<path d="M2 4.5A1.5 1.5 0 0 1 3.5 3h2.6l1.4 1.5h5A1.5 1.5 0 0 1 14 6v5.5a1.5 1.5 0 0 1-1.5 1.5h-9A1.5 1.5 0 0 1 2 11.5z"/>"#),
    ("accounts", r#"<circle cx="8" cy="5.5" r="2.75"/><path d="M2.75 13.5c.5-2.6 2.6-4.25 5.25-4.25s4.75 1.65 5.25 4.25"/>"#),
    ("key", r#"<circle cx="5.25" cy="10.75" r="2.75"/><path d="M7.2 8.8L13 3m-2 2l1.75 1.75M9.5 6.5l1.25 1.25"/>"#),
    ("terminal", r#"<rect x="1.75" y="2.75" width="12.5" height="10.5" rx="1.5"/><path d="M4.5 6.25L6.75 8 4.5 9.75M8.5 10h3"/>"#),
    ("check", r#"<path d="M3.5 8.5l3 3 6-7"/>"#),
    ("info", r#"<circle cx="8" cy="8" r="6"/><path d="M8 7.25V11M8 5h.01"/>"#),
    ("warning", r#"<path d="M7.13 2.5a1 1 0 0 1 1.74 0l5.5 9.75a1 1 0 0 1-.87 1.5H2.5a1 1 0 0 1-.87-1.5z"/><path d="M8 6.5v3M8 11.5h.01"/>"#),
    ("error", r#"<circle cx="8" cy="8" r="6"/><path d="M6 6l4 4M10 6l-4 4"/>"#),
    ("repeat", r#"<path d="M3 7V6a2 2 0 0 1 2-2h7.5m-2-2l2 2-2 2M13 9v1a2 2 0 0 1-2 2H3.5m2 2l-2-2 2-2"/>"#),
    ("splitRight", r#"<rect x="2.25" y="2.25" width="11.5" height="11.5" rx="1.5"/><path d="M8 2.25v11.5"/>"#),
    ("splitDown", r#"<rect x="2.25" y="2.25" width="11.5" height="11.5" rx="1.5"/><path d="M2.25 8h11.5"/>"#),
    ("maximize", r#"<path d="M9.5 2.5h4v4M6.5 13.5h-4v-4M13.5 2.5L9 7M2.5 13.5L7 9"/>"#),
    ("rename", r#"<path d="M10.5 2.75l2.75 2.75L6 12.75 2.75 13.25 3.25 10z"/>"#),
    ("external", r#"<path d="M9 2.5h4.5V7M13.5 2.5L7.5 8.5M11.5 9.5v3a1 1 0 0 1-1 1h-7a1 1 0 0 1-1-1v-7a1 1 0 0 1 1-1h3"/>"#),
    ("usage", r#"<path d="M3 13V9M6.5 13V5M10 13V7.5M13.5 13V3"/>"#),
    ("settings", r#"<circle cx="8" cy="8" r="2"/><path d="M6.9 1.75h2.2l.35 1.7 1.25.7 1.65-.55 1.1 1.9-1.3 1.15v1.4l1.3 1.15-1.1 1.9-1.65-.55-1.25.7-.35 1.7H6.9l-.35-1.7-1.25-.7-1.65.55-1.1-1.9 1.3-1.15v-1.4L2.55 5.5l1.1-1.9 1.65.55 1.25-.7z"/>"#),
    ("sparkle", r#"<path d="M8 2v3M8 11v3M2 8h3M11 8h3M4 4l2 2M10 10l2 2M12 4l-2 2M6 10l-2 2"/>"#),
    ("chat", r#"<path d="M2.75 4.25a1.5 1.5 0 0 1 1.5-1.5h7.5a1.5 1.5 0 0 1 1.5 1.5v5a1.5 1.5 0 0 1-1.5 1.5H7l-3 2.5v-2.5h0a1.5 1.5 0 0 1-1.25-1.5z"/>"#),
    ("send", r#"<path d="M8 13V3M4 7l4-4 4 4"/>"#),
    ("stop", r#"<rect x="4" y="4" width="8" height="8" rx="1.25"/>"#),
    ("file", r#"<path d="M4 2.25h5l3 3v8.5H4z"/><path d="M9 2.25v3h3"/>"#),
    ("globe", r#"<circle cx="8" cy="8" r="5.75"/><path d="M2.25 8h11.5M8 2.25c1.75 1.75 1.75 9.75 0 11.5M8 2.25c-1.75 1.75-1.75 9.75 0 11.5"/>"#),
    ("task", r#"<rect x="2.75" y="2.75" width="10.5" height="10.5" rx="1.5"/><path d="M5.5 8l1.75 1.75L10.5 6.5"/>"#),
    ("copy", r#"<rect x="5.25" y="5.25" width="8" height="8" rx="1.25"/><path d="M10.75 5.25v-1.5a1 1 0 0 0-1-1h-6a1 1 0 0 0-1 1v6a1 1 0 0 0 1 1h1.5"/>"#),
];

/// The full SVG document for an icon, as v1.0.3 wrapped it.
pub fn svg_doc(name: &str) -> Option<String> {
    let body = ICONS.iter().find(|(n, _)| *n == name)?.1;
    Some(format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="black" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round">{}</svg>"#,
        body.replace("currentColor", "black")
    ))
}

/// The window controls, drawn on their own 10px grid as v1.0.3's were.
pub const WINDOW_CONTROLS: &[(&str, &str)] = &[
    ("win-min", r#"<rect y="4.5" width="10" height="1" fill="black"/>"#),
    ("win-max", r#"<rect x="0.5" y="0.5" width="9" height="9" fill="none" stroke="black"/>"#),
    ("win-restore", r#"<rect x="0.5" y="2.5" width="7" height="7" fill="none" stroke="black"/><path d="M2.5 2.5V0.5h7v7h-2" fill="none" stroke="black"/>"#),
    ("win-close", r#"<path d="M0 0 L10 10 M10 0 L0 10" stroke="black" stroke-width="1.2"/>"#),
];

fn window_control_doc(name: &str) -> Option<String> {
    let body = WINDOW_CONTROLS.iter().find(|(n, _)| *n == name)?.1;
    Some(format!(r#"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10" viewBox="0 0 10 10">{body}</svg>"#))
}

/// The icon a toolbar button shows, by the button's id.
pub fn tool_icon(id: &str) -> &'static str {
    match id {
        "layout-btn" => "layout",
        "fanout-btn" => "fanOut",
        "squad-btn" => "squad",
        "orch-btn" => "orchestra",
        "git-btn" => "worktrees",
        "mission-btn" => "mission",
        "projects-btn" => "projects",
        "accounts-btn" => "accounts",
        "usage-btn" => "usage",
        "settings-btn" => "settings",
        _ => "more",
    }
}

/// The app's assets: the icons, and nothing else yet.
pub struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> gpui::Result<Option<Cow<'static, [u8]>>> {
        let Some(name) = path.strip_prefix("icons/").and_then(|p| p.strip_suffix(".svg")) else { return Ok(None) };
        Ok(svg_doc(name).or_else(|| window_control_doc(name)).map(|s| Cow::Owned(s.into_bytes())))
    }

    fn list(&self, path: &str) -> gpui::Result<Vec<SharedString>> {
        if path.trim_end_matches('/') == "icons" {
            return Ok(ICONS.iter().map(|(n, _)| SharedString::from(format!("icons/{n}.svg"))).collect());
        }
        Ok(Vec::new())
    }
}

/// An icon element, `size` px square, in the muted text colour. gpui's svg
/// does not inherit colour from its parent, so a hover tint goes through a
/// group: see [`icon_in`].
pub fn icon(name: &'static str, size: f32) -> Svg {
    icon_c(name, size, crate::theme::fg_muted())
}

pub fn icon_c(name: &'static str, size: f32, color: gpui::Hsla) -> Svg {
    svg().path(format!("icons/{name}.svg")).size(px(size)).flex_none().text_color(color)
}

/// An icon inside an element named `group`: muted, `hover` while the group
/// is hovered.
pub fn icon_in(name: &'static str, size: f32, color: gpui::Hsla, group: &'static str, hover: gpui::Hsla) -> Svg {
    icon_c(name, size, color).group_hover(group, move |s| s.text_color(hover))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_icon_parses_as_svg() {
        for (name, _) in ICONS {
            let doc = svg_doc(name).unwrap();
            assert!(doc.starts_with("<svg") && doc.ends_with("</svg>"), "{name}");
            assert!(!doc.contains("currentColor"), "{name}");
        }
        assert!(svg_doc("nope").is_none());
        assert!(ICONS.len() >= 30);
    }
}
