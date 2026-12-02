//! Linux `evdev` and `uinput` system wrappers with panic-safe ungrab guarantees.

use crate::frame::{RawInputEvent, BTN_LEFT, EV_KEY, EV_MSC, EV_REL, EV_SYN, REL_X, REL_Y};
use std::ffi::CStr;
use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::Once;
use thiserror::Error;

const EVIOCGID: libc::c_ulong = 0x8008_4502;
const EVIOCGRAB: libc::c_ulong = 0x4004_4590;
const EVIOCGNAME_256: libc::c_ulong = 0x8100_4506;
const EVIOCGBIT_EV_8: libc::c_ulong = 0x8008_4520;
const EVIOCGBIT_KEY_96: libc::c_ulong = 0x8060_4521;
const EVIOCGBIT_REL_8: libc::c_ulong = 0x8008_4522;
const EVIOCGBIT_MSC_8: libc::c_ulong = 0x8008_4524;

const UI_DEV_CREATE: libc::c_ulong = 0x5501;
const UI_DEV_DESTROY: libc::c_ulong = 0x5502;
const UI_DEV_SETUP: libc::c_ulong = 0x405c_5503;
const UI_SET_EVBIT: libc::c_ulong = 0x4004_5564;
const UI_SET_KEYBIT: libc::c_ulong = 0x4004_5565;
const UI_SET_RELBIT: libc::c_ulong = 0x4004_5566;
const UI_SET_MSCBIT: libc::c_ulong = 0x4004_5568;
const UI_SET_PROPBIT: libc::c_ulong = 0x4004_556e;

const INPUT_PROP_POINTER: libc::c_int = 0x00;
const BUS_VIRTUAL: u16 = 0x06;
const UINPUT_MAX_NAME_SIZE: usize = 80;
const MAX_GRAB_SLOTS: usize = 16;

/// Virtual device name prefix used to prevent grabbing our own `uinput` output.
pub const VIRTUAL_DEVICE_NAME: &str = "polarhid virtual mouse";

static ACTIVE_GRAB_FDS: [AtomicI32; MAX_GRAB_SLOTS] =
    [const { AtomicI32::new(-1) }; MAX_GRAB_SLOTS];
static PANIC_HOOK_ONCE: Once = Once::new();

/// Errors returned by Linux input device operations.
#[derive(Debug, Error)]
pub enum InputError {
    /// Failed to open or query a `/dev/input/event*` or `/dev/uinput` device.
    #[error("input I/O error at `{path}`: {source}")]
    Io {
        /// Device path involved.
        path: PathBuf,
        /// Underlying OS error.
        #[source]
        source: io::Error,
    },

    /// No physical pointer mouse matching the criteria was found.
    #[error("no matching mouse device found")]
    NoMatchingDevice,

    /// Physical device disconnected (`ENODEV`) or `read`/`write` EOF.
    #[error("device disconnected: {0}")]
    Disconnected(PathBuf),
}

/// Linux `struct input_id`.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct InputId {
    /// Bus type (`BUS_USB`, `BUS_BLUETOOTH`, etc.).
    pub bustype: u16,
    /// Vendor ID.
    pub vendor: u16,
    /// Product ID.
    pub product: u16,
    /// Hardware version.
    pub version: u16,
}

impl InputId {
    /// Formats `vendor:product` as lowercase hex (`"046d:c094"`).
    #[must_use]
    pub fn vid_pid(self) -> String {
        format!("{:04x}:{:04x}", self.vendor, self.product)
    }
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
struct UinputSetup {
    id: InputId,
    name: [u8; UINPUT_MAX_NAME_SIZE],
    ff_effects_max: u32,
}

/// Bitmasks describing capabilities mirrored from a physical mouse.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceCapabilities {
    /// Supported `EV_*` types (1-byte bitmask is plenty since `EV_MAX = 0x1f`).
    pub ev_bits: [u8; 8],
    /// Supported `EV_KEY` codes (`0..768` bits = 96 bytes).
    pub key_bits: [u8; 96],
    /// Supported `EV_REL` codes (`0..64` bits = 8 bytes).
    pub rel_bits: [u8; 8],
    /// Supported `EV_MSC` codes (`0..64` bits = 8 bytes).
    pub msc_bits: [u8; 8],
}

