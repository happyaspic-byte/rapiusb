pub mod api;
pub mod model;

pub use api::*;
pub use model::*;

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_fp(devnum: u8, vendor_id: u16, product_id: u16) -> DeviceFingerprint {
        DeviceFingerprint {
            bus_id: "3-1".into(),
            devnum,
            vendor_id,
            product_id,
            serial: Some("4C530001".into()),
            sysfs_realpath: "/sys/devices/platform/xhci/usb3/3-1".into(),
        }
    }

    #[test]
    fn bus_id_validation() {
        assert!(is_valid_bus_id("3-1"));
        assert!(is_valid_bus_id("1-1.4.2"));
        assert!(!is_valid_bus_id("usb3"));
        assert!(!is_valid_bus_id("3-1:1.0"));
        assert!(!is_valid_bus_id("3-"));
        assert!(!is_valid_bus_id("-1"));
        assert!(!is_valid_bus_id("1-2..3"));
    }

    #[test]
    fn fingerprint_changes_on_reinsert_or_replacement() {
        let first = sample_fp(2, 0x0781, 0x5567);
        let reinserted = sample_fp(3, 0x0781, 0x5567);
        let replaced = sample_fp(2, 0x0403, 0x6001);

        assert_eq!(first.instance_id(), first.instance_id());
        assert_ne!(first.instance_id(), reinserted.instance_id());
        assert_ne!(first.instance_id(), replaced.instance_id());
        assert_eq!(first.policy_key(), reinserted.policy_key());
        assert_ne!(first.policy_key(), replaced.policy_key());
    }

    #[test]
    fn cli_line_matches_pi_baseline_verbatim() {
        let fp = sample_fp(2, 0x0781, 0x5567);
        let snap = UsbDeviceSnapshot {
            instance_id: fp.instance_id(),
            policy_key: fp.policy_key(),
            bus_id: "3-1".into(),
            devnum: 2,
            vendor_id: 0x0781,
            product_id: 0x5567,
            speed_mbps: 480.0,
            device_class: 0,
            interface_classes: vec![8],
            manufacturer: Some("SanDisk".into()),
            product: Some("Cruzer Blade".into()),
            serial: Some("4C530001".into()),
            driver: Some("usb".into()),
            is_storage: true,
            blocks: vec![],
            safety_block: Some(BlockReason::Mounted {
                mounts: vec![MountEntry {
                    device: "sda1".into(),
                    source: "/dev/sda1".into(),
                    target: "/media/rapi/32 GB".into(),
                    fstype: "vfat".into(),
                    is_root: false,
                }],
            }),
        };

        let entry = ProbeEntry::Device(Box::new(snap));
        assert_eq!(
            entry.cli_line(),
            "3-1 0781:5567 480 Mbit/s BLOCKED: mounted /dev/sda1 at /media/rapi/32 GB"
        );
    }

    #[test]
    fn serde_wire_tags_use_snake_case() {
        let event = WsServerEvent::DeviceRemoved {
            device_id: "dev_0123456789abcdef".into(),
            bus_id: "3-1".into(),
        };
        let json = serde_json::to_string(&event).unwrap();
        assert!(json.contains("\"type\":\"device_removed\""));
        assert!(json.contains("\"device_id\":\"dev_0123456789abcdef\""));
    }
}
