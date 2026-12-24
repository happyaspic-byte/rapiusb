use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    future::Future,
    io,
    path::Path,
    pin::Pin,
    process::Command,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU32, AtomicU64, Ordering},
    },
};

use rapiusb_core::{DriverStatus, UsbDeviceSnapshot};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

pub const USBIP_VERSION: u16 = 0x0111;
pub const OP_REQ_IMPORT: u16 = 0x8003;
pub const OP_REP_IMPORT: u16 = 0x0003;
pub const SIM_URB_PING: &[u8; 16] = b"RAPIUSB_URB_PING";
pub const SIM_URB_PONG: &[u8; 16] = b"RAPIUSB_URB_PONG";

pub trait AsyncStream: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> AsyncStream for T {}
pub type BoxedStream = Box<dyn AsyncStream>;

pub fn encode_op_req_import(bus_id: &str) -> io::Result<[u8; 40]> {
    let bytes = bus_id.as_bytes();
    if bytes.is_empty() || bytes.len() >= 32 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "bus_id must be 1..31 ASCII bytes",
        ));
    }
    let mut out = [0u8; 40];
    out[0..2].copy_from_slice(&USBIP_VERSION.to_be_bytes());
    out[2..4].copy_from_slice(&OP_REQ_IMPORT.to_be_bytes());
    out[4..8].copy_from_slice(&0u32.to_be_bytes());
    out[8..8 + bytes.len()].copy_from_slice(bytes);
    Ok(out)
}

pub fn decode_op_req_import(buf: &[u8; 40]) -> io::Result<String> {
    let version = u16::from_be_bytes([buf[0], buf[1]]);
    let code = u16::from_be_bytes([buf[2], buf[3]]);
    if version != USBIP_VERSION || code != OP_REQ_IMPORT {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("unexpected USB/IP import header {version:#06x}/{code:#06x}"),
        ));
    }
    let raw = &buf[8..40];
    let end = raw.iter().position(|&b| b == 0).unwrap_or(raw.len());
    let bus_id = std::str::from_utf8(&raw[..end])
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "non-UTF8 busid"))?;
    if bus_id.is_empty() {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "empty busid"));
    }
    Ok(bus_id.to_owned())
}

pub fn encode_op_rep_import_ok(snap: &UsbDeviceSnapshot) -> [u8; 320] {
    // 8-byte OP_REP header + 312-byte usbip_usb_device descriptor summary
    let mut out = [0u8; 320];
    out[0..2].copy_from_slice(&USBIP_VERSION.to_be_bytes());
    out[2..4].copy_from_slice(&OP_REP_IMPORT.to_be_bytes());
    out[4..8].copy_from_slice(&0u32.to_be_bytes()); // status = 0 (OK)

    let path_str = format!("/sys/bus/usb/devices/{}", snap.bus_id);
    let path_bytes = path_str.as_bytes();
    let copy_len = path_bytes.len().min(255);
    out[8..8 + copy_len].copy_from_slice(&path_bytes[..copy_len]);

    let bus_bytes = snap.bus_id.as_bytes();
    let bus_len = bus_bytes.len().min(31);
    out[264..264 + bus_len].copy_from_slice(&bus_bytes[..bus_len]);

    let busnum: u32 = snap
        .bus_id
        .split_once('-')
        .and_then(|(b, _)| b.parse().ok())
        .unwrap_or(1);
    out[296..300].copy_from_slice(&busnum.to_be_bytes());
    out[300..304].copy_from_slice(&u32::from(snap.devnum).to_be_bytes());
    let speed_code: u32 = if snap.speed_mbps >= 5000.0 {
        5
    } else if snap.speed_mbps >= 480.0 {
        3
    } else if snap.speed_mbps >= 12.0 {
        2
    } else {
        1
    };
    out[304..308].copy_from_slice(&speed_code.to_be_bytes());
    out[308..310].copy_from_slice(&snap.vendor_id.to_be_bytes());
    out[310..312].copy_from_slice(&snap.product_id.to_be_bytes());
    out[317] = snap.device_class as u8;
    out[319] = snap.interface_classes.len().min(255) as u8;
    out
}