impl DeviceCapabilities {
    #[must_use]
    pub const fn has_bit(mask: &[u8], code: u16) -> bool {
        let idx = (code as usize) / 8;
        let bit = (code as usize) % 8;
        if idx >= mask.len() {
            return false;
        }
        (mask[idx] & (1_u8 << bit)) != 0
    }

    /// Returns `true` if this device behaves like a relative pointer mouse and is not our own virtual device.
    #[must_use]
    pub fn is_physical_mouse(&self, name: &str) -> bool {
        if name.starts_with("polarhid") {
            return false;
        }
        Self::has_bit(&self.ev_bits, EV_REL)
            && Self::has_bit(&self.rel_bits, REL_X)
            && Self::has_bit(&self.rel_bits, REL_Y)
            && Self::has_bit(&self.ev_bits, EV_KEY)
            && Self::has_bit(&self.key_bits, BTN_LEFT)
    }
}

/// Summary metadata for a discovered `/dev/input/event*` mouse candidate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceInfo {
    /// Device node path (e.g., `/dev/input/event5`).
    pub path: PathBuf,
    /// Human-readable device name.
    pub name: String,
    /// USB/BT hardware IDs.
    pub id: InputId,
    /// Capability bitmasks.
    pub caps: DeviceCapabilities,
}

impl DeviceInfo {
    /// Returns `"VID:PID"` string.
    #[must_use]
    pub fn vid_pid(&self) -> String {
        self.id.vid_pid()
    }
}

/// Installs a process-wide panic hook that releases any active `EVIOCGRAB` before unwinding.
pub fn install_panic_ungrab_hook() {
    PANIC_HOOK_ONCE.call_once(|| {
        let prev = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            release_all_active_grabs();
            prev(info);
        }));
    });
}

fn register_grab_fd(fd: RawFd) {
    for slot in &ACTIVE_GRAB_FDS {
        if slot
            .compare_exchange(-1, fd, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
        {
            return;
        }
    }
}

fn unregister_grab_fd(fd: RawFd) {
    for slot in &ACTIVE_GRAB_FDS {
        let _ = slot.compare_exchange(fd, -1, Ordering::SeqCst, Ordering::SeqCst);
    }
}

/// Emergency release of every tracked grabbed fd (safe to invoke from panic hook).
pub fn release_all_active_grabs() {
    for slot in &ACTIVE_GRAB_FDS {
        let fd = slot.swap(-1, Ordering::SeqCst);
        if fd >= 0 {
            #[allow(unsafe_code)]
            unsafe {
                // SAFETY: `fd` was registered while open; releasing grab is best-effort on panic.
                let _ = libc::ioctl(fd, EVIOCGRAB, 0 as libc::c_int);
            }
        }
    }
}

/// Probes a specific `/dev/input/event*` device read-only without grabbing it.
///
/// # Errors
/// Returns [`InputError::Io`] if opening or ioctl queries fail.
pub fn probe_device(path: &Path) -> Result<DeviceInfo, InputError> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(path)
        .map_err(|source| InputError::Io {
            path: path.to_path_buf(),
            source,
        })?;
    let fd = file.as_raw_fd();
    let (name, id, caps) = query_device_metadata(fd, path)?;
    Ok(DeviceInfo {
        path: path.to_path_buf(),
        name,
        id,
        caps,
    })
}

