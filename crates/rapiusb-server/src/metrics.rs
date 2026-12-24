use std::fs;

use rapiusb_core::{DeviceLifecycleState, DeviceView, ServerMetrics};

pub fn read_hostname() -> String {
    fs::read_to_string("/etc/hostname")
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "rapi-server".into())
}

pub fn read_kernel_release() -> String {
    fs::read_to_string("/proc/sys/kernel/osrelease")
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "linux".into())
}

pub fn sample_host_metrics(
    devices: &[DeviceView],
    active_sessions: usize,
    tunnel_bytes_tx: u64,
    tunnel_bytes_rx: u64,
) -> ServerMetrics {
    let cpu_load_1m = fs::read_to_string("/proc/loadavg")
        .ok()
        .and_then(|s| s.split_ascii_whitespace().next()?.parse::<f64>().ok())
        .unwrap_or(0.0);

    let rss_bytes = fs::read_to_string("/proc/self/statm")
        .ok()
        .and_then(|s| s.split_ascii_whitespace().nth(1)?.parse::<u64>().ok())
        .map(|pages| pages.saturating_mul(4096))
        .unwrap_or(0);

    let cpu_temp_celsius = fs::read_to_string("/sys/class/thermal/thermal_zone0/temp")
        .ok()
        .and_then(|s| s.trim().parse::<f64>().ok())
        .map(|milli| (milli / 100.0).round() / 10.0);

    let mut total_devices = 0usize;
    let mut available_devices = 0usize;
    let mut in_use_devices = 0usize;
    let mut blocked_devices = 0usize;

    for d in devices {
        if d.state == DeviceLifecycleState::Removed {
            continue;
        }
        total_devices += 1;
        match d.state {
            DeviceLifecycleState::Available => available_devices += 1,
            DeviceLifecycleState::Reserved
            | DeviceLifecycleState::Connecting
            | DeviceLifecycleState::InUse
            | DeviceLifecycleState::Disconnecting => in_use_devices += 1,
            DeviceLifecycleState::Blocked
            | DeviceLifecycleState::Recovery
            | DeviceLifecycleState::Discovered => blocked_devices += 1,
            DeviceLifecycleState::Removed => {}
        }
    }

    ServerMetrics {
        cpu_load_1m,
        rss_bytes,
        cpu_temp_celsius,
        total_devices,
        available_devices,
        in_use_devices,
        blocked_devices,
        active_sessions,
        tunnel_bytes_tx,
        tunnel_bytes_rx,
    }
}
