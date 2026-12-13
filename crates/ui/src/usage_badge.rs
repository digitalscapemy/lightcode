//! The token badge on a pane's header: context used out of the model's window.

use core_lc::usage::UsageUpdate;

pub fn fmt_tokens(n: i64) -> String {
    if n < 1000 {
        n.to_string()
    } else if n < 1_000_000 {
        format!("{}k", (n as f64 / 1000.0).round() as i64)
    } else {
        format!("{:.1}M", n as f64 / 1e6)
    }
}

/// Context window by model, per Anthropic's model catalog (2026-06): all
/// current-generation models are 1M (Fable/Mythos 5, Opus 4.6+, Sonnet 4.6+
/// and Sonnet 5) while Haiku and older generations are 200K.
pub fn context_window_for(model: Option<&str>) -> i64 {
    let Some(m) = model else { return 200_000 };
    let m = m.to_lowercase();
    if m.contains("[1m]") || m.contains("fable") || m.contains("mythos") {
        return 1_000_000;
    }
    if m.contains("haiku") {
        return 200_000;
    }
    // "claude-opus-4-8" -> 4, 8
    let Some(caps) = regex_lite_version(&m) else { return 200_000 };
    let (major, minor) = caps;
    if m.contains("opus") {
        return if major > 4 || (major == 4 && minor >= 6) { 1_000_000 } else { 200_000 };
    }
    if m.contains("sonnet") {
        return if major >= 5 || (major == 4 && minor >= 6) { 1_000_000 } else { 200_000 };
    }
    200_000
}

/// The first `-<digits>(-<digits>)?` in the id, as JS `/-(\d+)(?:-(\d+))?/`.
fn regex_lite_version(m: &str) -> Option<(u32, u32)> {
    let b = m.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'-' && b.get(i + 1).is_some_and(u8::is_ascii_digit) {
            let mut j = i + 1;
            while j < b.len() && b[j].is_ascii_digit() {
                j += 1;
            }
            let major = m[i + 1..j].parse().ok()?;
            let mut minor = 0;
            if b.get(j) == Some(&b'-') && b.get(j + 1).is_some_and(u8::is_ascii_digit) {
                let mut k = j + 1;
                while k < b.len() && b[k].is_ascii_digit() {
                    k += 1;
                }
                minor = m[j + 1..k].parse().unwrap_or(0);
            }
            return Some((major, minor));
        }
        i += 1;
    }
    None
}

pub fn badge(u: &UsageUpdate) -> Option<String> {
    if u.context_tokens <= 0 {
        return None;
    }
    let win = context_window_for(u.model.as_deref());
    let pct = ((u.context_tokens as f64 / win as f64) * 100.0).round() as i64;
    Some(format!("{}/{} \u{00b7} {pct}%", fmt_tokens(u.context_tokens), fmt_tokens(win)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens() {
        assert_eq!(fmt_tokens(999), "999");
        assert_eq!(fmt_tokens(12_400), "12k");
        assert_eq!(fmt_tokens(1_250_000), "1.3M");
    }

    #[test]
    fn windows() {
        assert_eq!(context_window_for(Some("claude-opus-4-8")), 1_000_000);
        assert_eq!(context_window_for(Some("claude-opus-4-1")), 200_000);
        assert_eq!(context_window_for(Some("claude-sonnet-5")), 1_000_000);
        assert_eq!(context_window_for(Some("claude-haiku-4-5")), 200_000);
        assert_eq!(context_window_for(Some("claude-fable-5-2")), 1_000_000);
        assert_eq!(context_window_for(None), 200_000);
    }
}
