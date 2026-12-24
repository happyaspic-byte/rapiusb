use std::{
    fs,
    os::unix::fs::symlink,
    path::{Path, PathBuf},
    time::Duration,
};

use rapiusb_client::{
    ActiveAttachment, AddServerRequest, ClientBackendMode, ClientDaemonConfig,
    ClientDevicesResponse, ConnectDeviceRequest, DisconnectDeviceRequest, DiscoverRequest,
    DiscoveredServer, SavedServerPublic, start_client_daemon,
};
use rapiusb_core::{ApiErrorBody, DeviceLifecycleState};
use rapiusb_linux::SysfsProbeConfig;
use rapiusb_server::{ServerConfig, session::SessionTimeouts, start_server, store::random_hex};

struct TempDirGuard(PathBuf);

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn setup_fixture(sys: &Path) {
    let usb_pi = sys.join("bus/usb/devices/3-1");
    fs::create_dir_all(usb_pi.join("3-1:1.0/block/sda/sda1")).unwrap();
    fs::create_dir_all(sys.join("class/block")).unwrap();
    for (k, v) in [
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
        fs::write(usb_pi.join(k), v).unwrap();
    }
    for (suffix, dev) in [("sda", "8:0"), ("sda/sda1", "8:1")] {
        let p = usb_pi.join("3-1:1.0/block").join(suffix);
        fs::write(p.join("dev"), dev).unwrap();
        symlink(&p, sys.join("class/block").join(p.file_name().unwrap())).unwrap();
    }

    let usb_ser = sys.join("bus/usb/devices/1-2");
    fs::create_dir_all(usb_ser.join("1-2:1.0")).unwrap();
    for (k, v) in [
        ("idVendor", "0403"),
        ("idProduct", "6001"),
        ("speed", "12"),
        ("devnum", "3"),
        ("bDeviceClass", "00"),
        ("bNumInterfaces", "1"),
        ("manufacturer", "FTDI"),
        ("product", "USB Serial Adapter"),
        ("serial", "FTDI-001"),
        ("1-2:1.0/bInterfaceClass", "ff"),
    ] {
        fs::write(usb_ser.join(k), v).unwrap();
    }

    fs::write(
        sys.join("mountinfo"),
        "1 0 179:2 / / rw - ext4 /dev/mmcblk0p2 rw\n2 1 8:1 / /media/rapi/32\\040GB rw - vfat /dev/sda1 rw\n",
    )
    .unwrap();
}