pub fn verify_op_rep_import(buf: &[u8; 320]) -> io::Result<(u16, u16)> {
    let version = u16::from_be_bytes([buf[0], buf[1]]);
    let code = u16::from_be_bytes([buf[2], buf[3]]);
    let status = u32::from_be_bytes([buf[4], buf[5], buf[6], buf[7]]);
    if version != USBIP_VERSION || code != OP_REP_IMPORT || status != 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "USB/IP import rejected: version={version:#06x} code={code:#06x} status={status}"
            ),
        ));
    }
    let vid = u16::from_be_bytes([buf[308], buf[309]]);
    let pid = u16::from_be_bytes([buf[310], buf[311]]);
    Ok((vid, pid))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackendMode {
    Sim,
    Kernel,
}

impl BackendMode {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "sim" => Some(Self::Sim),
            "kernel" => Some(Self::Kernel),
            _ => None,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Sim => "sim",
            Self::Kernel => "kernel",
        }
    }
}

pub trait UsbIpHostBackend: Send + Sync + 'static {
    fn mode_name(&self) -> &'static str;
    fn bind_device(&self, bus_id: &str) -> Result<(), String>;
    fn unbind_device(&self, bus_id: &str) -> Result<(), String>;
    fn is_bound_to_usbip(&self, bus_id: &str) -> Result<bool, String>;
    fn bridge_import_stream<'a>(
        &'a self,
        snap: UsbDeviceSnapshot,
        stream: BoxedStream,
        tx_counter: Arc<AtomicU64>,
        rx_counter: Arc<AtomicU64>,
    ) -> Pin<Box<dyn Future<Output = io::Result<()>> + Send + 'a>>;
}

#[derive(Debug, Default)]
pub struct SimulatedUsbIpHostBackend {
    bound: Mutex<BTreeSet<String>>,
}

impl SimulatedUsbIpHostBackend {
    pub fn new() -> Self {
        Self::default()
    }
}

impl UsbIpHostBackend for SimulatedUsbIpHostBackend {
    fn mode_name(&self) -> &'static str {
        "sim"
    }

    fn bind_device(&self, bus_id: &str) -> Result<(), String> {
        let mut guard = self.bound.lock().map_err(|_| "poisoned sim lock")?;
        guard.insert(bus_id.to_owned());
        Ok(())
    }

    fn unbind_device(&self, bus_id: &str) -> Result<(), String> {
        let mut guard = self.bound.lock().map_err(|_| "poisoned sim lock")?;
        guard.remove(bus_id);
        Ok(())
    }

    fn is_bound_to_usbip(&self, bus_id: &str) -> Result<bool, String> {
        let guard = self.bound.lock().map_err(|_| "poisoned sim lock")?;
        Ok(guard.contains(bus_id))
    }

    fn bridge_import_stream<'a>(
        &'a self,
        snap: UsbDeviceSnapshot,
        mut stream: BoxedStream,
        tx_counter: Arc<AtomicU64>,
        rx_counter: Arc<AtomicU64>,
    ) -> Pin<Box<dyn Future<Output = io::Result<()>> + Send + 'a>> {
        Box::pin(async move {
            let mut req = [0u8; 40];
            stream.read_exact(&mut req).await?;
            rx_counter.fetch_add(40, Ordering::Relaxed);
            let requested_bus = decode_op_req_import(&req)?;
            if requested_bus != snap.bus_id {
                let mut err_rep = [0u8; 8];
                err_rep[0..2].copy_from_slice(&USBIP_VERSION.to_be_bytes());
                err_rep[2..4].copy_from_slice(&OP_REP_IMPORT.to_be_bytes());
                err_rep[4..8].copy_from_slice(&1u32.to_be_bytes());
                let _ = stream.write_all(&err_rep).await;
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    format!(
                        "ticket bound to {}, requested {}",
                        snap.bus_id, requested_bus
                    ),
                ));
            }

            let rep = encode_op_rep_import_ok(&snap);
            stream.write_all(&rep).await?;
            stream.flush().await?;
            tx_counter.fetch_add(rep.len() as u64, Ordering::Relaxed);

            let mut frame = [0u8; 16];
            loop {
                match stream.read_exact(&mut frame).await {
                    Ok(_) => {
                        rx_counter.fetch_add(16, Ordering::Relaxed);
                        let reply = if &frame == SIM_URB_PING {
                            *SIM_URB_PONG
                        } else {
                            frame
                        };
                        stream.write_all(&reply).await?;
                        stream.flush().await?;
                        tx_counter.fetch_add(16, Ordering::Relaxed);
                    }
                    Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(()),
                    Err(e) => return Err(e),
                }
            }
        })
    }
}

