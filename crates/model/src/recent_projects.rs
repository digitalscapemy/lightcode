//! Folders tabs were recently opened in, newest first, for the welcome page.
//! Ported from `recentProjects.ts`.
//!
//! A convenience: losing it costs nothing, so reading tolerates a missing or
//! damaged stored value. The renderer kept it in localStorage; here it is a
//! plain list the UI persists (under [`STORAGE_KEY`] if it keeps a key/value
//! store), and these functions hold the logic.

/// The key the renderer stored the list under.
pub const STORAGE_KEY: &str = "lightcode.recentProjects";
/// How many folders are remembered.
pub const MAX_RECENT: usize = 6;

/// The list from its stored JSON. Anything that is not a JSON array gives an
/// empty list; entries that are not non-empty strings are dropped.
pub fn parse_recent_projects(raw: Option<&str>) -> Vec<String> {
    let Some(raw) = raw.filter(|r| !r.is_empty()) else {
        return Vec::new();
    };
    match serde_json::from_str::<serde_json::Value>(raw) {
        Ok(serde_json::Value::Array(items)) => items
            .into_iter()
            .filter_map(|x| match x {
                serde_json::Value::String(s) if !s.is_empty() => Some(s),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    }
}

/// The list as JSON, for the UI to store.
pub fn serialize_recent_projects(list: &[String]) -> String {
    serde_json::to_string(list).unwrap_or_else(|_| "[]".to_string())
}

/// Two spellings of one folder compare equal: trailing separators dropped,
/// case ignored.
fn same_folder_key(p: &str) -> String {
    p.trim_end_matches(['\\', '/']).to_lowercase()
}

/// The list with `path` moved (or added) to the front, other spellings of the
/// same folder removed, capped at [`MAX_RECENT`]. An empty path changes
/// nothing.
pub fn note_recent_project(list: &[String], path: &str) -> Vec<String> {
    if path.is_empty() {
        return list.to_vec();
    }
    let key = same_folder_key(path);
    std::iter::once(path.to_string())
        .chain(list.iter().filter(|p| same_folder_key(p) != key).cloned())
        .take(MAX_RECENT)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn tolerates_missing_or_damaged_storage() {
        assert!(parse_recent_projects(None).is_empty());
        assert!(parse_recent_projects(Some("")).is_empty());
        assert!(parse_recent_projects(Some("{not json")).is_empty());
        assert!(parse_recent_projects(Some("{\"a\":1}")).is_empty());
        assert_eq!(parse_recent_projects(Some("[\"/a\", 3, \"\", null, \"/b\"]")), v(&["/a", "/b"]));
    }

    #[test]
    fn round_trips_through_json() {
        let list = v(&["C:\\a", "/b"]);
        assert_eq!(parse_recent_projects(Some(&serialize_recent_projects(&list))), list);
    }

    #[test]
    fn puts_the_newest_first_and_drops_other_spellings_of_it() {
        let list = v(&["/a", "C:\\Work\\Repo\\", "/b"]);
        assert_eq!(note_recent_project(&list, "c:\\work\\repo"), v(&["c:\\work\\repo", "/a", "/b"]));
        assert_eq!(note_recent_project(&list, "/b/"), v(&["/b/", "/a", "C:\\Work\\Repo\\"]));
    }

    #[test]
    fn keeps_at_most_six() {
        let list = v(&["/1", "/2", "/3", "/4", "/5", "/6"]);
        assert_eq!(note_recent_project(&list, "/7"), v(&["/7", "/1", "/2", "/3", "/4", "/5"]));
    }

    #[test]
    fn ignores_an_empty_path() {
        let list = v(&["/a"]);
        assert_eq!(note_recent_project(&list, ""), list);
    }
}
