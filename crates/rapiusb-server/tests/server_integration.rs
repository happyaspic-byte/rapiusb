use std::{
    fs,
    os::unix::fs::symlink,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use rapiusb_core::{
    AcquireSessionRequest, AcquireSessionResponse, ApiErrorBody, ApiErrorCode, AuditEvent,
    BlockReason, CreateClientRequest, DeviceLifecycleState, DevicePolicyPatch, DeviceView,
    SessionSummary,
};
use rapiusb_linux::{
    SIM_URB_PING, SIM_URB_PONG, SysfsProbeConfig, encode_op_req_import, verify_op_rep_import,
};
use rapiusb_server::{ServerConfig, session::SessionTimeouts, start_server, store::random_hex};
use rustls_pki_types::{CertificateDer, ServerName, pem::PemObject};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    sync::Barrier,
};
use tokio_rustls::TlsConnector;

struct TempEnv {
    root: PathBuf,
}

impl Drop for TempEnv {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn write_usb_storage_pi_baseline(sys: &Path) {
    let usb = sys.join("bus/usb/devices/3-1");
    fs::create_dir_all(usb.join("3-1:1.0/block/sda/sda1")).unwrap();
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
        ("serial", "4C530001051121115372"),
        ("3-1:1.0/bInterfaceClass", "08"),
    ] {
        fs::write(usb.join(k), v).unwrap();
    }
    for (suffix, dev, sectors) in [("sda", "8:0", "60062500"), ("sda/sda1", "8:1", "60060452")] {
        let p = usb.join("3-1:1.0/block").join(suffix);
        fs::write(p.join("dev"), dev).unwrap();
        fs::write(p.join("size"), sectors).unwrap();
        symlink(&p, sys.join("class/block").join(p.file_name().unwrap())).unwrap();
    }
}

fn write_usb_serial(sys: &Path, bus_id: &str, devnum: u8, vid: &str, pid: &str, product: &str) {
    let usb = sys.join("bus/usb/devices").join(bus_id);
    let iface = format!("{bus_id}:1.0");
    fs::create_dir_all(usb.join(&iface)).unwrap();
    for (k, v) in [
        ("idVendor", vid),
        ("idProduct", pid),
        ("speed", "12"),
        ("devnum", &devnum.to_string()),
        ("bDeviceClass", "00"),
        ("bNumInterfaces", "1"),
        ("manufacturer", "FTDI"),
        ("product", product),
        ("serial", &format!("SER-{bus_id}-{devnum}")),
        (&format!("{iface}/bInterfaceClass"), "ff"),
    ] {
        fs::write(usb.join(k), v).unwrap();
    }
}

fn write_unmounted_ssd(sys: &Path, bus_id: &str, devnum: u8) {
    let usb = sys.join("bus/usb/devices").join(bus_id);
    let iface = format!("{bus_id}:1.0");
    fs::create_dir_all(usb.join(&iface).join("block/sdb/sdb1")).unwrap();
    fs::create_dir_all(sys.join("class/block")).unwrap();
    for (k, v) in [
        ("idVendor", "174c"),
        ("idProduct", "55aa"),
        ("speed", "5000"),
        ("devnum", &devnum.to_string()),
        ("bDeviceClass", "00"),
        ("bNumInterfaces", "1"),
        ("manufacturer", "ASMedia"),
        ("product", "External SSD"),
        ("serial", &format!("SSD-{devnum}")),
        (&format!("{iface}/bInterfaceClass"), "08"),
    ] {
        fs::write(usb.join(k), v).unwrap();
    }
    for (suffix, dev, sectors) in [
        ("sdb", "8:16", "1000215216"),
        ("sdb/sdb1", "8:17", "1000212480"),
    ] {
        let p = usb.join(&iface).join("block").join(suffix);
        fs::write(p.join("dev"), dev).unwrap();
        fs::write(p.join("size"), sectors).unwrap();
        let link = sys.join("class/block").join(p.file_name().unwrap());
        let _ = fs::remove_file(&link);
        symlink(&p, link).unwrap();
    }
}

