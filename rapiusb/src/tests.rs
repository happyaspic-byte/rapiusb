use super::*;
use rapiusb_core::{BlockReason, ProbeEntry};
use rapiusb_linux::{
    SimulatedUsbIpHostBackend, SimulatedVhciBackend, UsbIpClientBackend, UsbIpHostBackend,
    spawn_hotplug_watcher, unescape_mountinfo,
};
use std::{
    fs, io,
    os::unix::fs::symlink,
    path::PathBuf,
    sync::{Arc, atomic::AtomicU64},
    time::Duration,
};

struct Fixture(PathBuf);

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

const ROOT: &str = "1 0 179:2 / / rw - ext4 /dev/mmcblk0p2 rw\n";

impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "rapiusb-{}-{:?}-{}",
            std::process::id(),
            std::thread::current().id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&root).unwrap();
        let f = Self(root);
        let usb = f.0.join("bus/usb/devices/3-1");
        fs::create_dir_all(usb.join("3-1:1.0/block/sda/sda1")).unwrap();
        fs::create_dir_all(f.0.join("class/block")).unwrap();
        for (name, value) in [
            ("idVendor", "0781"),
            ("idProduct", "5567"),
            ("speed", "480"),
            ("devnum", "2"),
            ("bDeviceClass", "00"),
            ("bNumInterfaces", "1"),
            ("manufacturer", "SanDisk"),
            ("product", "Cruzer Blade"),
            ("serial", "4C530001"),
            ("3-1:1.0/bInterfaceClass", "08"),
        ] {
            fs::write(usb.join(name), value).unwrap();
        }
        for (suffix, n) in [("sda", "8:0"), ("sda/sda1", "8:1")] {
            let p = usb.join("3-1:1.0/block").join(suffix);
            fs::write(p.join("dev"), n).unwrap();
            symlink(&p, f.0.join("class/block").join(p.file_name().unwrap())).unwrap();
        }
        f.mounts("");
        f
    }

    fn cfg(&self) -> SysfsProbeConfig {
        let mut cfg = SysfsProbeConfig::for_fixture(&self.0);
        let swaps = self.0.join("swaps");
        if swaps.exists() {
            cfg.swaps_path = Some(swaps);
        }
        cfg
    }

    fn mounts(&self, line: &str) {
        fs::write(self.0.join("mountinfo"), format!("{ROOT}{line}")).unwrap();
    }

    fn run(&self, id: Option<&str>) -> Result<String, ProbeError> {
        scan_with_config(&self.cfg(), id)
    }
}

#[test]
fn pi_partition() {
    let f = Fixture::new();
    f.mounts("2 1 8:1 / /media/rapi/32\\040GB rw - vfat /dev/sda1 rw\n");
    for id in [None, Some("3-1")] {
        let text = f.run(id).unwrap();
        assert!(
            text.contains(
                "3-1 0781:5567 480 Mbit/s BLOCKED: mounted /dev/sda1 at /media/rapi/32 GB"
            )
        );
    }
}

#[test]
fn root_disk_by_number() {
    let f = Fixture::new();
    fs::write(
        f.0.join("mountinfo"),
        "1 0 8:0 / / rw - ext4 /dev/root rw\n",
    )
    .unwrap();
    assert!(
        f.run(None)
            .unwrap()
            .contains("BLOCKED: mounted /dev/sda at / (root)")
    );
}

#[test]
fn unrelated_mount() {
    let f = Fixture::new();
    assert!(f.run(None).unwrap().contains("NO_MOUNT_FOUND"));
}

#[test]
fn unknown_mounts() {
    let f = Fixture::new();
    let path = f.0.join("mountinfo");
    for bad in ["", "bad", &format!("{ROOT}broken")] {
        fs::write(&path, bad).unwrap();
        assert!(f.run(None).unwrap().contains("BLOCKED: unknown"));
    }
    fs::remove_file(path).unwrap();
    assert!(f.run(None).unwrap().contains("BLOCKED: unknown"));
}

#[test]
fn removed_partition() {
    let f = Fixture::new();
    fs::remove_file(f.0.join("class/block/sda1/dev")).unwrap();
    assert!(f.run(None).unwrap().contains("BLOCKED: unknown"));
}

#[test]
fn hub() {
    let f = Fixture::new();
    fs::write(f.0.join("bus/usb/devices/3-1/bDeviceClass"), "09").unwrap();
    assert!(f.run(None).unwrap().contains("BLOCKED: hub"));
}

#[test]
fn empty_vs_failure() {
    let f = Fixture::new();
    let dir = f.0.join("bus/usb/devices");
    fs::rename(dir.join("3-1"), dir.join("usb3")).unwrap();
    assert!(f.run(None).unwrap().contains("No USB devices"));
    let missing = f.run(Some("3-1")).unwrap_err();
    assert!(matches!(missing, ProbeError::NotFound));
    assert_eq!(missing.exit_code(), 2);
    fs::rename(&dir, f.0.join("gone")).unwrap();
    for id in [None, Some("3-1")] {
        let failure = f.run(id).unwrap_err();
        assert!(matches!(&failure, ProbeError::Lookup(e) if e.kind() == io::ErrorKind::NotFound));
        assert_eq!(failure.exit_code(), 1);
    }
}

