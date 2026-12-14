//! Drives a real agent through chat mode and prints every event, approving
//! each request: `cargo run -p lightcode-core --example chat_probe -- claude <dir> "<prompt>"`.

use std::sync::Arc;
use std::sync::mpsc;
use std::time::Duration;

use core_lc::chat::session::{ChatOptions, ChatSession};
use core_lc::chat::{ChatAgent, ChatEvent, Decision, PermissionMode};

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let agent = if a.get(1).map(String::as_str) == Some("codex") { ChatAgent::Codex } else { ChatAgent::Claude };
    let cwd = a.get(2).cloned().unwrap_or_else(|| ".".into());
    let prompt = a.get(3).cloned().unwrap_or_else(|| "Say hi.".into());
    let (tx, rx) = mpsc::channel();
    let opts = ChatOptions {
        agent,
        cwd: cwd.into(),
        mode: PermissionMode::Ask,
        resume: None,
        model: (agent == ChatAgent::Claude).then(|| "haiku".to_string()),
        env: vec![],
    };
    let s = ChatSession::start(opts, Arc::new(move |e| { let _ = tx.send(e); })).expect("start");
    s.send(&prompt);
    while let Ok(e) = rx.recv_timeout(Duration::from_secs(180)) {
        match &e {
            ChatEvent::TextDelta { .. } | ChatEvent::ToolOutput { .. } => continue,
            ChatEvent::ApprovalNeeded { request, .. } => {
                println!("{e:?}");
                s.decide(request, Decision::Allow);
                continue;
            }
            _ => println!("{e:?}"),
        }
        if matches!(e, ChatEvent::TurnFinished { .. } | ChatEvent::Exited { .. }) {
            break;
        }
    }
}
