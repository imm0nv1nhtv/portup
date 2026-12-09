//! Terminal helpers: prompts, headings and the pager.

use std::io::{BufRead, IsTerminal, Write};

use crate::error::Result;
use crate::runner::{Cmd, CommandRunner};

/// Show `text` in `$PAGER` (default `less`) when stdout is a terminal,
/// otherwise print it.
pub fn page(r: &dyn CommandRunner, text: &str) -> Result<()> {
    if !std::io::stdout().is_terminal() {
        print!("{text}");
        return Ok(());
    }
    let pager = std::env::var("PAGER")
        .ok()
        .filter(|p| !p.trim().is_empty())
        .unwrap_or_else(|| "less".into());
    let mut parts = pager.split_whitespace();
    let program = parts.next().unwrap_or("less");
    let mut cmd = Cmd::new(program).args(parts);
    // -F: quit if one screen, -R: keep colours, -X: leave text on screen.
    if program == "less" && cmd.args.is_empty() {
        cmd = cmd.arg("-FRX");
    }
    r.with_stdin(&cmd, text)?;
    Ok(())
}

pub fn heading(title: &str) {
    println!("\n\x1b[1;34m==>\x1b[0m \x1b[1m{title}\x1b[0m");
}

pub fn info(msg: &str) {
    println!("    {msg}");
}

pub fn warn(msg: &str) {
    println!("\x1b[1;33m  !\x1b[0m {msg}");
}

/// Print the command about to run, so the user always sees what executes.
pub fn show_cmd(cmd: &Cmd) {
    println!("\x1b[1;32m  $\x1b[0m {}", cmd.display());
}

/// Ask a yes/no question. Empty answer picks `default`. End of input
/// (Ctrl-D) counts as "no".
pub fn confirm(question: &str, default: bool) -> bool {
    let hint = if default { "[Y/n]" } else { "[y/N]" };
    loop {
        print!("\x1b[1m::\x1b[0m {question} {hint} ");
        let _ = std::io::stdout().flush();
        let mut line = String::new();
        match std::io::stdin().lock().read_line(&mut line) {
            Ok(0) | Err(_) => {
                println!();
                return false;
            }
            Ok(_) => {}
        }
        match line.trim().to_ascii_lowercase().as_str() {
            "" => return default,
            "y" | "yes" => return true,
            "n" | "no" => return false,
            _ => println!("    Please answer y or n."),
        }
    }
}

/// Used when the tray opened the terminal: keep the window open until the
/// user has read the output.
pub fn wait_for_enter() {
    print!("\nPress Enter to close this window.");
    let _ = std::io::stdout().flush();
    let mut line = String::new();
    let _ = std::io::stdin().lock().read_line(&mut line);
}