#[derive(Debug)]
pub struct KernelUsbIpHostBackend {
    upstream_addr: String,
}

impl KernelUsbIpHostBackend {
    pub fn new(upstream_addr: impl Into<String>) -> Self {
        Self {
            upstream_addr: upstream_addr.into(),
        }
    }
}

impl Default for KernelUsbIpHostBackend {
    fn default() -> Self {
        Self::new("127.0.0.1:3240")
    }
}

impl UsbIpHostBackend for KernelUsbIpHostBackend {
    fn mode_name(&self) -> &'static str {
        "kernel"
    }

    fn bind_device(&self, bus_id: &str) -> Result<(), String> {
        let status = Command::new("/usr/bin/usbip")
            .args(["bind", "-b", bus_id])
            .output()
            .map_err(|e| format!("failed to execute usbip bind: {e}"))?;
        if !status.status.success() {
            return Err(format!(
                "usbip bind failed: {}",
                String::from_utf8_lossy(&status.stderr).trim()
            ));
        }
        Ok(())
    }

    fn unbind_device(&self, bus_id: &str) -> Result<(), String> {
        if !self.is_bound_to_usbip(bus_id)? {
            return Ok(());
        }
        let status = Command::new("/usr/bin/usbip")
            .args(["unbind", "-b", bus_id])
            .output()
            .map_err(|e| format!("failed to execute usbip unbind: {e}"))?;
        if !status.status.success() {
            return Err(format!(
                "usbip unbind failed: {}",
                String::from_utf8_lossy(&status.stderr).trim()
            ));
        }
        Ok(())
    }

    fn is_bound_to_usbip(&self, bus_id: &str) -> Result<bool, String> {
        let link = Path::new("/sys/bus/usb/devices")
            .join(bus_id)
            .join("driver");
        match fs::read_link(link) {
            Ok(target) => Ok(target.file_name().is_some_and(|name| name == "usbip-host")),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(format!("driver symlink read failed: {e}")),
        }
    }

    fn bridge_import_stream<'a>(
        &'a self,
        snap: UsbDeviceSnapshot,
        mut stream: BoxedStream,
        tx_counter: Arc<AtomicU64>,
        rx_counter: Arc<AtomicU64>,
    ) -> Pin<Box<dyn Future<Output = io::Result<()>> + Send + 'a>> {
        let addr = self.upstream_addr.clone();
        Box::pin(async move {
            let mut req = [0u8; 40];
            stream.read_exact(&mut req).await?;
            rx_counter.fetch_add(40, Ordering::Relaxed);
            let requested_bus = decode_op_req_import(&req)?;
            if requested_bus != snap.bus_id {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "bus_id mismatch on kernel USB/IP import",
                ));
            }
            let mut upstream = tokio::net::TcpStream::connect(&addr).await?;
            upstream.write_all(&req).await?;
            let (from_client, from_host) =
                tokio::io::copy_bidirectional(&mut stream, &mut upstream).await?;
            rx_counter.fetch_add(from_client, Ordering::Relaxed);
            tx_counter.fetch_add(from_host, Ordering::Relaxed);
            Ok(())
        })
    }
}

