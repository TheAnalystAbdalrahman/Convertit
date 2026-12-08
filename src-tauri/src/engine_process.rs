//! Runs a verified local engine (FFprobe, later FFmpeg) with bounded time and output (#14, #16).
//!
//! The caller supplies an absolute program path and a fixed argument vector. Nothing here
//! comes from the webview, and no shell is involved. Stdin is closed, or holds only a small
//! input given up front (see "Input"), both pipes are read in turn on the calling thread,
//! output exactly at a cap is kept, and a nonzero exit is returned as `Ok` with that status.
//!
//! # Supported process scope
//!
//! The runner supervises one process: the direct child it starts. It is meant for engines
//! that start no processes of their own. That is the expected behaviour of FFprobe and FFmpeg
//! with Convertit's fixed arguments, but it must still be confirmed with the approved builds.
//!
//! Before the first engine starts, Convertit puts itself in a Job Object that ends every
//! process in it when the job's last handle closes. Only Convertit holds that handle, for its
//! whole life. A process created from inside a job joins it as part of being created, so
//! every engine is in the job from its first instruction, and ends when Convertit ends, even
//! in a crash. An engine therefore never writes an output after the app that recorded it is
//! gone. Processes started with `CREATE_BREAKAWAY_FROM_JOB`, such as File Explorer for "Show
//! in folder", stay out. If Convertit cannot join such a job, no engine is started.
//!
//! # Time
//!
//! - The limit, `limits.timeout`, starts once the engine process has been created. Creating
//!   the pipes and the process is not part of it.
//! - A result counts only if it is observed before the deadline. The runner first checks
//!   the pipes and the engine, then reads the clock. If that reading is at or past the
//!   deadline, the run is [`RunError::TimedOut`], whatever was observed. So a zero limit
//!   always times out.
//! - Success means the engine exited and both pipes reached end of file within their caps.
//! - The deadline is checked on every pass of the polling loop, including while the engine
//!   writes without pause, because each pass reads at most one bounded chunk per pipe.
//! - Any failure after the engine starts is followed by cleanup with its own budget,
//!   [`CLEANUP_BUDGET`]. Cleanup closes the read ends at once, then terminates and reaps the
//!   engine. A call therefore returns within about `limits.timeout + CLEANUP_BUDGET`. A
//!   failed termination, a failed reap, and an engine still running after the budget are
//!   each reported as a separate error, in place of the original cause.
//!
//! # Output pipes
//!
//! Each stream gets a local byte-mode named pipe created for one run. The engine gets a
//! write end for ordinary synchronous I/O. This process keeps the only handle to the read
//! end, created in nonblocking-wait mode (`PIPE_NOWAIT`). The calling thread polls both read
//! ends with synchronous `ReadFile` calls, which return at once when nothing is ready, and
//! sleeps for [`POLL_INTERVAL`] only after a pass that read nothing. This is periodic
//! polling for one or a few local runs at a time. There are no helper threads, no
//! overlapped I/O and nothing to cancel, so closing a read end releases it completely.
//!
//! # Input
//!
//! [`run_engine_fed`] gives the engine a few bytes on stdin, such as a password that must
//! not appear in its arguments. Before the engine starts, the whole input is written into the
//! buffer of a local byte-mode named pipe created for the run, in nonblocking-wait mode, and
//! this process's write end is closed, so the engine reads the input and then end of file.
//! The input must fit in the pipe's buffer at once ([`MAX_INPUT`]); a larger one is refused
//! before anything is created. Nothing waits on the engine to read it, so the polling loop
//! below is unchanged, and an engine that never reads its input is unaffected by it.
//!
//! # Watching a run
//!
//! [`run_engine_watched`] also hands each new piece of stdout to a [`Watch`] as soon as it is
//! read, and asks the watch on every pass whether the run was cancelled. A cancelled run is
//! stopped and cleaned up like a timed-out one and ends as [`RunError::Cancelled`]. FFmpeg
//! progress (#15, #16) arrives this way. Cancellation is seen within one polling pass, and
//! a watch that is already cancelled stops the run before anything is created. If a watch
//! panics, the engine is stopped and reaped before the panic continues.
//!
//! # Not provided
//!
//! - A descendant of the engine is not stopped when its run ends, only when Convertit does.
//!   If one keeps a pipe open, the run cannot reach end of file and ends as
//!   [`RunError::TimedOut`]. Cleanup still closes the read end, so the descendant then sees a
//!   broken pipe. Nothing of the run is left waiting on it.

use std::ffi::OsString;
use std::fmt;
use std::io;
use std::path::Path;
use std::process::{Child, ExitStatus};
use std::thread;
use std::time::{Duration, Instant};

/// How long to sleep after a pass that found nothing to do.
const POLL_INTERVAL: Duration = Duration::from_millis(10);

/// Budget for cleanup after a run fails: closing the read ends, terminating and reaping.
pub const CLEANUP_BUDGET: Duration = Duration::from_secs(2);

/// The most input [`run_engine_fed`] gives an engine: well within the input pipe's buffer.
pub const MAX_INPUT: usize = 16 * 1024;

/// Observes a run while it happens. Both methods are called on the supervising thread.
pub trait Watch {
    /// New stdout bytes, in order, right after they are read. They are also kept in
    /// [`EngineOutput::stdout`], within the same cap.
    fn stdout(&mut self, _new: &[u8]) {}
    /// Returning `true` stops the engine; the run ends as [`RunError::Cancelled`].
    fn cancelled(&self) -> bool {
        false
    }
}

/// A watch that observes nothing.
pub struct NoWatch;

impl Watch for NoWatch {}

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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stream {
    Stdout,
    Stderr,
}

