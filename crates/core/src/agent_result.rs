//! A Claude pane's last answer, read from its transcript: `lc result`.
//!
//! The screen is the agent's interface, not its answer: wrapped to the pane's
//! width, framed, half of it scrolled away. An orchestrator that scrapes it
//! gets a worse copy of something the transcript holds verbatim. So the answer
//! comes from the transcript: the text of the last assistant message after the
//! last thing a person (or `lc`) typed.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use serde_json::Value;

/// How much of the end of a transcript is read. One answer fits many times over.
pub const RESULT_TAIL_BYTES: u64 = 256 * 1024;

fn is_true(v: &Value, key: &str) -> bool {
    v.get(key) == Some(&Value::Bool(true))
}

fn content(v: &Value) -> Option<&Value> {
    v.get("message")?.get("content")
}

/// A user line that is somebody typing, as opposed to a tool's result being fed
/// back mid-turn. Those arrive as user lines too, and counting one as a new
/// question would cut the answer off at the agent's last tool call.
fn is_prompt(v: &Value) -> bool {
    if v.get("type").and_then(Value::as_str) != Some("user") || is_true(v, "isSidechain") || is_true(v, "isMeta") {
        return false;
    }
    match content(v) {
        Some(Value::String(_)) => true,
        Some(Value::Array(blocks)) => {
            !blocks.iter().any(|b| b.get("type").and_then(Value::as_str) == Some("tool_result"))
        }
        _ => false,
    }
}

/// The answer in some transcript lines, oldest first.
///
/// Main-thread assistant messages only: a subagent's lines are its own
/// working, not the answer. A message streamed over several lines shares its
/// id, so the last message's text blocks are joined; an earlier message in the
/// same turn ("let me look at the tests...") is narration, not the answer.
/// None when the turn has said nothing in words yet.
pub fn last_assistant_text_from<S: AsRef<str>>(lines: &[S]) -> Option<String> {
    // A line that does not parse is the partial first line of a tail, or a
    // write still landing: skipped.
    let parsed: Vec<Option<Value>> = lines
        .iter()
        .map(|l| serde_json::from_str::<Value>(l.as_ref()).ok().filter(Value::is_object))
        .collect();
    let start = parsed
        .iter()
        .rposition(|v| v.as_ref().is_some_and(is_prompt))
        .map_or(0, |i| i + 1);

    let mut last_id: Option<&str> = None;
    let mut parts: Vec<String> = Vec::new();
    for v in parsed[start..].iter().flatten() {
        if v.get("type").and_then(Value::as_str) != Some("assistant") || is_true(v, "isSidechain") {
            continue;
        }
        let texts: Vec<&str> = match content(v) {
            Some(Value::String(s)) => vec![s.as_str()],
            Some(Value::Array(blocks)) => blocks
                .iter()
                .filter(|b| b.get("type").and_then(Value::as_str) == Some("text"))
                .filter_map(|b| b.get("text").and_then(Value::as_str))
                .collect(),
            _ => Vec::new(),
        };
        let words: Vec<String> = texts.iter().map(|t| t.trim()).filter(|t| !t.is_empty()).map(String::from).collect();
        if words.is_empty() {
            continue;
        }
        let id = v.get("message").and_then(|m| m.get("id")).and_then(Value::as_str);
        if id.is_some() && id == last_id {
            parts.extend(words);
        } else {
            parts = words;
        }
        last_id = id;
    }
    (!parts.is_empty()).then(|| parts.join("\n\n"))
}

