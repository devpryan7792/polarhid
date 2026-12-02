//! `polarhid-daemon` library modules for `EV_SYN` frame batching, hotplug, IPC, and Linux input I/O.

pub mod config_store;
pub mod frame;
pub mod hotplug;
pub mod ipc;
pub mod sys_input;

pub use config_store::ProfileSet;
pub use frame::{FrameBatcher, RawInputEvent, FRAME_OUT_CAPACITY};
pub use hotplug::{parse_uevent_datagram, HotplugEvent, UeventMonitor};
pub use ipc::{
    default_socket_path, send_ipc_request, ActiveDeviceStatus, DaemonStatus, DiscoveredDeviceDto,
    IpcRequest, IpcResponse, IpcServer,
};
pub use sys_input::{
    discover_mice, probe_device, DeviceInfo, EvdevDevice, InputError, UinputDevice,
};