/// Discovers all candidate physical mice under `/dev/input/event*`.
#[must_use]
pub fn discover_mice() -> Vec<DeviceInfo> {
    let mut paths = Vec::new();
    if let Ok(entries) = fs::read_dir("/dev/input") {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("event"))
            {
                paths.push(p);
            }
        }
    }
    paths.sort();

    let mut mice = Vec::new();
    for path in paths {
        if let Ok(info) = probe_device(&path) {
            if info.caps.is_physical_mouse(&info.name) {
                mice.push(info);
            }
        }
    }
    mice
}

/// Opened physical `evdev` input device with RAII `EVIOCGRAB` release on drop.
#[derive(Debug)]
pub struct EvdevDevice {
    file: File,
    info: DeviceInfo,
    grabbed: bool,
}

impl EvdevDevice {
    /// Opens an input device in non-blocking mode and queries its metadata.
    ///
    /// # Errors
    /// Returns [`InputError::Io`] if opening or metadata ioctls fail.
    pub fn open(path: &Path) -> Result<Self, InputError> {
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC)
            .open(path)
            .map_err(|source| InputError::Io {
                path: path.to_path_buf(),
                source,
            })?;
        let fd = file.as_raw_fd();
        let (name, id, caps) = query_device_metadata(fd, path)?;
        Ok(Self {
            file,
            info: DeviceInfo {
                path: path.to_path_buf(),
                name,
                id,
                caps,
            },
            grabbed: false,
        })
    }

    /// Returns queried device metadata.
    #[must_use]
    pub const fn info(&self) -> &DeviceInfo {
        &self.info
    }

    /// Raw file descriptor for multiplexed `poll(2)`.
    #[must_use]
    pub fn as_raw_fd(&self) -> RawFd {
        self.file.as_raw_fd()
    }

    /// Exclusively grabs this device with `EVIOCGRAB(1)` (auto-released on [`Drop`]).
    ///
    /// # Errors
    /// Returns [`InputError::Io`] if `EVIOCGRAB` fails.
    pub fn grab(&mut self) -> Result<(), InputError> {
        if self.grabbed {
            return Ok(());
        }
        install_panic_ungrab_hook();
        let fd = self.file.as_raw_fd();
        #[allow(unsafe_code)]
        let rc = unsafe {
            // SAFETY: `fd` is a valid open evdev descriptor; `EVIOCGRAB` takes integer 1.
            libc::ioctl(fd, EVIOCGRAB, 1 as libc::c_int)
        };
        if rc < 0 {
            return Err(InputError::Io {
                path: self.info.path.clone(),
                source: io::Error::last_os_error(),
            });
        }
        register_grab_fd(fd);
        self.grabbed = true;
        Ok(())
    }

    /// Releases `EVIOCGRAB` if currently held.
    pub fn ungrab(&mut self) {
        if self.grabbed {
            let fd = self.file.as_raw_fd();
            unregister_grab_fd(fd);
            #[allow(unsafe_code)]
            unsafe {
                // SAFETY: `fd` is a valid open evdev descriptor; `EVIOCGRAB(0)` releases grab.
                let _ = libc::ioctl(fd, EVIOCGRAB, 0 as libc::c_int);
            }
            self.grabbed = false;
        }
    }

    /// Polls for readability with a bounded timeout in milliseconds.
    ///
    /// # Errors
    /// Returns [`InputError::Io`] on non-`EINTR` poll errors.
    pub fn poll_readable(&self, timeout_ms: i32) -> Result<bool, InputError> {
        let mut pfd = libc::pollfd {
            fd: self.file.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        #[allow(unsafe_code)]
        let rc = unsafe {
            // SAFETY: `pfd` points to a single valid `pollfd` struct.
            libc::poll(&raw mut pfd, 1, timeout_ms)
        };
        if rc < 0 {
            let err = io::Error::last_os_error();
            if err.raw_os_error() == Some(libc::EINTR) {
                return Ok(false);
            }
            return Err(InputError::Io {
                path: self.info.path.clone(),
                source: err,
            });
        }
        if (pfd.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL)) != 0 {
            return Err(InputError::Disconnected(self.info.path.clone()));
        }
        Ok(rc > 0 && (pfd.revents & libc::POLLIN) != 0)
    }

    /// Reads up to `buf.len()` events in non-blocking mode without allocating.
    ///
    /// # Errors
    /// Returns [`InputError::Disconnected`] on `ENODEV` or EOF, or [`InputError::Io`].
    pub fn read_events(&self, buf: &mut [RawInputEvent]) -> Result<usize, InputError> {
        let mut raw_buf = [libc::input_event {
            time: libc::timeval {
                tv_sec: 0,
                tv_usec: 0,
            },
            type_: 0,
            code: 0,
            value: 0,
        }; 64];
        let max_count = buf.len().min(raw_buf.len());
        let byte_cap = max_count * std::mem::size_of::<libc::input_event>();

        #[allow(unsafe_code)]
        let n_bytes = unsafe {
            // SAFETY: `raw_buf` is valid writable memory of `byte_cap` bytes.
            libc::read(
                self.file.as_raw_fd(),
                raw_buf.as_mut_ptr().cast::<libc::c_void>(),
                byte_cap,
            )
        };
        if n_bytes < 0 {
            let err = io::Error::last_os_error();
            return match err.raw_os_error() {
                Some(libc::EAGAIN | libc::EINTR) => Ok(0),
                Some(libc::ENODEV) => Err(InputError::Disconnected(self.info.path.clone())),
                _ => Err(InputError::Io {
                    path: self.info.path.clone(),
                    source: err,
                }),
            };
        }
        if n_bytes == 0 {
            return Err(InputError::Disconnected(self.info.path.clone()));
        }

        let n_events = (n_bytes as usize) / std::mem::size_of::<libc::input_event>();
        for (dst, src) in buf.iter_mut().zip(raw_buf.iter()).take(n_events) {
            *dst = RawInputEvent {
                tv_sec: src.time.tv_sec,
                tv_usec: src.time.tv_usec,
                type_: src.type_,
                code: src.code,
                value: src.value,
            };
        }
        Ok(n_events)
    }
}

