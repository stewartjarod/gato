//! Hotplug: udev's device events instead of a fast scan.
//!
//! One device scan (hidapi walks every hidraw node through udev) costs about 50 ms, so scanning every
//! 2 s was most of the daemon's idle CPU. This thread listens to udev's netlink broadcast, which is
//! sent after the rules ran (so the uaccess ACL is already on the node), and reports every hidraw
//! event. The loop then scans soon, and otherwise only rarely.

use crate::daemon::Ev;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::sync::mpsc::Sender;
use std::thread;

/// The netlink multicast group of udev's processed events (1 would be the kernel's raw ones).
const UDEV_GROUP: u32 = 2;

/// True for a udev event about a hidraw node. Both udev's binary header and the kernel's
/// `action@devpath` line are followed by NUL-separated `KEY=value` properties.
pub fn is_hidraw_event(msg: &[u8]) -> bool {
    msg.split(|b| *b == 0)
        .any(|field| field == b"SUBSYSTEM=hidraw")
}

/// Listen on a thread and send `Ev::Hotplug` for every hidraw event (and when events were lost),
/// or `Ev::HotplugStopped` if the socket fails later.
/// Returns false when the socket can't be opened; the daemon then keeps scanning every 2 s.
pub fn spawn(events: Sender<Ev>) -> bool {
    // SAFETY: plain socket(2)/bind(2) calls; the descriptor is owned right after creation.
    let fd = unsafe {
        libc::socket(
            libc::AF_NETLINK,
            libc::SOCK_DGRAM | libc::SOCK_CLOEXEC,
            libc::NETLINK_KOBJECT_UEVENT,
        )
    };
    if fd < 0 {
        log::warn!("hotplug: no netlink socket; scanning for decks every 2 s");
        return false;
    }
    // SAFETY: fd is a fresh descriptor that nothing else owns.
    let sock = unsafe { OwnedFd::from_raw_fd(fd) };
    // SAFETY: sockaddr_nl is plain data; all-zero is a valid value.
    let mut addr: libc::sockaddr_nl = unsafe { std::mem::zeroed() };
    addr.nl_family = libc::AF_NETLINK as libc::sa_family_t;
    addr.nl_groups = UDEV_GROUP;
    // SAFETY: addr is a valid sockaddr_nl and the length matches it.
    let rc = unsafe {
        libc::bind(
            sock.as_raw_fd(),
            (&addr as *const libc::sockaddr_nl).cast(),
            std::mem::size_of::<libc::sockaddr_nl>() as libc::socklen_t,
        )
    };
    if rc < 0 {
        log::warn!("hotplug: cannot join udev events; scanning for decks every 2 s");
        return false;
    }
    thread::spawn(move || {
        let mut buf = vec![0u8; 16 * 1024];
        loop {
            // SAFETY: buf is valid for buf.len() bytes for the whole call.
            let n = unsafe { libc::recv(sock.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len(), 0) };
            let relevant = if n < 0 {
                match std::io::Error::last_os_error().raw_os_error() {
                    Some(libc::EINTR) => continue,
                    // The socket overflowed: events were lost, so look once.
                    Some(libc::ENOBUFS) => true,
                    _ => {
                        log::warn!("hotplug: udev events stopped; scanning for decks every 2 s");
                        let _ = events.send(Ev::HotplugStopped);
                        return;
                    }
                }
            } else {
                is_hidraw_event(&buf[..n as usize])
            };
            if relevant && events.send(Ev::Hotplug).is_err() {
                return;
            }
        }
    });
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_hidraw_events_count() {
        let kernel = b"add@/devices/pci0000:00/usb5/5-1/5-1:1.0/0003:0FD9:0080.0042/hidraw/hidraw12\0ACTION=add\0DEVPATH=/devices/x\0SUBSYSTEM=hidraw\0DEVNAME=hidraw12\0SEQNUM=1\0";
        assert!(is_hidraw_event(kernel));
        let mut udev = b"libudev\0\xfe\xed\xca\xfe\x28\0\0\0".to_vec();
        udev.extend_from_slice(b"ACTION=remove\0SUBSYSTEM=hidraw\0DEVNAME=/dev/hidraw12\0");
        assert!(is_hidraw_event(&udev));
        assert!(!is_hidraw_event(
            b"add@/devices/x/usb6/6-2\0ACTION=add\0SUBSYSTEM=usb\0DEVTYPE=usb_device\0"
        ));
        assert!(!is_hidraw_event(b"ACTION=add\0SUBSYSTEM=hidrawx\0"));
    }
}