impl fmt::Display for Stream {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Stdout => "output",
            Self::Stderr => "error output",
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunError {
    /// Engine paths must be absolute, verified paths.
    RelativeProgram,
    /// The timeout plus the cleanup budget cannot be represented.
    InvalidLimits,
    /// The pipes could not be created, or the input could not be written to its pipe.
    Pipe(io::ErrorKind),
    /// The input is larger than [`MAX_INPUT`].
    InputTooLarge,
    Spawn(io::ErrorKind),
    /// Waiting for, or checking on, the running engine failed.
    Wait(io::ErrorKind),
    TimedOut,
    /// The watch asked for the run to stop.
    Cancelled,
    OutputTooLarge,
    /// Reading a pipe failed. Output is never returned as partial success.
    Capture(Stream, io::ErrorKind),
    /// Termination failed, and the engine was not seen to exit within the budget.
    /// It may still be running.
    Terminate(io::ErrorKind),
    /// Termination was requested, but the exit status could not be collected.
    Reap(io::ErrorKind),
    /// Termination was reported, but the engine was not seen to exit within the budget.
    StillRunning,
    /// This platform has no runner yet.
    #[cfg(not(windows))]
    Unsupported,
}

impl fmt::Display for RunError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::RelativeProgram => f.write_str("The media engine path is not absolute."),
            Self::InvalidLimits => f.write_str("The media engine time limit is too large."),
            Self::InputTooLarge => f.write_str("The media engine input is too large."),
            Self::Pipe(kind) => {
                write!(
                    f,
                    "The media engine output could not be connected ({kind})."
                )
            }
            Self::Spawn(io::ErrorKind::NotFound) => f.write_str("The media engine is missing."),
            Self::Spawn(kind) => write!(f, "The media engine could not start ({kind})."),
            Self::Wait(kind) => write!(f, "The media engine could not be monitored ({kind})."),
            Self::TimedOut => f.write_str("The media engine took too long and was stopped."),
            Self::Cancelled => f.write_str("The media engine was stopped as requested."),
            Self::OutputTooLarge => {
                f.write_str("The media engine returned too much output and was stopped.")
            }
            Self::Capture(stream, kind) => {
                write!(f, "Reading the media engine {stream} failed ({kind}).")
            }
            Self::Terminate(kind) => {
                write!(
                    f,
                    "The media engine could not be stopped ({kind}) and may still run."
                )
            }
            Self::Reap(kind) => {
                write!(
                    f,
                    "The media engine exit could not be confirmed after stopping ({kind})."
                )
            }
            Self::StillRunning => f.write_str("The media engine did not exit after being stopped."),
            #[cfg(not(windows))]
            Self::Unsupported => f.write_str("Media engines cannot run on this platform yet."),
        }
    }
}

impl std::error::Error for RunError {}

/// Runs `program` with `args`, enforcing `limits`. Stdin is closed.
///
/// See the module documentation for the supported process scope and time bound.
// The app itself runs engines through `run_engine_watched`; tests use this shorthand.
#[cfg_attr(not(test), allow(dead_code))]
pub fn run_engine(
    program: &Path,
    args: &[OsString],
    limits: &Limits,
) -> Result<EngineOutput, RunError> {
    run_engine_watched(program, args, limits, &mut NoWatch)
}

/// Like [`run_engine`], and also reports stdout to `watch` as it arrives and stops the
/// engine when `watch` reports cancellation.
pub fn run_engine_watched(
    program: &Path,
    args: &[OsString],
    limits: &Limits,
    watch: &mut dyn Watch,
) -> Result<EngineOutput, RunError> {
    run_engine_fed(program, args, &[], limits, watch)
}

/// Like [`run_engine_watched`], and also gives the engine `input` on stdin, followed by end
/// of file; empty `input` closes stdin. See "Input" in the module documentation.
pub fn run_engine_fed(
    program: &Path,
    args: &[OsString],
    input: &[u8],
    limits: &Limits,
    watch: &mut dyn Watch,
) -> Result<EngineOutput, RunError> {
    if !program.is_absolute() {
        return Err(RunError::RelativeProgram);
    }
    if input.len() > MAX_INPUT {
        return Err(RunError::InputTooLarge);
    }
    // Reject limits whose deadline plus cleanup budget cannot be represented, before
    // anything is created.
    limits
        .timeout
        .checked_add(CLEANUP_BUDGET)
        .and_then(|total| Instant::now().checked_add(total))
        .ok_or(RunError::InvalidLimits)?;
    if watch.cancelled() {
        return Err(RunError::Cancelled);
    }
    native::run(program, args, input, limits, watch)
}

/// The one rule for ending supervision. `now` must be read after everything reported in
/// `failure` and `finished` was observed. Nothing observed at or past the deadline is
/// accepted, so a zero limit always times out.
fn verdict(
    failure: Option<RunError>,
    finished: Option<ExitStatus>,
    now: Instant,
    deadline: Instant,
) -> Option<Result<ExitStatus, RunError>> {
    if now >= deadline {
        return Some(Err(RunError::TimedOut));
    }
    match failure {
        Some(failure) => Some(Err(failure)),
        None => finished.map(Ok),
    }
}

/// Appends `chunk` unless that would exceed `limit`. Output exactly at the cap is kept.
/// Returns `false` on overflow. Callers keep `collected.len() <= limit`.
fn append_capped(collected: &mut Vec<u8>, chunk: &[u8], limit: usize) -> bool {
    if chunk.len() > limit.saturating_sub(collected.len()) {
        return false;
    }
    collected.extend_from_slice(chunk);
    true
}

/// The two process operations used for cleanup, so their failures can be tested.
trait Stoppable {
    fn kill(&mut self) -> io::Result<()>;
    fn try_wait(&mut self) -> io::Result<Option<ExitStatus>>;
}

impl Stoppable for Child {
    fn kill(&mut self) -> io::Result<()> {
        Child::kill(self)
    }

    fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        Child::try_wait(self)
    }
}

/// Terminates the process and waits until `budget_end` for its exit status. It never
/// waits without a bound.
fn stop(process: &mut impl Stoppable, budget_end: Instant) -> Result<(), RunError> {
    let killed = process.kill().map_err(|error| error.kind());
    loop {
        match process.try_wait() {
            Ok(Some(_)) => return Ok(()),
            Ok(None) => {}
            Err(error) => {
                return Err(match killed {
                    Err(kind) => RunError::Terminate(kind),
                    Ok(()) => RunError::Reap(error.kind()),
                });
            }
        }
        let now = Instant::now();
        if now >= budget_end {
            return Err(match killed {
                Err(kind) => RunError::Terminate(kind),
                Ok(()) => RunError::StillRunning,
            });
        }
        thread::sleep(POLL_INTERVAL.min(budget_end - now));
    }
}

#[cfg(not(windows))]
mod native {
    use super::{EngineOutput, Limits, RunError, Watch};
    use std::ffi::OsString;
    use std::path::Path;