impl Drop for EvdevDevice {
    fn drop(&mut self) {
        self.ungrab();
    }
}

/// Virtual `/dev/uinput` mouse mirroring source device capabilities.
#[derive(Debug)]
pub struct UinputDevice {
    fd: OwnedFd,
}

impl UinputDevice {
    /// Creates and registers a virtual `uinput` device mirroring `source` capabilities.
    ///
    /// # Errors
    /// Returns [`InputError::Io`] if `/dev/uinput` cannot be opened or configured.
    pub fn create_mirror(source: &DeviceInfo) -> Result<Self, InputError> {
        let uinput_path = PathBuf::from("/dev/uinput");
        let file = OpenOptions::new()
            .write(true)
            .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC)
            .open(&uinput_path)
            .map_err(|err| InputError::Io {
                path: uinput_path.clone(),
                source: err,
            })?;

        let raw_fd = file.as_raw_fd();
        // Transfer ownership to OwnedFd so Drop calls UI_DEV_DESTROY before closing.
        #[allow(unsafe_code)]
        let fd = unsafe {
            // SAFETY: `into_raw_fd` transfers sole descriptor ownership into `OwnedFd`.
            use std::os::fd::IntoRawFd;
            OwnedFd::from_raw_fd(file.into_raw_fd())
        };

        let check = |rc: libc::c_int| -> Result<(), InputError> {
            if rc < 0 {
                Err(InputError::Io {
                    path: uinput_path.clone(),
                    source: io::Error::last_os_error(),
                })
            } else {
                Ok(())
            }
        };

