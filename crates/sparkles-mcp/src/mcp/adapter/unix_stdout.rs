//! Unix pollable stdout descriptor writer with offloaded blocking fallback.

use super::stdio_commit::{
    FINAL_COMMIT_COMMITTED, FINAL_COMMIT_NOT_STARTED, FinalCommitTracker, StdioWrite,
    begin_final_commit_attempt, pack_final_commit, reset_final_commit_not_started,
};
use crate::mcp::retained::CancelHook;
use std::future::Future;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Context, Poll};
use tokio::io::AsyncWrite;
use tokio::sync::oneshot;

enum FdTarget {
    Stdout,
    #[cfg(test)]
    Owned(OwnedFd),
}

impl FdTarget {
    fn raw_fd(&self) -> RawFd {
        match self {
            Self::Stdout => libc::STDOUT_FILENO,
            #[cfg(test)]
            Self::Owned(fd) => fd.as_raw_fd(),
        }
    }
}

#[derive(Clone, Copy)]
enum FdKind {
    Pipe,
    Socket,
    Tty,
    Other,
}

fn classify_fd(fd: RawFd) -> FdKind {
    // SAFETY: `libc::stat` is a plain C struct safe to zero-initialize.
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: `st` points to valid writable storage for `fstat`.
    if unsafe { libc::fstat(fd, &mut st) } != 0 {
        return FdKind::Other;
    }
    match st.st_mode & libc::S_IFMT {
        libc::S_IFIFO => FdKind::Pipe,
        libc::S_IFSOCK => FdKind::Socket,
        // SAFETY: `isatty` has no memory-safety preconditions on an integer fd.
        libc::S_IFCHR if unsafe { libc::isatty(fd) } == 1 => FdKind::Tty,
        _ => FdKind::Other,
    }
}

fn make_nonblocking_pipe() -> io::Result<(OwnedFd, OwnedFd)> {
    let mut fds = [0; 2];
    // SAFETY: `fds` provides two writable `c_int` slots for `pipe(2)`.
    if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `libc::pipe` succeeded and returned two newly opened owned fds.
    let (r, w) = unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) };
    for fd in [r.as_raw_fd(), w.as_raw_fd()] {
        // SAFETY: `fd` is an open owned file descriptor for `fcntl(2)`.
        let fd_flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
        if fd_flags < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `fd` is an open owned file descriptor and `F_SETFD` takes a bitmask `c_int`.
        if unsafe { libc::fcntl(fd, libc::F_SETFD, fd_flags | libc::FD_CLOEXEC) } < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `fd` is an open owned file descriptor for `fcntl(2)`.
        let fl = unsafe { libc::fcntl(fd, libc::F_GETFL) };
        if fl < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `fd` is an open owned file descriptor and `F_SETFL` takes a status flag mask.
        if unsafe { libc::fcntl(fd, libc::F_SETFL, fl | libc::O_NONBLOCK) } < 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok((r, w))
}

fn drain_nonblocking(fd: RawFd) {
    let mut buf = [0u8; 256];
    loop {
        // SAFETY: `buf` is valid writable storage and `fd` is non-blocking.
        let n = unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) };
        if n > 0 {
            continue;
        }
        if n < 0 && io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
            continue;
        }
        break;
    }
}

fn poll_fd_ready_now(fd: RawFd) -> io::Result<bool> {
    let mut pfd = libc::pollfd {
        fd,
        events: libc::POLLOUT,
        revents: 0,
    };
    loop {
        // SAFETY: `pfd` is a valid single-element `pollfd` array with timeout 0.
        let rc = unsafe { libc::poll(&mut pfd, 1, 0) };
        if rc < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(err);
        }
        if rc == 0 {
            return Ok(false);
        }
        if (pfd.revents & libc::POLLNVAL) != 0 {
            return Err(io::Error::from_raw_os_error(libc::EBADF));
        }
        return Ok((pfd.revents & (libc::POLLOUT | libc::POLLERR | libc::POLLHUP)) != 0);
    }
}

struct OffloadedWriteOutcome {
    result: io::Result<Option<usize>>,
    returned_tracker: Option<FinalCommitTracker>,
}

struct OffloadedWriteJob {
    data: Vec<u8>,
    done: oneshot::Sender<OffloadedWriteOutcome>,
    final_commit: Option<FinalCommitTracker>,
}

