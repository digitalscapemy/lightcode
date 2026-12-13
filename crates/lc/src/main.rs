//! `lc`: drive Light Code panes from a terminal.
//!
//! A native program on the pane's PATH. It used to be a script run by the
//! app's own Electron in node mode, which cost a whole Electron start on every
//! call; this starts in milliseconds. All the logic is in core::lc_cli.

use std::io::{Read, Write};
use std::process::ExitCode;

use core_lc::lc_cli::{run, socket_transport};

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let env = |k: &str| std::env::var(k).ok();
    let mut stdin = || {
        let mut s = String::new();
        std::io::stdin().read_to_string(&mut s).ok().map(|_| s)
    };
    let o = run(args, &env, &mut stdin, &socket_transport);
    if !o.out.is_empty() {
        let mut out = std::io::stdout().lock();
        let _ = writeln!(out, "{}", o.out);
    }
    if !o.err.is_empty() {
        let _ = writeln!(std::io::stderr(), "{}", o.err);
    }
    ExitCode::from(o.code as u8)
}