/// The last answer in a transcript file, or None. Reads only the tail, and
/// never fails: a transcript that is missing, unreadable or mid-write is an
/// answer of "nothing to say", and the caller falls back to the screen.
pub fn last_assistant_text(file: &Path) -> Option<String> {
    let mut f = File::open(file).ok()?;
    let size = f.metadata().ok()?.len();
    let length = size.min(RESULT_TAIL_BYTES);
    f.seek(SeekFrom::Start(size - length)).ok()?;
    let mut buf = Vec::with_capacity(length as usize);
    f.take(length).read_to_end(&mut buf).ok()?;
    let text = String::from_utf8_lossy(&buf);
    let mut lines: Vec<&str> = text.split('\n').collect();
    // Started mid-file: the first line is the back half of one. It could be the
    // back half of a line that happens to parse, so it goes regardless.
    if length < size && !lines.is_empty() {
        lines.remove(0);
    }
    let lines: Vec<&str> = lines.into_iter().filter(|l| !l.trim().is_empty()).collect();
    last_assistant_text_from(&lines)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn user(content: Value) -> String {
        json!({ "type": "user", "message": { "content": content } }).to_string()
    }
    fn assistant(id: &str, blocks: Value) -> String {
        json!({ "type": "assistant", "message": { "id": id, "content": blocks } }).to_string()
    }
    fn text(t: &str) -> Value {
        json!({ "type": "text", "text": t })
    }
    fn tool_use() -> Value {
        json!({ "type": "tool_use", "name": "Bash", "input": {} })
    }
    fn tool_result() -> Value {
        json!([{ "type": "tool_result", "tool_use_id": "t1", "content": "ok" }])
    }

    #[test]
    fn returns_the_final_message_of_the_last_turn_past_its_tool_calls() {
        let lines = [
            user(json!("first question")),
            assistant("m1", json!([text("first answer")])),
            user(json!("second question")),
            assistant("m2", json!([text("Let me look at the tests."), tool_use()])),
            user(tool_result()),
            assistant("m3", json!([tool_use()])),
            user(tool_result()),
            assistant("m4", json!([text("All 12 tests pass.")])),
        ];
        assert_eq!(last_assistant_text_from(&lines).as_deref(), Some("All 12 tests pass."));
    }

    #[test]
    fn does_not_mistake_a_tool_result_for_a_new_question() {
        let lines = [user(json!("q")), assistant("m1", json!([text("working on it"), tool_use()])), user(tool_result())];
        assert_eq!(last_assistant_text_from(&lines).as_deref(), Some("working on it"));
    }

    #[test]
    fn joins_a_message_streamed_over_several_lines() {
        let lines = [user(json!("q")), assistant("m1", json!([text("part one")])), assistant("m1", json!([text("part two")]))];
        assert_eq!(last_assistant_text_from(&lines).as_deref(), Some("part one\n\npart two"));
    }

    #[test]
    fn ignores_a_subagents_lines() {
        let side = json!({ "type": "assistant", "isSidechain": true, "message": { "id": "s1", "content": [text("subagent musing")] } });
        let lines = [user(json!("q")), assistant("m1", json!([text("the answer")])), side.to_string()];
        assert_eq!(last_assistant_text_from(&lines).as_deref(), Some("the answer"));
    }

    #[test]
    fn says_nothing_when_the_turn_has_not_answered_in_words_yet() {
        assert_eq!(last_assistant_text_from(&[user(json!("q")), assistant("m1", json!([tool_use()]))]), None);
        assert_eq!(last_assistant_text_from::<&str>(&[]), None);
    }

    #[test]
    fn skips_a_line_cut_off_mid_write() {
        let lines = [
            user(json!("q")),
            assistant("m1", json!([text("done")])),
            r#"{"type":"assistant","message":{"id":"m2","con"#.to_string(),
        ];
        assert_eq!(last_assistant_text_from(&lines).as_deref(), Some("done"));
    }

    #[test]
    fn reads_the_answer_from_a_transcript_file() {
        let d = tempfile::tempdir().unwrap();
        let file = d.path().join("a.jsonl");
        std::fs::write(&file, format!("{}\n{}\n", user(json!("q")), assistant("m1", json!([text("42")])))).unwrap();
        assert_eq!(last_assistant_text(&file).as_deref(), Some("42"));
    }

    #[test]
    fn reads_only_the_tail_of_a_long_transcript_and_still_finds_the_answer() {
        let d = tempfile::tempdir().unwrap();
        let file = d.path().join("long.jsonl");
        let filler = assistant("old", json!([text(&"x".repeat(1000))]));
        let n = (RESULT_TAIL_BYTES as usize * 2).div_ceil(filler.len());
        let mut lines = vec![filler; n];
        lines.push(user(json!("q")));
        lines.push(assistant("m1", json!([text("the end")])));
        std::fs::write(&file, lines.join("\n")).unwrap();
        assert_eq!(last_assistant_text(&file).as_deref(), Some("the end"));
    }

    #[test]
    fn answers_none_for_a_missing_file() {
        let d = tempfile::tempdir().unwrap();
        assert_eq!(last_assistant_text(&d.path().join("nope.jsonl")), None);
    }
}