#[test]
fn anonymous_mount_sources() {
    let f = Fixture::new();
    for kind in ["fuseblk", "fuse.exfat"] {
        f.mounts(&format!("2 1 0:42 / /usb rw - {kind} /dev/sda1 rw\n"));
        assert!(
            f.run(None)
                .unwrap()
                .contains("BLOCKED: mounted /dev/sda1 at /usb")
        );
    }
    fs::write(
        f.0.join("mountinfo"),
        "1 0 0:50 /@ / rw - btrfs /dev/sda1 rw\n",
    )
    .unwrap();
    assert!(
        f.run(Some("3-1"))
            .unwrap()
            .contains("BLOCKED: mounted /dev/sda1 at / (root)")
    );
    f.mounts("2 1 0:42 / /usb rw - fuseblk /dev/sda10 rw\n");
    assert!(f.run(None).unwrap().contains("NO_MOUNT_FOUND"));
}

#[test]
fn swap_active_blocks_device() {
    let f = Fixture::new();
    fs::write(
        f.0.join("swaps"),
        "Filename\t\t\t\tType\t\tSize\t\tUsed\t\tPriority\n/dev/sda1                               partition\t1048572\t\t0\t\t-2\n",
    )
    .unwrap();
    let entries = probe_entries(&f.cfg(), Some("3-1")).unwrap();
    let ProbeEntry::Device(snap) = &entries[0] else {
        panic!("expected device");
    };
    assert!(matches!(
        &snap.safety_block,
        Some(BlockReason::SwapActive { devices }) if devices == &vec!["/dev/sda1".to_owned()]
    ));
    assert!(
        f.run(None)
            .unwrap()
            .contains("BLOCKED: swap active on /dev/sda1")
    );
}

#[test]
fn holders_active_blocks_device() {
    let f = Fixture::new();
    let holders = f.0.join("class/block/sda1/holders");
    fs::create_dir_all(&holders).unwrap();
    fs::write(holders.join("dm-0"), "").unwrap();
    let entries = probe_entries(&f.cfg(), Some("3-1")).unwrap();
    let ProbeEntry::Device(snap) = &entries[0] else {
        panic!("expected device");
    };
    assert!(matches!(
        &snap.safety_block,
        Some(BlockReason::HoldersActive { device, holders })
            if device == "sda1" && holders == &vec!["dm-0".to_owned()]
    ));
    assert!(f.run(None).unwrap().contains("BLOCKED: unknown"));
}

#[test]
fn fingerprint_changes_on_reinsert_and_unescape_single_pass() {
    assert_eq!(unescape_mountinfo("/media/a\\134040b"), "/media/a\\040b");
    let f = Fixture::new();
    let first = match &probe_entries(&f.cfg(), Some("3-1")).unwrap()[0] {
        ProbeEntry::Device(d) => d.instance_id.clone(),
        _ => panic!("expected device"),
    };
    fs::write(f.0.join("bus/usb/devices/3-1/devnum"), "3").unwrap();
    let second = match &probe_entries(&f.cfg(), Some("3-1")).unwrap()[0] {
        ProbeEntry::Device(d) => d.instance_id.clone(),
        _ => panic!("expected device"),
    };
    assert_ne!(first, second);
}

#[tokio::test]
async fn sim_usbip_import_and_hotplug_roundtrip() {
    let f = Fixture::new();
    let (mut rx, watcher) = spawn_hotplug_watcher(f.cfg(), Duration::from_millis(30));
    let initial = tokio::time::timeout(Duration::from_secs(2), rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(initial.len(), 1);
    let ProbeEntry::Device(snap) = initial[0].clone() else {
        panic!("expected device");
    };

    // Test binary OP_REQ_IMPORT / OP_REP_IMPORT + URB ping/pong over duplex stream.
    let host = Arc::new(SimulatedUsbIpHostBackend::new());
    let vhci = SimulatedVhciBackend::new();
    host.bind_device("3-1").unwrap();
    assert!(host.is_bound_to_usbip("3-1").unwrap());

    let (client_io, server_io) = tokio::io::duplex(4096);
    let tx_bytes = Arc::new(AtomicU64::new(0));
    let rx_bytes = Arc::new(AtomicU64::new(0));
    let host_clone = host.clone();
    let snap_clone = (*snap).clone();
    let tx_c = tx_bytes.clone();
    let rx_c = rx_bytes.clone();
    let server_task = tokio::spawn(async move {
        host_clone
            .bridge_import_stream(snap_clone, Box::new(server_io), tx_c, rx_c)
            .await
    });

    let port = vhci
        .attach_tunnel(
            "3-1".into(),
            0x0781,
            0x5567,
            Box::new(client_io),
            Box::new(|_| {}),
        )
        .await
        .unwrap();
    assert_eq!(port, 1);
    vhci.detach_port(port).unwrap();
    server_task.await.unwrap().unwrap();
    assert!(tx_bytes.load(std::sync::atomic::Ordering::Relaxed) >= 336);
    assert!(rx_bytes.load(std::sync::atomic::Ordering::Relaxed) >= 56);

    // Hotplug add new device 1-2
    let usb2 = f.0.join("bus/usb/devices/1-2");
    fs::create_dir_all(usb2.join("1-2:1.0")).unwrap();
    for (k, v) in [
        ("idVendor", "0403"),
        ("idProduct", "6001"),
        ("speed", "12"),
        ("devnum", "4"),
        ("bDeviceClass", "00"),
        ("bNumInterfaces", "1"),
        ("1-2:1.0/bInterfaceClass", "ff"),
    ] {
        fs::write(usb2.join(k), v).unwrap();
    }

    let updated = tokio::time::timeout(Duration::from_secs(2), rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(updated.len(), 2);
    watcher.abort();
}