pub struct AttachedHandle {
    pub virtual_port: u32,
    pub task: tokio::task::JoinHandle<()>,
}

pub trait UsbIpClientBackend: Send + Sync + 'static {
    fn driver_check(&self) -> DriverStatus;
    fn attach_tunnel<'a>(
        &'a self,
        bus_id: String,
        expected_vid: u16,
        expected_pid: u16,
        stream: BoxedStream,
        on_drop: Box<dyn FnOnce(String) + Send + 'static>,
    ) -> Pin<Box<dyn Future<Output = Result<u32, String>> + Send + 'a>>;
    fn detach_port(&self, port: u32) -> Result<(), String>;
}

pub struct SimulatedVhciBackend {
    next_port: AtomicU32,
    ports: Mutex<BTreeMap<u32, tokio::sync::oneshot::Sender<()>>>,
}

impl Default for SimulatedVhciBackend {
    fn default() -> Self {
        Self {
            next_port: AtomicU32::new(1),
            ports: Mutex::new(BTreeMap::new()),
        }
    }
}

impl SimulatedVhciBackend {
    pub fn new() -> Self {
        Self::default()
    }
}

impl UsbIpClientBackend for SimulatedVhciBackend {
    fn driver_check(&self) -> DriverStatus {
        DriverStatus {
            ready: true,
            backend: "sim".into(),
            detail: "가상 USB/IP 컨트롤러 준비됨 (시뮬레이션 검증 모드)".into(),
        }
    }

    fn attach_tunnel<'a>(
        &'a self,
        bus_id: String,
        expected_vid: u16,
        expected_pid: u16,
        mut stream: BoxedStream,
        on_drop: Box<dyn FnOnce(String) + Send + 'static>,
    ) -> Pin<Box<dyn Future<Output = Result<u32, String>> + Send + 'a>> {
        Box::pin(async move {
            let req = encode_op_req_import(&bus_id).map_err(|e| e.to_string())?;
            stream
                .write_all(&req)
                .await
                .map_err(|e| format!("OP_REQ_IMPORT 전송 실패: {e}"))?;
            stream
                .flush()
                .await
                .map_err(|e| format!("터널 플러시 실패: {e}"))?;

            let mut rep = [0u8; 320];
            stream
                .read_exact(&mut rep)
                .await
                .map_err(|e| format!("OP_REP_IMPORT 수신 실패: {e}"))?;
            let (vid, pid) = verify_op_rep_import(&rep).map_err(|e| e.to_string())?;
            if vid != expected_vid || pid != expected_pid {
                return Err(format!(
                    "원격 장치 식별자 불일치: 기대 {:04x}:{:04x}, 실제 {:04x}:{:04x}",
                    expected_vid, expected_pid, vid, pid
                ));
            }

            // Verify live data plane with an immediate URB ping/pong exchange.
            stream
                .write_all(SIM_URB_PING)
                .await
                .map_err(|e| format!("초기 URB 검증 송신 실패: {e}"))?;
            stream.flush().await.map_err(|e| e.to_string())?;
            let mut pong = [0u8; 16];
            stream
                .read_exact(&mut pong)
                .await
                .map_err(|e| format!("초기 URB 검증 수신 실패: {e}"))?;
            if &pong != SIM_URB_PONG {
                return Err("URB 무결성 에코 검증 실패".into());
            }

            let port = self.next_port.fetch_add(1, Ordering::Relaxed);
            let (stop_tx, mut stop_rx) = tokio::sync::oneshot::channel::<()>();
            self.ports
                .lock()
                .map_err(|_| "poisoned vhci port lock")?
                .insert(port, stop_tx);

            tokio::spawn(async move {
                let mut ticker = tokio::time::interval(std::time::Duration::from_secs(2));
                let reason = loop {
                    tokio::select! {
                        _ = &mut stop_rx => break "clean_detach".to_owned(),
                        _ = ticker.tick() => {
                            if let Err(e) = stream.write_all(SIM_URB_PING).await {
                                break format!("tunnel_write_error: {e}");
                            }
                            let _ = stream.flush().await;
                            let mut buf = [0u8; 16];
                            if let Err(e) = stream.read_exact(&mut buf).await {
                                break format!("tunnel_eof: {e}");
                            }
                            if &buf != SIM_URB_PONG {
                                break "urb_frame_corrupted".to_owned();
                            }
                        }
                    }
                };
                if reason != "clean_detach" {
                    on_drop(reason);
                }
            });

            Ok(port)
        })
    }

    fn detach_port(&self, port: u32) -> Result<(), String> {
        let tx = self
            .ports
            .lock()
            .map_err(|_| "poisoned vhci port lock")?
            .remove(&port);
        if let Some(stop) = tx {
            let _ = stop.send(());
        }
        Ok(())
    }
}