    pub(super) fn run(
        _: &Path,
        _: &[OsString],
        _: &[u8],
        _: &Limits,
        _: &mut dyn Watch,
    ) -> Result<EngineOutput, RunError> {
        Err(RunError::Unsupported)
    }
}

/// The engine runs as a direct child. Its output goes to named pipes whose read ends are in
/// nonblocking-wait mode and are polled with synchronous reads on the calling thread.
#[cfg(windows)]
mod native {
    use super::{
        CLEANUP_BUDGET, EngineOutput, Limits, POLL_INTERVAL, RunError, Stream, Watch,
        append_capped, stop, verdict,
    };
    use std::ffi::OsString;
    use std::hash::{BuildHasher, RandomState};
    use std::io;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use std::os::windows::process::CommandExt;
    use std::panic::{self, AssertUnwindSafe};
    use std::path::Path;
    use std::process::{Child, Command, ExitStatus, Stdio};
    use std::ptr;
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::thread;
    use std::time::Instant;

    use windows_sys::Win32::Foundation::{
        ERROR_BROKEN_PIPE, ERROR_NO_DATA, GENERIC_READ, GENERIC_WRITE, GetLastError, HANDLE,
        INVALID_HANDLE_VALUE,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_FLAG_FIRST_PIPE_INSTANCE, OPEN_EXISTING, PIPE_ACCESS_INBOUND,
        PIPE_ACCESS_OUTBOUND, ReadFile, WriteFile,
    };
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_BREAKAWAY_OK,
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JobObjectExtendedLimitInformation, SetInformationJobObject,
    };
    use windows_sys::Win32::System::Pipes::{
        CreateNamedPipeW, PIPE_NOWAIT, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS,
        PIPE_TYPE_BYTE,
    };
    use windows_sys::Win32::System::Threading::{CREATE_NO_WINDOW, GetCurrentProcess};

    /// The most read from one pipe in one pass.
    const READ_CHUNK: usize = 8 * 1024;
    /// Inbound buffer size requested for each pipe.
    const PIPE_BUFFER: u32 = 64 * 1024;

    pub(super) fn run(
        program: &Path,
        args: &[OsString],
        input: &[u8],
        limits: &Limits,
        watch: &mut dyn Watch,
    ) -> Result<EngineOutput, RunError> {
        contain_engines()?;
        let stdin = if input.is_empty() {
            Stdio::null()
        } else {
            Stdio::from(input_pipe(input)?)
        };
        let (stdout, stdout_writer) = OutputPipe::create(Stream::Stdout, limits.max_stdout)?;
        let (stderr, stderr_writer) = OutputPipe::create(Stream::Stderr, limits.max_stderr)?;
        let mut pipes = [stdout, stderr];

        let mut command = Command::new(program);
        command
            .args(args)
            .stdin(stdin)
            .stdout(Stdio::from(stdout_writer))
            .stderr(Stdio::from(stderr_writer))
            // Keeps a console window from flashing up behind the GUI app.
            .creation_flags(CREATE_NO_WINDOW);
        let spawned = command.spawn();
        // Close this process's write ends, so end of file follows the engine's own exit.
        drop(command);
        let mut child = spawned.map_err(|error| RunError::Spawn(error.kind()))?;

        // The limit starts now that the engine exists.
        let mut exit = None;
        // The watch is the caller's code. If it panics, stop the engine before unwinding.
        let supervised = panic::catch_unwind(AssertUnwindSafe(|| {
            Instant::now()
                .checked_add(limits.timeout)
                .ok_or(RunError::InvalidLimits)
                .and_then(|deadline| supervise(&mut child, &mut exit, &mut pipes, deadline, watch))
        }));
        let outcome = match supervised {
            Ok(outcome) => outcome,
            Err(payload) => {
                clean_up(&mut child, exit.is_some(), pipes, RunError::Cancelled);
                panic::resume_unwind(payload);
            }
        };
        match outcome {
            Ok(status) => {
                let [stdout, stderr] = pipes;
                Ok(EngineOutput {
                    status,
                    stdout: stdout.collected,
                    stderr: stderr.collected,
                })
            }
            Err(cause) => Err(clean_up(&mut child, exit.is_some(), pipes, cause)),
        }
    }

    /// Puts this process in the job that ends engines with it, once. A failure is kept, so
    /// no engine ever starts outside the job. See "Supported process scope".
    fn contain_engines() -> Result<(), RunError> {
        static JOB: OnceLock<Result<OwnedHandle, io::ErrorKind>> = OnceLock::new();
        JOB.get_or_init(|| app_job().map_err(|error| error.kind()))
            .as_ref()
            .map(drop)
            .map_err(|&kind| RunError::Spawn(kind))
    }

    fn app_job() -> io::Result<OwnedHandle> {
        // SAFETY: no security attributes and no name: a new, unnamed job whose handle
        // cannot be inherited, so no child can keep the job alive.
        let handle = unsafe { CreateJobObjectW(ptr::null(), ptr::null()) };
        if handle.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: the handle was just created and nothing else owns it.
        let job = unsafe { OwnedHandle::from_raw_handle(handle) };
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags =
            JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_BREAKAWAY_OK;
        // SAFETY: `limits` is a complete JOBOBJECT_EXTENDED_LIMIT_INFORMATION that outlives the
        // call, and the job handle is open.
        let set = unsafe {
            SetInformationJobObject(
                job.as_raw_handle(),
                JobObjectExtendedLimitInformation,
                (&raw const limits).cast(),
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        };
        // SAFETY: the job handle is open; the pseudo handle of this process needs no closing.
        if set == 0
            || unsafe { AssignProcessToJobObject(job.as_raw_handle(), GetCurrentProcess()) } == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(job)
    }

    /// Waits for the engine to exit and both pipes to end, or for the first failure.
    /// Each pass reads at most one chunk from each pipe, checks the engine, and then
    /// applies [`verdict`]. So the deadline is checked every pass, even while the engine
    /// writes without pause. It sleeps only after a pass that read nothing. Records the
    /// exit status in `exit` once seen. New stdout goes to `watch` after each pass, and a
    /// cancellation it reports is a failure like any other.
    fn supervise(
        child: &mut Child,
        exit: &mut Option<ExitStatus>,
        pipes: &mut [OutputPipe; 2],
        deadline: Instant,
        watch: &mut dyn Watch,
    ) -> Result<ExitStatus, RunError> {
        let mut reported = 0;
        loop {
            let mut read_any = false;
            let mut failure = watch.cancelled().then_some(RunError::Cancelled);
            for pipe in pipes.iter_mut().filter(|_| failure.is_none()) {
                match pipe.poll() {
                    Ok(Poll::Read) => read_any = true,
                    Ok(Poll::Empty | Poll::Ended) => {}
                    Err(error) => {
                        failure = Some(error);
                        break;
                    }
                }
            }
            let stdout = &pipes[0].collected;
            if failure.is_none() && stdout.len() > reported {
                watch.stdout(&stdout[reported..]);
                reported = stdout.len();
            }
            if failure.is_none() && watch.cancelled() {
                failure = Some(RunError::Cancelled);
            }
            if failure.is_none() && exit.is_none() {
                match child.try_wait() {
                    Ok(status) => *exit = status,
                    Err(error) => failure = Some(RunError::Wait(error.kind())),
                }
            }
            let finished = exit.filter(|_| pipes.iter().all(|pipe| pipe.ended));
            let now = Instant::now();
            if let Some(outcome) = verdict(failure, finished, now, deadline) {
                return outcome;
            }
            if !read_any {
                // `verdict` returned nothing, so `now` is before the deadline.
                thread::sleep(POLL_INTERVAL.min(deadline - now));
            }
        }
    }

    /// Cleanup after a failure, within its own budget. The read ends are closed first, so
    /// a writer still holding a pipe gets a broken pipe instead of blocking. The engine is
    /// then terminated and reaped, unless its exit was already seen. A termination or reap
    /// failure takes precedence over `cause`, because the engine may still be running.
    fn clean_up(
        child: &mut Child,
        exited: bool,
        pipes: [OutputPipe; 2],
        cause: RunError,
    ) -> RunError {
        let now = Instant::now();
        let budget_end = now.checked_add(CLEANUP_BUDGET).unwrap_or(now);
        drop(pipes);
        let stopped = if exited {
            Ok(())
        } else {
            stop(child, budget_end)
        };
        stopped.err().unwrap_or(cause)
    }

    fn error_kind(code: u32) -> io::ErrorKind {
        io::Error::from_raw_os_error(code as i32).kind()
    }

    /// Takes ownership of a handle just returned by a Win32 call, or returns that call's error.
    fn owned(handle: HANDLE) -> io::Result<OwnedHandle> {
        if handle.is_null() || handle == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: the handle was just returned open by a Win32 call, and nothing else owns it.
        Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
    }

    /// Creates a pipe holding all of `input`, and returns the engine's read end. The write end
    /// is closed before this returns, so the engine reads `input` and then end of file.
    fn input_pipe(input: &[u8]) -> Result<OwnedHandle, RunError> {
        let failed = |error: io::Error| RunError::Pipe(error.kind());
        let name = pipe_name();
        // SAFETY: as in `OutputPipe::create`, with the directions swapped. PIPE_NOWAIT makes
        // the write below return at once with what fit in the buffer, instead of waiting for
        // the engine to read.
        let write = owned(unsafe {
            CreateNamedPipeW(
                name.as_ptr(),
                PIPE_ACCESS_OUTBOUND | FILE_FLAG_FIRST_PIPE_INSTANCE,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_NOWAIT | PIPE_REJECT_REMOTE_CLIENTS,
                1,
                PIPE_BUFFER,
                0,
                0,
                ptr::null(),
            )
        })
        .map_err(failed)?;
        // SAFETY: as in `OutputPipe::create`. The read end is opened for ordinary synchronous
        // I/O, as the engine expects.
        let reader = owned(unsafe {
            CreateFileW(
                name.as_ptr(),
                GENERIC_READ,
                0,
                ptr::null(),
                OPEN_EXISTING,
                0,
                ptr::null_mut(),
            )
        })
        .map_err(failed)?;
        let mut written = 0u32;
        // SAFETY: the handle is open and was not opened for overlapped I/O, so a null
        // OVERLAPPED makes this a synchronous write that has finished when the call returns.
        // `input` is at most MAX_INPUT bytes, so its length fits in a u32, and `written` is a
        // valid out-parameter.
        let wrote = unsafe {
            WriteFile(
                write.as_raw_handle(),
                input.as_ptr(),
                input.len() as u32,
                &mut written,
                ptr::null_mut(),
            )
        };
        if wrote == 0 {
            return Err(failed(io::Error::last_os_error()));
        }
        if written as usize != input.len() {
            return Err(RunError::Pipe(io::ErrorKind::WriteZero));
        }
        // What was written stays in the pipe for the engine to read.
        drop(write);
        Ok(reader)
    }

    /// A fresh local pipe name that is hard to guess, as NUL-terminated UTF-16.
    fn pipe_name() -> Vec<u16> {
        static SERIAL: AtomicU64 = AtomicU64::new(0);
        let serial = SERIAL.fetch_add(1, Ordering::Relaxed);
        let salt = RandomState::new().hash_one(serial);
        let process = std::process::id();
        let name = format!(r"\\.\pipe\convertit-engine-{process}-{serial}-{salt:016x}");
        name.encode_utf16().chain([0]).collect()
    }

    /// What one poll of a pipe found.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Poll {
        /// Bytes were read and kept.
        Read,
        /// Nothing was ready.
        Empty,
        /// The write end closed and everything written was read.
        Ended,
    }

    /// One output stream: the read end of its pipe and the bytes read so far.
    struct OutputPipe {
        stream: Stream,
        limit: usize,
        collected: Vec<u8>,
        ended: bool,
        /// The only handle to the read end. It is in nonblocking-wait mode and never has
        /// overlapped I/O, so dropping it closes it at once and leaves nothing behind.
        read: OwnedHandle,
    }

    impl OutputPipe {
        /// Creates the pipe for one stream. Returns the read side and the engine's write end.
        fn create(stream: Stream, limit: usize) -> Result<(Self, OwnedHandle), RunError> {
            let failed = |error: io::Error| RunError::Pipe(error.kind());
            let name = pipe_name();
            // SAFETY: `name` is NUL-terminated UTF-16 that outlives the call. Null security
            // attributes give a handle that is not inherited. FILE_FLAG_FIRST_PIPE_INSTANCE
            // makes the call fail if the name already exists. With one instance allowed,
            // no other client can connect once ours has. PIPE_NOWAIT applies to this read end
            // only. The write end opened below is in the default blocking-wait mode.
            let read = owned(unsafe {
                CreateNamedPipeW(
                    name.as_ptr(),
                    PIPE_ACCESS_INBOUND | FILE_FLAG_FIRST_PIPE_INSTANCE,
                    PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_NOWAIT | PIPE_REJECT_REMOTE_CLIENTS,
                    1,
                    0,
                    PIPE_BUFFER,
                    0,
                    ptr::null(),
                )
            })
            .map_err(failed)?;
            // SAFETY: as above. The write end is opened for ordinary synchronous I/O, as
            // the engine expects. It is not inherited. The standard library duplicates it as
            // inheritable only for the spawn.
            let writer = owned(unsafe {
                CreateFileW(
                    name.as_ptr(),
                    GENERIC_WRITE,
                    0,
                    ptr::null(),
                    OPEN_EXISTING,
                    0,
                    ptr::null_mut(),
                )
            })
            .map_err(failed)?;
            let pipe = Self {
                stream,
                limit,
                collected: Vec::new(),
                ended: false,
                read,
            };
            Ok((pipe, writer))
        }

        /// Reads at most one chunk. The read is synchronous, and it returns at once because
        /// the read end is in nonblocking-wait mode: with nothing written yet, ReadFile fails
        /// with ERROR_NO_DATA. Once the write end has closed and everything written was
        /// read, it fails with ERROR_BROKEN_PIPE, which is end of file.
        fn poll(&mut self) -> Result<Poll, RunError> {
            if self.ended {
                return Ok(Poll::Ended);
            }
            let mut buffer = [0u8; READ_CHUNK];
            let mut count = 0u32;
            // SAFETY: the handle is open and was not opened for overlapped I/O, so a null
            // OVERLAPPED makes this a synchronous read that has finished when the call
            // returns. `buffer` holds READ_CHUNK bytes and `count` is a valid out-parameter.
            let read = unsafe {
                ReadFile(
                    self.read.as_raw_handle(),
                    buffer.as_mut_ptr(),
                    READ_CHUNK as u32,
                    &mut count,
                    ptr::null_mut(),
                )
            };
            if read == 0 {
                // SAFETY: reads this thread's last error, which ReadFile has just set.
                return match unsafe { GetLastError() } {
                    ERROR_NO_DATA => Ok(Poll::Empty),
                    ERROR_BROKEN_PIPE => {
                        self.ended = true;
                        Ok(Poll::Ended)
                    }
                    code => Err(RunError::Capture(self.stream, error_kind(code))),
                };
            }
            // A successful read of zero bytes is not end of file on a pipe.
            let chunk = &buffer[..(count as usize).min(READ_CHUNK)];
            if chunk.is_empty() {
                return Ok(Poll::Empty);
            }
            if append_capped(&mut self.collected, chunk, self.limit) {
                Ok(Poll::Read)
            } else {
                Err(RunError::OutputTooLarge)
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::fs::File;
        use std::io::Write;
        use std::time::Duration;

        /// Polls until the pipe ends or fails, sleeping between empty polls.
        fn drain(pipe: &mut OutputPipe) -> Result<Vec<u8>, RunError> {
            let give_up = Instant::now() + Duration::from_secs(5);
            loop {
                match pipe.poll()? {
                    Poll::Ended => return Ok(std::mem::take(&mut pipe.collected)),
                    Poll::Read => {}
                    Poll::Empty => thread::sleep(POLL_INTERVAL),
                }
                assert!(Instant::now() < give_up, "the pipe did not end");
            }
        }

        #[test]
        fn reads_to_end_of_file_with_an_exact_cap() {
            for (limit, expected) in [(3, Ok(b"abc".to_vec())), (2, Err(RunError::OutputTooLarge))]
            {
                let (mut pipe, writer) = OutputPipe::create(Stream::Stdout, limit).unwrap();
                // The temporary `File` closes the write end at the end of the statement.
                File::from(writer).write_all(b"abc").unwrap();
                assert_eq!(drain(&mut pipe), expected, "limit {limit}");
            }
        }

        #[test]
        fn a_closed_silent_writer_is_end_of_file() {
            let (mut pipe, writer) = OutputPipe::create(Stream::Stdout, 0).unwrap();
            drop(writer);
            assert_eq!(drain(&mut pipe), Ok(Vec::new()));
        }

        /// The test holds the write end open and silent, like a producer that never ends.
        /// Every poll must return at once, and closing the read end must break the pipe.
        #[test]
        fn a_held_open_silent_writer_never_blocks_a_poll() {
            let (mut pipe, writer) = OutputPipe::create(Stream::Stderr, 64).unwrap();
            let started = Instant::now();
            for _ in 0..100 {
                assert_eq!(pipe.poll(), Ok(Poll::Empty));
            }
            assert!(started.elapsed() < Duration::from_secs(1));

            drop(pipe);
            // The read end is closed, so the producer can no longer write.
            let error = File::from(writer).write_all(b"x").unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::BrokenPipe);
        }

        /// With more than one chunk ready, a poll still reads only one.
        #[test]
        fn one_poll_reads_at_most_one_chunk() {
            let (mut pipe, writer) = OutputPipe::create(Stream::Stdout, usize::MAX).unwrap();
            let mut writer = File::from(writer);
            writer.write_all(&[7; READ_CHUNK * 2]).unwrap();
            assert_eq!(pipe.poll(), Ok(Poll::Read));
            assert_eq!(pipe.collected.len(), READ_CHUNK);
            drop(writer);
            let rest = drain(&mut pipe).map(|bytes| bytes.len());
            assert_eq!(rest, Ok(READ_CHUNK * 2));
        }

        /// A read error other than "no data" or "broken pipe" is a typed capture failure,
        /// never end of file or partial success. Reading the write-only end makes one.
        #[test]
        fn a_read_error_is_a_capture_failure_not_end_of_file() {
            let (mut pipe, writer) = OutputPipe::create(Stream::Stderr, 64).unwrap();
            let read = std::mem::replace(&mut pipe.read, writer);
            let result = pipe.poll();
            let writer = std::mem::replace(&mut pipe.read, read);
            assert!(
                matches!(result, Err(RunError::Capture(Stream::Stderr, _))),
                "{result:?}"
            );
            assert!(!pipe.ended);
            assert!(pipe.collected.is_empty());
            drop(writer);
            drop(pipe);
        }
    }
}