#[cfg(test)]
pub(super) type BeforeWriteHook = Arc<dyn Fn(&[u8]) + Send + Sync>;

#[cfg(test)]
pub(super) type AfterWriteHook = Arc<dyn Fn(&[u8], usize) + Send + Sync>;

#[cfg(test)]
#[derive(Clone, Default)]
pub(super) struct OffloadedWriteTestHooks {
    pub(super) before_write: Option<BeforeWriteHook>,
    /// Runs after publishing `FINAL_COMMIT_IN_SYSCALL` and BEFORE calling `libc::write(2)`,
    /// modeling thread preemption between storing `IN_SYSCALL` and entering the kernel.
    pub(super) after_in_syscall: Option<BeforeWriteHook>,
    /// Runs after `libc::write(2)` returns `n >= 0` and BEFORE marking
    /// `FINAL_COMMIT_COMMITTED`, modeling kernel-to-userspace return preemption.
    pub(super) before_commit: Option<AfterWriteHook>,
    /// Runs after storing `FINAL_COMMIT_COMMITTED` and BEFORE calling
    /// `commit_notify.notify_waiters()`, modeling preemption between store and wake.
    pub(super) after_commit_before_notify: Option<AfterWriteHook>,
    /// Runs after `FINAL_COMMIT_COMMITTED` is published and notified, and BEFORE
    /// reporting `job.done` back to `spawn_sink`, modeling delayed completion reporting.
    pub(super) after_write: Option<AfterWriteHook>,
}

enum WriteMode {
    /// Socket write via `send(..., MSG_DONTWAIT)`: guaranteed nonblocking regardless
    /// of `O_NONBLOCK` on the shared file description.
    Socket,
    /// Potentially blocking descriptor (`Pipe`, `Tty`, `Other` regular files):
    /// runs `write(2)` on a dedicated detached OS thread outside `StdioQueue`'s
    /// mutex and outside Tokio's blocking pool so a stalled descriptor never blocks
    /// EOF teardown, admission, cancellation, or runtime shutdown.
    Offloaded { poll_before_write: bool },
}

enum PendingOp {
    Idle,
    Polling(oneshot::Receiver<io::Result<()>>, Arc<AtomicBool>),
    Writing(oneshot::Receiver<OffloadedWriteOutcome>),
}

/// `AsyncWrite` for Unix stdout (and test descriptors) that never sets `O_NONBLOCK`
/// on the shared output file description and never blocks a Tokio worker, Tokio
/// runtime shutdown, or `StdioQueue`'s mutex inside a blocking `write(2)` syscall.
///
/// - Sockets (all Unix) use `send(..., MSG_DONTWAIT)` for guaranteed nonblocking
///   synchronized newline commits under `queue.lock()`.
/// - Pipes/FIFOs, TTYs, and regular files offload `write(2)` to a dedicated detached
///   OS thread outside `queue.lock()`, coordinating terminating-newline visibility
///   with `CreditedStdioTransport::receive` via `FinalCommitTracker`.
pub(super) struct PollableFdWriter {
    target: Arc<FdTarget>,
    kind: FdKind,
    mode: WriteMode,
    wake_r: Arc<OwnedFd>,
    wake_w: OwnedFd,
    write_tx: Option<std::sync::mpsc::Sender<OffloadedWriteJob>>,
    pending: PendingOp,
    final_commit_tracker: Option<FinalCommitTracker>,
    #[cfg(test)]
    test_hooks: OffloadedWriteTestHooks,
}

impl PollableFdWriter {
    pub(super) fn stdout() -> io::Result<Self> {
        let _ = io::Write::flush(&mut io::stdout());
        Self::from_target(
            FdTarget::Stdout,
            None,
            #[cfg(test)]
            OffloadedWriteTestHooks::default(),
        )
    }

    #[cfg(test)]
    pub(super) fn from_owned_fd(fd: OwnedFd) -> io::Result<Self> {
        Self::from_target(
            FdTarget::Owned(fd),
            None,
            OffloadedWriteTestHooks::default(),
        )
    }

