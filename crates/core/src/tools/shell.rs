//! Runs the input as a shell command and captures its output.
//!
//! Unlike every other tool this one has real side effects, so it is deliberately
//! fenced off from the AI paths (`ai_excluded`) and carries no detector — it is
//! reachable only where the user types it by name (the palette and the CLI). The
//! command runs under the user's shell from the home directory, with stdout and
//! stderr captured on reader threads so a chatty command can't dead-lock on a
//! full pipe, and a wait-with-deadline loop kills it once the timeout elapses.

use std::io::Read;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use crate::tool::*;

pub struct ShellRun;

/// Default timeout, and the ceiling a user-supplied one is clamped to.
const DEFAULT_TIMEOUT: u64 = 10;
const MAX_TIMEOUT: u64 = 120;
/// Cap on captured stdout/stderr; beyond it a marker is appended and the rest is
/// drained but discarded, so unbounded output can't exhaust memory.
const MAX_STREAM: usize = 200 * 1024;

impl Tool for ShellRun {
    fn id(&self) -> &'static str {
        "shell.run"
    }
    fn name(&self) -> &'static str {
        "Run in Shell"
    }
    fn category(&self) -> Category {
        Category::System
    }
    fn description(&self) -> &'static str {
        "Run the input as a shell command and capture its output."
    }
    fn keywords(&self) -> &'static [&'static str] {
        &["shell", "run", "command", "exec", "sh", "bash", "terminal", "cmd"]
    }
    fn ai_excluded(&self) -> bool {
        true
    }
    fn params(&self) -> Vec<ParamSpec> {
        vec![ParamSpec::text("timeout", "Timeout (s)", "10")]
    }
    fn run(&self, input: &Input, params: &Params) -> Result<Output, ToolError> {
        let command = input.as_str().trim();
        if command.is_empty() {
            return Err(ToolError::NoInput);
        }
        let timeout = params
            .get("timeout")
            .and_then(|v| v.trim().parse::<u64>().ok())
            .unwrap_or(DEFAULT_TIMEOUT)
            .clamp(1, MAX_TIMEOUT);

        let outcome = run_command(command, Duration::from_secs(timeout))?;
        Ok(build_output(outcome, timeout))
    }
}

/// How the process ended.
enum Status {
    Exited(i32),
    /// Terminated without an exit code (a unix signal).
    Signal,
    /// Killed because it outran its deadline.
    TimedOut,
}

struct Outcome {
    stdout: Vec<u8>,
    stdout_truncated: bool,
    stderr: Vec<u8>,
    stderr_truncated: bool,
    status: Status,
}

/// Spawn `command` under the shell, capture both streams, and kill it if it
/// runs past `timeout`. Reader threads drain the pipes so a full buffer can't
/// wedge the child while we poll for exit.
fn run_command(command: &str, timeout: Duration) -> Result<Outcome, ToolError> {
    let mut cmd = shell_command(command);
    if let Some(home) = home_dir() {
        cmd.current_dir(home);
    }
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());

    let mut child =
        cmd.spawn().map_err(|e| ToolError::Other(format!("could not start the shell: {e}")))?;
    let stdout = child.stdout.take().expect("stdout was piped");
    let stderr = child.stderr.take().expect("stderr was piped");
    let out_reader = std::thread::spawn(move || read_capped(stdout));
    let err_reader = std::thread::spawn(move || read_capped(stderr));

    let deadline = Instant::now() + timeout;
    let mut timed_out = false;
    let exit = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    timed_out = true;
                    break child.wait().map_err(|e| ToolError::Other(e.to_string()))?;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(e) => return Err(ToolError::Other(e.to_string())),
        }
    };

    let (stdout, stdout_truncated) = out_reader.join().unwrap_or_default();
    let (stderr, stderr_truncated) = err_reader.join().unwrap_or_default();

    let status = if timed_out {
        Status::TimedOut
    } else if let Some(code) = exit.code() {
        Status::Exited(code)
    } else {
        Status::Signal
    };

    Ok(Outcome { stdout, stdout_truncated, stderr, stderr_truncated, status })
}

fn build_output(outcome: Outcome, timeout: u64) -> Output {
    let stdout = with_marker(trim_trailing_newlines(&to_text(&outcome.stdout)), outcome.stdout_truncated);
    let stderr = with_marker(trim_trailing_newlines(&to_text(&outcome.stderr)), outcome.stderr_truncated);

    let (status_value, ok) = match outcome.status {
        Status::Exited(0) => ("exited 0".to_string(), true),
        Status::Exited(code) => (format!("exited {code}"), false),
        Status::Signal => ("terminated by signal".to_string(), false),
        Status::TimedOut => (format!("timed out after {timeout}s"), false),
    };

    let mut sections = Vec::new();
    if !stdout.is_empty() {
        sections.push(Section::new("Output", vec![Row::new("", stdout.clone())]));
    }
    sections.push(Section::new(
        "Result",
        vec![Row::new("Exit status", status_value)
            .status(if ok { RowStatus::Good } else { RowStatus::Bad })],
    ));
    if !stderr.is_empty() {
        sections.push(Section::new("Standard error", vec![Row::new("", stderr.clone())]));
    }

    // Canonical body for the CLI: stdout, or stderr when stdout is empty.
    let body = if !stdout.is_empty() { stdout } else { stderr };
    Output::mono(body).with_sections(sections)
}