        #[allow(unsafe_code)]
        unsafe {
            // SAFETY: `raw_fd` is a valid open `/dev/uinput` descriptor; all ioctls match Linux ABI.
            check(libc::ioctl(raw_fd, UI_SET_EVBIT, libc::c_int::from(EV_SYN)))?;
            check(libc::ioctl(raw_fd, UI_SET_EVBIT, libc::c_int::from(EV_KEY)))?;
            check(libc::ioctl(raw_fd, UI_SET_EVBIT, libc::c_int::from(EV_REL)))?;
            if DeviceCapabilities::has_bit(&source.caps.ev_bits, EV_MSC) {
                check(libc::ioctl(raw_fd, UI_SET_EVBIT, libc::c_int::from(EV_MSC)))?;
                for code in 0..64_u16 {
                    if DeviceCapabilities::has_bit(&source.caps.msc_bits, code) {
                        check(libc::ioctl(raw_fd, UI_SET_MSCBIT, libc::c_int::from(code)))?;
                    }
                }
            }

            for code in 0..768_u16 {
                if DeviceCapabilities::has_bit(&source.caps.key_bits, code) {
                    check(libc::ioctl(raw_fd, UI_SET_KEYBIT, libc::c_int::from(code)))?;
                }
            }
            for code in 0..64_u16 {
                if DeviceCapabilities::has_bit(&source.caps.rel_bits, code) {
                    check(libc::ioctl(raw_fd, UI_SET_RELBIT, libc::c_int::from(code)))?;
                }
            }
            check(libc::ioctl(raw_fd, UI_SET_PROPBIT, INPUT_PROP_POINTER))?;

            let mut setup = UinputSetup {
                id: InputId {
                    bustype: BUS_VIRTUAL,
                    vendor: source.id.vendor,
                    product: source.id.product,
                    version: source.id.version,
                },
                name: [0_u8; UINPUT_MAX_NAME_SIZE],
                ff_effects_max: 0,
            };
            let name_bytes = VIRTUAL_DEVICE_NAME.as_bytes();
            let copy_len = name_bytes.len().min(UINPUT_MAX_NAME_SIZE - 1);
            setup.name[..copy_len].copy_from_slice(&name_bytes[..copy_len]);

            check(libc::ioctl(raw_fd, UI_DEV_SETUP, &raw const setup))?;
            check(libc::ioctl(raw_fd, UI_DEV_CREATE))?;
        }

        Ok(Self { fd })
    }

    /// Writes a batch of `RawInputEvent` records to `/dev/uinput` without allocating.
    ///
    /// # Errors
    /// Returns [`InputError::Io`] on write failures.
    pub fn write_events(&self, events: &[RawInputEvent]) -> Result<(), InputError> {
        if events.is_empty() {
            return Ok(());
        }
        let mut raw_buf = [libc::input_event {
            time: libc::timeval {
                tv_sec: 0,
                tv_usec: 0,
            },
            type_: 0,
            code: 0,
            value: 0,
        }; 68];

        let count = events.len().min(raw_buf.len());
        for (dst, src) in raw_buf.iter_mut().zip(events.iter()).take(count) {
            dst.time.tv_sec = src.tv_sec;
            dst.time.tv_usec = src.tv_usec;
            dst.type_ = src.type_;
            dst.code = src.code;
            dst.value = src.value;
        }

        let byte_len = count * std::mem::size_of::<libc::input_event>();
        let mut written = 0_usize;
        let ptr = raw_buf.as_ptr().cast::<u8>();

        while written < byte_len {
            #[allow(unsafe_code)]
            let rc = unsafe {
                // SAFETY: `ptr.add(written)` points within `raw_buf` for `byte_len - written` bytes.
                libc::write(
                    self.fd.as_raw_fd(),
                    ptr.add(written).cast::<libc::c_void>(),
                    byte_len - written,
                )
            };
            if rc < 0 {
                let err = io::Error::last_os_error();
                if err.raw_os_error() == Some(libc::EINTR) {
                    continue;
                }
                return Err(InputError::Io {
                    path: PathBuf::from("/dev/uinput"),
                    source: err,
                });
            }
            written += rc as usize;
        }
        Ok(())
    }
}