    #[cfg(test)]
    pub(super) fn from_owned_fd_with_hooks(
        fd: OwnedFd,
        hooks: OffloadedWriteTestHooks,
    ) -> io::Result<Self> {
        Self::from_target(FdTarget::Owned(fd), None, hooks)
    }

    #[cfg(test)]
    pub(super) fn from_owned_fd_offloaded(
        fd: OwnedFd,
        poll_before_write: bool,
    ) -> io::Result<Self> {
        Self::from_target(
            FdTarget::Owned(fd),
            Some(poll_before_write),
            OffloadedWriteTestHooks::default(),
        )
    }

    #[cfg(test)]
    pub(super) fn from_owned_fd_offloaded_with_hooks(
        fd: OwnedFd,
        poll_before_write: bool,
        hooks: OffloadedWriteTestHooks,
    ) -> io::Result<Self> {
        Self::from_target(FdTarget::Owned(fd), Some(poll_before_write), hooks)
    }

    fn from_target(
        target: FdTarget,
        force_offloaded_poll: Option<bool>,
        #[cfg(test)] test_hooks: OffloadedWriteTestHooks,
    ) -> io::Result<Self> {
        let kind = classify_fd(target.raw_fd());
        let (wake_r, wake_w) = make_nonblocking_pipe()?;
        let mode = if let Some(poll_before_write) = force_offloaded_poll {
            WriteMode::Offloaded { poll_before_write }
        } else {
            match kind {
                FdKind::Socket => WriteMode::Socket,
                FdKind::Pipe | FdKind::Tty => WriteMode::Offloaded {
                    poll_before_write: true,
                },
                FdKind::Other => WriteMode::Offloaded {
                    poll_before_write: false,
                },
            }
        };
        Ok(Self {
            target: Arc::new(target),
            kind,
            mode,
            wake_r: Arc::new(wake_r),
            wake_w,
            write_tx: None,
            pending: PendingOp::Idle,
            final_commit_tracker: None,
            #[cfg(test)]
            test_hooks,
        })
    }

    fn poll_ready_now(&self) -> io::Result<bool> {
        poll_fd_ready_now(self.target.raw_fd())
    }

    fn start_poll_waiter(&mut self) -> &mut oneshot::Receiver<io::Result<()>> {
        drain_nonblocking(self.wake_r.as_raw_fd());
        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_bg = cancel.clone();
        let target = self.target.clone();
        let wake_r = self.wake_r.clone();
        let (tx, rx) = oneshot::channel();
        tokio::task::spawn_blocking(move || {
            let res = loop {
                if cancel_bg.load(Ordering::Acquire) {
                    break Ok(());
                }
                let mut pfds = [
                    libc::pollfd {
                        fd: target.raw_fd(),
                        events: libc::POLLOUT,
                        revents: 0,
                    },
                    libc::pollfd {
                        fd: wake_r.as_raw_fd(),
                        events: libc::POLLIN,
                        revents: 0,
                    },
                ];
                // SAFETY: `pfds` is a valid 2-element `pollfd` array; `target` and
                // `wake_r` keep both fds open for the duration of `poll(2)`.
                let rc = unsafe { libc::poll(pfds.as_mut_ptr(), 2, -1) };
                if rc < 0 {
                    let err = io::Error::last_os_error();
                    if err.kind() == io::ErrorKind::Interrupted {
                        continue;
                    }
                    break Err(err);
                }
                if rc > 0 {
                    if (pfds[1].revents & libc::POLLIN) != 0 {
                        drain_nonblocking(wake_r.as_raw_fd());
                        if cancel_bg.load(Ordering::Acquire) {
                            break Ok(());
                        }
                    }
                    if (pfds[0].revents & libc::POLLNVAL) != 0 {
                        break Err(io::Error::from_raw_os_error(libc::EBADF));
                    }
                    if (pfds[0].revents & (libc::POLLOUT | libc::POLLERR | libc::POLLHUP)) != 0 {
                        break Ok(());
                    }
                }
            };
            let _ = tx.send(res);
        });
        self.pending = PendingOp::Polling(rx, cancel);
        match &mut self.pending {
            PendingOp::Polling(rx, _) => rx,
            _ => unreachable!("poll waiter just installed"),
        }
    }

