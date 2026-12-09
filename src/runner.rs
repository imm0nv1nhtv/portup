//! Every external program goes through [`CommandRunner`].
//!
//! `SystemRunner` really executes commands. `FakeRunner` (tests only) answers
//! from recorded output in `tests/fixtures/` and remembers what it was asked
//! to run, so tests never depend on the state of the machine.

use std::io::Write;
use std::process::{Command, Stdio};

use crate::error::{Error, Result};

/// A command line: program, arguments and extra environment variables.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cmd {
    pub program: String,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
}

impl Cmd {
    pub fn new(program: impl Into<String>) -> Self {
        Cmd {
            program: program.into(),
            args: Vec::new(),
            env: Vec::new(),
        }
    }

    pub fn arg(mut self, a: impl Into<String>) -> Self {
        self.args.push(a.into());
        self
    }

    pub fn args<I, S>(mut self, it: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.args.extend(it.into_iter().map(Into::into));
        self
    }

    pub fn env(mut self, k: impl Into<String>, v: impl Into<String>) -> Self {
        self.env.push((k.into(), v.into()));
        self
    }

    /// Prefix the command with `sudo`.
    pub fn sudo(self) -> Self {
        let mut args = vec![self.program];
        args.extend(self.args);
        Cmd {
            program: "sudo".into(),
            args,
            env: self.env,
        }
    }

    /// Prefix with `sudo -n`: fail instead of prompting for a password.
    pub fn sudo_noninteractive(self) -> Self {
        let mut args = vec!["-n".to_string(), self.program];
        args.extend(self.args);
        Cmd {
            program: "sudo".into(),
            args,
            env: self.env,
        }
    }

    /// The command as a user would type it (environment not included).
    pub fn display(&self) -> String {
        let mut s = self.program.clone();
        for a in &self.args {
            s.push(' ');
            if a.is_empty() || a.contains(|c: char| c.is_whitespace() || "'\"$*?".contains(c)) {
                s.push('\'');
                s.push_str(&a.replace('\'', r"'\''"));
                s.push('\'');
            } else {
                s.push_str(a);
            }
        }
        s
    }
}

/// Captured result of a non-interactive command.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Output {
    /// Exit code; `None` if killed by a signal.
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

impl Output {
    pub fn success(&self) -> bool {
        self.code == Some(0)
    }

    /// Turn a non-zero exit into an [`Error::CommandFailed`] naming `cmd`.
    pub fn check(self, cmd: &Cmd) -> Result<Output> {
        if self.success() {
            Ok(self)
        } else {
            Err(Error::CommandFailed {
                command: cmd.display(),
                code: self.code,
                stderr: if self.stderr.trim().is_empty() {
                    self.stdout.clone()
                } else {
                    self.stderr.clone()
                },
            })
        }
    }
}

pub trait CommandRunner {
    /// Run a command and capture its output. A non-zero exit code is *not*
    /// an error here: callers decide, because some tools use exit codes to
    /// carry information. Failing to start the program is an error.
    fn output(&self, cmd: &Cmd) -> Result<Output>;

    /// Run a command attached to the user's terminal and return its exit
    /// code (`None` when killed by a signal).
    fn interactive(&self, cmd: &Cmd) -> Result<Option<i32>>;

    /// Run a command attached to the terminal, feeding `input` to its stdin
    /// (used to page text through `less`).
    fn with_stdin(&self, cmd: &Cmd, input: &str) -> Result<Option<i32>>;

    /// Start a program in the background and do not wait for it (the tray
    /// uses this to open a terminal). The child is reaped by a thread.
    fn spawn_detached(&self, cmd: &Cmd) -> Result<()>;
}

/// Runs commands for real.
pub struct SystemRunner;

fn build(cmd: &Cmd) -> Command {
    let mut c = Command::new(&cmd.program);
    c.args(&cmd.args);
    for (k, v) in &cmd.env {
        c.env(k, v);
    }
    c
}

fn spawn_err(cmd: &Cmd, source: std::io::Error) -> Error {
    Error::Spawn {
        command: cmd.display(),
        source,
    }
}

impl CommandRunner for SystemRunner {
    fn output(&self, cmd: &Cmd) -> Result<Output> {
        let out = build(cmd)
            .stdin(Stdio::null())
            .output()
            .map_err(|e| spawn_err(cmd, e))?;
        Ok(Output {
            code: out.status.code(),
            stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        })
    }

    fn interactive(&self, cmd: &Cmd) -> Result<Option<i32>> {
        let status = build(cmd).status().map_err(|e| spawn_err(cmd, e))?;
        Ok(status.code())
    }

