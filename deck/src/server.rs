//! Unix socket server: JSON lines in, JSON lines out.
//!
//! The socket sits in a 0700 folder we own, is 0600 itself, and each connection must come from
//! our own uid (`SO_PEERCRED`); there is no idle timeout. Every client is bounded both ways, so
//! no client can grow the daemon's memory or hold up its event loop:
//! - in: a line over [`MAX_LINE`] closes the connection, and the reader stops reading while
//!   [`MAX_PENDING`] of its lines wait for the event loop (the kernel socket buffer then pushes
//!   back on the sender);
//! - out: events go to a per-client queue that never blocks the event loop; a client whose queue
//!   passes [`OUT_BUDGET`] bytes has stopped reading and is dropped;
//! - at most [`MAX_CLIENTS`] are served at once; the next gets one `busy` error line and is
//!   closed.

use crate::daemon::Ev;
use std::collections::VecDeque;
use std::fs::{self, DirBuilder};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::Shutdown;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::Duration;

/// Longest line a client may send, newline excluded. Every op is far smaller.
pub const MAX_LINE: usize = 64 * 1024;
/// Most clients served at once.
pub const MAX_CLIENTS: usize = 16;

/// Lines read from one client that the daemon has not handled yet; the reader waits at this.
/// With [`MAX_CLIENTS`] and [`MAX_LINE`]: at most 16 x 16 x 64 KiB = 16 MiB of unhandled input.
pub const MAX_PENDING: usize = 16;
/// Bytes queued for one client before it counts as not reading and is dropped.
pub const OUT_BUDGET: usize = 4 * 1024 * 1024;

/// Our uid.
fn my_uid() -> u32 {
    // SAFETY: getuid has no arguments and cannot fail.
    unsafe { libc::getuid() }
}

/// Bind the client socket. The directory is created 0700 and must be a real directory (not a
/// symlink) owned by us; the socket is 0600. A stale socket file is replaced; a live one means
/// another daemon is running and is an `AddrInUse` error.
pub fn bind(path: &Path) -> io::Result<UnixListener> {
    let dir = path
        .parent()
        .ok_or_else(|| io::Error::other("socket path has no directory"))?;
    socket_dir(dir, my_uid())?;
    if path.exists() {
        if UnixStream::connect(path).is_ok() {
            return Err(io::Error::new(
                io::ErrorKind::AddrInUse,
                "another gato-deck is already listening",
            ));
        }
        let _ = fs::remove_file(path);
    }
    // SAFETY: umask only affects files created while it is set; restored immediately.
    let old = unsafe { libc::umask(0o077) };
    let listener = UnixListener::bind(path);
    unsafe {
        libc::umask(old);
    }
    let listener = listener?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    Ok(listener)
}

/// Create `dir` (mode 0700) if needed, then refuse it unless `symlink_metadata` shows a
/// directory owned by `uid`; finally make sure it is 0700.
fn socket_dir(dir: &Path, uid: u32) -> io::Result<()> {
    match DirBuilder::new().recursive(true).mode(0o700).create(dir) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e),
    }
    let meta = fs::symlink_metadata(dir)?;
    let refuse = |why: &str| {
        Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("socket folder {} {why}", dir.display()),
        ))
    };
    if meta.file_type().is_symlink() {
        return refuse("is a symlink");
    }
    if !meta.is_dir() {
        return refuse("is not a directory");
    }
    if meta.uid() != uid {
        return refuse("is not owned by us");
    }
    if meta.permissions().mode() & 0o777 != 0o700 {
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

/// The uid of the process at the other end of `stream` (`SO_PEERCRED`).
fn peer_uid(stream: &UnixStream) -> Option<u32> {
    let mut cred = libc::ucred {
        pid: 0,
        uid: 0,
        gid: 0,
    };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: `cred` and `len` are valid for writes of the sizes passed.
    let rc = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&mut cred as *mut libc::ucred).cast(),
            &mut len,
        )
    };
    (rc == 0 && len as usize == std::mem::size_of::<libc::ucred>()).then_some(cred.uid)
}

/// A connection is served only when its peer is known to run as `me`.
fn peer_allowed(peer: Option<u32>, me: u32) -> bool {
    peer == Some(me)
}

/// One client's outgoing queue, shared by the daemon (push) and the client's writer (pop).
#[derive(Default)]
struct Outbox {
    state: Mutex<OutState>,
    ready: Condvar,
}