/// Deadline, cap and cleanup tests that use no processes.
#[cfg(test)]
mod boundary_tests {
    use super::*;

    const WAIT: Duration = Duration::from_secs(5);

    #[test]
    fn caps_are_exact() {
        let mut collected = Vec::new();
        assert!(append_capped(&mut collected, &[7; 6], 10));
        assert!(append_capped(&mut collected, &[7; 4], 10));
        assert_eq!(collected, vec![7u8; 10]);
        assert!(!append_capped(&mut collected, &[7], 10));
        assert_eq!(collected.len(), 10);
        assert!(append_capped(&mut Vec::new(), &[], 0));
        assert!(!append_capped(&mut Vec::new(), &[7], 0));
    }

    #[test]
    fn a_result_counts_only_when_observed_before_the_deadline() {
        let start = Instant::now();
        let step = Duration::from_millis(10);
        let done = Some(exit_status());
        let timed_out = Some(Err(RunError::TimedOut));
        // A zero limit puts the deadline at the start, so nothing is ever accepted.
        let zero = start + Duration::ZERO;
        assert_eq!(verdict(None, done, start, zero), timed_out);
        assert_eq!(
            verdict(Some(RunError::OutputTooLarge), None, start, zero),
            timed_out
        );
        // Before, at and after a nonzero deadline.
        assert_eq!(
            verdict(None, done, start, start + step),
            Some(Ok(exit_status()))
        );
        assert_eq!(verdict(None, done, start + step, start + step), timed_out);
        assert_eq!(
            verdict(None, done, start + step * 2, start + step),
            timed_out
        );
        // A failure before the deadline is reported as itself, and nothing ends early.
        let too_large = Some(Err(RunError::OutputTooLarge));
        assert_eq!(
            verdict(Some(RunError::OutputTooLarge), done, start, start + step),
            too_large
        );
        assert_eq!(verdict(None, None, start, start + step), None);
    }