    fn with_stdin(&self, cmd: &Cmd, input: &str) -> Result<Option<i32>> {
        let mut child = build(cmd)
            .stdin(Stdio::piped())
            .spawn()
            .map_err(|e| spawn_err(cmd, e))?;
        if let Some(mut stdin) = child.stdin.take() {
            // The pager may quit before reading everything (user pressed q):
            // a broken pipe is expected then, not an error.
            match stdin.write_all(input.as_bytes()) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::BrokenPipe => {}
                Err(e) => return Err(spawn_err(cmd, e)),
            }
        }
        let status = child.wait().map_err(|e| spawn_err(cmd, e))?;
        Ok(status.code())
    }

    fn spawn_detached(&self, cmd: &Cmd) -> Result<()> {
        let mut child = build(cmd)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| spawn_err(cmd, e))?;
        std::thread::spawn(move || {
            let _ = child.wait();
        });
        Ok(())
    }
}

#[cfg(test)]
pub mod fake {
    //! A runner that replays recorded output.

    use super::*;
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::path::PathBuf;

    pub fn fixture(name: &str) -> String {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures")
            .join(name);
        match std::fs::read_to_string(&path) {
            Ok(s) => s,
            Err(e) => panic!("missing fixture {}: {e}", path.display()),
        }
    }

    #[derive(Default)]
    pub struct FakeRunner {
        /// Keyed by `Cmd::display()`.
        responses: HashMap<String, Output>,
        interactive_codes: HashMap<String, i32>,
        /// Every command asked for, in order.
        pub calls: RefCell<Vec<String>>,
    }

    impl FakeRunner {
        pub fn new() -> Self {
            Self::default()
        }

        /// Answer `cmdline` with the given fixture files and exit code.
        pub fn respond(
            mut self,
            cmdline: &str,
            stdout_fixture: Option<&str>,
            stderr_fixture: Option<&str>,
            code: i32,
        ) -> Self {
            let out = Output {
                code: Some(code),
                stdout: stdout_fixture.map(fixture).unwrap_or_default(),
                stderr: stderr_fixture.map(fixture).unwrap_or_default(),
            };
            self.responses.insert(cmdline.to_string(), out);
            self
        }

        pub fn respond_text(mut self, cmdline: &str, stdout: &str, code: i32) -> Self {
            self.responses.insert(
                cmdline.to_string(),
                Output {
                    code: Some(code),
                    stdout: stdout.into(),
                    stderr: String::new(),
                },
            );
            self
        }

        pub fn interactive_code(mut self, cmdline: &str, code: i32) -> Self {
            self.interactive_codes.insert(cmdline.to_string(), code);
            self
        }
    }

    impl CommandRunner for FakeRunner {
        fn output(&self, cmd: &Cmd) -> Result<Output> {
            let key = cmd.display();
            self.calls.borrow_mut().push(key.clone());
            match self.responses.get(&key) {
                Some(o) => Ok(o.clone()),
                None => Err(Error::Spawn {
                    command: key,
                    source: std::io::Error::new(
                        std::io::ErrorKind::NotFound,
                        "no recorded output (FakeRunner)",
                    ),
                }),
            }
        }

        fn interactive(&self, cmd: &Cmd) -> Result<Option<i32>> {
            let key = cmd.display();
            self.calls.borrow_mut().push(key.clone());
            Ok(Some(*self.interactive_codes.get(&key).unwrap_or(&0)))
        }

        fn with_stdin(&self, cmd: &Cmd, _input: &str) -> Result<Option<i32>> {
            self.calls.borrow_mut().push(cmd.display());
            Ok(Some(0))
        }

        fn spawn_detached(&self, cmd: &Cmd) -> Result<()> {
            self.calls.borrow_mut().push(cmd.display());
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_quotes_when_needed() {
        let c = Cmd::new("find").args(["/etc", "-name", "._cfg????_*"]);
        assert_eq!(c.display(), "find /etc -name '._cfg????_*'");
    }

    #[test]
    fn sudo_prefixes() {
        let c = Cmd::new("emerge").arg("@world").sudo();
        assert_eq!(c.display(), "sudo emerge @world");
    }

    #[test]
    fn check_reports_exit_code() {
        let cmd = Cmd::new("false");
        let out = Output {
            code: Some(3),
            ..Default::default()
        };
        let err = out.check(&cmd).err().map(|e| e.to_string());
        assert_eq!(err.as_deref(), Some("`false` failed with exit code 3"));
    }
}
