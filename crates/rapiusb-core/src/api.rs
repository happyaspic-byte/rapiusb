use serde::{Deserialize, Serialize};

use crate::model::{BlockDeviceInfo, BlockReason, DeviceLifecycleState, UsbDeviceSnapshot};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DevicePolicy {
    pub policy_key: String,
    pub alias: Option<String>,
    pub allowed: bool,
    pub allowed_client_ids: Vec<String>,
    pub updated_at_ms: i64,
}

impl DevicePolicy {
    pub fn default_for(policy_key: impl Into<String>) -> Self {
        Self {
            policy_key: policy_key.into(),
            alias: None,
            allowed: true,
            allowed_client_ids: Vec::new(),
            updated_at_ms: 0,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DevicePolicyPatch {
    pub alias: Option<String>,
    pub allowed: Option<bool>,
    pub allowed_client_ids: Option<Vec<String>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionSummary {
    pub session_id: String,
    pub device_id: String,
    pub bus_id: String,
    pub client_id: String,
    pub client_name: String,
    pub state: DeviceLifecycleState,
    pub created_at_ms: i64,
    pub connected_at_ms: Option<i64>,
    pub last_heartbeat_ms: i64,
    pub bytes_tx: u64,
    pub bytes_rx: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DeviceView {
    pub instance_id: String,
    pub policy_key: String,
    pub bus_id: String,
    pub devnum: u8,
    pub vendor_id: u16,
    pub product_id: u16,
    pub vid_pid: String,
    pub speed_mbps: f64,
    pub device_class: u16,
    pub interface_classes: Vec<u16>,
    pub manufacturer: Option<String>,
    pub product: Option<String>,
    pub serial: Option<String>,
    pub driver: Option<String>,
    pub is_storage: bool,
    pub blocks: Vec<BlockDeviceInfo>,
    pub safety_block: Option<BlockReason>,
    pub alias: Option<String>,
    pub display_name: String,
    pub allowed: bool,
    pub allowed_client_ids: Vec<String>,
    pub state: DeviceLifecycleState,
    pub effective_block: Option<BlockReason>,
    pub active_session: Option<SessionSummary>,
    pub last_seen_ms: i64,
}

impl DeviceView {
    pub fn compose(
        snap: &UsbDeviceSnapshot,
        policy: &DevicePolicy,
        session: Option<SessionSummary>,
        recovery_reason: Option<String>,
        removed: bool,
        last_seen_ms: i64,
    ) -> Self {
        let alias = policy
            .alias
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let display_name = alias.clone().unwrap_or_else(|| snap.default_display_name());

        let (state, effective_block) = if removed {
            (DeviceLifecycleState::Removed, snap.safety_block.clone())
        } else if let Some(reason) = recovery_reason {
            (
                DeviceLifecycleState::Recovery,
                Some(BlockReason::RecoveryPending { reason }),
            )
        } else if let Some(active) = &session {
            (
                active.state,
                Some(BlockReason::Occupied {
                    session_id: active.session_id.clone(),
                    client_id: active.client_id.clone(),
                    client_name: active.client_name.clone(),
                }),
            )
        } else if let Some(safety) = &snap.safety_block {
            (DeviceLifecycleState::Blocked, Some(safety.clone()))
        } else if !policy.allowed {
            (
                DeviceLifecycleState::Blocked,
                Some(BlockReason::PolicyDenied {
                    reason: "관리자 정책으로 공유 비활성화".into(),
                }),
            )
        } else {
            (DeviceLifecycleState::Available, None)
        };

        Self {
            instance_id: snap.instance_id.clone(),
            policy_key: snap.policy_key.clone(),
            bus_id: snap.bus_id.clone(),
            devnum: snap.devnum,
            vendor_id: snap.vendor_id,
            product_id: snap.product_id,
            vid_pid: snap.vid_pid(),
            speed_mbps: snap.speed_mbps,
            device_class: snap.device_class,
            interface_classes: snap.interface_classes.clone(),
            manufacturer: snap.manufacturer.clone(),
            product: snap.product.clone(),
            serial: snap.serial.clone(),
            driver: snap.driver.clone(),
            is_storage: snap.is_storage,
            blocks: snap.blocks.clone(),
            safety_block: snap.safety_block.clone(),
            alias,
            display_name,
            allowed: policy.allowed,
            allowed_client_ids: policy.allowed_client_ids.clone(),
            state,
            effective_block,
            active_session: session,
            last_seen_ms,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcquireSessionRequest {
    pub device_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcquireSessionResponse {
    pub session: SessionSummary,
    pub data_port: u16,
    pub tunnel_ticket: String,
    pub tls_cert_sha256: String,
    pub tls_cert_pem: String,
    pub reservation_ttl_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClientStatus {
    Approved,
    Pending,
    Revoked,
}

impl ClientStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Approved => "approved",
            Self::Pending => "pending",
            Self::Revoked => "revoked",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "approved" => Some(Self::Approved),
            "pending" => Some(Self::Pending),
            "revoked" => Some(Self::Revoked),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClientRecord {
    pub client_id: String,
    pub client_name: String,
    pub status: ClientStatus,
    pub created_at_ms: i64,
    pub last_seen_ms: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegisterClientRequest {
    pub client_name: String,
    pub pairing_code: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegisterClientResponse {
    pub client: ClientRecord,
    pub client_token: String,
    pub server_id: String,
    pub server_name: String,
    pub tls_cert_sha256: String,
    pub tls_cert_pem: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateClientRequest {
    pub client_name: String,
    pub approved: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PatchClientRequest {
    pub status: ClientStatus,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditEvent {
    pub id: i64,
    pub ts_ms: i64,
    pub level: String,
    pub kind: String,
    pub device_id: Option<String>,
    pub bus_id: Option<String>,
    pub client_id: Option<String>,
    pub message: String,
    pub detail_json: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ServerMetrics {
    pub cpu_load_1m: f64,
    pub rss_bytes: u64,
    pub cpu_temp_celsius: Option<f64>,
    pub total_devices: usize,
    pub available_devices: usize,
    pub in_use_devices: usize,
    pub blocked_devices: usize,
    pub active_sessions: usize,
    pub tunnel_bytes_tx: u64,
    pub tunnel_bytes_rx: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HealthResponse {
    pub ok: bool,
    pub server_id: String,
    pub boot_id: String,
    pub server_name: String,
    pub version: String,
    pub data_port: u16,
    pub tls_cert_sha256: String,
    pub tls_cert_pem: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ServerInfoResponse {
    pub server_id: String,
    pub boot_id: String,
    pub server_name: String,
    pub hostname: String,
    pub kernel: String,
    pub version: String,
    pub backend_mode: String,
    pub data_port: u16,
    pub discovery_port: u16,
    pub tls_cert_sha256: String,
    pub tls_cert_pem: String,
    pub uptime_ms: u64,
    pub metrics: ServerMetrics,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PatchServerRequest {
    pub server_name: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApiErrorCode {
    Unauthorized,
    Forbidden,
    NotFound,
    Conflict,
    DeviceBlocked,
    InvalidInput,
    LookupFailed,
    InternalError,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApiErrorBody {
    pub code: ApiErrorCode,
    pub message: String,
    pub block_reason: Option<BlockReason>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum WsServerEvent {
    Snapshot {
        server: Box<ServerInfoResponse>,
        devices: Vec<DeviceView>,
        sessions: Vec<SessionSummary>,
        clients: Vec<ClientRecord>,
    },
    DeviceUpserted(Box<DeviceView>),
    DeviceRemoved {
        device_id: String,
        bus_id: String,
    },
    SessionChanged(SessionSummary),
    SessionEnded {
        session_id: String,
        device_id: String,
        reason: String,
    },
    ClientChanged(ClientRecord),
    AuditLogged(AuditEvent),
    MetricsUpdated(ServerMetrics),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscoveryBeacon {
    pub service: String,
    pub version: String,
    pub server_id: String,
    pub server_name: String,
    pub api_port: u16,
    pub data_port: u16,
    pub tls_cert_sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DriverStatus {
    pub ready: bool,
    pub backend: String,
    pub detail: String,
}