    fn ensure_write_worker(&mut self) -> io::Result<&std::sync::mpsc::Sender<OffloadedWriteJob>> {
        if self.write_tx.is_none() {
            let (tx, rx) = std::sync::mpsc::channel::<OffloadedWriteJob>();
            let target = self.target.clone();
            #[cfg(test)]
            let hooks = self.test_hooks.clone();
            std::thread::Builder::new()
                .name("mcp-stdio-write".into())
                .spawn(move || {
                    let fd = target.raw_fd();
                    while let Ok(mut job) = rx.recv() {
                        if job.done.is_closed() {
                            if let Some(tracker) = job.final_commit.take() {
                                reset_final_commit_not_started(&tracker.state);
                                tracker.commit_notify.notify_waiters();
                                drop(tracker);
                            }
                            continue;
                        }
                        #[cfg(test)]
                        if let Some(ref hook) = hooks.before_write {
                            hook(&job.data);
                        }
                        if job.done.is_closed() {
                            if let Some(tracker) = job.final_commit.take() {
                                reset_final_commit_not_started(&tracker.state);
                                tracker.commit_notify.notify_waiters();
                                drop(tracker);
                            }
                            continue;
                        }
                        let attempt = job.final_commit.as_ref().map(|tracker| {
                            let attempt = begin_final_commit_attempt(&tracker.state);
                            #[cfg(test)]
                            if let Some(ref hook) = hooks.after_in_syscall {
                                hook(&job.data);
                            }
                            attempt
                        });
                        if job.done.is_closed() {
                            if let (Some(attempt), Some(tracker)) =
                                (attempt, job.final_commit.take())
                            {
                                tracker.state.store(
                                    pack_final_commit(attempt, FINAL_COMMIT_NOT_STARTED),
                                    Ordering::SeqCst,
                                );
                                tracker.commit_notify.notify_waiters();
                                drop(tracker);
                            }
                            continue;
                        }
                        let outcome = loop {
                            // SAFETY: `job.data` is valid readable memory and `target`
                            // keeps `fd` open for the duration of `write(2)`.
                            let n = unsafe {
                                libc::write(fd, job.data.as_ptr().cast(), job.data.len())
                            };
                            if n >= 0 {
                                let n = n as usize;
                                #[cfg(test)]
                                if let Some(ref hook) = hooks.before_commit {
                                    hook(&job.data, n);
                                }
                                if n == job.data.len() {
                                    if let (Some(attempt), Some(mut tracker)) =
                                        (attempt, job.final_commit.take())
                                    {
                                        let disarmed = tracker
                                            .cancel_hook
                                            .as_mut()
                                            .and_then(CancelHook::take_disarmed);
                                        drop(disarmed);
                                        tracker.state.store(
                                            pack_final_commit(attempt, FINAL_COMMIT_COMMITTED),
                                            Ordering::SeqCst,
                                        );
                                        #[cfg(test)]
                                        if let Some(ref hook) = hooks.after_commit_before_notify {
                                            hook(&job.data, n);
                                        }
                                        tracker.commit_notify.notify_waiters();
                                    }
                                    #[cfg(test)]
                                    if let Some(ref hook) = hooks.after_write {
                                        hook(&job.data, n);
                                    }
                                    break OffloadedWriteOutcome {
                                        result: Ok(Some(n)),
                                        returned_tracker: None,
                                    };
                                }
                                if let (Some(attempt), Some(tracker)) =
                                    (attempt, job.final_commit.as_ref())
                                {
                                    tracker.state.store(
                                        pack_final_commit(attempt, FINAL_COMMIT_NOT_STARTED),
                                        Ordering::SeqCst,
                                    );
                                    tracker.commit_notify.notify_waiters();
                                }
                                #[cfg(test)]
                                if let Some(ref hook) = hooks.after_write {
                                    hook(&job.data, n);
                                }
                                let returned_tracker = if n == 0 {
                                    drop(job.final_commit.take());
                                    None
                                } else {
                                    job.final_commit.take()
                                };
                                break OffloadedWriteOutcome {
                                    result: Ok(Some(n)),
                                    returned_tracker,
                                };
                            }
                            let err = io::Error::last_os_error();
                            if err.kind() == io::ErrorKind::Interrupted {
                                continue;
                            }
                            if let (Some(attempt), Some(tracker)) =
                                (attempt, job.final_commit.as_ref())
                            {
                                tracker.state.store(
                                    pack_final_commit(attempt, FINAL_COMMIT_NOT_STARTED),
                                    Ordering::SeqCst,
                                );
                                tracker.commit_notify.notify_waiters();
                            }
                            if err.kind() == io::ErrorKind::WouldBlock {
                                break OffloadedWriteOutcome {
                                    result: Ok(None),
                                    returned_tracker: job.final_commit.take(),
                                };
                            }
                            drop(job.final_commit.take());
                            break OffloadedWriteOutcome {
                                result: Err(err),
                                returned_tracker: None,
                            };
                        };
                        let _ = job.done.send(outcome);
                    }
                })?;
            self.write_tx = Some(tx);
        }
        Ok(self
            .write_tx
            .as_ref()
            .expect("offloaded write worker installed"))
    }