    /// A stand-in process whose termination and status checks can fail on demand.
    struct FakeProcess {
        kill_error: Option<io::ErrorKind>,
        wait_error: Option<io::ErrorKind>,
        exits: bool,
    }

    impl Stoppable for FakeProcess {
        fn kill(&mut self) -> io::Result<()> {
            self.kill_error.map_or(Ok(()), |kind| Err(kind.into()))
        }

        fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
            if let Some(kind) = self.wait_error {
                return Err(kind.into());
            }
            Ok(self.exits.then(exit_status))
        }
    }

    #[cfg(windows)]
    fn exit_status() -> ExitStatus {
        std::os::windows::process::ExitStatusExt::from_raw(1)
    }

    #[cfg(unix)]
    fn exit_status() -> ExitStatus {
        std::os::unix::process::ExitStatusExt::from_raw(0)
    }

    fn stop_fake(
        kill_error: Option<io::ErrorKind>,
        wait_error: Option<io::ErrorKind>,
        exits: bool,
    ) -> Result<(), RunError> {
        let mut process = FakeProcess {
            kill_error,
            wait_error,
            exits,
        };
        let started = Instant::now();
        let result = stop(&mut process, started + Duration::from_millis(200));
        assert!(started.elapsed() < WAIT);
        result
    }

    #[test]
    fn termination_and_reap_failures_are_distinct_and_bounded() {
        let denied = io::ErrorKind::PermissionDenied;
        let invalid = io::ErrorKind::InvalidInput;
        let kill_failed = Err(RunError::Terminate(denied));
        let reap_failed = Err(RunError::Reap(invalid));
        assert_eq!(stop_fake(None, None, true), Ok(()));
        // A failed kill does not matter if the process is seen to exit.
        assert_eq!(stop_fake(Some(denied), None, true), Ok(()));
        assert_eq!(stop_fake(Some(denied), None, false), kill_failed);
        assert_eq!(stop_fake(Some(denied), Some(invalid), false), kill_failed);
        assert_eq!(stop_fake(None, Some(invalid), false), reap_failed);
        assert_eq!(stop_fake(None, None, false), Err(RunError::StillRunning));
    }

    #[test]
    fn an_unrepresentable_timeout_is_rejected_before_spawning() {
        let limits = Limits {
            timeout: Duration::MAX,
            max_stdout: 1,
            max_stderr: 1,
        };
        // The program does not exist, so reaching the spawn would give `Spawn(NotFound)`.
        let program = std::env::temp_dir().join("convertit-missing-engine.exe");
        let result = run_engine(&program, &[], &limits);
        assert_eq!(result.unwrap_err(), RunError::InvalidLimits);
    }
}