#[derive(Default)]
struct OutState {
    lines: VecDeque<String>,
    bytes: usize,
    /// No more lines: the client is gone, was cut off, or the daemon let go of it.
    closed: bool,
}

impl Outbox {
    fn close(&self) {
        if let Ok(mut st) = self.state.lock() {
            st.closed = true;
            st.lines.clear();
            st.bytes = 0;
        }
        self.ready.notify_all();
    }

    /// The next line for the writer; `None` once the outbox is closed.
    fn pop(&self) -> Option<String> {
        let mut st = self.state.lock().ok()?;
        loop {
            if st.closed {
                return None;
            }
            if let Some(line) = st.lines.pop_front() {
                st.bytes -= line.len() + 1;
                return Some(line);
            }
            st = self.ready.wait(st).ok()?;
        }
    }
}

/// The daemon's handle on one client: its outgoing queue and the socket, so a client that stops
/// reading can be cut off (its writer may be stuck in `write`, which only `shutdown` ends).
/// Dropping it (the daemon forgot the client) ends the writer.
pub struct ClientTx {
    out: Arc<Outbox>,
    stream: UnixStream,
}

impl ClientTx {
    /// Queue one line; never blocks. False when the client is gone or was just cut off for
    /// passing [`OUT_BUDGET`] queued bytes (its socket is shut down, which ends both of its
    /// threads).
    pub fn send(&self, line: String) -> bool {
        let Ok(mut st) = self.out.state.lock() else {
            return false;
        };
        if st.closed {
            return false;
        }
        if st.bytes + line.len() + 1 > OUT_BUDGET {
            drop(st);
            log::warn!("dropping a client that stopped reading");
            self.out.close();
            let _ = self.stream.shutdown(Shutdown::Both);
            return false;
        }
        st.bytes += line.len() + 1;
        st.lines.push_back(line);
        drop(st);
        self.out.ready.notify_one();
        true
    }
}

impl Drop for ClientTx {
    fn drop(&mut self) {
        self.out.close();
    }
}

/// How many of one client's lines wait for the event loop. Each line travels with a
/// [`Ticket`]; the reader waits while [`MAX_PENDING`] are out.
#[derive(Default)]
struct Pending {
    count: Mutex<usize>,
    freed: Condvar,
}