    fn start_offloaded_write(
        &mut self,
        buf: &[u8],
    ) -> io::Result<&mut oneshot::Receiver<OffloadedWriteOutcome>> {
        let max_chunk = match self.kind {
            FdKind::Pipe => libc::PIPE_BUF.clamp(1, 4096),
            FdKind::Socket | FdKind::Other => 64 << 10,
            FdKind::Tty => 1,
        };
        let data = buf[..buf.len().min(max_chunk)].to_vec();
        let final_commit = if data.len() == buf.len() {
            self.final_commit_tracker.take()
        } else {
            None
        };
        let (tx, rx) = oneshot::channel();
        let worker = self.ensure_write_worker()?;
        worker
            .send(OffloadedWriteJob {
                data,
                done: tx,
                final_commit,
            })
            .map_err(|_| io::Error::other("stdout offloaded writer exited"))?;
        self.pending = PendingOp::Writing(rx);
        match &mut self.pending {
            PendingOp::Writing(rx) => Ok(rx),
            _ => unreachable!("offloaded writer just installed"),
        }
    }

    fn send_socket_nonblocking(&self, buf: &[u8]) -> io::Result<Option<usize>> {
        let fd = self.target.raw_fd();
        let len = buf.len().min(64 << 10);
        #[cfg(target_os = "linux")]
        let flags = libc::MSG_DONTWAIT | libc::MSG_NOSIGNAL;
        #[cfg(not(target_os = "linux"))]
        let flags = libc::MSG_DONTWAIT;
        loop {
            // SAFETY: `buf[..len]` is valid readable memory; `MSG_DONTWAIT`
            // guarantees nonblocking behavior regardless of socket flags.
            let n = unsafe { libc::send(fd, buf.as_ptr().cast(), len, flags) };
            if n >= 0 {
                return Ok(Some(n as usize));
            }
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            if err.kind() == io::ErrorKind::WouldBlock {
                return Ok(None);
            }
            return Err(err);
        }
    }
}

impl Drop for PollableFdWriter {
    fn drop(&mut self) {
        if let PendingOp::Polling(_, cancel) = std::mem::replace(&mut self.pending, PendingOp::Idle)
        {
            cancel.store(true, Ordering::Release);
            let byte = 1u8;
            // SAFETY: `byte` is 1 readable byte and `wake_w` is an open non-blocking fd.
            let _ = unsafe {
                libc::write(self.wake_w.as_raw_fd(), std::ptr::from_ref(&byte).cast(), 1)
            };
        }
    }
}

impl StdioWrite for PollableFdWriter {
    fn supports_sync_commit(&self) -> bool {
        !matches!(self.mode, WriteMode::Offloaded { .. })
    }

    fn has_committed_write_in_flight(&self) -> bool {
        matches!(self.pending, PendingOp::Writing(_))
    }

    fn set_final_commit_tracker(&mut self, tracker: Option<FinalCommitTracker>) {
        self.final_commit_tracker = tracker;
    }

    fn take_final_commit_tracker(&mut self) -> Option<FinalCommitTracker> {
        self.final_commit_tracker.take()
    }