impl Drop for UinputDevice {
    fn drop(&mut self) {
        #[allow(unsafe_code)]
        unsafe {
            // SAFETY: `self.fd` is a valid open `/dev/uinput` descriptor; destroy before closing.
            let _ = libc::ioctl(self.fd.as_raw_fd(), UI_DEV_DESTROY);
        }
    }
}

fn query_device_metadata(
    fd: RawFd,
    path: &Path,
) -> Result<(String, InputId, DeviceCapabilities), InputError> {
    let mut id = InputId::default();
    #[allow(unsafe_code)]
    let rc_id = unsafe {
        // SAFETY: `id` is a valid mutable `InputId` matching `struct input_id`.
        libc::ioctl(fd, EVIOCGID, &raw mut id)
    };
    if rc_id < 0 {
        return Err(InputError::Io {
            path: path.to_path_buf(),
            source: io::Error::last_os_error(),
        });
    }

    let mut name_buf = [0_u8; 256];
    #[allow(unsafe_code)]
    let rc_name = unsafe {
        // SAFETY: `name_buf` is 256 bytes matching `EVIOCGNAME(256)`.
        libc::ioctl(fd, EVIOCGNAME_256, name_buf.as_mut_ptr())
    };
    let name = if rc_name >= 0 {
        let end = name_buf
            .iter()
            .position(|&b| b == 0)
            .unwrap_or(name_buf.len());
        CStr::from_bytes_with_nul(&name_buf[..=end.min(name_buf.len() - 1)])
            .ok()
            .and_then(|s| s.to_str().ok())
            .map_or_else(|| "unknown".to_owned(), str::to_owned)
    } else {
        "unknown".to_owned()
    };

    let mut caps = DeviceCapabilities {
        ev_bits: [0_u8; 8],
        key_bits: [0_u8; 96],
        rel_bits: [0_u8; 8],
        msc_bits: [0_u8; 8],
    };

    #[allow(unsafe_code)]
    unsafe {
        // SAFETY: Buffers match sizes encoded in `EVIOCGBIT_*` constants.
        let _ = libc::ioctl(fd, EVIOCGBIT_EV_8, caps.ev_bits.as_mut_ptr());
        let _ = libc::ioctl(fd, EVIOCGBIT_KEY_96, caps.key_bits.as_mut_ptr());
        let _ = libc::ioctl(fd, EVIOCGBIT_REL_8, caps.rel_bits.as_mut_ptr());
        let _ = libc::ioctl(fd, EVIOCGBIT_MSC_8, caps.msc_bits.as_mut_ptr());
    }

    Ok((name, id, caps))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kernel_struct_sizes_match_linux_x86_64_abi() {
        assert_eq!(std::mem::size_of::<libc::input_event>(), 24);
        assert_eq!(std::mem::size_of::<UinputSetup>(), 92);
        assert_eq!(std::mem::size_of::<InputId>(), 8);
    }

    #[test]
    fn self_device_name_is_never_classified_as_physical_mouse() {
        let mut caps = DeviceCapabilities {
            ev_bits: [0_u8; 8],
            key_bits: [0_u8; 96],
            rel_bits: [0_u8; 8],
            msc_bits: [0_u8; 8],
        };
        caps.ev_bits[0] |= (1 << EV_REL) | (1 << EV_KEY);
        caps.rel_bits[0] |= (1 << REL_X) | (1 << REL_Y);
        caps.key_bits[(BTN_LEFT as usize) / 8] |= 1 << ((BTN_LEFT as usize) % 8);

        assert!(caps.is_physical_mouse("Logitech G Pro X"));
        assert!(!caps.is_physical_mouse(VIRTUAL_DEVICE_NAME));
    }
}