/// Process-lifecycle tests with harmless system programs that always end on their own.
#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use std::panic;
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

    /// For Windows PowerShell, whose first start on a busy CI runner can take over 20 seconds.
    /// These tests check output and cleanup, not the deadline.
    const SLOW_START: Limits = Limits {
        timeout: Duration::from_secs(120),
        ..ROOMY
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

    fn findstr() -> PathBuf {
        cmd().with_file_name("findstr.exe")
    }

    /// `findstr "^"` copies every line of stdin to stdout and exits at end of file.
    #[test]
    fn an_engine_reads_its_input_then_end_of_file() {
        let input = "--first\nsecond line, with spaces  \n\u{645}\u{631}\u{62d}\u{628}\u{627}\n";
        let out = run_engine_fed(
            &findstr(),
            &args(&["^"]),
            input.as_bytes(),
            &ROOMY,
            &mut NoWatch,
        )
        .unwrap();
        assert_eq!(out.status.code(), Some(0));
        assert_eq!(out.stdout, input.as_bytes());
    }

    #[test]
    fn input_up_to_the_limit_is_given_whole_and_more_is_refused_before_anything_runs() {
        // Whole lines of 100 bytes, then one shorter line, to exactly MAX_INPUT bytes.
        let line = "x".repeat(99) + "\n";
        let mut input = line.repeat(MAX_INPUT / line.len());
        input += &"y".repeat(MAX_INPUT - input.len() - 1);
        input.push('\n');
        assert_eq!(input.len(), MAX_INPUT);
        let out = run_engine_fed(
            &findstr(),
            &args(&["^"]),
            input.as_bytes(),
            &ROOMY,
            &mut NoWatch,
        )
        .unwrap();
        assert_eq!(out.stdout, input.as_bytes());

        let too_much = vec![b'x'; MAX_INPUT + 1];
        let started = Instant::now();
        let result = run_engine_fed(
            &ping(),
            &args(&["-n", "11", "127.0.0.1"]),
            &too_much,
            &ROOMY,
            &mut NoWatch,
        );
        assert_eq!(result.unwrap_err(), RunError::InputTooLarge);
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn an_engine_that_never_reads_its_input_still_finishes() {
        let out = run_engine_fed(
            &cmd(),
            &args(&["/C", "echo done& exit 4"]),
            b"unread\n",
            &ROOMY,
            &mut NoWatch,
        )
        .unwrap();
        assert_eq!(out.status.code(), Some(4));
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "done");
    }

    #[test]
    fn without_input_stdin_is_closed() {
        // `findstr` reads stdin to its end; a closed stdin ends it at once with nothing.
        let out = run_engine_fed(&findstr(), &args(&["^"]), &[], &ROOMY, &mut NoWatch).unwrap();
        assert!(out.stdout.is_empty());
    }

    #[test]
    fn kills_and_reaps_an_engine_that_runs_too_long() {
        let limits = Limits {
            timeout: Duration::from_millis(300),
            ..ROOMY
        };
        let started = Instant::now();
        // Without the kill this would run for about 10 seconds, then end by itself.
        let result = run_engine(&ping(), &args(&["-n", "11", "127.0.0.1"]), &limits);
        assert_eq!(result.unwrap_err(), RunError::TimedOut);
        assert!(started.elapsed() < limits.timeout + CLEANUP_BUDGET);
    }

    /// The limit starts after the spawn, and nothing seen at or past the deadline counts,
    /// so even an engine that exits at once times out under a zero limit.
    #[test]
    fn a_zero_limit_never_accepts_success() {
        let limits = Limits {
            timeout: Duration::ZERO,
            ..ROOMY
        };
        let started = Instant::now();
        let result = run_engine(&cmd(), &args(&["/C", "exit 0"]), &limits);
        assert_eq!(result.unwrap_err(), RunError::TimedOut);
        assert!(started.elapsed() < CLEANUP_BUDGET + Duration::from_secs(5));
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

    /// Much more output than one pipe buffer, on both streams, is captured in full.
    #[test]
    fn captures_high_volume_output_on_both_streams() {
        let limits = Limits {
            max_stdout: 1024 * 1024,
            max_stderr: 1024 * 1024,
            ..SLOW_START
        };
        // One buffered write of 240,000 bytes per stream; far faster than a cmd echo loop.
        let powershell = cmd()
            .with_file_name("WindowsPowerShell")
            .join("v1.0")
            .join("powershell.exe");
        let script = "$bytes=[Text.Encoding]::ASCII.GetBytes('a'*240000); [Console]::OpenStandardOutput().Write($bytes,0,$bytes.Length); $bytes=[Text.Encoding]::ASCII.GetBytes('b'*240000); [Console]::OpenStandardError().Write($bytes,0,$bytes.Length)";
        let out = run_engine(
            &powershell,
            &args(&[
                "-NoLogo",
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                script,
            ]),
            &limits,
        )
        .unwrap();
        assert!(out.status.success());
        assert_eq!(out.stdout.len(), 240_000);
        assert_eq!(out.stderr.len(), 240_000);
        assert!(out.stdout.iter().all(|&byte| byte == b'a'));
        assert!(out.stderr.iter().all(|&byte| byte == b'b'));
    }

    /// An engine that writes without pause still meets the deadline.
    #[test]
    fn a_continuous_writer_still_times_out() {
        let limits = Limits {
            timeout: Duration::from_millis(300),
            max_stdout: usize::MAX,
            ..ROOMY
        };
        let started = Instant::now();
        // Without the kill this would print for a very long time.
        let script = "for /L %i in (1,1,2000000000) do @echo 0123456789";
        let result = run_engine(&cmd(), &args(&["/C", script]), &limits);
        assert_eq!(result.unwrap_err(), RunError::TimedOut);
        assert!(started.elapsed() < limits.timeout + CLEANUP_BUDGET);
    }

    /// Records stdout as it arrives and cancels once `stop_after` bytes were seen.
    struct Recorder {
        seen: Vec<u8>,
        calls: usize,
        stop_after: usize,
    }

    impl Watch for Recorder {
        fn stdout(&mut self, new: &[u8]) {
            assert!(!new.is_empty());
            self.calls += 1;
            self.seen.extend_from_slice(new);
        }

        fn cancelled(&self) -> bool {
            self.seen.len() >= self.stop_after
        }
    }

    #[test]
    fn a_watch_sees_all_stdout_in_order() {
        let mut watch = Recorder {
            seen: Vec::new(),
            calls: 0,
            stop_after: usize::MAX,
        };
        let out = run_engine_watched(
            &cmd(),
            &args(&["/C", "echo one& echo two 1>&2& echo three"]),
            &ROOMY,
            &mut watch,
        )
        .unwrap();
        assert!(out.status.success());
        assert_eq!(watch.seen, out.stdout);
        assert_eq!(String::from_utf8_lossy(&watch.seen), "one\r\nthree\r\n");
        assert!(watch.calls >= 1);
    }

    /// A cancelled engine is stopped promptly, long before it would end by itself.
    #[test]
    fn cancelling_stops_a_running_engine() {
        let mut watch = Recorder {
            seen: Vec::new(),
            calls: 0,
            stop_after: 1,
        };
        let started = Instant::now();
        // Prints its first reply quickly, then would run for about 10 more seconds.
        let result = run_engine_watched(
            &ping(),
            &args(&["-n", "11", "127.0.0.1"]),
            &ROOMY,
            &mut watch,
        );
        assert_eq!(result.unwrap_err(), RunError::Cancelled);
        assert!(started.elapsed() < Duration::from_secs(5));
        assert!(!watch.seen.is_empty());
    }

    /// A watch that is already cancelled stops the run before the engine starts.
    #[test]
    fn cancelling_before_the_run_starts_nothing() {
        let mut watch = Recorder {
            seen: Vec::new(),
            calls: 0,
            stop_after: 0,
        };
        // Would fail with Spawn(NotFound) if it got as far as starting the engine.
        let missing = cmd().with_file_name("convertit-missing-engine.exe");
        let result = run_engine_watched(&missing, &[], &ROOMY, &mut watch);
        assert_eq!(result.unwrap_err(), RunError::Cancelled);
        assert_eq!(watch.calls, 0);
    }

    #[test]
    fn a_watch_sees_output_larger_than_one_read_in_pieces() {
        let mut watch = Recorder {
            seen: Vec::new(),
            calls: 0,
            stop_after: usize::MAX,
        };
        // 2,000 lines of 12 bytes: about three read chunks.
        let script = "for /L %i in (1,1,2000) do @echo 0123456789";
        let out = run_engine_watched(&cmd(), &args(&["/C", script]), &ROOMY, &mut watch).unwrap();
        assert_eq!(out.stdout.len(), 24_000);
        assert_eq!(watch.seen, out.stdout);
        assert!(watch.calls >= 2, "{} calls", watch.calls);
    }

    fn powershell() -> PathBuf {
        cmd()
            .with_file_name("WindowsPowerShell")
            .join("v1.0")
            .join("powershell.exe")
    }

    fn running(pid: u32) -> bool {
        let out = std::process::Command::new(cmd().with_file_name("tasklist.exe"))
            .args(["/NH", "/FI", &format!("PID eq {pid}")])
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).contains(&pid.to_string())
    }

    /// Cancellation from another thread reaches a silent engine while the runner idles.
    #[test]
    fn cancelling_from_another_thread_stops_a_silent_engine() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};

        struct Flag(Arc<AtomicBool>);
        impl Watch for Flag {
            fn cancelled(&self) -> bool {
                self.0.load(Ordering::Relaxed)
            }
        }
        let flag = Arc::new(AtomicBool::new(false));
        let setter = Arc::clone(&flag);
        let started = Instant::now();
        let canceller = thread::spawn(move || {
            thread::sleep(Duration::from_millis(500));
            setter.store(true, Ordering::Relaxed);
        });
        let result = run_engine_watched(
            &powershell(),
            &args(&[
                "-NoLogo",
                "-NoProfile",
                "-Command",
                "Start-Sleep -Seconds 15",
            ]),
            &ROOMY,
            &mut Flag(flag),
        );
        canceller.join().unwrap();
        assert_eq!(result.unwrap_err(), RunError::Cancelled);
        assert!(started.elapsed() < Duration::from_secs(8));
    }

    const ORPHAN_HELPER: &str = "CONVERTIT_ENGINE_ORPHAN_HELPER";

    /// Runs inside the process `an_engine_ends_with_the_app_that_started_it` starts and
    /// kills. Does nothing in an ordinary test run.
    #[test]
    fn orphan_helper() {
        if std::env::var_os(ORPHAN_HELPER).is_none() {
            return;
        }
        /// Announces the engine's PID once its whole line has arrived.
        struct Announce(Vec<u8>);
        impl Watch for Announce {
            fn stdout(&mut self, new: &[u8]) {
                use std::io::Write;
                let had_line = self.0.contains(&b'\n');
                self.0.extend_from_slice(new);
                if !had_line && let Some(end) = self.0.iter().position(|&byte| byte == b'\n') {
                    let pid = String::from_utf8_lossy(&self.0[..end]).trim().to_string();
                    let mut out = std::io::stdout().lock();
                    let _ = writeln!(out, "ENGINE_PID={pid}");
                    let _ = out.flush();
                }
            }
        }
        let _ = run_engine_watched(
            &powershell(),
            &args(&[
                "-NoLogo",
                "-NoProfile",
                "-Command",
                "[Console]::Out.WriteLine($PID); [Console]::Out.Flush(); Start-Sleep -Seconds 60",
            ]),
            &SLOW_START,
            &mut Announce(Vec::new()),
        );
    }

    /// An engine ends with the process that started it, even when that process is killed
    /// and none of its cleanup runs.
    #[test]
    fn an_engine_ends_with_the_app_that_started_it() {
        use std::io::{BufRead, BufReader};
        let mut helper = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "engine_process::tests::orphan_helper",
                "--nocapture",
                "--test-threads=1",
            ])
            .env(ORPHAN_HELPER, "1")
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let stdout = helper.stdout.take().unwrap();
        let (sender, receiver) = std::sync::mpsc::channel();
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                // libtest may print the test's name on the same line first.
                if let Some(pid) = line
                    .split("ENGINE_PID=")
                    .nth(1)
                    .and_then(|pid| pid.trim().parse().ok())
                {
                    let _ = sender.send(pid);
                }
            }
        });
        let pid: u32 = match receiver.recv_timeout(Duration::from_secs(120)) {
            Ok(pid) => pid,
            Err(error) => {
                let _ = helper.kill();
                panic!("the helper reported no engine: {error}");
            }
        };
        assert!(running(pid));
        // As a crash would: TerminateProcess, so nothing in the helper cleans up.
        helper.kill().unwrap();
        helper.wait().unwrap();
        let killed = Instant::now();
        while running(pid) && killed.elapsed() < Duration::from_secs(10) {
            thread::sleep(Duration::from_millis(100));
        }
        assert!(
            !running(pid),
            "engine {pid} outlived the app that started it"
        );
    }

    /// A panicking watch still leaves no engine running.
    #[test]
    fn a_panicking_watch_stops_the_engine() {
        struct Panics(Option<u32>);
        impl Watch for Panics {
            fn stdout(&mut self, new: &[u8]) {
                self.0 = String::from_utf8_lossy(new).trim().parse().ok();
                panic!("watch failed");
            }
        }
        let mut watch = Panics(None);
        let result = panic::catch_unwind(panic::AssertUnwindSafe(|| {
            run_engine_watched(
                &powershell(),
                &args(&[
                    "-NoLogo",
                    "-NoProfile",
                    "-Command",
                    "[Console]::Out.WriteLine($PID); [Console]::Out.Flush(); Start-Sleep -Seconds 15",
                ]),
                &SLOW_START,
                &mut watch,
            )
        }));
        assert!(result.is_err(), "the panic continues");
        let pid = watch.0.expect("the engine printed its PID");
        assert!(!running(pid), "engine {pid} is still running");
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
