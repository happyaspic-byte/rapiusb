pub mod discovery;
pub mod http;
pub mod metrics;
pub mod session;
pub mod store;
pub mod tunnel;

pub use http::{RunningServer, ServerConfig, start_server};

#[cfg(test)]
mod tests {
    use std::{fs, os::unix::fs::symlink, sync::Arc};

    use rapiusb_core::ClientStatus;
    use rapiusb_linux::{SimulatedUsbIpHostBackend, SysfsProbeConfig, probe_entries};
    use tokio::sync::broadcast;

    use crate::{
        session::{SessionError, SessionManager, SessionTimeouts},
        store::SqliteStore,
    };

    #[tokio::test]
    async fn single_owner_race_and_mounted_block() {
        let dir =
            std::env::temp_dir().join(format!("rapiusb-srv-unit-{}", crate::store::random_hex(6)));
        fs::create_dir_all(dir.join("sys/bus/usb/devices/3-1/3-1:1.0/block/sda/sda1")).unwrap();
        fs::create_dir_all(dir.join("sys/bus/usb/devices/1-2/1-2:1.0")).unwrap();
        fs::create_dir_all(dir.join("sys/class/block")).unwrap();

        for (k, v) in [
            ("idVendor", "0781"),
            ("idProduct", "5567"),
            ("speed", "480"),
            ("devnum", "2"),
            ("bDeviceClass", "00"),
            ("bNumInterfaces", "1"),
            ("3-1:1.0/bInterfaceClass", "08"),
        ] {
            fs::write(dir.join("sys/bus/usb/devices/3-1").join(k), v).unwrap();
        }
        for (suffix, dev) in [("sda", "8:0"), ("sda/sda1", "8:1")] {
            let p = dir
                .join("sys/bus/usb/devices/3-1/3-1:1.0/block")
                .join(suffix);
            fs::write(p.join("dev"), dev).unwrap();
            symlink(&p, dir.join("sys/class/block").join(p.file_name().unwrap())).unwrap();
        }
        for (k, v) in [
            ("idVendor", "0403"),
            ("idProduct", "6001"),
            ("speed", "12"),
            ("devnum", "3"),
            ("bDeviceClass", "00"),
            ("bNumInterfaces", "1"),
            ("1-2:1.0/bInterfaceClass", "ff"),
        ] {
            fs::write(dir.join("sys/bus/usb/devices/1-2").join(k), v).unwrap();
        }
        fs::write(
            dir.join("sys/mountinfo"),
            "1 0 179:2 / / rw - ext4 /dev/mmcblk0p2 rw\n2 1 8:1 / /media/rapi/32\\040GB rw - vfat /dev/sda1 rw\n",
        )
        .unwrap();

        let (store, _) =
            SqliteStore::open(&dir.join("db"), Some("adm123"), Some("pair12"), "Pi-Test").unwrap();
        let store = Arc::new(store);
        // Raw token never stored in SQLite
        assert!(store.verify_admin_token("adm123").unwrap());
        assert!(!store.verify_admin_token("wrong").unwrap());

        let (client_a, tok_a) = store
            .register_client("PC-A", ClientStatus::Approved)
            .unwrap();
        let (client_b, _) = store
            .register_client("PC-B", ClientStatus::Approved)
            .unwrap();
        assert_eq!(
            store
                .authenticate_client_token(&tok_a)
                .unwrap()
                .unwrap()
                .client_id,
            client_a.client_id
        );

        let cfg = SysfsProbeConfig::for_fixture(&dir.join("sys"));
        let (tx, _) = broadcast::channel(64);
        let backend = Arc::new(SimulatedUsbIpHostBackend::new());
        let mgr = SessionManager::new(store, cfg.clone(), backend, tx, SessionTimeouts::default());
        mgr.sync_probe_entries(probe_entries(&cfg, None).unwrap())
            .await;

        let devs = mgr.list_devices().await;
        let sandisk = devs.iter().find(|d| d.bus_id == "3-1").unwrap();
        let serial = devs.iter().find(|d| d.bus_id == "1-2").unwrap();

        assert!(matches!(
            mgr.acquire_session(&client_a, &sandisk.instance_id, 8421, "sha", "pem")
                .await,
            Err(SessionError::DeviceBlocked(_, _))
        ));

        let acquired = mgr
            .acquire_session(&client_a, &serial.instance_id, 8421, "sha", "pem")
            .await
            .unwrap();
        assert!(matches!(
            mgr.acquire_session(&client_b, &serial.instance_id, 8421, "sha", "pem")
                .await,
            Err(SessionError::Conflict(_, _))
        ));

        // Ticket is single-use
        assert!(
            mgr.consume_tunnel_ticket(&acquired.tunnel_ticket)
                .await
                .is_ok()
        );
        assert!(
            mgr.consume_tunnel_ticket(&acquired.tunnel_ticket)
                .await
                .is_err()
        );

        mgr.release_session(
            &acquired.session.session_id,
            Some(&client_a.client_id),
            false,
            "done",
        )
        .await
        .unwrap();
        let _ = fs::remove_dir_all(&dir);
    }
}
