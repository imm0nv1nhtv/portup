//! Error type shared by every module.
//!
//! Every variant that involves an external program carries the full command
//! line so that the message tells the user exactly what failed.

use std::fmt;
use std::path::PathBuf;

#[derive(Debug)]
pub enum Error {
    /// The program could not be started at all (missing binary, permissions…).
    Spawn {
        command: String,
        source: std::io::Error,
    },
    /// The program ran but exited unsuccessfully.
    CommandFailed {
        command: String,
        /// `None` when the process was killed by a signal.
        code: Option<i32>,
        stderr: String,
    },
    /// Reading or writing a file failed.
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
    /// A config or state file could not be parsed.
    Parse { path: PathBuf, message: String },
    /// Anything else, with a human readable explanation.
    Other(String),
}

pub type Result<T> = std::result::Result<T, Error>;

impl Error {
    pub fn io(path: impl Into<PathBuf>, source: std::io::Error) -> Self {
        Error::Io {
            path: path.into(),
            source,
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Spawn { command, source } => {
                write!(f, "could not start `{command}`: {source}")
            }
            Error::CommandFailed {
                command,
                code,
                stderr,
            } => {
                match code {
                    Some(c) => write!(f, "`{command}` failed with exit code {c}")?,
                    None => write!(f, "`{command}` was terminated by a signal")?,
                }
                let tail = last_lines(stderr, 5);
                if !tail.is_empty() {
                    write!(f, ":\n{tail}")?;
                }
                Ok(())
            }
            Error::Io { path, source } => write!(f, "{}: {source}", path.display()),
            Error::Parse { path, message } => {
                write!(f, "could not parse {}: {message}", path.display())
            }
            Error::Other(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for Error {}

/// Keep error messages short: only the last few non-empty lines of stderr.
fn last_lines(text: &str, n: usize) -> String {
    let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
    let start = lines.len().saturating_sub(n);
    lines[start..].join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_failed_names_command_and_code() {
        let e = Error::CommandFailed {
            command: "emerge -p @world".into(),
            code: Some(1),
            stderr: "a\nb\n".into(),
        };
        let msg = e.to_string();
        assert!(msg.contains("`emerge -p @world` failed with exit code 1"));
        assert!(msg.ends_with("a\nb"));
    }
}