    fn poll_ready_for_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<io::Result<()>> {
        let poll_before_write = matches!(
            self.mode,
            WriteMode::Offloaded {
                poll_before_write: true
            }
        );
        if !poll_before_write {
            return Poll::Ready(Ok(()));
        }
        loop {
            match &mut self.pending {
                PendingOp::Polling(rx, _) => match Pin::new(rx).poll(cx) {
                    Poll::Pending => return Poll::Pending,
                    Poll::Ready(Ok(Ok(()))) => {
                        self.pending = PendingOp::Idle;
                    }
                    Poll::Ready(Ok(Err(e))) => {
                        self.pending = PendingOp::Idle;
                        return Poll::Ready(Err(e));
                    }
                    Poll::Ready(Err(_)) => {
                        self.pending = PendingOp::Idle;
                        return Poll::Ready(Err(io::Error::other(
                            "stdout readiness waiter cancelled",
                        )));
                    }
                },
                PendingOp::Writing(_) => return Poll::Ready(Ok(())),
                PendingOp::Idle => {}
            }
            match self.poll_ready_now() {
                Ok(true) => return Poll::Ready(Ok(())),
                Ok(false) => {
                    let rx = self.start_poll_waiter();
                    match Pin::new(rx).poll(cx) {
                        Poll::Pending => return Poll::Pending,
                        Poll::Ready(Ok(Ok(()))) => {
                            self.pending = PendingOp::Idle;
                            continue;
                        }
                        Poll::Ready(Ok(Err(e))) => {
                            self.pending = PendingOp::Idle;
                            return Poll::Ready(Err(e));
                        }
                        Poll::Ready(Err(_)) => {
                            self.pending = PendingOp::Idle;
                            return Poll::Ready(Err(io::Error::other(
                                "stdout readiness waiter cancelled",
                            )));
                        }
                    }
                }
                Err(e) => return Poll::Ready(Err(e)),
            }
        }
    }
}

