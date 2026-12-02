//! Linux `NETLINK_KOBJECT_UEVENT` hotplug monitor for `/dev/input/event*`.

use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::path::PathBuf;

const NETLINK_KOBJECT_UEVENT: libc::c_int = 15;

/// Parsed hotplug notification for a Linux `input` event device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HotplugEvent {
    /// A new `/dev/input/event*` node appeared.
    Add(PathBuf),
    /// An existing `/dev/input/event*` node was removed.
    Remove(PathBuf),
}

/// Non-blocking netlink listener receiving kernel uevents on `SUBSYSTEM=input`.
#[derive(Debug)]
pub struct UeventMonitor {
    fd: OwnedFd,
}

impl UeventMonitor {
    /// Opens and binds a `NETLINK_KOBJECT_UEVENT` socket.
    ///
    /// # Errors
    /// Returns an `io::Error` if netlink socket creation or binding is denied.
    pub fn open() -> std::io::Result<Self> {
        #[allow(unsafe_code)]
        let raw_fd = unsafe {
            // SAFETY: Creating a netlink datagram socket with standard POSIX flags.
            libc::socket(
                libc::AF_NETLINK,
                libc::SOCK_DGRAM | libc::SOCK_NONBLOCK | libc::SOCK_CLOEXEC,
                NETLINK_KOBJECT_UEVENT,
            )
        };
        if raw_fd < 0 {
            return Err(std::io::Error::last_os_error());
        }

        #[allow(unsafe_code)]
        let fd = unsafe {
            // SAFETY: `raw_fd` is a newly created valid socket descriptor.
            OwnedFd::from_raw_fd(raw_fd)
        };

        #[allow(unsafe_code)]
        let mut addr: libc::sockaddr_nl = unsafe {
            // SAFETY: `sockaddr_nl` is plain-old-data and zero-initialization is valid.
            std::mem::zeroed()
        };
        addr.nl_family = libc::AF_NETLINK as libc::sa_family_t;
        addr.nl_pid = 0;
        addr.nl_groups = 1; // Kernel uevents multicast group

        #[allow(unsafe_code)]
        let rc = unsafe {
            // SAFETY: `addr` matches `socklen_t` of `sockaddr_nl`.
            libc::bind(
                fd.as_raw_fd(),
                (&raw const addr).cast::<libc::sockaddr>(),
                std::mem::size_of::<libc::sockaddr_nl>() as libc::socklen_t,
            )
        };
        if rc < 0 {
            return Err(std::io::Error::last_os_error());
        }

        Ok(Self { fd })
    }

    /// Raw file descriptor for `poll(2)`.
    #[must_use]
    pub fn as_raw_fd(&self) -> RawFd {
        self.fd.as_raw_fd()
    }

    /// Reads one pending uevent datagram without blocking, returning `Some` if it's an `event*` device event.
    #[must_use]
    pub fn try_read_event(&self) -> Option<HotplugEvent> {
        let mut buf = [0_u8; 4096];
        #[allow(unsafe_code)]
        let n = unsafe {
            // SAFETY: `buf` is a 4096-byte writable stack buffer.
            libc::recv(
                self.fd.as_raw_fd(),
                buf.as_mut_ptr().cast::<libc::c_void>(),
                buf.len(),
                0,
            )
        };
        if n <= 0 {
            return None;
        }
        parse_uevent_datagram(&buf[..n as usize])
    }
}

/// Parses a NUL-delimited kernel uevent payload into a [`HotplugEvent`] if applicable.
#[must_use]
pub fn parse_uevent_datagram(payload: &[u8]) -> Option<HotplugEvent> {
    let mut action: Option<&str> = None;
    let mut subsystem_is_input = false;
    let mut devname: Option<&str> = None;

    for part in payload.split(|&b| b == 0) {
        let Ok(s) = std::str::from_utf8(part) else {
            continue;
        };
        if let Some(val) = s.strip_prefix("ACTION=") {
            action = Some(val);
        } else if s == "SUBSYSTEM=input" {
            subsystem_is_input = true;
        } else if let Some(val) = s.strip_prefix("DEVNAME=") {
            devname = Some(val);
        }
    }

    if !subsystem_is_input {
        return None;
    }

    let dev = devname?;
    let file_name = dev.rsplit('/').next()?;
    if !file_name.starts_with("event") {
        return None;
    }
    let path = PathBuf::from("/dev").join(dev);

    match action? {
        "add" => Some(HotplugEvent::Add(path)),
        "remove" => Some(HotplugEvent::Remove(path)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_input_event_add_and_remove_uevents() {
        let add_msg = b"add@/devices/pci0/usb1/input/input12/event7\0ACTION=add\0SUBSYSTEM=input\0DEVNAME=input/event7\0";
        assert_eq!(
            parse_uevent_datagram(add_msg),
            Some(HotplugEvent::Add(PathBuf::from("/dev/input/event7")))
        );

        let rm_msg = b"remove@/devices/pci0/usb1/input/input12/event7\0ACTION=remove\0SUBSYSTEM=input\0DEVNAME=input/event7\0";
        assert_eq!(
            parse_uevent_datagram(rm_msg),
            Some(HotplugEvent::Remove(PathBuf::from("/dev/input/event7")))
        );

        let js_msg = b"add@/devices/input/js0\0ACTION=add\0SUBSYSTEM=input\0DEVNAME=input/js0\0";
        assert_eq!(parse_uevent_datagram(js_msg), None);
    }
}
