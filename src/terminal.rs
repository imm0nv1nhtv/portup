//! Choosing a terminal emulator to run the interactive commands in.
//!
//! Order: the configured terminal (Konsole by default), then `$TERMINAL`,
//! then `xdg-terminal-exec`. The first one found on `$PATH` wins.

use std::path::Path;

use crate::config::Config;
use crate::runner::Cmd;

/// Arguments that make a terminal run a command, for terminals we know.
fn default_exec_args(terminal: &str) -> Vec<&'static str> {
    let name = Path::new(terminal)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(terminal);
    match name {
        "gnome-terminal" | "kgx" | "ptyxis" => vec!["--"],
        "xfce4-terminal" | "terminator" | "mate-terminal" => vec!["-x"],
        "kitty" | "foot" | "xdg-terminal-exec" => vec![],
        "wezterm" => vec!["start", "--"],
        // konsole, xterm, alacritty, urxvt, st, ghostty, qterminal...
        _ => vec!["-e"],
    }
}

/// `$PATH` lookup, `which`-style. Absolute or relative paths are checked
/// directly.
pub fn find_in_path(program: &str, path_var: Option<&str>) -> bool {
    if program.contains('/') {
        return Path::new(program).is_file();
    }
    path_var
        .unwrap_or("")
        .split(':')
        .filter(|d| !d.is_empty())
        .any(|d| Path::new(d).join(program).is_file())
}

/// Build the command that opens a terminal running `program args...`.
/// `None` when no terminal could be found.
pub fn command(
    cfg: &Config,
    terminal_env: Option<&str>,
    path_var: Option<&str>,
    program: &str,
    args: &[&str],
) -> Option<Cmd> {
    let configured = Some(cfg.terminal.as_str());
    let candidates = [configured, terminal_env, Some("xdg-terminal-exec")];
    let chosen = candidates
        .into_iter()
        .flatten()
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .find(|t| find_in_path(t, path_var))?;

    // User-supplied arguments only apply to the configured terminal.
    let exec_args: Vec<String> = match (&cfg.terminal_args, chosen == cfg.terminal.trim()) {
        (Some(a), true) => a.clone(),
        _ => default_exec_args(chosen)
            .into_iter()
            .map(String::from)
            .collect(),
    };
    Some(
        Cmd::new(chosen)
            .args(exec_args)
            .arg(program)
            .args(args.iter().copied()),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fake_path(bins: &[&str]) -> std::io::Result<tempfile::TempDir> {
        let dir = tempfile::tempdir()?;
        for b in bins {
            std::fs::write(dir.path().join(b), "")?;
        }
        Ok(dir)
    }

    #[test]
    fn konsole_by_default() -> std::io::Result<()> {
        let d = fake_path(&["konsole", "foot"])?;
        let p = d.path().to_str();
        let c = command(
            &Config::default(),
            Some("foot"),
            p,
            "gentoo-update",
            &["update"],
        );
        assert_eq!(
            c.map(|c| c.display()).as_deref(),
            Some("konsole -e gentoo-update update")
        );
        Ok(())
    }

    #[test]
    fn falls_back_to_terminal_env_then_xdg() -> std::io::Result<()> {
        let d = fake_path(&["foot", "xdg-terminal-exec"])?;
        let p = d.path().to_str();
        let cfg = Config::default();
        let c = command(&cfg, Some("foot"), p, "x", &[]);
        assert_eq!(c.map(|c| c.display()).as_deref(), Some("foot x"));
        let c = command(&cfg, None, p, "x", &["a"]);
        assert_eq!(
            c.map(|c| c.display()).as_deref(),
            Some("xdg-terminal-exec x a")
        );
        let empty = fake_path(&[])?;
        assert_eq!(command(&cfg, None, empty.path().to_str(), "x", &[]), None);
        Ok(())
    }

    #[test]
    fn configured_args_override() -> std::io::Result<()> {
        let d = fake_path(&["wezterm"])?;
        let cfg = Config {
            terminal: "wezterm".into(),
            terminal_args: Some(vec!["start".into(), "--always-new-process".into()]),
            ..Config::default()
        };
        let c = command(&cfg, None, d.path().to_str(), "x", &[]);
        assert_eq!(
            c.map(|c| c.display()).as_deref(),
            Some("wezterm start --always-new-process x")
        );
        Ok(())
    }
}