#[allow(deprecated)]
fn make_pinned_tls_connector(cert_pem: &str) -> TlsConnector {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let cert_der = CertificateDer::from_pem_slice(cert_pem.as_bytes()).unwrap();
    let mut roots = rustls::RootCertStore::empty();
    roots.add(cert_der).unwrap();
    let cfg = rustls::ClientConfig::builder()
        .with_root_certificates(roots)
        .with_no_client_auth();
    TlsConnector::from(Arc::new(cfg))
}

async fn read_line_crlf<S: tokio::io::AsyncRead + Unpin>(s: &mut S) -> String {
    let mut out = Vec::new();
    let mut b = [0u8; 1];
    while out.len() < 128 {
        match s.read(&mut b).await {
            Ok(0) | Err(_) => break,
            Ok(_) => {
                if b[0] == b'\n' {
                    break;
                }
                out.push(b[0]);
            }
        }
    }
    String::from_utf8_lossy(&out).trim().to_owned()
}

#[tokio::test]
async fn full_server_safety_concurrency_security_and_recovery_suite() {
    let root = std::env::temp_dir().join(format!("rapiusb-srv-int-{}", random_hex(6)));
    fs::create_dir_all(&root).unwrap();
    let _guard = TempEnv { root: root.clone() };

    let sys = root.join("sys");
    write_usb_storage_pi_baseline(&sys);
    write_usb_serial(&sys, "1-2", 3, "0403", "6001", "USB Serial Adapter");
    write_unmounted_ssd(&sys, "1-3", 4);
    fs::write(
        sys.join("mountinfo"),
        "1 0 179:2 / / rw - ext4 /dev/mmcblk0p2 rw\n2 1 8:1 / /media/rapi/32\\040GB rw - vfat /dev/sda1 rw\n",
    )
    .unwrap();

    let admin_token = "adm_secret_test_token_01";
    let pairing_code = "pair_code_7788";

    let cfg = ServerConfig {
        api_listen: "127.0.0.1:0".parse().unwrap(),
        data_listen: "127.0.0.1:0".parse().unwrap(),
        discovery_listen: "127.0.0.1:0".parse().unwrap(),
        data_dir: root.join("data"),
        web_dir: None,
        probe_cfg: SysfsProbeConfig::for_fixture(&sys),
        backend_mode: rapiusb_linux::BackendMode::Sim,
        admin_token_override: Some(admin_token.into()),
        pairing_code_override: Some(pairing_code.into()),
        default_server_name: "Pi5-Integration".into(),
        hotplug_poll_interval: Duration::from_millis(40),
        timeouts: SessionTimeouts {
            reservation_ttl: Duration::from_secs(3),
            heartbeat_timeout: Duration::from_millis(280),
            reaper_interval: Duration::from_millis(60),
        },
    };

    let srv = start_server(cfg).await.unwrap();
    let base = format!("http://{}", srv.api_addr);
    let http = reqwest::Client::new();

    // --- Scenario 1: Auth enforcement + Pi baseline mounted device block ---
    let unauth = http
        .get(format!("{base}/api/v1/devices"))
        .send()
        .await
        .unwrap();
    assert_eq!(unauth.status().as_u16(), 401);

    let devs: Vec<DeviceView> = http
        .get(format!("{base}/api/v1/devices"))
        .bearer_auth(admin_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(devs.len(), 3);

    let sandisk = devs.iter().find(|d| d.bus_id == "3-1").unwrap();
    assert_eq!(sandisk.display_name, "SanDisk Cruzer Blade");
    assert_eq!(sandisk.vid_pid, "0781:5567");
    assert_eq!(sandisk.state, DeviceLifecycleState::Blocked);
    match &sandisk.effective_block {
        Some(BlockReason::Mounted { mounts }) => {
            assert_eq!(mounts.len(), 1);
            assert_eq!(mounts[0].device, "sda1");
            assert_eq!(mounts[0].fstype, "vfat");
            assert_eq!(mounts[0].target, "/media/rapi/32 GB");
        }
        other => panic!("expected Mounted block on 3-1, got {other:?}"),
    }

    let serial_dev = devs.iter().find(|d| d.bus_id == "1-2").unwrap().clone();
    let ssd_dev = devs.iter().find(|d| d.bus_id == "1-3").unwrap().clone();
    assert_eq!(serial_dev.state, DeviceLifecycleState::Available);
    assert_eq!(ssd_dev.state, DeviceLifecycleState::Available);

    // Create two approved clients PC-A and PC-B (plus a malicious formula-named client for CSV test)
    let create_client = |name: &'static str| {
        let http = http.clone();
        let base = base.clone();
        async move {
            let res: serde_json::Value = http
                .post(format!("{base}/api/v1/clients"))
                .bearer_auth(admin_token)
                .json(&CreateClientRequest {
                    client_name: name.into(),
                    approved: Some(true),
                })
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
            res["client_token"].as_str().unwrap().to_owned()
        }
    };
    let tok_a = create_client("PC-A").await;
    let tok_b = create_client("PC-B").await;
    let _tok_csv = create_client("=CMD|' /C calc'!A0").await;

    // Non-admin client cannot mutate device policy or view admin events
    let forbidden_policy = http
        .patch(format!(
            "{base}/api/v1/devices/{}/policy",
            serial_dev.instance_id
        ))
        .bearer_auth(&tok_a)
        .json(&DevicePolicyPatch {
            alias: Some("Hacked".into()),
            allowed: Some(false),
            allowed_client_ids: None,
        })
        .send()
        .await
        .unwrap();
    assert_eq!(forbidden_policy.status().as_u16(), 403);

    // Mounted SanDisk 3-1 MUST refuse session acquisition with 423 Locked
    let blocked_acq = http
        .post(format!("{base}/api/v1/sessions"))
        .bearer_auth(&tok_a)
        .json(&AcquireSessionRequest {
            device_id: sandisk.instance_id.clone(),
        })
        .send()
        .await
        .unwrap();
    assert_eq!(blocked_acq.status().as_u16(), 423);
    let blocked_err: ApiErrorBody = blocked_acq.json().await.unwrap();
    assert_eq!(blocked_err.code, ApiErrorCode::DeviceBlocked);

    // --- Scenario 2: 16-way single-owner race on 1-2 + parallel connection on 1-3 ---
    let barrier = Arc::new(Barrier::new(16));
    let mut handles = Vec::new();
    for idx in 0..16 {
        let b = barrier.clone();
        let h = http.clone();
        let url = format!("{base}/api/v1/sessions");
        let tok = if idx % 2 == 0 {
            tok_a.clone()
        } else {
            tok_b.clone()
        };
        let dev_id = serial_dev.instance_id.clone();
        handles.push(tokio::spawn(async move {
            b.wait().await;
            let r = h
                .post(url)
                .bearer_auth(tok)
                .json(&AcquireSessionRequest { device_id: dev_id })
                .send()
                .await
                .unwrap();
            let code = r.status().as_u16();
            let body = r.text().await.unwrap();
            (idx, code, body)
        }));
    }

    let mut winners = Vec::new();
    let mut conflicts = 0usize;
    for h in handles {
        let (idx, code, body) = h.await.unwrap();
        match code {
            201 => {
                let parsed: AcquireSessionResponse = serde_json::from_str(&body).unwrap();
                winners.push((idx, parsed));
            }
            409 => conflicts += 1,
            other => panic!("unexpected status {other}: {body}"),
        }
    }
    assert_eq!(
        winners.len(),
        1,
        "exactly one client may win single-owner lock"
    );
    assert_eq!(
        conflicts, 15,
        "all 15 losing racers must receive 409 Conflict"
    );

    let (winner_idx, win_resp) = winners.pop().unwrap();
    let loser_tok = if winner_idx % 2 == 0 { &tok_b } else { &tok_a };

    // Losing client CAN simultaneously acquire distinct USB device 1-3
    let parallel_res = http
        .post(format!("{base}/api/v1/sessions"))
        .bearer_auth(loser_tok)
        .json(&AcquireSessionRequest {
            device_id: ssd_dev.instance_id.clone(),
        })
        .send()
        .await
        .unwrap();
    assert_eq!(parallel_res.status().as_u16(), 201);
    let ssd_acq: AcquireSessionResponse = parallel_res.json().await.unwrap();

    // --- Scenario 3: Protected TLS data port security & one-time ticket enforcement ---
    // 3a. Raw plaintext TCP connection without TLS must be rejected
    {
        let mut raw_tcp = TcpStream::connect(srv.data_addr).await.unwrap();
        let _ = raw_tcp
            .write_all(format!("RAPIUSB1 {}\n", win_resp.tunnel_ticket).as_bytes())
            .await;
        let mut buf = [0u8; 32];
        let n = raw_tcp.read(&mut buf).await.unwrap_or(0);
        assert!(
            !buf[..n].starts_with(b"OK"),
            "plaintext TCP on TLS tunnel port must not receive OK"
        );
        assert!(
            n == 0 || buf[0] == 0x15,
            "plaintext TCP must receive TLS fatal alert (0x15) or EOF"
        );
    }

    let connector = make_pinned_tls_connector(&srv.tls_cert_pem);

    // 3b. TLS connection with forged ticket must receive ERR unauthorized
    {
        let tcp = TcpStream::connect(srv.data_addr).await.unwrap();
        let mut tls = connector
            .connect(ServerName::try_from("localhost").unwrap(), tcp)
            .await
            .unwrap();
        tls.write_all(format!("RAPIUSB1 {}\n", "f".repeat(64)).as_bytes())
            .await
            .unwrap();
        assert_eq!(read_line_crlf(&mut tls).await, "ERR unauthorized");
    }

    // 3c. Valid ticket succeeds once, transitions session to InUse, exchanges URB ping/pong
    let live_tls_1_2 = {
        let tcp = TcpStream::connect(srv.data_addr).await.unwrap();
        let mut tls = connector
            .connect(ServerName::try_from("localhost").unwrap(), tcp)
            .await
            .unwrap();
        tls.write_all(format!("RAPIUSB1 {}\n", win_resp.tunnel_ticket).as_bytes())
            .await
            .unwrap();
        assert_eq!(read_line_crlf(&mut tls).await, "OK");

        let req = encode_op_req_import("1-2").unwrap();
        tls.write_all(&req).await.unwrap();
        let mut rep = [0u8; 320];
        tls.read_exact(&mut rep).await.unwrap();
        assert_eq!(verify_op_rep_import(&rep).unwrap(), (0x0403, 0x6001));

        tls.write_all(SIM_URB_PING).await.unwrap();
        let mut pong = [0u8; 16];
        tls.read_exact(&mut pong).await.unwrap();
        assert_eq!(&pong, SIM_URB_PONG);
        tls
    };

    // 3d. Replaying the consumed ticket on a second TLS connection MUST be rejected
    {
        let tcp = TcpStream::connect(srv.data_addr).await.unwrap();
        let mut tls = connector
            .connect(ServerName::try_from("localhost").unwrap(), tcp)
            .await
            .unwrap();
        tls.write_all(format!("RAPIUSB1 {}\n", win_resp.tunnel_ticket).as_bytes())
            .await
            .unwrap();
        assert_eq!(read_line_crlf(&mut tls).await, "ERR unauthorized");
    }

    // Confirm session state is InUse
    let active_sessions: Vec<SessionSummary> = http
        .get(format!("{base}/api/v1/sessions"))
        .bearer_auth(admin_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let s12 = active_sessions
        .iter()
        .find(|s| s.session_id == win_resp.session.session_id)
        .unwrap();
    assert_eq!(s12.state, DeviceLifecycleState::InUse);

    // --- Scenario 4a: Abrupt client crash recovery (drop TLS + heartbeat expiry) ---
    drop(live_tls_1_2);
    // Wait up to 1.5s for automatic Recovery -> unbind -> Available
    let mut recovered = false;
    for _ in 0..25 {
        tokio::time::sleep(Duration::from_millis(60)).await;
        let d: DeviceView = http
            .get(format!("{base}/api/v1/devices/{}", serial_dev.instance_id))
            .bearer_auth(admin_token)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        if d.state == DeviceLifecycleState::Available {
            recovered = true;
            break;
        }
    }
    assert!(
        recovered,
        "crashed session on 1-2 must recover to Available"
    );

    // Another client can now cleanly acquire 1-2 after recovery and release it
    let reacquired = http
        .post(format!("{base}/api/v1/sessions"))
        .bearer_auth(loser_tok)
        .json(&AcquireSessionRequest {
            device_id: serial_dev.instance_id.clone(),
        })
        .send()
        .await
        .unwrap();
    assert_eq!(reacquired.status().as_u16(), 201);
    let reacq_body: AcquireSessionResponse = reacquired.json().await.unwrap();
    http.delete(format!(
        "{base}/api/v1/sessions/{}",
        reacq_body.session.session_id
    ))
    .bearer_auth(loser_tok)
    .send()
    .await
    .unwrap()
    .error_for_status()
    .unwrap();

    // --- Scenario 4b: Physical unplug of active 1-3 + replacement device on same port 1-3 ---
    let old_ssd_id = ssd_dev.instance_id.clone();
    assert_eq!(ssd_acq.session.device_id, old_ssd_id);
    fs::remove_dir_all(sys.join("bus/usb/devices/1-3")).unwrap();
    let _ = fs::remove_file(sys.join("class/block/sdb"));
    let _ = fs::remove_file(sys.join("class/block/sdb1"));

    // Wait for hotplug removal revocation
    let mut old_removed = false;
    for _ in 0..25 {
        tokio::time::sleep(Duration::from_millis(50)).await;
        let r = http
            .get(format!("{base}/api/v1/devices/{old_ssd_id}"))
            .bearer_auth(admin_token)
            .send()
            .await
            .unwrap();
        if r.status().as_u16() == 404 {
            old_removed = true;
            break;
        }
    }
    assert!(
        old_removed,
        "unplugged device old instance_id must become 404"
    );

    // Re-insert a new device on the exact same physical port 1-3 (devnum = 9)
    write_usb_serial(&sys, "1-3", 9, "10c4", "ea60", "CP2102 Replacement");
    let mut new_port_dev: Option<DeviceView> = None;
    for _ in 0..25 {
        tokio::time::sleep(Duration::from_millis(50)).await;
        let list: Vec<DeviceView> = http
            .get(format!("{base}/api/v1/devices"))
            .bearer_auth(admin_token)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        if let Some(found) = list.into_iter().find(|d| d.bus_id == "1-3") {
            new_port_dev = Some(found);
            break;
        }
    }
    let replacement = new_port_dev.expect("replacement device on 1-3 must be detected");
    assert_ne!(
        replacement.instance_id, old_ssd_id,
        "re-inserted device on same port must NOT reuse old instance_id"
    );
    assert_eq!(replacement.state, DeviceLifecycleState::Available);
    assert!(
        replacement.active_session.is_none(),
        "re-inserted device on same port must NOT inherit previous session ownership"
    );

    // Verify audit events logged unauthorized tunnel attempts & CSV export works safely without raw secrets
    let audits: Vec<AuditEvent> = http
        .get(format!("{base}/api/v1/events?limit=200"))
        .bearer_auth(admin_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        audits
            .iter()
            .any(|a| a.kind == "unauthorized_tunnel_attempt"),
        "unauthorized tunnel attempts must be recorded in audit log"
    );
    assert!(
        audits
            .iter()
            .any(|a| a.kind == "device_unplugged_mid_session"),
        "mid-session physical unplug must be recorded in audit log"
    );

    let csv_text = http
        .get(format!("{base}/api/v1/events?format=csv"))
        .bearer_auth(admin_token)
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(csv_text.starts_with("id,ts_ms,level,kind,bus_id,device_id,client_id,message\n"));
    assert!(!csv_text.contains(admin_token));
    assert!(!csv_text.contains(&tok_a));
    assert!(!csv_text.contains(&win_resp.tunnel_ticket));

    srv.abort_all();
}