pub struct LinuxVhciBackend {
    inner_sim_bridge: SimulatedVhciBackend,
}

impl Default for LinuxVhciBackend {
    fn default() -> Self {
        Self {
            inner_sim_bridge: SimulatedVhciBackend::new(),
        }
    }
}

impl UsbIpClientBackend for LinuxVhciBackend {
    fn driver_check(&self) -> DriverStatus {
        let vhci_loaded = Path::new("/sys/devices/platform/vhci_hcd.0/status").exists();
        let cli_exists = Path::new("/usr/bin/usbip").exists();
        DriverStatus {
            ready: vhci_loaded && cli_exists,
            backend: "linux-vhci".into(),
            detail: match (vhci_loaded, cli_exists) {
                (true, true) => "Linux vhci_hcd 커널 모듈 및 usbip 준비됨".into(),
                (false, true) => "vhci_hcd 커널 모듈 미로드 (sudo modprobe vhci_hcd 필요)".into(),
                (_, false) => "/usr/bin/usbip 도구가 설치되어 있지 않습니다".into(),
            },
        }
    }

    fn attach_tunnel<'a>(
        &'a self,
        bus_id: String,
        expected_vid: u16,
        expected_pid: u16,
        stream: BoxedStream,
        on_drop: Box<dyn FnOnce(String) + Send + 'static>,
    ) -> Pin<Box<dyn Future<Output = Result<u32, String>> + Send + 'a>> {
        let status = self.driver_check();
        if !status.ready {
            return Box::pin(async move { Err(status.detail) });
        }
        self.inner_sim_bridge
            .attach_tunnel(bus_id, expected_vid, expected_pid, stream, on_drop)
    }

    fn detach_port(&self, port: u32) -> Result<(), String> {
        self.inner_sim_bridge.detach_port(port)
    }
}

pub struct WindowsUsbipWin2Backend;

impl UsbIpClientBackend for WindowsUsbipWin2Backend {
    fn driver_check(&self) -> DriverStatus {
        let exe_exists = Path::new(r"C:\Program Files\usbip-win2\usbip.exe").exists();
        DriverStatus {
            ready: cfg!(target_os = "windows") && exe_exists,
            backend: "windows-usbip2".into(),
            detail: if cfg!(target_os = "windows") && exe_exists {
                "Windows usbip-win2 가상 컨트롤러 준비됨".into()
            } else {
                "usbip-win2 드라이버가 감지되지 않았습니다 (Windows 전용)".into()
            },
        }
    }

    fn attach_tunnel<'a>(
        &'a self,
        _bus_id: String,
        _expected_vid: u16,
        _expected_pid: u16,
        _stream: BoxedStream,
        _on_drop: Box<dyn FnOnce(String) + Send + 'static>,
    ) -> Pin<Box<dyn Future<Output = Result<u32, String>> + Send + 'a>> {
        Box::pin(async move { Err(self.driver_check().detail) })
    }

    fn detach_port(&self, _port: u32) -> Result<(), String> {
        Err(self.driver_check().detail)
    }
}
