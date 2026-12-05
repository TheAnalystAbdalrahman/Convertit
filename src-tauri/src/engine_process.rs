//! Runs a verified local engine (FFprobe, later FFmpeg) with hard limits (#14, #16).
//!
//! The caller supplies an absolute program path and a fixed argument vector; nothing
//! here comes from the webview. A run ends in one of three ways: the engine exits,
//! the time limit passes, or its output grows past the cap. In the last two cases
//! the process is killed and reaped before returning, so no engine is left running.

use std::ffi::OsString;
use std::fmt;
use std::io::{self, Read};
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

const POLL_INTERVAL: Duration = Duration::from_millis(10);
const READ_CHUNK: usize = 8 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    pub timeout: Duration,
    pub max_stdout: usize,
    pub max_stderr: usize,
}

#[derive(Debug)]
pub struct EngineOutput {
    /// A nonzero exit is returned as-is; the caller decides what it means.
    pub status: ExitStatus,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunError {
    /// Engine paths must be absolute, verified paths.
    RelativeProgram,
    Spawn(io::ErrorKind),
    Wait(io::ErrorKind),
    TimedOut,
    OutputTooLarge,
}

impl fmt::Display for RunError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::RelativeProgram => f.write_str("The media engine path is not absolute."),
            Self::Spawn(io::ErrorKind::NotFound) => f.write_str("The media engine is missing."),
            Self::Spawn(kind) => write!(f, "The media engine could not start ({kind})."),
            Self::Wait(kind) => write!(f, "The media engine could not be monitored ({kind})."),
            Self::TimedOut => f.write_str("The media engine took too long and was stopped."),
            Self::OutputTooLarge => {
                f.write_str("The media engine returned too much output and was stopped.")
            }
        }
    }
}

impl std::error::Error for RunError {}

/// Runs `program` with `args`, enforcing `limits`. Stdin is closed.
pub fn run_engine(
    program: &Path,
    args: &[OsString],
    limits: &Limits,
) -> Result<EngineOutput, RunError> {
    if !program.is_absolute() {
        return Err(RunError::RelativeProgram);
    }
    let mut command = Command::new(program);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // Keeps a console window from flashing up behind the GUI app.
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = command
        .spawn()
        .map_err(|error| RunError::Spawn(error.kind()))?;

    let over_limit = Arc::new(AtomicBool::new(false));
    let stdout = child
        .stdout
        .take()
        .map(|pipe| read_bounded(pipe, limits.max_stdout, Arc::clone(&over_limit)));
    let stderr = child
        .stderr
        .take()
        .map(|pipe| read_bounded(pipe, limits.max_stderr, Arc::clone(&over_limit)));

    let outcome = wait_with_deadline(&mut child, limits.timeout, &over_limit);
    if outcome.is_err() {
        // Kill, then wait so the process is reaped and its pipes close.
        let _ = child.kill();
        let _ = child.wait();
    }
    let stdout = join(stdout);
    let stderr = join(stderr);
    let status = outcome?;
    if over_limit.load(Ordering::Acquire) {
        return Err(RunError::OutputTooLarge);
    }
    Ok(EngineOutput {
        status,
        stdout,
        stderr,
    })
}

fn wait_with_deadline(
    child: &mut Child,
    timeout: Duration,
    over_limit: &AtomicBool,
) -> Result<ExitStatus, RunError> {
    let deadline = Instant::now() + timeout;
    loop {
        if over_limit.load(Ordering::Acquire) {
            return Err(RunError::OutputTooLarge);
        }
        match child.try_wait() {
            Ok(Some(status)) => return Ok(status),
            Ok(None) if Instant::now() >= deadline => return Err(RunError::TimedOut),
            Ok(None) => thread::sleep(POLL_INTERVAL),
            Err(error) => return Err(RunError::Wait(error.kind())),
        }
    }
}