/// Build the platform's shell invocation: `$SHELL -c <command>` on unix
/// (`/bin/sh` when `SHELL` is unset), `%COMSPEC% /C <command>` on Windows
/// (`cmd.exe` when `COMSPEC` is unset).
fn shell_command(command: &str) -> Command {
    #[cfg(windows)]
    {
        let comspec = std::env::var("COMSPEC").unwrap_or_else(|_| "cmd.exe".to_string());
        let mut cmd = Command::new(comspec);
        cmd.arg("/C").arg(command);
        cmd
    }
    #[cfg(not(windows))]
    {
        let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".to_string());
        let mut cmd = Command::new(shell);
        cmd.arg("-c").arg(command);
        cmd
    }
}

fn home_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        std::env::var_os("USERPROFILE").map(PathBuf::from)
    }
    #[cfg(not(windows))]
    {
        std::env::var_os("HOME").map(PathBuf::from)
    }
}

/// Read a stream to EOF, keeping at most [`MAX_STREAM`] bytes but always draining
/// the rest so the child never blocks on a full pipe. Returns the bytes and
/// whether anything was dropped.
fn read_capped<R: Read>(mut reader: R) -> (Vec<u8>, bool) {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 8192];
    let mut truncated = false;
    loop {
        match reader.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                if buf.len() < MAX_STREAM {
                    let take = (MAX_STREAM - buf.len()).min(n);
                    buf.extend_from_slice(&chunk[..take]);
                    truncated |= take < n;
                } else {
                    truncated = true;
                }
            }
            Err(_) => break,
        }
    }
    (buf, truncated)
}

fn to_text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn trim_trailing_newlines(s: &str) -> &str {
    s.trim_end_matches(['\n', '\r'])
}

fn with_marker(text: &str, truncated: bool) -> String {
    if truncated {
        format!("{text}\n… [output truncated at {} KB]", MAX_STREAM / 1024)
    } else {
        text.to_string()
    }
}

// These tests spawn a real shell. That is fine on a developer machine and in
// this project's CI; a sandbox that forbids process spawning would fail them —
// they are left un-`ignore`d deliberately so a real regression is caught.
#[cfg(test)]
#[cfg(not(windows))]
mod tests {
    use super::*;

    fn run(command: &str, timeout: &str) -> Result<Output, ToolError> {
        ShellRun.run(&Input::text(command), &Params::new().with("timeout", timeout))
    }

    fn exit_status(out: &Output) -> (&str, Option<RowStatus>) {
        let row = out
            .sections
            .iter()
            .flat_map(|s| s.rows.iter())
            .find(|r| r.key == "Exit status")
            .expect("an Exit status row");
        (row.value.as_str(), row.status)
    }

    #[test]
    fn echo_round_trips_stdout() {
        let out = run("echo hello there", "10").unwrap();
        assert_eq!(out.body, "hello there");
        let (value, status) = exit_status(&out);
        assert_eq!(value, "exited 0");
        assert_eq!(status, Some(RowStatus::Good));
        // No stderr section when the command wrote nothing to it.
        assert!(!out.sections.iter().any(|s| s.title == "Standard error"));
    }

    #[test]
    fn non_zero_exit_is_marked_bad() {
        let out = run("exit 3", "10").unwrap();
        let (value, status) = exit_status(&out);
        assert_eq!(value, "exited 3");
        assert_eq!(status, Some(RowStatus::Bad));
    }

    #[test]
    fn stderr_is_captured_and_becomes_the_body_when_stdout_empty() {
        let out = run("echo oops 1>&2", "10").unwrap();
        // stdout empty → the body falls back to stderr.
        assert_eq!(out.body, "oops");
        let stderr = out.sections.iter().find(|s| s.title == "Standard error").expect("stderr section");
        assert_eq!(stderr.rows[0].value, "oops");
        // Command still succeeded.
        assert_eq!(exit_status(&out).1, Some(RowStatus::Good));
    }

    #[test]
    fn timeout_kills_a_slow_command() {
        let start = Instant::now();
        let out = run("sleep 60", "1").unwrap();
        // The kill lands within a couple of seconds, nowhere near the 60s sleep.
        assert!(start.elapsed() < Duration::from_secs(10), "timeout did not kill promptly");
        let (value, status) = exit_status(&out);
        assert!(value.contains("timed out"), "unexpected status: {value}");
        assert_eq!(status, Some(RowStatus::Bad));
    }

    #[test]
    fn empty_command_is_rejected() {
        assert!(matches!(run("   ", "10"), Err(ToolError::NoInput)));
    }

    #[test]
    fn read_capped_truncates_and_flags() {
        let big = vec![b'x'; MAX_STREAM + 100];
        let (kept, truncated) = read_capped(&big[..]);
        assert_eq!(kept.len(), MAX_STREAM);
        assert!(truncated);
    }
}
