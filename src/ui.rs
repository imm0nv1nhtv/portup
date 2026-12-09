//! Terminal helpers: prompts, headings and the pager.

use std::io::{BufRead, IsTerminal, Write};
use std::sync::atomic::{AtomicBool, Ordering};

use crate::error::Result;
use crate::runner::{Cmd, CommandRunner};

static COLOR: AtomicBool = AtomicBool::new(false);

/// Turn colours on when the config allows them, NO_COLOR is unset and
/// stdout is a terminal.
pub fn init_color(cfg_color: bool) {
    let on = cfg_color
        && std::env::var_os("NO_COLOR").is_none_or(|v| v.is_empty())
        && std::io::stdout().is_terminal();
    COLOR.store(on, Ordering::Relaxed);
}

pub fn color() -> bool {
    COLOR.load(Ordering::Relaxed)
}

/// Wrap `text` in an SGR sequence when colours are on.
pub fn paint(code: &str, text: &str) -> String {
    if color() && !text.is_empty() {
        format!("\x1b[{code}m{text}\x1b[0m")
    } else {
        text.to_string()
    }
}

/// Length of the part two versions share, cut after the last separator
/// both still had in common: "6.18.67" and "6.18.70" share "6.18.".
pub fn shared_prefix(old: &str, new: &str) -> usize {
    let mut end = 0;
    for (i, (a, b)) in old.bytes().zip(new.bytes()).enumerate() {
        if a != b {
            break;
        }
        if matches!(a, b'.' | b'-' | b'_' | b':') {
            end = i + 1;
        }
    }
    end
}

/// "old -> new" with the changed part of each version in colour (red for
/// what goes, green for what comes).
pub fn version_change(old: &str, new: &str) -> String {
    let n = shared_prefix(old, new);
    format!(
        "{}{} -> {}{}",
        &old[..n],
        paint("1;31", &old[n..]),
        &new[..n],
        paint("1;32", &new[n..])
    )
}

/// Parse an answer like "1 3 5": numbers from 1 to `max`, in the order
/// given, without repeats. "0" alone means all of them, an empty answer
/// none. `None` when the answer is not valid.
pub fn parse_selection(answer: &str, max: usize) -> Option<Vec<usize>> {
    let words: Vec<&str> = answer.split_whitespace().collect();
    if words == ["0"] {
        return Some((1..=max).collect());
    }
    let mut out = Vec::new();
    for w in words {
        let n: usize = w.parse().ok()?;
        if n == 0 || n > max {
            return None;
        }
        if !out.contains(&n) {
            out.push(n);
        }
    }
    Some(out)
}

/// Print `question` and read one line. End of input gives "".
pub fn read_line(question: &str) -> String {
    print!("{} {question} ", paint("1;34", "::"));
    let _ = std::io::stdout().flush();
    let mut line = String::new();
    match std::io::stdin().lock().read_line(&mut line) {
        Ok(0) | Err(_) => {
            println!();
            String::new()
        }
        Ok(_) => line.trim().to_string(),
    }
}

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
    println!("\n{} {}", paint("1;34", "==>"), paint("1", title));
}

/// A step's result, on its own line: "==> No update available."
pub fn done(msg: &str) {
    println!("\n{} {}", paint("1;32", "==>"), paint("1", msg));
}

pub fn info(msg: &str) {
    println!("    {msg}");
}

pub fn warn(msg: &str) {
    println!("{} {msg}", paint("1;33", "  !"));
}

pub fn error(msg: &str) {
    println!("{} {msg}", paint("1;31", "  ✗"));
}

/// Print the command about to run, so the user always sees what executes.
pub fn show_cmd(cmd: &Cmd) {
    println!("{} {}", paint("1;32", "  $"), cmd.display());
}

/// Ask a yes/no question. Empty answer picks `default`. End of input
/// (Ctrl-D) counts as "no".
pub fn confirm(question: &str, default: bool) -> bool {
    let hint = if default { "[Y/n]" } else { "[y/N]" };
    loop {
        print!("{} {question} {hint} ", paint("1;34", "::"));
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_version_parts() {
        assert_eq!(shared_prefix("6.18.67", "6.18.70"), 5);
        assert_eq!(shared_prefix("1.2.3-r1", "1.2.3-r2"), 6);
        assert_eq!(shared_prefix("145.0", "146.0"), 0);
        // Colours are off in tests (stdout is not a terminal).
        assert_eq!(version_change("1.2-r1", "1.2-r2"), "1.2-r1 -> 1.2-r2");
    }

    #[test]
    fn selections() {
        assert_eq!(parse_selection("", 3), Some(vec![]));
        assert_eq!(parse_selection("0", 3), Some(vec![1, 2, 3]));
        assert_eq!(parse_selection("3 1 3", 3), Some(vec![3, 1]));
        assert_eq!(parse_selection("4", 3), None);
        assert_eq!(parse_selection("1 0", 3), None);
        assert_eq!(parse_selection("x", 3), None);
    }
}
