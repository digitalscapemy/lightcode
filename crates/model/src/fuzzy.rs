//! Fuzzy matching for the command palette. Ported from `fuzzy.ts`.
//!
//! Positions are counted in characters, not bytes, so a title with non-ASCII
//! letters scores the way it did in the renderer.

/// The separators after which a match counts as starting a word.
fn is_word_break(c: char) -> bool {
    c.is_whitespace() || matches!(c, '-' | '_' | '/' | ':' | '.')
}

fn find_from(hay: &[char], needle: char, from: usize) -> Option<usize> {
    hay.iter().skip(from).position(|&c| c == needle).map(|i| i + from)
}

fn find_sub(hay: &[char], needle: &[char]) -> Option<usize> {
    if needle.len() > hay.len() {
        return None;
    }
    (0..=hay.len() - needle.len()).find(|&i| &hay[i..i + needle.len()] == needle)
}

/// Every character of the query must appear in the text, in order. Matches
/// score higher when they start a word ("sr" matches "Split Right"), run
/// together, or sit near the start, so the obvious command comes first without
/// the user typing it out. Returns None when the text does not match at all.
pub fn fuzzy_score(query: &str, text: &str) -> Option<i64> {
    let q: Vec<char> = query.trim().to_lowercase().chars().collect();
    if q.is_empty() {
        return Some(0);
    }
    let t: Vec<char> = text.to_lowercase().chars().collect();
    let at_word = |i: usize| i == 0 || is_word_break(t[i - 1]);

    // A plain substring is the strongest signal there is.
    if let Some(sub) = find_sub(&t, &q) {
        return Some(
            1000 - sub as i64
                + if at_word(sub) { 200 } else { 0 }
                + if q.len() == t.len() { 300 } else { 0 },
        );
    }

    let mut score: i64 = 0;
    let mut ti: usize = 0;
    let mut prev: i64 = -2;
    for &ch in &q {
        if ch == ' ' {
            continue;
        }
        let found = find_from(&t, ch, ti)?;
        score += if at_word(found) { 30 } else { 1 };
        if found as i64 == prev + 1 {
            score += 15; // consecutive
        }
        score -= ((found - ti) as i64).min(10); // gap
        prev = found as i64;
        ti = found + 1;
    }
    Some(score)
}

/// Rank items by their best-matching field; non-matches are dropped. Ties keep
/// the input order. An empty query keeps every item, in order.
pub fn fuzzy_rank<'a, T, F, S>(query: &str, items: &'a [T], fields: F) -> Vec<&'a T>
where
    F: Fn(&T) -> Vec<S>,
    S: AsRef<str>,
{
    if query.trim().is_empty() {
        return items.iter().collect();
    }
    let mut scored: Vec<(&T, i64, usize)> = Vec::new();
    for (i, item) in items.iter().enumerate() {
        let mut best: Option<i64> = None;
        for (fi, f) in fields(item).iter().enumerate() {
            // The first field (the title) counts more than keywords.
            let weighted = fuzzy_score(query, f.as_ref()).map(|s| if fi == 0 { s + 50 } else { s });
            if let Some(w) = weighted
                && best.is_none_or(|b| w > b)
            {
                best = Some(w);
            }
        }
        if let Some(score) = best {
            scored.push((item, score, i));
        }
    }
    scored.sort_by(|a, b| b.1.cmp(&a.1).then(a.2.cmp(&b.2)));
    scored.into_iter().map(|(item, _, _)| item).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_characters_in_order_and_only_in_order() {
        assert!(fuzzy_score("sr", "Split right").is_some());
        assert!(fuzzy_score("rs", "Split right").is_none());
        assert!(fuzzy_score("xyz", "Split right").is_none());
    }

    #[test]
    fn treats_an_empty_query_as_a_match_for_everything() {
        assert_eq!(fuzzy_score("  ", "anything"), Some(0));
    }

    #[test]
    fn prefers_a_substring_at_a_word_start() {
        assert!(fuzzy_score("fan", "Fan-out").unwrap() > fuzzy_score("fan", "Elephant fanclub").unwrap());
    }

    const CMDS: [&str; 5] = [
        "Split right",
        "Split down",
        "Fan-out: one task, several agents",
        "Mission Control",
        "Worktrees panel",
    ];

    fn rank(q: &str) -> Vec<&'static str> {
        fuzzy_rank(q, &CMDS, |c| vec![*c]).into_iter().copied().collect()
    }

    #[test]
    fn puts_the_obvious_command_first() {
        assert_eq!(rank("fan")[0], "Fan-out: one task, several agents");
        assert_eq!(rank("mission")[0], "Mission Control");
        assert_eq!(rank("sd")[0], "Split down");
        assert_eq!(rank("work")[0], "Worktrees panel");
    }

    #[test]
    fn drops_non_matches_and_keeps_everything_for_an_empty_query() {
        assert!(rank("zzz").is_empty());
        assert_eq!(rank(""), CMDS.to_vec());
    }

    #[test]
    fn searches_keywords_as_well_as_titles_ranking_titles_higher() {
        struct Item {
            t: &'static str,
            k: &'static str,
        }
        let items = [
            Item { t: "Worktrees panel", k: "git tree branches" },
            Item { t: "Git commit helper", k: "" },
        ];
        let r = fuzzy_rank("git", &items, |i| vec![i.t, i.k]);
        assert_eq!(r.iter().map(|i| i.t).collect::<Vec<_>>(), ["Git commit helper", "Worktrees panel"]);
    }

    #[test]
    fn counts_positions_in_characters() {
        // "é" is two bytes; a byte index would shift the score by one.
        assert_eq!(fuzzy_score("x", "éx"), fuzzy_score("x", "ax"));
    }
}
