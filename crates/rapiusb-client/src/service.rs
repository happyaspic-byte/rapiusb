use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use rapiusb_core::{
    AcquireSessionRequest, AcquireSessionResponse, ApiErrorBody, ApiErrorCode, BlockReason,
    ClientStatus, DeviceView, DiscoveryBeacon, DriverStatus, HealthResponse, RegisterClientRequest,
    RegisterClientResponse, ServerInfoResponse,
};
use rapiusb_linux::{
    LinuxVhciBackend, SimulatedVhciBackend, UsbIpClientBackend, WindowsUsbipWin2Backend,
};
use rustls_pki_types::{CertificateDer, ServerName, pem::PemObject};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpStream, UdpSocket},
    sync::{Mutex, broadcast, watch},
};
use tokio_rustls::TlsConnector;

const DISCOVERY_MAGIC: &[u8] = b"RAPIUSB_DISCOVER_V1?";

pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(bytes);
    hex::encode(h.finalize())
}

pub fn random_hex(num_bytes: usize) -> String {
    let mut out = vec![0u8; num_bytes];
    for b in &mut out {
        *b = rand::random::<u8>();
    }
    hex::encode(out)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClientBackendMode {
    Sim,
    LinuxVhci,
    WindowsUsbip2,
}

impl ClientBackendMode {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "sim" => Some(Self::Sim),
            "linux-vhci" => Some(Self::LinuxVhci),
            "windows-usbip2" => Some(Self::WindowsUsbip2),
            _ => None,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Sim => "sim",
            Self::LinuxVhci => "linux-vhci",
            Self::WindowsUsbip2 => "windows-usbip2",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SavedServer {
    pub server_id: String,
    pub server_name: String,
    pub api_base_url: String,
    pub data_host: String,
    pub data_port: u16,
    pub client_id: String,
    pub client_token: String,
    pub client_status: ClientStatus,
    pub tls_cert_pem: String,
    pub tls_cert_sha256: String,
    pub added_at_ms: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SavedServerPublic {
    pub server_id: String,
    pub server_name: String,
    pub api_base_url: String,
    pub data_host: String,
    pub data_port: u16,
    pub client_id: String,
    pub client_status: ClientStatus,
    pub tls_cert_sha256: String,
    pub added_at_ms: i64,
}

impl From<&SavedServer> for SavedServerPublic {
    fn from(s: &SavedServer) -> Self {
        Self {
            server_id: s.server_id.clone(),
            server_name: s.server_name.clone(),
            api_base_url: s.api_base_url.clone(),
            data_host: s.data_host.clone(),
            data_port: s.data_port,
            client_id: s.client_id.clone(),
            client_status: s.client_status,
            tls_cert_sha256: s.tls_cert_sha256.clone(),
            added_at_ms: s.added_at_ms,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ActiveAttachment {
    pub attachment_id: String,
    pub server_id: String,
    pub server_name: String,
    pub session_id: String,
    pub device_id: String,
    pub policy_key: String,
    pub bus_id: String,
    pub display_name: String,
    pub vid_pid: String,
    pub speed_mbps: f64,
    pub virtual_port: u32,
    pub connected_at_ms: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiscoveredServer {
    pub server_id: String,
    pub server_name: String,
    pub host: String,
    pub api_port: u16,
    pub api_base_url: String,
    pub data_port: u16,
    pub tls_cert_sha256: String,
    pub already_registered: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DiscoverRequest {
    pub ports: Option<Vec<u16>>,
    pub hosts: Option<Vec<String>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AddServerRequest {
    pub api_base_url: String,
    pub client_name: Option<String>,
    pub pairing_code: Option<String>,
    pub client_token: Option<String>,
    pub expected_tls_sha256: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConnectDeviceRequest {
    pub server_id: String,
    pub device_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DisconnectDeviceRequest {
    pub attachment_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FavoriteToggleRequest {
    pub policy_key: String,
    pub favorite: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServerReachability {
    pub server_id: String,
    pub server_name: String,
    pub api_base_url: String,
    pub client_status: ClientStatus,
    pub reachable: bool,
    pub error_message: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClientDeviceItem {
    pub server_id: String,
    pub server_name: String,
    pub device: DeviceView,
    pub is_favorite: bool,
    pub local_attachment: Option<ActiveAttachment>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClientDevicesResponse {
    pub servers: Vec<ServerReachability>,
    pub devices: Vec<ClientDeviceItem>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClientStatusResponse {
    pub os: String,
    pub client_name: String,
    pub driver: DriverStatus,
    pub servers: Vec<SavedServerPublic>,
    pub attachments: Vec<ActiveAttachment>,
    pub favorites: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum WsClientEvent {
    Snapshot(ClientStatusResponse),
    Changed(ClientStatusResponse),
    Notification { level: String, message: String },
}

#[derive(Debug)]
pub struct ClientServiceError {
    pub status: u16,
    pub body: ApiErrorBody,
}

impl ClientServiceError {
    pub fn bad_request(msg: impl Into<String>) -> Self {
        Self {
            status: 400,
            body: ApiErrorBody {
                code: ApiErrorCode::InvalidInput,
                message: msg.into(),
                block_reason: None,
            },
        }
    }

    pub fn not_found(msg: impl Into<String>) -> Self {
        Self {
            status: 404,
            body: ApiErrorBody {
                code: ApiErrorCode::NotFound,
                message: msg.into(),
                block_reason: None,
            },
        }
    }

    pub fn internal(msg: impl Into<String>) -> Self {
        Self {
            status: 500,
            body: ApiErrorBody {
                code: ApiErrorCode::InternalError,
                message: msg.into(),
                block_reason: None,
            },
        }
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct PersistedClientState {
    servers: BTreeMap<String, SavedServer>,
    favorites: BTreeSet<String>,
}

struct AttachmentEntry {
    info: ActiveAttachment,
    stop_hb: watch::Sender<bool>,
}

pub struct ClientService {
    state_file: PathBuf,
    client_name: String,
    default_discovery_ports: Vec<u16>,
    heartbeat_interval: Duration,
    http: reqwest::Client,
    vhci: Arc<dyn UsbIpClientBackend>,
    persisted: Mutex<PersistedClientState>,
    attachments: Mutex<BTreeMap<String, AttachmentEntry>>,
    events_tx: broadcast::Sender<WsClientEvent>,
}

fn parse_host_from_url(url: &str) -> Result<(String, String), ClientServiceError> {
    let trimmed = url.trim().trim_end_matches('/');
    let rest = trimmed
        .strip_prefix("http://")
        .or_else(|| trimmed.strip_prefix("https://"))
        .ok_or_else(|| {
            ClientServiceError::bad_request("서버 주소는 http:// 또는 https://로 시작해야 합니다")
        })?;
    let host_port = rest.split('/').next().unwrap_or("");
    if host_port.is_empty() {
        return Err(ClientServiceError::bad_request(
            "유효하지 않은 서버 주소입니다",
        ));
    }
    let host = if let Some(stripped) = host_port.strip_prefix('[') {
        stripped.split(']').next().unwrap_or("").to_owned()
    } else {
        host_port.split(':').next().unwrap_or("").to_owned()
    };
    if host.is_empty() {
        return Err(ClientServiceError::bad_request(
            "서버 호스트를 확인할 수 없습니다",
        ));
    }
    Ok((trimmed.to_owned(), host))
}

#[allow(deprecated)]
fn ensure_ring_provider() {
    let _ = rustls::crypto::ring::default_provider().install_default();
}

#[allow(deprecated)]
async fn open_pinned_tls_tunnel(
    host: &str,
    port: u16,
    cert_pem: &str,
    expected_sha256: &str,
    ticket: &str,
) -> Result<tokio_rustls::client::TlsStream<TcpStream>, String> {
    ensure_ring_provider();
    let cert_der = CertificateDer::from_pem_slice(cert_pem.as_bytes())
        .map_err(|e| format!("서버 TLS 인증서 PEM 파싱 실패: {e}"))?;
    let actual_sha = sha256_hex(cert_der.as_ref());
    if !actual_sha.eq_ignore_ascii_case(expected_sha256) {
        return Err(format!(
            "서버 TLS 인증서 지문 불일치 (기대: {expected_sha256}, 실제: {actual_sha})"
        ));
    }

    let mut roots = rustls::RootCertStore::empty();
    roots
        .add(cert_der)
        .map_err(|e| format!("핀 고정 인증서 등록 실패: {e}"))?;

    let client_cfg = rustls::ClientConfig::builder()
        .with_root_certificates(roots)
        .with_no_client_auth();
    let connector = TlsConnector::from(Arc::new(client_cfg));

    let addr = format!("{host}:{port}");
    let tcp = tokio::time::timeout(Duration::from_secs(5), TcpStream::connect(&addr))
        .await
        .map_err(|_| format!("데이터 터널({addr}) 연결 시간 초과"))?
        .map_err(|e| format!("데이터 터널({addr}) TCP 연결 실패: {e}"))?;
    let _ = tcp.set_nodelay(true);

    // Server certificate always includes SAN "localhost" and is strictly pinned in RootCertStore.
    let server_name = ServerName::try_from("localhost").unwrap();
    let mut tls = tokio::time::timeout(Duration::from_secs(5), connector.connect(server_name, tcp))
        .await
        .map_err(|_| "데이터 터널 TLS 핸드셰이크 시간 초과".to_owned())?
        .map_err(|e| format!("데이터 터널 TLS 검증 실패: {e}"))?;

    let preface = format!("RAPIUSB1 {ticket}\n");
    tls.write_all(preface.as_bytes())
        .await
        .map_err(|e| format!("터널 티켓 전송 실패: {e}"))?;
    tls.flush().await.map_err(|e| e.to_string())?;

    let mut line = Vec::with_capacity(32);
    let mut b = [0u8; 1];
    while line.len() < 64 {
        let n = tokio::time::timeout(Duration::from_secs(5), tls.read(&mut b))
            .await
            .map_err(|_| "터널 티켓 승인 응답 시간 초과".to_owned())?
            .map_err(|e| format!("터널 응답 읽기 실패: {e}"))?;
        if n == 0 {
            break;
        }
        if b[0] == b'\n' {
            break;
        }
        line.push(b[0]);
    }
    let reply = String::from_utf8_lossy(&line).trim().to_owned();
    if reply != "OK" {
        return Err(format!("데이터 터널 티켓 거부됨: {reply}"));
    }

    Ok(tls)
}

impl ClientService {
    pub fn new(
        data_dir: &Path,
        client_name: String,
        backend_mode: ClientBackendMode,
        default_discovery_ports: Vec<u16>,
        heartbeat_interval: Duration,
    ) -> Result<Arc<Self>, String> {
        ensure_ring_provider();
        fs::create_dir_all(data_dir).map_err(|e| format!("client data_dir create failed: {e}"))?;
        let state_file = data_dir.join("client-state.json");
        let persisted: PersistedClientState = if state_file.exists() {
            let text = fs::read_to_string(&state_file)
                .map_err(|e| format!("client-state read failed: {e}"))?;
            serde_json::from_str(&text).unwrap_or_default()
        } else {
            PersistedClientState::default()
        };

        let vhci: Arc<dyn UsbIpClientBackend> = match backend_mode {
            ClientBackendMode::Sim => Arc::new(SimulatedVhciBackend::new()),
            ClientBackendMode::LinuxVhci => Arc::new(LinuxVhciBackend::default()),
            ClientBackendMode::WindowsUsbip2 => Arc::new(WindowsUsbipWin2Backend),
        };

        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(6))
            .build()
            .map_err(|e| format!("reqwest init failed: {e}"))?;

        let (events_tx, _) = broadcast::channel(128);
        Ok(Arc::new(Self {
            state_file,
            client_name,
            default_discovery_ports,
            heartbeat_interval,
            http,
            vhci,
            persisted: Mutex::new(persisted),
            attachments: Mutex::new(BTreeMap::new()),
            events_tx,
        }))
    }

    pub fn subscribe(&self) -> broadcast::Receiver<WsClientEvent> {
        self.events_tx.subscribe()
    }

    fn persist_locked(&self, state: &PersistedClientState) -> Result<(), ClientServiceError> {
        let json = serde_json::to_string_pretty(state)
            .map_err(|e| ClientServiceError::internal(e.to_string()))?;
        fs::write(&self.state_file, json)
            .map_err(|e| ClientServiceError::internal(format!("상태 저장 실패: {e}")))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&self.state_file, fs::Permissions::from_mode(0o600));
        }
        Ok(())
    }

    pub async fn status_snapshot(&self) -> ClientStatusResponse {
        let p = self.persisted.lock().await;
        let a = self.attachments.lock().await;
        ClientStatusResponse {
            os: std::env::consts::OS.into(),
            client_name: self.client_name.clone(),
            driver: self.vhci.driver_check(),
            servers: p.servers.values().map(SavedServerPublic::from).collect(),
            attachments: a.values().map(|e| e.info.clone()).collect(),
            favorites: p.favorites.iter().cloned().collect(),
        }
    }

    async fn emit_changed(&self) {
        let snap = self.status_snapshot().await;
        let _ = self.events_tx.send(WsClientEvent::Changed(snap));
    }

    pub async fn discover_servers(
        &self,
        req: DiscoverRequest,
    ) -> Result<Vec<DiscoveredServer>, ClientServiceError> {
        let socket = UdpSocket::bind("0.0.0.0:0")
            .await
            .map_err(|e| ClientServiceError::internal(format!("UDP 소켓 바인드 실패: {e}")))?;
        let _ = socket.set_broadcast(true);

        let ports = req
            .ports
            .filter(|p| !p.is_empty())
            .unwrap_or_else(|| self.default_discovery_ports.clone());
        let mut hosts = req.hosts.unwrap_or_default();
        if !hosts.iter().any(|h| h == "127.0.0.1") {
            hosts.push("127.0.0.1".into());
        }
        if !hosts.iter().any(|h| h == "255.255.255.255") {
            hosts.push("255.255.255.255".into());
        }

        for host in &hosts {
            for &port in &ports {
                if let Ok(target) = format!("{host}:{port}").parse::<SocketAddr>() {
                    let _ = socket.send_to(DISCOVERY_MAGIC, target).await;
                }
            }
        }

        let registered_ids: BTreeSet<String> = {
            let p = self.persisted.lock().await;
            p.servers.keys().cloned().collect()
        };

        let mut found: BTreeMap<String, DiscoveredServer> = BTreeMap::new();
        let deadline = tokio::time::Instant::now() + Duration::from_millis(380);
        let mut buf = [0u8; 2048];

        while let Ok(remaining) = deadline
            .checked_duration_since(tokio::time::Instant::now())
            .ok_or(())
        {
            match tokio::time::timeout(remaining, socket.recv_from(&mut buf)).await {
                Ok(Ok((n, peer))) => {
                    if let Ok(beacon) = serde_json::from_slice::<DiscoveryBeacon>(&buf[..n])
                        && beacon.service == "rapiusb"
                    {
                        let host = peer.ip().to_string();
                        let api_base_url = format!("http://{}:{}", host, beacon.api_port);
                        let already_registered = registered_ids.contains(&beacon.server_id);
                        found.insert(
                            beacon.server_id.clone(),
                            DiscoveredServer {
                                server_id: beacon.server_id,
                                server_name: beacon.server_name,
                                host,
                                api_port: beacon.api_port,
                                api_base_url,
                                data_port: beacon.data_port,
                                tls_cert_sha256: beacon.tls_cert_sha256,
                                already_registered,
                            },
                        );
                    }
                }
                _ => break,
            }
        }

        Ok(found.into_values().collect())
    }

    pub async fn add_server(
        &self,
        req: AddServerRequest,
    ) -> Result<SavedServerPublic, ClientServiceError> {
        let (api_base_url, data_host) = parse_host_from_url(&req.api_base_url)?;
        let health_url = format!("{api_base_url}/api/v1/health");
        let health: HealthResponse = self
            .http
            .get(&health_url)
            .send()
            .await
            .map_err(|e| {
                ClientServiceError::bad_request(format!("서버 연결 실패 ({health_url}): {e}"))
            })?
            .error_for_status()
            .map_err(|e| ClientServiceError::bad_request(format!("서버 상태 응답 오류: {e}")))?
            .json()
            .await
            .map_err(|e| ClientServiceError::bad_request(format!("서버 응답 파싱 실패: {e}")))?;

        let cert_der = CertificateDer::from_pem_slice(health.tls_cert_pem.as_bytes())
            .map_err(|e| ClientServiceError::bad_request(format!("서버 인증서 형식 오류: {e}")))?;
        let computed_sha = sha256_hex(cert_der.as_ref());
        if !computed_sha.eq_ignore_ascii_case(&health.tls_cert_sha256) {
            return Err(ClientServiceError::bad_request(
                "서버가 보고한 TLS 지문과 실제 인증서가 일치하지 않습니다",
            ));
        }
        if let Some(expected) = req
            .expected_tls_sha256
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            && !computed_sha.eq_ignore_ascii_case(expected)
        {
            return Err(ClientServiceError::bad_request(
                "지정한 TLS 인증서 지문과 서버 인증서가 일치하지 않습니다",
            ));
        }

        let (client_id, client_token, client_status) = if let Some(tok) = req
            .client_token
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let check_resp = self
                .http
                .get(format!("{api_base_url}/api/v1/server"))
                .bearer_auth(tok)
                .send()
                .await
                .map_err(|e| {
                    ClientServiceError::bad_request(format!("토큰 검증 요청 실패: {e}"))
                })?;
            if !check_resp.status().is_success() {
                let status = check_resp.status().as_u16();
                let err_body = check_resp
                    .json::<ApiErrorBody>()
                    .await
                    .unwrap_or(ApiErrorBody {
                        code: ApiErrorCode::Unauthorized,
                        message: "클라이언트 토큰 인증 실패".into(),
                        block_reason: None,
                    });
                return Err(ClientServiceError {
                    status,
                    body: err_body,
                });
            }
            let _info: ServerInfoResponse = check_resp
                .json()
                .await
                .map_err(|e| ClientServiceError::internal(e.to_string()))?;
            (
                format!("cli_direct_{}", random_hex(4)),
                tok.to_owned(),
                ClientStatus::Approved,
            )
        } else {
            let client_name = req
                .client_name
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(&self.client_name)
                .to_owned();
            let reg_resp = self
                .http
                .post(format!("{api_base_url}/api/v1/clients/register"))
                .json(&RegisterClientRequest {
                    client_name,
                    pairing_code: req.pairing_code,
                })
                .send()
                .await
                .map_err(|e| {
                    ClientServiceError::bad_request(format!("클라이언트 등록 요청 실패: {e}"))
                })?;
            if !reg_resp.status().is_success() {
                let status = reg_resp.status().as_u16();
                let body = reg_resp
                    .json::<ApiErrorBody>()
                    .await
                    .unwrap_or(ApiErrorBody {
                        code: ApiErrorCode::Forbidden,
                        message: "클라이언트 페어링 거부됨".into(),
                        block_reason: None,
                    });
                return Err(ClientServiceError { status, body });
            }
            let reg: RegisterClientResponse = reg_resp
                .json()
                .await
                .map_err(|e| ClientServiceError::internal(e.to_string()))?;
            (reg.client.client_id, reg.client_token, reg.client.status)
        };

        let saved = SavedServer {
            server_id: health.server_id.clone(),
            server_name: health.server_name,
            api_base_url,
            data_host,
            data_port: health.data_port,
            client_id,
            client_token,
            client_status,
            tls_cert_pem: health.tls_cert_pem,
            tls_cert_sha256: computed_sha,
            added_at_ms: now_ms(),
        };
        let public = SavedServerPublic::from(&saved);

        {
            let mut p = self.persisted.lock().await;
            p.servers.insert(saved.server_id.clone(), saved);
            self.persist_locked(&p)?;
        }
        self.emit_changed().await;
        Ok(public)
    }

    pub async fn refresh_server(
        &self,
        server_id: &str,
    ) -> Result<SavedServerPublic, ClientServiceError> {
        let server = {
            let p = self.persisted.lock().await;
            p.servers
                .get(server_id)
                .cloned()
                .ok_or_else(|| ClientServiceError::not_found("등록된 서버를 찾을 수 없습니다"))?
        };

        let resp = self
            .http
            .get(format!("{}/api/v1/server", server.api_base_url))
            .bearer_auth(&server.client_token)
            .send()
            .await
            .map_err(|e| ClientServiceError::bad_request(format!("서버 조회 실패: {e}")))?;

        let mut p = self.persisted.lock().await;
        let Some(entry) = p.servers.get_mut(server_id) else {
            return Err(ClientServiceError::not_found("서버가 삭제되었습니다"));
        };
        if resp.status().is_success() {
            if let Ok(info) = resp.json::<ServerInfoResponse>().await {
                entry.server_name = info.server_name;
                entry.data_port = info.data_port;
            }
            entry.client_status = ClientStatus::Approved;
        } else if resp.status().as_u16() == 403 {
            let msg = resp
                .json::<ApiErrorBody>()
                .await
                .map(|b| b.message)
                .unwrap_or_default();
            entry.client_status = if msg.contains("대기") {
                ClientStatus::Pending
            } else {
                ClientStatus::Revoked
            };
        }
        let pub_view = SavedServerPublic::from(&*entry);
        self.persist_locked(&p)?;
        drop(p);
        self.emit_changed().await;
        Ok(pub_view)
    }

    pub async fn remove_server(&self, server_id: &str) -> Result<(), ClientServiceError> {
        let att_ids: Vec<String> = {
            let a = self.attachments.lock().await;
            a.iter()
                .filter(|(_, e)| e.info.server_id == server_id)
                .map(|(id, _)| id.clone())
                .collect()
        };
        for aid in att_ids {
            let _ = self.disconnect_device(&aid).await;
        }

        let mut p = self.persisted.lock().await;
        if p.servers.remove(server_id).is_none() {
            return Err(ClientServiceError::not_found(
                "삭제할 서버를 찾을 수 없습니다",
            ));
        }
        self.persist_locked(&p)?;
        drop(p);
        self.emit_changed().await;
        Ok(())
    }

    pub async fn toggle_favorite(
        &self,
        policy_key: &str,
        favorite: bool,
    ) -> Result<Vec<String>, ClientServiceError> {
        let mut p = self.persisted.lock().await;
        if favorite {
            p.favorites.insert(policy_key.to_owned());
        } else {
            p.favorites.remove(policy_key);
        }
        self.persist_locked(&p)?;
        let out: Vec<String> = p.favorites.iter().cloned().collect();
        drop(p);
        self.emit_changed().await;
        Ok(out)
    }

    pub async fn list_aggregated_devices(&self) -> ClientDevicesResponse {
        let (servers, favorites) = {
            let p = self.persisted.lock().await;
            (
                p.servers.values().cloned().collect::<Vec<_>>(),
                p.favorites.clone(),
            )
        };
        let local_by_device: BTreeMap<(String, String), ActiveAttachment> = {
            let a = self.attachments.lock().await;
            a.values()
                .map(|e| {
                    (
                        (e.info.server_id.clone(), e.info.device_id.clone()),
                        e.info.clone(),
                    )
                })
                .collect()
        };

        let mut reachabilities = Vec::with_capacity(servers.len());
        let mut items = Vec::new();

        for srv in servers {
            let url = format!("{}/api/v1/devices", srv.api_base_url);
            match self
                .http
                .get(&url)
                .bearer_auth(&srv.client_token)
                .send()
                .await
            {
                Ok(resp) if resp.status().is_success() => {
                    match resp.json::<Vec<DeviceView>>().await {
                        Ok(devs) => {
                            if srv.client_status != ClientStatus::Approved {
                                let mut p = self.persisted.lock().await;
                                if let Some(saved) = p.servers.get_mut(&srv.server_id) {
                                    saved.client_status = ClientStatus::Approved;
                                    let _ = self.persist_locked(&p);
                                }
                            }
                            reachabilities.push(ServerReachability {
                                server_id: srv.server_id.clone(),
                                server_name: srv.server_name.clone(),
                                api_base_url: srv.api_base_url.clone(),
                                client_status: ClientStatus::Approved,
                                reachable: true,
                                error_message: None,
                            });
                            for d in devs {
                                let is_fav = favorites.contains(&d.policy_key);
                                let local_attachment = local_by_device
                                    .get(&(srv.server_id.clone(), d.instance_id.clone()))
                                    .cloned();
                                items.push(ClientDeviceItem {
                                    server_id: srv.server_id.clone(),
                                    server_name: srv.server_name.clone(),
                                    device: d,
                                    is_favorite: is_fav,
                                    local_attachment,
                                });
                            }
                        }
                        Err(e) => {
                            reachabilities.push(ServerReachability {
                                server_id: srv.server_id,
                                server_name: srv.server_name,
                                api_base_url: srv.api_base_url,
                                client_status: srv.client_status,
                                reachable: false,
                                error_message: Some(format!("응답 파싱 오류: {e}")),
                            });
                        }
                    }
                }
                Ok(resp) => {
                    let code = resp.status().as_u16();
                    let err_msg = resp
                        .json::<ApiErrorBody>()
                        .await
                        .map(|b| b.message)
                        .unwrap_or_else(|_| format!("HTTP {code}"));
                    let status = if code == 403 && err_msg.contains("대기") {
                        ClientStatus::Pending
                    } else if code == 403 {
                        ClientStatus::Revoked
                    } else {
                        srv.client_status
                    };
                    reachabilities.push(ServerReachability {
                        server_id: srv.server_id,
                        server_name: srv.server_name,
                        api_base_url: srv.api_base_url,
                        client_status: status,
                        reachable: true,
                        error_message: Some(err_msg),
                    });
                }
                Err(e) => {
                    reachabilities.push(ServerReachability {
                        server_id: srv.server_id,
                        server_name: srv.server_name,
                        api_base_url: srv.api_base_url,
                        client_status: srv.client_status,
                        reachable: false,
                        error_message: Some(format!("서버 연결 실패: {e}")),
                    });
                }
            }
        }

        items.sort_by(|a, b| {
            b.is_favorite
                .cmp(&a.is_favorite)
                .then_with(|| a.server_name.cmp(&b.server_name))
                .then_with(|| a.device.bus_id.cmp(&b.device.bus_id))
        });

        ClientDevicesResponse {
            servers: reachabilities,
            devices: items,
        }
    }

    pub async fn connect_device(
        self: &Arc<Self>,
        req: ConnectDeviceRequest,
    ) -> Result<ActiveAttachment, ClientServiceError> {
        let driver = self.vhci.driver_check();
        if !driver.ready {
            return Err(ClientServiceError {
                status: 423,
                body: ApiErrorBody {
                    code: ApiErrorCode::DeviceBlocked,
                    message: format!("로컬 가상 USB 드라이버 준비 필요: {}", driver.detail),
                    block_reason: Some(BlockReason::Unknown {
                        detail: driver.detail,
                    }),
                },
            });
        }

        let srv = {
            let p = self.persisted.lock().await;
            p.servers
                .get(&req.server_id)
                .cloned()
                .ok_or_else(|| ClientServiceError::not_found("등록된 서버를 찾을 수 없습니다"))?
        };

        let dev_resp = self
            .http
            .get(format!(
                "{}/api/v1/devices/{}",
                srv.api_base_url, req.device_id
            ))
            .bearer_auth(&srv.client_token)
            .send()
            .await
            .map_err(|e| ClientServiceError::bad_request(format!("장치 정보 조회 실패: {e}")))?;
        if !dev_resp.status().is_success() {
            let status = dev_resp.status().as_u16();
            let body = dev_resp
                .json::<ApiErrorBody>()
                .await
                .unwrap_or(ApiErrorBody {
                    code: ApiErrorCode::NotFound,
                    message: "USB 장치를 찾을 수 없습니다".into(),
                    block_reason: None,
                });
            return Err(ClientServiceError { status, body });
        }
        let dev_view: DeviceView = dev_resp
            .json()
            .await
            .map_err(|e| ClientServiceError::internal(e.to_string()))?;

        let acq_resp = self
            .http
            .post(format!("{}/api/v1/sessions", srv.api_base_url))
            .bearer_auth(&srv.client_token)
            .json(&AcquireSessionRequest {
                device_id: req.device_id.clone(),
            })
            .send()
            .await
            .map_err(|e| ClientServiceError::bad_request(format!("세션 연결 요청 실패: {e}")))?;

        if !acq_resp.status().is_success() {
            let status = acq_resp.status().as_u16();
            let body = acq_resp
                .json::<ApiErrorBody>()
                .await
                .unwrap_or(ApiErrorBody {
                    code: ApiErrorCode::Conflict,
                    message: "USB 연결 요청이 거부되었습니다".into(),
                    block_reason: None,
                });
            return Err(ClientServiceError { status, body });
        }

        let acquired: AcquireSessionResponse = acq_resp
            .json()
            .await
            .map_err(|e| ClientServiceError::internal(e.to_string()))?;

        if !acquired
            .tls_cert_sha256
            .eq_ignore_ascii_case(&srv.tls_cert_sha256)
        {
            let _ = self
                .http
                .delete(format!(
                    "{}/api/v1/sessions/{}",
                    srv.api_base_url, acquired.session.session_id
                ))
                .bearer_auth(&srv.client_token)
                .send()
                .await;
            return Err(ClientServiceError::bad_request(
                "서버 TLS 인증서 지문이 핀 고정 값과 달라 연결을 차단했습니다",
            ));
        }

        let tls_stream = match open_pinned_tls_tunnel(
            &srv.data_host,
            acquired.data_port,
            &srv.tls_cert_pem,
            &srv.tls_cert_sha256,
            &acquired.tunnel_ticket,
        )
        .await
        {
            Ok(s) => s,
            Err(err) => {
                let _ = self
                    .http
                    .delete(format!(
                        "{}/api/v1/sessions/{}",
                        srv.api_base_url, acquired.session.session_id
                    ))
                    .bearer_auth(&srv.client_token)
                    .send()
                    .await;
                return Err(ClientServiceError::internal(err));
            }
        };

        let attachment_id = format!("att_{}", random_hex(8));
        let svc_for_drop = self.clone();
        let att_id_for_drop = attachment_id.clone();
        let dev_name_for_drop = dev_view.display_name.clone();

        let virtual_port = match self
            .vhci
            .attach_tunnel(
                dev_view.bus_id.clone(),
                dev_view.vendor_id,
                dev_view.product_id,
                Box::new(tls_stream),
                Box::new(move |drop_reason| {
                    let svc = svc_for_drop;
                    let aid = att_id_for_drop;
                    let dname = dev_name_for_drop;
                    tokio::spawn(async move {
                        let removed = {
                            let mut a = svc.attachments.lock().await;
                            a.remove(&aid)
                        };
                        if let Some(entry) = removed {
                            let _ = entry.stop_hb.send(true);
                            let _ = svc.events_tx.send(WsClientEvent::Notification {
                                level: "warn".into(),
                                message: format!(
                                    "'{}' USB 연결이 중단되어 자동 복구 상태로 전환되었습니다 ({drop_reason})",
                                    dname
                                ),
                            });
                            svc.emit_changed().await;
                        }
                    });
                }),
            )
            .await
        {
            Ok(port) => port,
            Err(err) => {
                let _ = self
                    .http
                    .delete(format!(
                        "{}/api/v1/sessions/{}",
                        srv.api_base_url, acquired.session.session_id
                    ))
                    .bearer_auth(&srv.client_token)
                    .send()
                    .await;
                return Err(ClientServiceError::internal(err));
            }
        };

        let info = ActiveAttachment {
            attachment_id: attachment_id.clone(),
            server_id: srv.server_id.clone(),
            server_name: srv.server_name.clone(),
            session_id: acquired.session.session_id.clone(),
            device_id: dev_view.instance_id.clone(),
            policy_key: dev_view.policy_key.clone(),
            bus_id: dev_view.bus_id.clone(),
            display_name: dev_view.display_name.clone(),
            vid_pid: dev_view.vid_pid.clone(),
            speed_mbps: dev_view.speed_mbps,
            virtual_port,
            connected_at_ms: now_ms(),
        };

        let (stop_tx, mut stop_rx) = watch::channel(false);
        {
            let mut a = self.attachments.lock().await;
            a.insert(
                attachment_id.clone(),
                AttachmentEntry {
                    info: info.clone(),
                    stop_hb: stop_tx,
                },
            );
        }

        let svc_hb = self.clone();
        let hb_url = format!(
            "{}/api/v1/sessions/{}/heartbeat",
            srv.api_base_url, acquired.session.session_id
        );
        let hb_token = srv.client_token.clone();
        let hb_aid = attachment_id.clone();
        let hb_port = virtual_port;
        let hb_interval = self.heartbeat_interval;

        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(hb_interval);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                tokio::select! {
                    _ = stop_rx.changed() => break,
                    _ = ticker.tick() => {
                        match svc_hb.http.post(&hb_url).bearer_auth(&hb_token).send().await {
                            Ok(r) if r.status().is_success() => {}
                            Ok(r) if r.status().as_u16() == 404 || r.status().as_u16() == 403 => {
                                let _ = svc_hb.vhci.detach_port(hb_port);
                                let removed = svc_hb.attachments.lock().await.remove(&hb_aid);
                                if let Some(entry) = removed {
                                    let _ = svc_hb.events_tx.send(WsClientEvent::Notification {
                                        level: "warn".into(),
                                        message: format!("서버에서 '{}' 세션이 종료되었습니다", entry.info.display_name),
                                    });
                                    svc_hb.emit_changed().await;
                                }
                                break;
                            }
                            _ => {}
                        }
                    }
                }
            }
        });

        let _ = self.events_tx.send(WsClientEvent::Notification {
            level: "info".into(),
            message: format!("'{}' 장치가 이 PC에 연결되었습니다", info.display_name),
        });
        self.emit_changed().await;
        Ok(info)
    }

    pub async fn disconnect_device(&self, attachment_id: &str) -> Result<(), ClientServiceError> {
        let entry = {
            let mut a = self.attachments.lock().await;
            a.remove(attachment_id)
                .ok_or_else(|| ClientServiceError::not_found("활성 연결을 찾을 수 없습니다"))?
        };
        let _ = entry.stop_hb.send(true);
        let _ = self.vhci.detach_port(entry.info.virtual_port);

        let srv = {
            let p = self.persisted.lock().await;
            p.servers.get(&entry.info.server_id).cloned()
        };
        if let Some(s) = srv {
            let _ = self
                .http
                .delete(format!(
                    "{}/api/v1/sessions/{}",
                    s.api_base_url, entry.info.session_id
                ))
                .bearer_auth(&s.client_token)
                .send()
                .await;
        }

        let _ = self.events_tx.send(WsClientEvent::Notification {
            level: "info".into(),
            message: format!(
                "'{}' 장치가 안전하게 해제되었습니다",
                entry.info.display_name
            ),
        });
        self.emit_changed().await;
        Ok(())
    }

    pub async fn disconnect_all(&self) {
        let ids: Vec<String> = {
            let a = self.attachments.lock().await;
            a.keys().cloned().collect()
        };
        for id in ids {
            let _ = self.disconnect_device(&id).await;
        }
    }
}

impl From<io::Error> for ClientServiceError {
    fn from(e: io::Error) -> Self {
        Self::internal(e.to_string())
    }
}