#[tokio::test]
async fn client_daemon_discovery_pairing_pinned_tls_connect_conflict_and_disconnect() {
    let root = std::env::temp_dir().join(format!("rapiusb-cli-e2e-{}", random_hex(6)));
    fs::create_dir_all(&root).unwrap();
    let _guard = TempDirGuard(root.clone());

    let sys = root.join("sys");
    setup_fixture(&sys);

    let server = start_server(ServerConfig {
        api_listen: "127.0.0.1:0".parse().unwrap(),
        data_listen: "127.0.0.1:0".parse().unwrap(),
        discovery_listen: "127.0.0.1:0".parse().unwrap(),
        data_dir: root.join("server-data"),
        web_dir: None,
        probe_cfg: SysfsProbeConfig::for_fixture(&sys),
        backend_mode: rapiusb_linux::BackendMode::Sim,
        admin_token_override: Some("e2e-admin-tok".into()),
        pairing_code_override: Some("e2e-pair-999".into()),
        default_server_name: "Pi5-Lab".into(),
        hotplug_poll_interval: Duration::from_millis(50),
        timeouts: SessionTimeouts::default(),
    })
    .await
    .unwrap();

    let client_a = start_client_daemon(ClientDaemonConfig {
        listen: "127.0.0.1:0".parse().unwrap(),
        allow_non_loopback: false,
        data_dir: root.join("client-a"),
        web_dir: None,
        backend_mode: ClientBackendMode::Sim,
        client_name: "Desktop-A".into(),
        discovery_ports: vec![server.discovery_addr.port()],
        heartbeat_interval: Duration::from_millis(200),
    })
    .await
    .unwrap();

    let client_b = start_client_daemon(ClientDaemonConfig {
        listen: "127.0.0.1:0".parse().unwrap(),
        allow_non_loopback: false,
        data_dir: root.join("client-b"),
        web_dir: None,
        backend_mode: ClientBackendMode::Sim,
        client_name: "Desktop-B".into(),
        discovery_ports: vec![server.discovery_addr.port()],
        heartbeat_interval: Duration::from_millis(200),
    })
    .await
    .unwrap();

    let http = reqwest::Client::new();
    let url_a = format!("http://{}", client_a.listen_addr);
    let url_b = format!("http://{}", client_b.listen_addr);

    // 1. CSRF header enforcement on localhost client daemon
    let no_csrf = http
        .post(format!("{url_a}/client-api/v1/discover"))
        .json(&DiscoverRequest::default())
        .send()
        .await
        .unwrap();
    assert_eq!(no_csrf.status().as_u16(), 403);

    // 2. UDP Auto-Discovery finds Pi5-Lab server with TLS SHA-256 fingerprint
    let discovered: Vec<DiscoveredServer> = http
        .post(format!("{url_a}/client-api/v1/discover"))
        .header("X-Rapiusb-Client", "1")
        .json(&DiscoverRequest {
            ports: Some(vec![server.discovery_addr.port()]),
            hosts: Some(vec!["127.0.0.1".into()]),
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(discovered.len(), 1);
    assert_eq!(discovered[0].server_name, "Pi5-Lab");
    assert_eq!(discovered[0].tls_cert_sha256, server.tls_cert_sha256);

    // 3. Pair Desktop-A and Desktop-B using pairing code + pinned TLS fingerprint
    let saved_a_resp = http
        .post(format!("{url_a}/client-api/v1/servers"))
        .header("X-Rapiusb-Client", "1")
        .json(&AddServerRequest {
            api_base_url: discovered[0].api_base_url.clone(),
            client_name: Some("Desktop-A".into()),
            pairing_code: Some("e2e-pair-999".into()),
            client_token: None,
            expected_tls_sha256: Some(discovered[0].tls_cert_sha256.clone()),
        })
        .send()
        .await
        .unwrap();
    assert_eq!(saved_a_resp.status().as_u16(), 201);
    let saved_a_raw = saved_a_resp.text().await.unwrap();
    assert!(
        !saved_a_raw.contains("client_token"),
        "public server response must never leak client_token"
    );
    let saved_a: SavedServerPublic = serde_json::from_str(&saved_a_raw).unwrap();

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(root.join("client-a/client-state.json"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600, "client-state.json must be chmod 0600");
    }

    http.post(format!("{url_b}/client-api/v1/servers"))
        .header("X-Rapiusb-Client", "1")
        .json(&AddServerRequest {
            api_base_url: discovered[0].api_base_url.clone(),
            client_name: Some("Desktop-B".into()),
            pairing_code: Some("e2e-pair-999".into()),
            client_token: None,
            expected_tls_sha256: Some(discovered[0].tls_cert_sha256.clone()),
        })
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();

    // 4. Aggregated device list shows blocked SanDisk (3-1) and available Serial (1-2)
    let agg: ClientDevicesResponse = http
        .get(format!("{url_a}/client-api/v1/devices"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(agg.devices.len(), 2);
    let sandisk = agg
        .devices
        .iter()
        .find(|i| i.device.bus_id == "3-1")
        .unwrap();
    let serial = agg
        .devices
        .iter()
        .find(|i| i.device.bus_id == "1-2")
        .unwrap();
    assert_eq!(sandisk.device.state, DeviceLifecycleState::Blocked);
    assert_eq!(serial.device.state, DeviceLifecycleState::Available);

    // Connecting to mounted SanDisk fails with 423
    let mount_blocked = http
        .post(format!("{url_a}/client-api/v1/connect"))
        .header("X-Rapiusb-Client", "1")
        .json(&ConnectDeviceRequest {
            server_id: saved_a.server_id.clone(),
            device_id: sandisk.device.instance_id.clone(),
        })
        .send()
        .await
        .unwrap();
    assert_eq!(mount_blocked.status().as_u16(), 423);

    // 5. Desktop-A one-click connects to 1-2 over pinned TLS + binary USB/IP framing
    let conn_resp = http
        .post(format!("{url_a}/client-api/v1/connect"))
        .header("X-Rapiusb-Client", "1")
        .json(&ConnectDeviceRequest {
            server_id: saved_a.server_id.clone(),
            device_id: serial.device.instance_id.clone(),
        })
        .send()
        .await
        .unwrap();
    assert_eq!(conn_resp.status().as_u16(), 201);
    let att: ActiveAttachment = conn_resp.json().await.unwrap();
    assert_eq!(att.bus_id, "1-2");
    assert_eq!(att.virtual_port, 1);

    // 6. Desktop-B attempting to connect to 1-2 receives 409 Conflict naming Desktop-A
    let conflict_resp = http
        .post(format!("{url_b}/client-api/v1/connect"))
        .header("X-Rapiusb-Client", "1")
        .json(&ConnectDeviceRequest {
            server_id: saved_a.server_id.clone(),
            device_id: serial.device.instance_id.clone(),
        })
        .send()
        .await
        .unwrap();
    assert_eq!(conflict_resp.status().as_u16(), 409);
    let conflict_err: ApiErrorBody = conflict_resp.json().await.unwrap();
    assert!(
        conflict_err.message.contains("Desktop-A"),
        "conflict error must name current owner Desktop-A: {}",
        conflict_err.message
    );

    // 7. Safe disconnect releases virtual port and restores server device to Available
    http.post(format!("{url_a}/client-api/v1/disconnect"))
        .header("X-Rapiusb-Client", "1")
        .json(&DisconnectDeviceRequest {
            attachment_id: att.attachment_id,
        })
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();

    let agg_after: ClientDevicesResponse = http
        .get(format!("{url_b}/client-api/v1/devices"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let serial_after = agg_after
        .devices
        .iter()
        .find(|i| i.device.bus_id == "1-2")
        .unwrap();
    assert_eq!(serial_after.device.state, DeviceLifecycleState::Available);

    client_a.abort();
    client_b.abort();
    server.abort_all();
}