impl Pending {
    /// Wait for room, then take a ticket.
    fn take(self: &Arc<Self>) -> Ticket {
        let mut n = self.count.lock().unwrap_or_else(|e| e.into_inner());
        while *n >= MAX_PENDING {
            n = self
                .freed
                .wait_timeout(n, Duration::from_millis(100))
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
        *n += 1;
        Ticket(self.clone())
    }
}

/// Carried with each [`Ev::ClientLine`]; dropping it (once the event loop has handled the line)
/// lets the client's reader read on.
pub struct Ticket(Arc<Pending>);

impl Drop for Ticket {
    fn drop(&mut self) {
        let mut n = self.0.count.lock().unwrap_or_else(|e| e.into_inner());
        *n = n.saturating_sub(1);
        drop(n);
        self.0.freed.notify_one();
    }
}

/// Accept clients until the listener fails. Each client gets a reader thread (lines to the
/// daemon) and a writer thread (events back).
pub fn accept_loop(listener: UnixListener, events: Sender<Ev>) {
    let active = Arc::new(AtomicUsize::new(0));
    let me = my_uid();
    let mut next_id: u64 = 1;
    for stream in listener.incoming() {
        let Ok(stream) = stream else { continue };
        if !peer_allowed(peer_uid(&stream), me) {
            log::warn!("refused a client running as another user");
            continue;
        }
        if active.load(Ordering::SeqCst) >= MAX_CLIENTS {
            log::warn!("refused a client: {MAX_CLIENTS} already connected");
            refuse_busy(stream);
            continue;
        }
        let slot = Slot::take(&active);
        let id = next_id;
        next_id += 1;
        let events = events.clone();
        thread::spawn(move || {
            let _slot = slot;
            client(id, stream, events);
        });
    }
}

/// Tell a client over [`MAX_CLIENTS`] why it is closed: one `busy` error line, written without
/// waiting (a client that does not read just misses it).
fn refuse_busy(mut stream: UnixStream) {
    let _ = stream.set_nonblocking(true);
    let line = crate::protocol::ev_error(BUSY_CODE, BUSY_MESSAGE) + "\n";
    let _ = stream.write_all(line.as_bytes());
    let _ = stream.shutdown(Shutdown::Both);
}

/// The error a client over [`MAX_CLIENTS`] gets (`gato` reports it as such).
pub const BUSY_CODE: &str = "busy";
pub const BUSY_MESSAGE: &str = "too many clients";

/// One of the [`MAX_CLIENTS`] slots, freed when the client's reader thread ends.
struct Slot(Arc<AtomicUsize>);

impl Slot {
    fn take(active: &Arc<AtomicUsize>) -> Slot {
        active.fetch_add(1, Ordering::SeqCst);
        Slot(active.clone())
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

fn client(id: u64, stream: UnixStream, events: Sender<Ev>) {
    let (Ok(mut writer), Ok(handle)) = (stream.try_clone(), stream.try_clone()) else {
        return;
    };
    let out = Arc::new(Outbox::default());
    // The writer starts first, so the daemon's connect replay is drained as it is queued.
    {
        let out = out.clone();
        thread::spawn(move || {
            while let Some(line) = out.pop() {
                if writer
                    .write_all(line.as_bytes())
                    .and_then(|_| writer.write_all(b"\n"))
                    .is_err()
                {
                    break;
                }
            }
            // A failed write: later sends report the client gone.
            out.close();
        });
    }
    if events
        .send(Ev::ClientConnected(
            id,
            ClientTx {
                out,
                stream: handle,
            },
        ))
        .is_err()
    {
        return;
    }
    let pending = Arc::new(Pending::default());
    let mut reader = BufReader::new(&stream);
    loop {
        match read_line(&mut reader) {
            Line::Text(line) if !line.trim().is_empty() => {
                let ticket = pending.take();
                if events.send(Ev::ClientLine(id, line, ticket)).is_err() {
                    break;
                }
            }
            Line::Text(_) => {}
            Line::TooLong => {
                log::warn!("dropping a client that sent a line over {MAX_LINE} bytes");
                break;
            }
            Line::End => break,
        }
    }
    // Ends the writer too, should it be stuck writing to a client that stopped reading.
    let _ = stream.shutdown(Shutdown::Both);
    let _ = events.send(Ev::ClientGone(id));
}

#[derive(Debug, PartialEq)]
enum Line {
    Text(String),
    TooLong,
    End,
}

/// One line of at most [`MAX_LINE`] bytes (without its `\n`, or a `\r` before that), read
/// through `take` so an endless line never grows past the cap. End of input, a read error or a
/// line that is not UTF-8 ends the connection; a last line without `\n` still counts.
fn read_line(reader: &mut impl BufRead) -> Line {
    let mut buf = Vec::new();
    match reader
        .by_ref()
        .take(MAX_LINE as u64 + 1)
        .read_until(b'\n', &mut buf)
    {
        Ok(0) | Err(_) => return Line::End,
        Ok(_) => {}
    }
    if buf.last() == Some(&b'\n') {
        buf.pop();
        if buf.last() == Some(&b'\r') {
            buf.pop();
        }
    } else if buf.len() > MAX_LINE {
        return Line::TooLong;
    }
    match String::from_utf8(buf) {
        Ok(s) => Line::Text(s),
        Err(_) => Line::End,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn lines_are_capped_without_reading_past_the_cap() {
        let exact = "a".repeat(MAX_LINE);
        let mut r = Cursor::new(format!("{exact}\nnext\r\nlast"));
        assert_eq!(read_line(&mut r), Line::Text(exact.clone()));
        assert_eq!(read_line(&mut r), Line::Text("next".into()));
        assert_eq!(read_line(&mut r), Line::Text("last".into()));
        assert_eq!(read_line(&mut r), Line::End);

        let mut r = Cursor::new(format!("{exact}b\nmore"));
        assert_eq!(read_line(&mut r), Line::TooLong);
        assert_eq!(r.position(), MAX_LINE as u64 + 1, "read past the cap");

        let mut r = Cursor::new(vec![0xff, b'\n']);
        assert_eq!(read_line(&mut r), Line::End);
    }

    #[test]
    fn only_our_own_uid_is_served() {
        let (a, _b) = UnixStream::pair().unwrap();
        let me = my_uid();
        assert_eq!(peer_uid(&a), Some(me));
        assert!(peer_allowed(peer_uid(&a), me));
        assert!(!peer_allowed(Some(me + 1), me));
        assert!(!peer_allowed(None, me));
    }

    #[test]
    fn the_socket_folder_must_be_our_own_directory() {
        let base = crate::testutil::sock_tmp("srv");
        let me = my_uid();
        let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;

        // Created 0700, and an existing looser folder is tightened.
        let dir = base.join("gato");
        socket_dir(&dir, me).unwrap();
        assert_eq!(mode(&dir), 0o700);
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
        socket_dir(&dir, me).unwrap();
        assert_eq!(mode(&dir), 0o700);

        // Someone else's folder is refused (simulated: we pretend to be uid `me + 1`).
        let err = socket_dir(&dir, me + 1).unwrap_err();
        assert!(err.to_string().contains("not owned by us"), "{err}");

        // A symlink to a directory, even our own, is refused and its target left alone.
        let target = base.join("elsewhere");
        fs::create_dir(&target).unwrap();
        fs::set_permissions(&target, fs::Permissions::from_mode(0o755)).unwrap();
        let link = base.join("link");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let err = socket_dir(&link, me).unwrap_err();
        assert!(err.to_string().contains("is a symlink"), "{err}");
        assert_eq!(mode(&target), 0o755);
        assert!(bind(&link.join("deck.sock")).is_err());
        assert!(!target.join("deck.sock").exists());

        // A file is refused.
        let file = base.join("file");
        fs::write(&file, "").unwrap();
        let err = socket_dir(&file, me).unwrap_err();
        assert!(err.to_string().contains("not a directory"), "{err}");

        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn sends_never_wait_and_a_client_over_its_budget_is_cut_off() {
        let (ours, theirs) = UnixStream::pair().unwrap();
        let c = ClientTx {
            out: Arc::new(Outbox::default()),
            stream: ours,
        };
        // Nobody drains this queue: every send returns at once until the budget is passed.
        let line = "x".repeat(1023);
        let started = std::time::Instant::now();
        let fits = OUT_BUDGET / 1024;
        for i in 0..fits {
            assert!(c.send(line.clone()), "line {i} is within the budget");
        }
        assert!(!c.send(line.clone()), "one line over the budget");
        assert!(!c.send("later".into()), "a cut-off client stays gone");
        assert!(
            started.elapsed() < std::time::Duration::from_secs(1),
            "sending took {:?}",
            started.elapsed()
        );
        // The socket was shut down: the other end reads end of file.
        let mut buf = [0u8; 8];
        assert_eq!((&theirs).read(&mut buf).unwrap(), 0);
    }

    #[test]
    fn the_writer_ends_when_the_daemon_lets_go() {
        let out = Arc::new(Outbox::default());
        let (ours, _theirs) = UnixStream::pair().unwrap();
        let c = ClientTx {
            out: out.clone(),
            stream: ours,
        };
        assert!(c.send("a".into()));
        assert_eq!(out.pop().as_deref(), Some("a"));
        let waiter = {
            let out = out.clone();
            std::thread::spawn(move || out.pop())
        };
        std::thread::sleep(std::time::Duration::from_millis(50));
        drop(c);
        assert_eq!(waiter.join().unwrap(), None);
    }

    #[test]
    fn unhandled_input_is_at_most_16_mib_in_all() {
        // Worst case the docs state: 16 clients x 16 pending lines x 64 KiB.
        assert_eq!(MAX_PENDING, 16);
        assert_eq!(MAX_CLIENTS * MAX_PENDING * MAX_LINE, 16 * 1024 * 1024);
    }

    #[test]
    fn a_reader_waits_while_its_lines_are_not_handled() {
        // Nobody handles the events: the reader must stop at MAX_PENDING lines, so the socket
        // buffer pushes back on the sender instead of the daemon's queue growing.
        let (ours, mut theirs) = UnixStream::pair().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || client(1, ours, tx));
        theirs.set_nonblocking(true).unwrap();
        let line = format!(
            "{{\"op\":\"state\",\"key\":\"k\",\"value\":\"{}\"}}\n",
            "v".repeat(1000)
        );
        let mut written = 0;
        for _ in 0..5000 {
            match theirs.write_all(line.as_bytes()) {
                Ok(()) => written += 1,
                Err(_) => break,
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(300));
        // Keep every event (and so every ticket) while counting.
        let events: Vec<Ev> = rx.try_iter().collect();
        let lines = events
            .iter()
            .filter(|ev| matches!(ev, Ev::ClientLine(..)))
            .count();
        assert!(written > 64, "wrote only {written}");
        assert_eq!(lines, MAX_PENDING, "lines queued while none was handled");
    }
}
