//! The audio pipe to FFmpeg: an outbound, single-instance, local-only named pipe whose DACL grants
//! access to the current user only (meeting audio must not be readable by other accounts).
//!
//! Writes happen on a dedicated thread behind a small bounded queue, so the real-time output loop
//! never blocks: a queue that stays full means FFmpeg stopped consuming (stall).

use crate::RecordingError;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender, TrySendError};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, LocalFree, ERROR_PIPE_CONNECTED, HANDLE, INVALID_HANDLE_VALUE};

const OUT_BUFFER: u32 = 1 << 16;
const QUEUE_CHUNKS: usize = 64;

struct Handle(HANDLE);
// SAFETY: a pipe handle is a kernel handle usable from any thread; ownership is single.
unsafe impl Send for Handle {}
impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: we own the handle.
        unsafe { CloseHandle(self.0) };
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn err(code: &'static str, what: &str) -> RecordingError {
    RecordingError::new(code, format!("{what}（{}）", std::io::Error::last_os_error()))
}

/// The current user's SID as an SDDL string (e.g. `S-1-5-21-…`).
fn current_user_sid() -> Result<String, RecordingError> {
    use windows_sys::Win32::Security::Authorization::ConvertSidToStringSidW;
    use windows_sys::Win32::Security::{GetTokenInformation, TokenUser, TOKEN_QUERY, TOKEN_USER};
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    // SAFETY: standard token query; buffers are sized by the first call, freed/closed below.
    unsafe {
        let mut token: HANDLE = std::ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return Err(err("pipe_acl", "无法确定当前用户 SID 以限制音频管道访问"));
        }
        let token = Handle(token);
        let mut len = 0u32;
        GetTokenInformation(token.0, TokenUser, std::ptr::null_mut(), 0, &mut len);
        let mut buf = vec![0u64; (len as usize).div_ceil(8).max(1)];
        if GetTokenInformation(token.0, TokenUser, buf.as_mut_ptr().cast(), len, &mut len) == 0 {
            return Err(err("pipe_acl", "无法确定当前用户 SID 以限制音频管道访问"));
        }
        let user = &*(buf.as_ptr() as *const TOKEN_USER);
        let mut s: *mut u16 = std::ptr::null_mut();
        if ConvertSidToStringSidW(user.User.Sid, &mut s) == 0 {
            return Err(err("pipe_acl", "无法确定当前用户 SID 以限制音频管道访问"));
        }
        let n = (0..).take_while(|&i| *s.add(i) != 0).count();
        let sid = String::from_utf16_lossy(std::slice::from_raw_parts(s, n));
        LocalFree(s.cast());
        Ok(sid)
    }
}

pub struct PipeServer {
    name: String,
    handle: Handle,
}