impl AsyncWrite for PollableFdWriter {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        if buf.is_empty() {
            return Poll::Ready(Ok(0));
        }
        loop {
            match &mut self.pending {
                PendingOp::Polling(rx, _) => match Pin::new(rx).poll(cx) {
                    Poll::Pending => return Poll::Pending,
                    Poll::Ready(Ok(Ok(()))) => {
                        self.pending = PendingOp::Idle;
                    }
                    Poll::Ready(Ok(Err(e))) => {
                        self.pending = PendingOp::Idle;
                        return Poll::Ready(Err(e));
                    }
                    Poll::Ready(Err(_)) => {
                        self.pending = PendingOp::Idle;
                        return Poll::Ready(Err(io::Error::other(
                            "stdout readiness waiter cancelled",
                        )));
                    }
                },
                PendingOp::Writing(rx) => match Pin::new(rx).poll(cx) {
                    Poll::Pending => return Poll::Pending,
                    Poll::Ready(Ok(OffloadedWriteOutcome {
                        result: Ok(Some(n)),
                        returned_tracker,
                    })) => {
                        self.pending = PendingOp::Idle;
                        if let Some(tracker) = returned_tracker {
                            self.final_commit_tracker = Some(tracker);
                        }
                        return Poll::Ready(Ok(n));
                    }
                    Poll::Ready(Ok(OffloadedWriteOutcome {
                        result: Ok(None),
                        returned_tracker,
                    })) => {
                        self.pending = PendingOp::Idle;
                        if let Some(tracker) = returned_tracker {
                            self.final_commit_tracker = Some(tracker);
                        }
                        let rx = self.start_poll_waiter();
                        match Pin::new(rx).poll(cx) {
                            Poll::Pending => return Poll::Pending,
                            Poll::Ready(Ok(Ok(()))) => {
                                self.pending = PendingOp::Idle;
                                continue;
                            }
                            Poll::Ready(Ok(Err(e))) => {
                                self.pending = PendingOp::Idle;
                                return Poll::Ready(Err(e));
                            }
                            Poll::Ready(Err(_)) => {
                                self.pending = PendingOp::Idle;
                                return Poll::Ready(Err(io::Error::other(
                                    "stdout readiness waiter cancelled",
                                )));
                            }
                        }
                    }
                    Poll::Ready(Ok(OffloadedWriteOutcome {
                        result: Err(e),
                        returned_tracker,
                    })) => {
                        self.pending = PendingOp::Idle;
                        drop(returned_tracker);
                        return Poll::Ready(Err(e));
                    }
                    Poll::Ready(Err(_)) => {
                        self.pending = PendingOp::Idle;
                        return Poll::Ready(Err(io::Error::other(
                            "stdout offloaded writer cancelled",
                        )));
                    }
                },
                PendingOp::Idle => {}
            }

            match &self.mode {
                WriteMode::Socket => match self.send_socket_nonblocking(buf) {
                    Ok(Some(n)) => return Poll::Ready(Ok(n)),
                    Ok(None) => {
                        let rx = self.start_poll_waiter();
                        match Pin::new(rx).poll(cx) {
                            Poll::Pending => return Poll::Pending,
                            Poll::Ready(Ok(Ok(()))) => {
                                self.pending = PendingOp::Idle;
                                continue;
                            }
                            Poll::Ready(Ok(Err(e))) => {
                                self.pending = PendingOp::Idle;
                                return Poll::Ready(Err(e));
                            }
                            Poll::Ready(Err(_)) => {
                                self.pending = PendingOp::Idle;
                                return Poll::Ready(Err(io::Error::other(
                                    "stdout readiness waiter cancelled",
                                )));
                            }
                        }
                    }
                    Err(e) => return Poll::Ready(Err(e)),
                },
                WriteMode::Offloaded { poll_before_write } => {
                    let poll_first = *poll_before_write;
                    if poll_first {
                        match self.poll_ready_now() {
                            Ok(true) => {}
                            Ok(false) => {
                                let rx = self.start_poll_waiter();
                                match Pin::new(rx).poll(cx) {
                                    Poll::Pending => return Poll::Pending,
                                    Poll::Ready(Ok(Ok(()))) => {
                                        self.pending = PendingOp::Idle;
                                        continue;
                                    }
                                    Poll::Ready(Ok(Err(e))) => {
                                        self.pending = PendingOp::Idle;
                                        return Poll::Ready(Err(e));
                                    }
                                    Poll::Ready(Err(_)) => {
                                        self.pending = PendingOp::Idle;
                                        return Poll::Ready(Err(io::Error::other(
                                            "stdout readiness waiter cancelled",
                                        )));
                                    }
                                }
                            }
                            Err(e) => return Poll::Ready(Err(e)),
                        }
                    }
                    let rx = match self.start_offloaded_write(buf) {
                        Ok(rx) => rx,
                        Err(e) => return Poll::Ready(Err(e)),
                    };
                    match Pin::new(rx).poll(cx) {
                        Poll::Pending => return Poll::Pending,
                        Poll::Ready(Ok(OffloadedWriteOutcome {
                            result: Ok(Some(n)),
                            returned_tracker,
                        })) => {
                            self.pending = PendingOp::Idle;
                            if let Some(tracker) = returned_tracker {
                                self.final_commit_tracker = Some(tracker);
                            }
                            return Poll::Ready(Ok(n));
                        }
                        Poll::Ready(Ok(OffloadedWriteOutcome {
                            result: Ok(None),
                            returned_tracker,
                        })) => {
                            self.pending = PendingOp::Idle;
                            if let Some(tracker) = returned_tracker {
                                self.final_commit_tracker = Some(tracker);
                            }
                            let rx = self.start_poll_waiter();
                            match Pin::new(rx).poll(cx) {
                                Poll::Pending => return Poll::Pending,
                                Poll::Ready(Ok(Ok(()))) => {
                                    self.pending = PendingOp::Idle;
                                    continue;
                                }
                                Poll::Ready(Ok(Err(e))) => {
                                    self.pending = PendingOp::Idle;
                                    return Poll::Ready(Err(e));
                                }
                                Poll::Ready(Err(_)) => {
                                    self.pending = PendingOp::Idle;
                                    return Poll::Ready(Err(io::Error::other(
                                        "stdout readiness waiter cancelled",
                                    )));
                                }
                            }
                        }
                        Poll::Ready(Ok(OffloadedWriteOutcome {
                            result: Err(e),
                            returned_tracker,
                        })) => {
                            self.pending = PendingOp::Idle;
                            drop(returned_tracker);
                            return Poll::Ready(Err(e));
                        }
                        Poll::Ready(Err(_)) => {
                            self.pending = PendingOp::Idle;
                            return Poll::Ready(Err(io::Error::other(
                                "stdout offloaded writer cancelled",
                            )));
                        }
                    }
                }
            }
        }
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}