/// Reads a pipe on its own thread so neither pipe can fill up and block the engine.
/// Past `limit` it flags the run and stops reading; the engine is then killed.
fn read_bounded(
    mut pipe: impl Read + Send + 'static,
    limit: usize,
    over_limit: Arc<AtomicBool>,
) -> JoinHandle<Vec<u8>> {
    thread::spawn(move || {
        let mut collected = Vec::new();
        let mut chunk = [0u8; READ_CHUNK];
        loop {
            match pipe.read(&mut chunk) {
                Ok(0) => break,
                Ok(read) if collected.len() + read > limit => {
                    over_limit.store(true, Ordering::Release);
                    break;
                }
                Ok(read) => collected.extend_from_slice(&chunk[..read]),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(_) => break,
            }
        }
        collected
    })
}

fn join(reader: Option<JoinHandle<Vec<u8>>>) -> Vec<u8> {
    reader
        .and_then(|handle| handle.join().ok())
        .unwrap_or_default()
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn cmd() -> PathBuf {
        let root = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
        PathBuf::from(root).join("System32").join("cmd.exe")
    }

    fn ping() -> PathBuf {
        cmd().with_file_name("PING.EXE")
    }

    fn args(list: &[&str]) -> Vec<OsString> {
        list.iter().map(OsString::from).collect()
    }

    const ROOMY: Limits = Limits {
        timeout: Duration::from_secs(20),
        max_stdout: 64 * 1024,
        max_stderr: 64 * 1024,
    };

    #[test]
    fn captures_output_and_exit_status() {
        let out = run_engine(
            &cmd(),
            &args(&["/C", "echo hello& echo oops 1>&2& exit 3"]),
            &ROOMY,
        )
        .unwrap();
        assert_eq!(out.status.code(), Some(3));
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "hello");
        assert_eq!(String::from_utf8_lossy(&out.stderr).trim(), "oops");
    }

    #[test]
    fn kills_and_reaps_an_engine_that_runs_too_long() {
        let limits = Limits {
            timeout: Duration::from_millis(300),
            ..ROOMY
        };
        let started = Instant::now();
        // Without the kill this would run for about 30 seconds.
        let result = run_engine(&ping(), &args(&["-n", "31", "127.0.0.1"]), &limits);
        assert_eq!(result.unwrap_err(), RunError::TimedOut);
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    #[test]
    fn stops_an_engine_that_prints_too_much() {
        for (script, limits) in [
            (
                "for /L %i in (1,1,200000) do @echo 0123456789",
                Limits {
                    max_stdout: 4096,
                    ..ROOMY
                },
            ),
            (
                "for /L %i in (1,1,200000) do @echo 0123456789 1>&2",
                Limits {
                    max_stderr: 4096,
                    ..ROOMY
                },
            ),
        ] {
            let started = Instant::now();
            let result = run_engine(&cmd(), &args(&["/C", script]), &limits);
            assert_eq!(result.unwrap_err(), RunError::OutputTooLarge, "{script}");
            assert!(started.elapsed() < Duration::from_secs(10));
        }
    }

    #[test]
    fn output_exactly_at_the_cap_is_kept() {
        // `echo 12345678` prints 10 bytes with CRLF.
        let limits = Limits {
            max_stdout: 10,
            ..ROOMY
        };
        let out = run_engine(&cmd(), &args(&["/C", "echo 12345678"]), &limits).unwrap();
        assert_eq!(out.stdout, b"12345678\r\n");
    }

    #[test]
    fn rejects_relative_and_missing_programs() {
        let result = run_engine(Path::new("ffprobe.exe"), &[], &ROOMY);
        assert_eq!(result.unwrap_err(), RunError::RelativeProgram);
        let missing = cmd().with_file_name("convertit-missing-engine.exe");
        let result = run_engine(&missing, &[], &ROOMY);
        assert_eq!(
            result.unwrap_err(),
            RunError::Spawn(io::ErrorKind::NotFound)
        );
    }

    /// Runs the real development engine when `CONVERTIT_FFPROBE` is set; skipped otherwise.
    #[test]
    fn runs_the_dev_ffprobe() {
        let Some(ffprobe) = std::env::var_os("CONVERTIT_FFPROBE") else {
            eprintln!("skipped: CONVERTIT_FFPROBE is not set");
            return;
        };
        let out = run_engine(
            Path::new(&ffprobe),
            &args(&["-hide_banner", "-version"]),
            &ROOMY,
        )
        .unwrap();
        assert!(out.status.success());
        assert!(out.stdout.starts_with(b"ffprobe version"));
    }
}
