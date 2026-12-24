use std::{
    io,
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    path::Path,
    time::Duration,
};

use rapiusb_core::ProbeEntry;
use tokio::{io::unix::AsyncFd, sync::mpsc, task::JoinHandle};

use crate::probe::{SysfsProbeConfig, probe_entries};

const NETLINK_KOBJECT_UEVENT: libc::c_int = 15;

fn try_open_uevent_netlink() -> io::Result<AsyncFd<OwnedFd>> {
    // SAFETY: socket() creates a new file descriptor with CLOEXEC and NONBLOCK flags;
    // return value < 0 is immediately converted into last_os_error().
    let fd = unsafe {
        libc::socket(
            libc::AF_NETLINK,
            libc::SOCK_DGRAM | libc::SOCK_NONBLOCK | libc::SOCK_CLOEXEC,
            NETLINK_KOBJECT_UEVENT,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: fd was just validated >= 0 and belongs exclusively to OwnedFd.
    let owned = unsafe { OwnedFd::from_raw_fd(fd) };

    // SAFETY: sockaddr_nl is a plain old data C struct safe to zero-initialize.
    let mut addr: libc::sockaddr_nl = unsafe { std::mem::zeroed() };
    addr.nl_family = libc::AF_NETLINK as libc::sa_family_t;
    addr.nl_pid = 0;
    addr.nl_groups = 1;

    // SAFETY: addr points to valid sockaddr_nl for the exact size of sockaddr_nl.
    let rc = unsafe {
        libc::bind(
            owned.as_raw_fd(),
            (&raw const addr).cast::<libc::sockaddr>(),
            std::mem::size_of::<libc::sockaddr_nl>() as libc::socklen_t,
        )
    };
    if rc < 0 {
        return Err(io::Error::last_os_error());
    }
    #[allow(deprecated)]
    AsyncFd::with_interest(owned, tokio::io::Interest::READABLE)
}

fn drain_relevant_uevent(fd: &OwnedFd) -> bool {
    let mut buf = [0u8; 4096];
    let mut relevant = false;
    loop {
        // SAFETY: buf is valid mutable stack memory of buf.len() bytes.
        let n = unsafe {
            libc::recv(
                fd.as_raw_fd(),
                buf.as_mut_ptr().cast::<libc::c_void>(),
                buf.len(),
                libc::MSG_DONTWAIT,
            )
        };
        if n <= 0 {
            break;
        }
        let text = String::from_utf8_lossy(&buf[..n as usize]);
        if text.contains("SUBSYSTEM=usb") || text.contains("SUBSYSTEM=block") {
            relevant = true;
        }
    }
    relevant
}

pub fn spawn_hotplug_watcher(
    cfg: SysfsProbeConfig,
    poll_interval: Duration,
) -> (mpsc::Receiver<Vec<ProbeEntry>>, JoinHandle<()>) {
    let (tx, rx) = mpsc::channel(32);
    let handle = tokio::spawn(async move {
        let netlink = if cfg.sys_root == Path::new("/sys") {
            try_open_uevent_netlink().ok()
        } else {
            None
        };

        let mut ticker = tokio::time::interval(poll_interval.max(Duration::from_millis(25)));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut last_snapshot: Option<Vec<ProbeEntry>> = None;

        loop {
            let should_probe = if let Some(afd) = &netlink {
                tokio::select! {
                    _ = tx.closed() => break,
                    _ = ticker.tick() => true,
                    guard = afd.readable() => {
                        match guard {
                            Ok(mut g) => {
                                let hit = drain_relevant_uevent(g.get_inner());
                                g.clear_ready();
                                if hit {
                                    tokio::time::sleep(Duration::from_millis(60)).await;
                                }
                                hit
                            }
                            Err(_) => true,
                        }
                    }
                }
            } else {
                tokio::select! {
                    _ = tx.closed() => break,
                    _ = ticker.tick() => true,
                }
            };

            if !should_probe {
                continue;
            }

            if let Ok(entries) = probe_entries(&cfg, None) {
                let changed = last_snapshot.as_ref() != Some(&entries);
                if changed {
                    last_snapshot = Some(entries.clone());
                    if tx.send(entries).await.is_err() {
                        break;
                    }
                }
            }
        }
    });

    (rx, handle)
}