impl PipeServer {
    pub fn create() -> Result<Self, RecordingError> {
        use windows_sys::Win32::Security::Authorization::{
            ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
        };
        use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
        use windows_sys::Win32::Storage::FileSystem::{FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_OUTBOUND};
        use windows_sys::Win32::System::Pipes::{CreateNamedPipeW, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_WAIT};

        let name = format!("kiku-audio-{}", uuid::Uuid::new_v4().simple());
        let sddl = wide(&format!("D:P(A;;GA;;;{})", current_user_sid()?));
        // SAFETY: the descriptor is freed after CreateNamedPipeW copied it into the pipe object.
        unsafe {
            let mut sd = std::ptr::null_mut();
            if ConvertStringSecurityDescriptorToSecurityDescriptorW(sddl.as_ptr(), SDDL_REVISION_1, &mut sd, std::ptr::null_mut()) == 0 {
                return Err(err("pipe_acl", "无法创建音频管道的访问控制"));
            }
            let sa = SECURITY_ATTRIBUTES {
                nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
                lpSecurityDescriptor: sd,
                bInheritHandle: 0,
            };
            let path = wide(&format!(r"\\.\pipe\{name}"));
            let h = CreateNamedPipeW(
                path.as_ptr(),
                PIPE_ACCESS_OUTBOUND | FILE_FLAG_FIRST_PIPE_INSTANCE,
                PIPE_TYPE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                1,
                OUT_BUFFER,
                0,
                0,
                &sa,
            );
            LocalFree(sd);
            if h == INVALID_HANDLE_VALUE {
                return Err(err("pipe_create_failed", "无法创建音频管道"));
            }
            Ok(Self { name, handle: Handle(h) })
        }
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    /// Waits for FFmpeg to open the pipe. `abort` is polled (e.g. "FFmpeg already exited").
    pub fn wait_for_connection(self, timeout: Duration, mut abort: impl FnMut() -> bool) -> Result<PipeWriter, RecordingError> {
        use windows_sys::Win32::System::Pipes::ConnectNamedPipe;
        let raw = self.handle.0 as usize;
        let (tx, rx) = mpsc::channel::<bool>();
        let waiter = std::thread::spawn(move || {
            // SAFETY: the handle outlives this thread (joined below before it can be closed).
            let ok = unsafe { ConnectNamedPipe(raw as HANDLE, std::ptr::null_mut()) != 0 || GetLastError() == ERROR_PIPE_CONNECTED };
            let _ = tx.send(ok);
        });
        let deadline = Instant::now() + timeout;
        let outcome = loop {
            match rx.recv_timeout(Duration::from_millis(100)) {
                Ok(true) => break Ok(()),
                Ok(false) => break Err(err("pipe_connect_failed", "音频管道连接失败")),
                Err(_) if abort() => break Err(RecordingError::new("ffmpeg_exited", "FFmpeg 在连接音频管道前已退出。")),
                Err(_) if Instant::now() >= deadline => {
                    break Err(RecordingError::new("pipe_timeout", "FFmpeg 未在超时内连接音频管道。"));
                }
                Err(_) => {}
            }
        };
        if outcome.is_err() {
            self.unblock_connect();
        }
        let _ = waiter.join();
        outcome?;
        Ok(PipeWriter::spawn(self.handle))
    }

    /// Connects a throwaway client so a blocked ConnectNamedPipe returns.
    fn unblock_connect(&self) {
        use windows_sys::Win32::Foundation::GENERIC_READ;
        use windows_sys::Win32::Storage::FileSystem::{CreateFileW, OPEN_EXISTING};
        let path = wide(&format!(r"\\.\pipe\{}", self.name));
        // SAFETY: opening and immediately closing our own pipe.
        unsafe {
            let h = CreateFileW(path.as_ptr(), GENERIC_READ, 0, std::ptr::null(), OPEN_EXISTING, 0, std::ptr::null_mut());
            if h != INVALID_HANDLE_VALUE {
                CloseHandle(h);
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PipeWriteError {
    /// FFmpeg stopped consuming (queue stayed full).
    Stalled,
    /// The pipe broke (FFmpeg gone).
    Broken,
}

pub struct PipeWriter {
    tx: Option<SyncSender<Vec<u8>>>,
    done: Receiver<()>,
    broken: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl PipeWriter {
    fn spawn(handle: Handle) -> Self {
        let (tx, rx) = mpsc::sync_channel::<Vec<u8>>(QUEUE_CHUNKS);
        let (done_tx, done) = mpsc::channel();
        let broken = Arc::new(AtomicBool::new(false));
        let b = broken.clone();
        let thread = std::thread::Builder::new()
            .name("kiku-rec-pipe".into())
            .spawn(move || {
                for buf in rx {
                    if write_all(&handle, &buf).is_err() {
                        b.store(true, Ordering::SeqCst);
                        break;
                    }
                }
                if !b.load(Ordering::SeqCst) {
                    // Wait until FFmpeg has read the tail; closing afterwards keeps nothing unread.
                    // SAFETY: valid owned handle.
                    unsafe { windows_sys::Win32::Storage::FileSystem::FlushFileBuffers(handle.0) };
                }
                drop(handle); // EOF for FFmpeg
                let _ = done_tx.send(());
            })
            .expect("spawn pipe writer");
        Self { tx: Some(tx), done, broken, thread: Some(thread) }
    }

    pub fn is_broken(&self) -> bool {
        self.broken.load(Ordering::SeqCst)
    }

    /// Queues `bytes`; waits up to `stall` for room.
    pub fn send(&self, bytes: Vec<u8>, stall: Duration) -> Result<(), PipeWriteError> {
        let Some(tx) = &self.tx else { return Err(PipeWriteError::Broken) };
        let start = Instant::now();
        let mut item = bytes;
        loop {
            if self.is_broken() {
                return Err(PipeWriteError::Broken);
            }
            match tx.try_send(item) {
                Ok(()) => return Ok(()),
                Err(TrySendError::Disconnected(_)) => return Err(PipeWriteError::Broken),
                Err(TrySendError::Full(back)) => {
                    if start.elapsed() >= stall {
                        return Err(PipeWriteError::Stalled);
                    }
                    item = back;
                    std::thread::sleep(Duration::from_millis(10));
                }
            }
        }
    }

    /// Ends the stream (EOF after the queued data drains). Returns true if it drained in time;
    /// otherwise the writer thread finishes on its own once FFmpeg reads or exits.
    pub fn close(mut self, timeout: Duration) -> bool {
        self.tx = None;
        let drained = self.done.recv_timeout(timeout).is_ok();
        if drained
            && let Some(t) = self.thread.take() {
                let _ = t.join();
            }
        drained
    }
}

impl Drop for PipeWriter {
    fn drop(&mut self) {
        self.tx = None; // the thread exits after draining or when the pipe breaks
    }
}

fn write_all(h: &Handle, mut buf: &[u8]) -> std::io::Result<()> {
    use windows_sys::Win32::Storage::FileSystem::WriteFile;
    while !buf.is_empty() {
        let mut written = 0u32;
        let len = buf.len().min(u32::MAX as usize) as u32;
        // SAFETY: buf is valid for len bytes; synchronous write on a blocking pipe.
        let ok = unsafe { WriteFile(h.0, buf.as_ptr(), len, &mut written, std::ptr::null_mut()) };
        if ok == 0 {
            return Err(std::io::Error::last_os_error());
        }
        buf = &buf[written as usize..];
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

    #[test]
    fn round_trip_through_pipe() {
        let server = PipeServer::create().unwrap();
        let path = format!(r"\\.\pipe\{}", server.name());
        let reader = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            let mut f = std::fs::File::open(path).unwrap();
            let mut all = Vec::new();
            f.read_to_end(&mut all).ok(); // broken pipe at EOF is fine
            all
        });
        let w = server.wait_for_connection(Duration::from_secs(5), || false).unwrap();
        w.send(vec![1, 2, 3], Duration::from_secs(1)).unwrap();
        w.send(vec![4; 100_000], Duration::from_secs(1)).unwrap();
        assert!(w.close(Duration::from_secs(5)));
        let got = reader.join().unwrap();
        assert_eq!(got.len(), 100_003);
        assert_eq!(&got[..4], &[1, 2, 3, 4]);
    }

    #[test]
    fn times_out_without_client() {
        let server = PipeServer::create().unwrap();
        let e = server.wait_for_connection(Duration::from_millis(300), || false).err().unwrap();
        assert_eq!(e.code, "pipe_timeout");
        let server = PipeServer::create().unwrap();
        let e = server.wait_for_connection(Duration::from_secs(5), || true).err().unwrap();
        assert_eq!(e.code, "ffmpeg_exited");
    }
}
