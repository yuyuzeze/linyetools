//! JSON Lines transport: a worker process's stdin/stdout as a line channel, with stderr kept in a
//! small ring buffer for diagnostics. A kill-on-close Job Object plus an explicit kill on shutdown
//! guarantee the worker never outlives the app.

use std::collections::VecDeque;
use std::path::Path;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

const MAX_STDERR_LINES: usize = 200;
pub const DEFAULT_CAPACITY: usize = 256;
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Line transport over any reader/writer pair. One background task reads lines into a bounded
/// channel, so a slow consumer back-pressures the worker through the OS pipe.
pub struct JsonLinesChannel {
    writer: Box<dyn AsyncWrite + Send + Unpin>,
    incoming: mpsc::Receiver<String>,
    reader: JoinHandle<()>,
}

impl JsonLinesChannel {
    pub fn new(
        reader: impl AsyncRead + Send + Unpin + 'static,
        writer: impl AsyncWrite + Send + Unpin + 'static,
        capacity: usize,
    ) -> Self {
        let (tx, incoming) = mpsc::channel(capacity.max(1));
        let reader = tokio::spawn(async move {
            let mut lines = BufReader::new(reader).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                if line.trim().is_empty() {
                    continue;
                }
                if tx.send(line).await.is_err() {
                    break;
                }
            }
        });
        Self { writer: Box::new(writer), incoming, reader }
    }

    pub async fn send(&mut self, line: &str) -> std::io::Result<()> {
        let mut buf = Vec::with_capacity(line.len() + 1);
        buf.extend_from_slice(line.as_bytes());
        buf.push(b'\n');
        self.writer.write_all(&buf).await?;
        self.writer.flush().await
    }

    /// The next stdout line; `None` once the worker closed its stdout.
    pub async fn recv(&mut self) -> Option<String> {
        self.incoming.recv().await
    }

    /// A line that is already buffered, without waiting.
    pub fn try_recv(&mut self) -> Option<String> {
        self.incoming.try_recv().ok()
    }

    /// Closes stdin (EOF) so a well-behaved worker exits.
    pub async fn close_input(&mut self) {
        let _ = self.writer.shutdown().await;
        self.writer = Box::new(tokio::io::sink());
    }
}

impl Drop for JsonLinesChannel {
    fn drop(&mut self) {
        self.reader.abort();
    }
}

/// A launched worker process: its line channel, stderr tail and lifetime guards.
pub struct WorkerProcess {
    pub channel: JsonLinesChannel,
    child: Child,
    stderr: Arc<Mutex<VecDeque<String>>>,
    _job: Option<JobObject>,
}

impl WorkerProcess {
    pub fn spawn(exe: &Path, args: &[String], label: &'static str) -> std::io::Result<Self> {
        let mut cmd = Command::new(exe);
        cmd.args(args)
            .current_dir(exe.parent().unwrap_or(Path::new(".")))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        #[cfg(windows)]
        cmd.creation_flags(CREATE_NO_WINDOW);
        let mut child = cmd.spawn()?;

        let job = match JobObject::kill_on_close().and_then(|j| j.assign(&child).map(|_| j)) {
            Ok(j) => Some(j),
            Err(e) => {
                tracing::warn!(error = %e, "job object unavailable; relying on explicit kill");
                None
            }
        };

        let stdout = child.stdout.take().expect("piped stdout");
        let stdin = child.stdin.take().expect("piped stdin");
        let stderr_pipe = child.stderr.take().expect("piped stderr");
        let stderr = Arc::new(Mutex::new(VecDeque::new()));
        {
            let stderr = stderr.clone();
            tokio::spawn(async move {
                let mut lines = BufReader::new(stderr_pipe).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    tracing::debug!(target: "kiku_speech::worker", "{label} stderr: {line}");
                    let mut q = stderr.lock().unwrap();
                    q.push_back(line);
                    while q.len() > MAX_STDERR_LINES {
                        q.pop_front();
                    }
                }
            });
        }
        tracing::info!(pid = child.id(), "{label} worker started");
        Ok(Self { channel: JsonLinesChannel::new(stdout, stdin, DEFAULT_CAPACITY), child, stderr, _job: job })
    }

    /// Recent stderr diagnostics (never contains PCM or caption text).
    pub fn stderr_tail(&self) -> String {
        self.stderr.lock().unwrap().iter().cloned().collect::<Vec<_>>().join("\n")
    }

    pub fn has_exited(&mut self) -> bool {
        !matches!(self.child.try_wait(), Ok(None))
    }

    /// EOF on stdin, wait up to `timeout`, then kill.
    pub async fn shutdown(&mut self, timeout: Duration) {
        self.channel.close_input().await;
        if tokio::time::timeout(timeout, self.child.wait()).await.is_err() {
            let _ = self.child.kill().await;
        }
    }
}

#[cfg(windows)]
struct JobObject(windows_sys::Win32::Foundation::HANDLE);

// SAFETY: a job handle is a plain kernel handle, usable from any thread.
#[cfg(windows)]
unsafe impl Send for JobObject {}
#[cfg(windows)]
unsafe impl Sync for JobObject {}

#[cfg(windows)]
impl JobObject {
    fn kill_on_close() -> std::io::Result<Self> {
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::JobObjects::{
            CreateJobObjectW, JobObjectExtendedLimitInformation, SetInformationJobObject,
            JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        };
        // SAFETY: plain Win32 calls with valid pointers; the handle is closed on failure.
        unsafe {
            let h = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if h.is_null() {
                return Err(std::io::Error::last_os_error());
            }
            let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let ok = SetInformationJobObject(
                h,
                JobObjectExtendedLimitInformation,
                &info as *const _ as *const _,
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            );
            if ok == 0 {
                let e = std::io::Error::last_os_error();
                CloseHandle(h);
                return Err(e);
            }
            Ok(Self(h))
        }
    }

    fn assign(&self, child: &Child) -> std::io::Result<()> {
        use windows_sys::Win32::System::JobObjects::AssignProcessToJobObject;
        let Some(handle) = child.raw_handle() else {
            return Err(std::io::Error::other("process already exited"));
        };
        // SAFETY: both handles are valid for the duration of the call.
        let ok = unsafe { AssignProcessToJobObject(self.0, handle as _) };
        if ok == 0 { Err(std::io::Error::last_os_error()) } else { Ok(()) }
    }
}

#[cfg(windows)]
impl Drop for JobObject {
    fn drop(&mut self) {
        // SAFETY: we own the handle.
        unsafe { windows_sys::Win32::Foundation::CloseHandle(self.0) };
    }
}

#[cfg(not(windows))]
struct JobObject;

#[cfg(not(windows))]
impl JobObject {
    fn kill_on_close() -> std::io::Result<Self> {
        Err(std::io::Error::new(std::io::ErrorKind::Unsupported, "job objects are Windows-only"))
    }
    fn assign(&self, _child: &Child) -> std::io::Result<()> {
        Ok(())
    }
}
