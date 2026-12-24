use std::{
    net::SocketAddr,
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

use axum::{
    Json, Router,
    extract::{
        Path as AxumPath, Query, State,
        ws::{Message, WebSocket, WebSocketUpgrade},
    },
    http::{HeaderMap, StatusCode, header},
    response::{Html, IntoResponse, Response},
    routing::{get, patch, post},
};
use rapiusb_core::{
    AcquireSessionRequest, ApiErrorBody, ApiErrorCode, BlockReason, ClientRecord, ClientStatus,
    CreateClientRequest, DevicePolicyPatch, HealthResponse, PatchClientRequest, PatchServerRequest,
    RegisterClientRequest, RegisterClientResponse, ServerInfoResponse, WsServerEvent,
};
use rapiusb_linux::{
    BackendMode, KernelUsbIpHostBackend, SimulatedUsbIpHostBackend, SysfsProbeConfig,
    UsbIpHostBackend, probe_entries, spawn_hotplug_watcher,
};
use serde::{Deserialize, Serialize};
use tokio::{net::TcpListener, sync::broadcast, task::JoinHandle};
use tower_http::{
    cors::{Any, CorsLayer},
    services::{ServeDir, ServeFile},
};

use crate::{
    discovery::spawn_discovery_responder,
    metrics::{read_hostname, read_kernel_release, sample_host_metrics},
    session::{SessionError, SessionManager, SessionTimeouts},
    store::{BootstrapSecrets, SqliteStore, random_hex},
    tunnel::{ServerTlsIdentity, load_or_generate_tls, spawn_tls_tunnel_server},
};

#[derive(Debug, Clone)]
pub struct ServerConfig {
    pub api_listen: SocketAddr,
    pub data_listen: SocketAddr,
    pub discovery_listen: SocketAddr,
    pub data_dir: PathBuf,
    pub web_dir: Option<PathBuf>,
    pub probe_cfg: SysfsProbeConfig,
    pub backend_mode: BackendMode,
    pub admin_token_override: Option<String>,
    pub pairing_code_override: Option<String>,
    pub default_server_name: String,
    pub hotplug_poll_interval: Duration,
    pub timeouts: SessionTimeouts,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            api_listen: "127.0.0.1:8420".parse().unwrap(),
            data_listen: "127.0.0.1:8421".parse().unwrap(),
            discovery_listen: "127.0.0.1:8422".parse().unwrap(),
            data_dir: PathBuf::from("./var/server"),
            web_dir: Some(PathBuf::from("./web/dist")),
            probe_cfg: SysfsProbeConfig::default(),
            backend_mode: BackendMode::Sim,
            admin_token_override: std::env::var("RAPIUSB_ADMIN_TOKEN").ok(),
            pairing_code_override: std::env::var("RAPIUSB_PAIRING_CODE").ok(),
            default_server_name: "RapiUSB Pi Server".into(),
            hotplug_poll_interval: Duration::from_millis(500),
            timeouts: SessionTimeouts::default(),
        }
    }
}

pub struct RunningServer {
    pub api_addr: SocketAddr,
    pub data_addr: SocketAddr,
    pub discovery_addr: SocketAddr,
    pub boot_id: String,
    pub server_id: String,
    pub tls_cert_sha256: String,
    pub tls_cert_pem: String,
    pub secrets: BootstrapSecrets,
    pub store: Arc<SqliteStore>,
    pub sessions: Arc<SessionManager>,
    tasks: Vec<JoinHandle<()>>,
}

impl RunningServer {
    pub fn abort_all(&self) {
        for t in &self.tasks {
            t.abort();
        }
    }
}

impl Drop for RunningServer {
    fn drop(&mut self) {
        self.abort_all();
    }
}

#[derive(Clone)]
struct AppState {
    boot_id: String,
    hostname: String,
    kernel: String,
    started_at: Instant,
    data_port: u16,
    discovery_port: u16,
    tls: ServerTlsIdentity,
    store: Arc<SqliteStore>,
    sessions: Arc<SessionManager>,
}

impl AppState {
    async fn build_server_info(&self) -> ServerInfoResponse {
        let devices = self.sessions.list_devices().await;
        let active_sessions = self.sessions.list_sessions().await;
        let (closed_tx, closed_rx) = self.sessions.cumulative_tunnel_bytes();
        let live_tx: u64 = active_sessions.iter().map(|s| s.bytes_tx).sum();
        let live_rx: u64 = active_sessions.iter().map(|s| s.bytes_rx).sum();
        let metrics = sample_host_metrics(
            &devices,
            active_sessions.len(),
            closed_tx.saturating_add(live_tx),
            closed_rx.saturating_add(live_rx),
        );
        ServerInfoResponse {
            server_id: self.store.server_id().to_owned(),
            boot_id: self.boot_id.clone(),
            server_name: self
                .store
                .server_name()
                .unwrap_or_else(|_| "RapiUSB Server".into()),
            hostname: self.hostname.clone(),
            kernel: self.kernel.clone(),
            version: env!("CARGO_PKG_VERSION").into(),
            backend_mode: self.sessions.host_backend_mode().into(),
            data_port: self.data_port,
            discovery_port: self.discovery_port,
            tls_cert_sha256: self.tls.cert_sha256.clone(),
            tls_cert_pem: self.tls.cert_pem.clone(),
            uptime_ms: self.started_at.elapsed().as_millis() as u64,
            metrics,
        }
    }
}

enum AuthRole {
    Admin,
    Client(ClientRecord),
}

impl AuthRole {
    fn is_admin(&self) -> bool {
        matches!(self, Self::Admin)
    }
}

struct HttpApiError {
    status: StatusCode,
    body: ApiErrorBody,
}

impl HttpApiError {
    fn new(
        status: StatusCode,
        code: ApiErrorCode,
        message: impl Into<String>,
        block_reason: Option<BlockReason>,
    ) -> Self {
        Self {
            status,
            body: ApiErrorBody {
                code,
                message: message.into(),
                block_reason,
            },
        }
    }

    fn unauthorized(msg: impl Into<String>) -> Self {
        Self::new(
            StatusCode::UNAUTHORIZED,
            ApiErrorCode::Unauthorized,
            msg,
            None,
        )
    }

    fn forbidden(msg: impl Into<String>, reason: Option<BlockReason>) -> Self {
        Self::new(StatusCode::FORBIDDEN, ApiErrorCode::Forbidden, msg, reason)
    }

    fn not_found(msg: impl Into<String>) -> Self {
        Self::new(StatusCode::NOT_FOUND, ApiErrorCode::NotFound, msg, None)
    }

    fn bad_request(msg: impl Into<String>) -> Self {
        Self::new(
            StatusCode::BAD_REQUEST,
            ApiErrorCode::InvalidInput,
            msg,
            None,
        )
    }

    fn internal(msg: impl Into<String>) -> Self {
        Self::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            ApiErrorCode::InternalError,
            msg,
            None,
        )
    }
}

impl From<SessionError> for HttpApiError {
    fn from(err: SessionError) -> Self {
        match err {
            SessionError::Forbidden(msg, r) => Self::forbidden(msg, r),
            SessionError::NotFound(msg) => Self::not_found(msg),
            SessionError::Conflict(msg, r) => {
                Self::new(StatusCode::CONFLICT, ApiErrorCode::Conflict, msg, Some(r))
            }
            SessionError::DeviceBlocked(msg, r) => Self::new(
                StatusCode::LOCKED,
                ApiErrorCode::DeviceBlocked,
                msg,
                Some(r),
            ),
            SessionError::Internal(msg) => Self::internal(msg),
        }
    }
}

impl IntoResponse for HttpApiError {
    fn into_response(self) -> Response {
        (self.status, Json(self.body)).into_response()
    }
}

fn extract_bearer(headers: &HeaderMap) -> Option<&str> {
    let raw = headers.get(header::AUTHORIZATION)?.to_str().ok()?.trim();
    if raw.len() > 7 && raw[..7].eq_ignore_ascii_case("bearer ") {
        Some(raw[7..].trim())
    } else {
        None
    }
}

fn authenticate(
    state: &AppState,
    headers: &HeaderMap,
    query_token: Option<&str>,
    allow_query: bool,
) -> Result<AuthRole, HttpApiError> {
    let token = extract_bearer(headers)
        .or(if allow_query { query_token } else { None })
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| HttpApiError::unauthorized("인증 토큰(Bearer)이 필요합니다"))?;

    if state
        .store
        .verify_admin_token(token)
        .map_err(HttpApiError::internal)?
    {
        return Ok(AuthRole::Admin);
    }

    match state
        .store
        .authenticate_client_token(token)
        .map_err(HttpApiError::internal)?
    {
        Some(rec) if rec.status == ClientStatus::Approved => Ok(AuthRole::Client(rec)),
        Some(rec) if rec.status == ClientStatus::Pending => Err(HttpApiError::forbidden(
            "관리자 승인 대기 중인 클라이언트입니다",
            None,
        )),
        Some(_) => Err(HttpApiError::forbidden(
            "접근 권한이 차단된 클라이언트입니다",
            None,
        )),
        None => {
            state.sessions.emit_audit(
                "warn",
                "auth_failed",
                None,
                None,
                None,
                "유효하지 않은 인증 토큰 접근이 거부되었습니다",
                None,
            );
            Err(HttpApiError::unauthorized("유효하지 않은 인증 토큰입니다"))
        }
    }
}

fn require_admin(state: &AppState, headers: &HeaderMap) -> Result<(), HttpApiError> {
    let role = authenticate(state, headers, None, false)?;
    if !role.is_admin() {
        return Err(HttpApiError::forbidden("관리자 권한이 필요합니다", None));
    }
    Ok(())
}

async fn get_health(State(state): State<AppState>) -> Json<HealthResponse> {
    Json(HealthResponse {
        ok: true,
        server_id: state.store.server_id().to_owned(),
        boot_id: state.boot_id.clone(),
        server_name: state
            .store
            .server_name()
            .unwrap_or_else(|_| "RapiUSB Server".into()),
        version: env!("CARGO_PKG_VERSION").into(),
        data_port: state.data_port,
        tls_cert_sha256: state.tls.cert_sha256.clone(),
        tls_cert_pem: state.tls.cert_pem.clone(),
    })
}

async fn get_server(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<ServerInfoResponse>, HttpApiError> {
    let _ = authenticate(&state, &headers, None, false)?;
    Ok(Json(state.build_server_info().await))
}

async fn patch_server(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<PatchServerRequest>,
) -> Result<Json<ServerInfoResponse>, HttpApiError> {
    require_admin(&state, &headers)?;
    state
        .store
        .set_server_name(&req.server_name)
        .map_err(HttpApiError::bad_request)?;
    state.sessions.emit_audit(
        "info",
        "server_settings_updated",
        None,
        None,
        None,
        &format!(
            "서버 표시 이름이 '{}'로 변경되었습니다",
            req.server_name.trim()
        ),
        None,
    );
    Ok(Json(state.build_server_info().await))
}

async fn get_devices(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Vec<rapiusb_core::DeviceView>>, HttpApiError> {
    let _ = authenticate(&state, &headers, None, false)?;
    Ok(Json(state.sessions.list_devices().await))
}

async fn get_device_by_id(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<rapiusb_core::DeviceView>, HttpApiError> {
    let _ = authenticate(&state, &headers, None, false)?;
    let dev = state
        .sessions
        .get_device(&id)
        .await
        .ok_or_else(|| HttpApiError::not_found("USB 장치를 찾을 수 없습니다"))?;
    Ok(Json(dev))
}

async fn patch_device_policy(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
    Json(patch): Json<DevicePolicyPatch>,
) -> Result<Json<rapiusb_core::DeviceView>, HttpApiError> {
    require_admin(&state, &headers)?;
    let existing = state
        .sessions
        .get_device(&id)
        .await
        .ok_or_else(|| HttpApiError::not_found("정책을 변경할 USB 장치를 찾을 수 없습니다"))?;
    state
        .store
        .upsert_policy(&existing.policy_key, &patch)
        .map_err(HttpApiError::internal)?;
    state.sessions.emit_audit(
        "info",
        "device_policy_updated",
        Some(&existing.instance_id),
        Some(&existing.bus_id),
        None,
        &format!("장치({}) 공유 정책이 변경되었습니다", existing.bus_id),
        None,
    );
    let updated = state
        .sessions
        .notify_policy_updated(&id)
        .await
        .ok_or_else(|| HttpApiError::not_found("USB 장치가 제거되었습니다"))?;
    Ok(Json(updated))
}

async fn get_sessions(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Vec<rapiusb_core::SessionSummary>>, HttpApiError> {
    let _ = authenticate(&state, &headers, None, false)?;
    Ok(Json(state.sessions.list_sessions().await))
}

async fn get_session_by_id(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<rapiusb_core::SessionSummary>, HttpApiError> {
    let _ = authenticate(&state, &headers, None, false)?;
    let sess = state
        .sessions
        .get_session(&id)
        .await
        .ok_or_else(|| HttpApiError::not_found("세션을 찾을 수 없습니다"))?;
    Ok(Json(sess))
}

async fn create_session(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<AcquireSessionRequest>,
) -> Result<(StatusCode, Json<rapiusb_core::AcquireSessionResponse>), HttpApiError> {
    let role = authenticate(&state, &headers, None, false)?;
    let client = match role {
        AuthRole::Client(c) => c,
        AuthRole::Admin => {
            return Err(HttpApiError::bad_request(
                "실제 USB 연결은 등록된 데스크톱 클라이언트 토큰으로 요청해야 합니다",
            ));
        }
    };
    let resp = state
        .sessions
        .acquire_session(
            &client,
            &req.device_id,
            state.data_port,
            &state.tls.cert_sha256,
            &state.tls.cert_pem,
        )
        .await?;
    Ok((StatusCode::CREATED, Json(resp)))
}

async fn heartbeat_session(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<rapiusb_core::SessionSummary>, HttpApiError> {
    let role = authenticate(&state, &headers, None, false)?;
    let AuthRole::Client(client) = role else {
        return Err(HttpApiError::forbidden(
            "클라이언트 전용 엔드포인트입니다",
            None,
        ));
    };
    let summary = state.sessions.heartbeat(&id, &client.client_id).await?;
    Ok(Json(summary))
}

async fn delete_session(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<serde_json::Value>, HttpApiError> {
    let role = authenticate(&state, &headers, None, false)?;
    let (caller_cid, is_admin, reason) = match &role {
        AuthRole::Admin => (None, true, "admin_force_release"),
        AuthRole::Client(c) => (Some(c.client_id.as_str()), false, "client_safe_disconnect"),
    };
    state
        .sessions
        .release_session(&id, caller_cid, is_admin, reason)
        .await?;
    Ok(Json(serde_json::json!({ "ok": true })))
}

async fn register_client(
    State(state): State<AppState>,
    Json(req): Json<RegisterClientRequest>,
) -> Result<(StatusCode, Json<RegisterClientResponse>), HttpApiError> {
    let trimmed_name = req.client_name.trim();
    if trimmed_name.is_empty() {
        return Err(HttpApiError::bad_request(
            "클라이언트 PC 이름을 입력해야 합니다",
        ));
    }

    let status = match req
        .pairing_code
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(code) => {
            if !state
                .store
                .verify_pairing_code(code)
                .map_err(HttpApiError::internal)?
            {
                state.sessions.emit_audit(
                    "warn",
                    "pairing_failed",
                    None,
                    None,
                    None,
                    &format!("'{}' 클라이언트 페어링 코드 불일치 거부", trimmed_name),
                    None,
                );
                return Err(HttpApiError::forbidden(
                    "페어링 코드가 올바르지 않습니다",
                    None,
                ));
            }
            ClientStatus::Approved
        }
        None => ClientStatus::Pending,
    };

    let (client, client_token) = state
        .store
        .register_client(trimmed_name, status)
        .map_err(HttpApiError::bad_request)?;
    let _ = state
        .sessions
        .events_sender()
        .send(WsServerEvent::ClientChanged(client.clone()));
    state.sessions.emit_audit(
        "info",
        "client_registered",
        None,
        None,
        Some(&client.client_id),
        &format!(
            "클라이언트 '{}' 등록됨 (상태: {})",
            client.client_name,
            client.status.as_str()
        ),
        None,
    );

    Ok((
        StatusCode::CREATED,
        Json(RegisterClientResponse {
            client,
            client_token,
            server_id: state.store.server_id().to_owned(),
            server_name: state
                .store
                .server_name()
                .unwrap_or_else(|_| "RapiUSB Server".into()),
            tls_cert_sha256: state.tls.cert_sha256.clone(),
            tls_cert_pem: state.tls.cert_pem.clone(),
        }),
    ))
}

#[derive(Debug, Serialize)]
struct AdminCreatedClientResponse {
    client: ClientRecord,
    client_token: String,
}

async fn list_clients(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Vec<ClientRecord>>, HttpApiError> {
    require_admin(&state, &headers)?;
    let list = state.store.list_clients().map_err(HttpApiError::internal)?;
    Ok(Json(list))
}

async fn admin_create_client(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<CreateClientRequest>,
) -> Result<(StatusCode, Json<AdminCreatedClientResponse>), HttpApiError> {
    require_admin(&state, &headers)?;
    let status = if req.approved.unwrap_or(true) {
        ClientStatus::Approved
    } else {
        ClientStatus::Pending
    };
    let (client, client_token) = state
        .store
        .register_client(&req.client_name, status)
        .map_err(HttpApiError::bad_request)?;
    let _ = state
        .sessions
        .events_sender()
        .send(WsServerEvent::ClientChanged(client.clone()));
    state.sessions.emit_audit(
        "info",
        "client_created_by_admin",
        None,
        None,
        Some(&client.client_id),
        &format!(
            "관리자가 클라이언트 '{}'를 등록했습니다",
            client.client_name
        ),
        None,
    );
    Ok((
        StatusCode::CREATED,
        Json(AdminCreatedClientResponse {
            client,
            client_token,
        }),
    ))
}

async fn patch_client(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
    Json(req): Json<PatchClientRequest>,
) -> Result<Json<ClientRecord>, HttpApiError> {
    require_admin(&state, &headers)?;
    let updated = state
        .store
        .update_client_status(&id, req.status)
        .map_err(HttpApiError::internal)?
        .ok_or_else(|| HttpApiError::not_found("클라이언트를 찾을 수 없습니다"))?;

    if req.status != ClientStatus::Approved {
        state.sessions.revoke_client_sessions(&id).await;
    }

    let _ = state
        .sessions
        .events_sender()
        .send(WsServerEvent::ClientChanged(updated.clone()));
    state.sessions.emit_audit(
        "info",
        "client_status_changed",
        None,
        None,
        Some(&updated.client_id),
        &format!(
            "클라이언트 '{}' 상태가 '{}'로 변경되었습니다",
            updated.client_name,
            updated.status.as_str()
        ),
        None,
    );
    Ok(Json(updated))
}

async fn delete_client(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<serde_json::Value>, HttpApiError> {
    require_admin(&state, &headers)?;
    state.sessions.revoke_client_sessions(&id).await;
    let existed = state
        .store
        .delete_client(&id)
        .map_err(HttpApiError::internal)?;
    if !existed {
        return Err(HttpApiError::not_found("클라이언트를 찾을 수 없습니다"));
    }
    state.sessions.emit_audit(
        "info",
        "client_deleted",
        None,
        None,
        Some(&id),
        &format!("클라이언트({id}) 승인이 삭제되었습니다"),
        None,
    );
    Ok(Json(serde_json::json!({ "ok": true })))
}

#[derive(Debug, Default, Deserialize)]
struct EventsQuery {
    limit: Option<usize>,
    kind: Option<String>,
    query: Option<String>,
    format: Option<String>,
    token: Option<String>,
}

fn csv_escape(field: &str) -> String {
    let safe = if field.starts_with(['=', '+', '-', '@']) {
        format!("'{field}")
    } else {
        field.to_owned()
    };
    if safe.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", safe.replace('"', "\"\""))
    } else {
        safe
    }
}

async fn get_events(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<EventsQuery>,
) -> Result<Response, HttpApiError> {
    let is_csv = q.format.as_deref() == Some("csv");
    let role = authenticate(&state, &headers, q.token.as_deref(), is_csv)?;
    if !role.is_admin() {
        return Err(HttpApiError::forbidden(
            "감사 로그는 관리자만 조회할 수 있습니다",
            None,
        ));
    }

    let events = state
        .store
        .query_audits(
            q.limit.unwrap_or(200),
            q.kind.as_deref(),
            q.query.as_deref(),
        )
        .map_err(HttpApiError::internal)?;

    if is_csv {
        let mut csv = String::from("id,ts_ms,level,kind,bus_id,device_id,client_id,message\n");
        for ev in &events {
            csv.push_str(&format!(
                "{},{},{},{},{},{},{},{}\n",
                ev.id,
                ev.ts_ms,
                csv_escape(&ev.level),
                csv_escape(&ev.kind),
                csv_escape(ev.bus_id.as_deref().unwrap_or("")),
                csv_escape(ev.device_id.as_deref().unwrap_or("")),
                csv_escape(ev.client_id.as_deref().unwrap_or("")),
                csv_escape(&ev.message),
            ));
        }
        Ok((
            StatusCode::OK,
            [
                (header::CONTENT_TYPE, "text/csv; charset=utf-8"),
                (
                    header::CONTENT_DISPOSITION,
                    "attachment; filename=\"rapiusb-events.csv\"",
                ),
            ],
            csv,
        )
            .into_response())
    } else {
        Ok(Json(events).into_response())
    }
}

#[derive(Debug, Default, Deserialize)]
struct StreamQuery {
    token: Option<String>,
}

async fn ws_stream(
    ws: WebSocketUpgrade,
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<StreamQuery>,
) -> Result<Response, HttpApiError> {
    let role = authenticate(&state, &headers, q.token.as_deref(), true)?;
    let is_admin = role.is_admin();
    Ok(ws.on_upgrade(move |socket| handle_ws_client(socket, state, is_admin)))
}

async fn handle_ws_client(mut socket: WebSocket, state: AppState, is_admin: bool) {
    let initial = WsServerEvent::Snapshot {
        server: Box::new(state.build_server_info().await),
        devices: state.sessions.list_devices().await,
        sessions: state.sessions.list_sessions().await,
        clients: if is_admin {
            state.store.list_clients().unwrap_or_default()
        } else {
            Vec::new()
        },
    };
    if let Ok(json) = serde_json::to_string(&initial)
        && socket.send(Message::Text(json.into())).await.is_err()
    {
        return;
    }

    let mut rx = state.sessions.subscribe();
    loop {
        tokio::select! {
            incoming = socket.recv() => {
                match incoming {
                    Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                    _ => {}
                }
            }
            ev = rx.recv() => {
                match ev {
                    Ok(event) => {
                        if !is_admin && matches!(event, WsServerEvent::ClientChanged(_) | WsServerEvent::AuditLogged(_)) {
                            continue;
                        }
                        if let Ok(json) = serde_json::to_string(&event)
                            && socket.send(Message::Text(json.into())).await.is_err()
                        {
                            break;
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        let resync = WsServerEvent::Snapshot {
                            server: Box::new(state.build_server_info().await),
                            devices: state.sessions.list_devices().await,
                            sessions: state.sessions.list_sessions().await,
                            clients: if is_admin {
                                state.store.list_clients().unwrap_or_default()
                            } else {
                                Vec::new()
                            },
                        };
                        if let Ok(json) = serde_json::to_string(&resync)
                            && socket.send(Message::Text(json.into())).await.is_err()
                        {
                            break;
                        }
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
        }
    }
}

pub async fn start_server(cfg: ServerConfig) -> Result<RunningServer, String> {
    let hostname = read_hostname();
    let kernel = read_kernel_release();
    let boot_id = format!("boot_{}", random_hex(8));

    let (store, secrets) = SqliteStore::open(
        &cfg.data_dir,
        cfg.admin_token_override.as_deref(),
        cfg.pairing_code_override.as_deref(),
        &cfg.default_server_name,
    )?;
    let store = Arc::new(store);
    let tls = load_or_generate_tls(&cfg.data_dir, &hostname)?;

    let host_backend: Arc<dyn UsbIpHostBackend> = match cfg.backend_mode {
        BackendMode::Sim => Arc::new(SimulatedUsbIpHostBackend::new()),
        BackendMode::Kernel => Arc::new(KernelUsbIpHostBackend::default()),
    };

    let (events_tx, _) = broadcast::channel(256);
    let sessions = SessionManager::new(
        store.clone(),
        cfg.probe_cfg.clone(),
        host_backend.clone(),
        events_tx.clone(),
        cfg.timeouts,
    );

    if let Ok(initial_entries) = probe_entries(&cfg.probe_cfg, None) {
        sessions.sync_probe_entries(initial_entries).await;
    }

    let (data_addr, tunnel_task) =
        spawn_tls_tunnel_server(cfg.data_listen, tls.clone(), sessions.clone(), host_backend)
            .await
            .map_err(|e| {
                format!(
                    "failed to bind TLS tunnel server on {}: {e}",
                    cfg.data_listen
                )
            })?;

    let api_listener = TcpListener::bind(cfg.api_listen)
        .await
        .map_err(|e| format!("failed to bind HTTP API server on {}: {e}", cfg.api_listen))?;
    let api_addr = api_listener.local_addr().map_err(|e| e.to_string())?;

    let (discovery_addr, discovery_task) = spawn_discovery_responder(
        cfg.discovery_listen,
        store.clone(),
        api_addr.port(),
        data_addr.port(),
        tls.cert_sha256.clone(),
    )
    .await
    .map_err(|e| {
        format!(
            "failed to bind UDP discovery on {}: {e}",
            cfg.discovery_listen
        )
    })?;

    let reaper_task = sessions.spawn_reaper_loop();

    let (mut hotplug_rx, hotplug_watcher_task) =
        spawn_hotplug_watcher(cfg.probe_cfg, cfg.hotplug_poll_interval);
    let sess_for_hotplug = sessions.clone();
    let hotplug_consumer_task = tokio::spawn(async move {
        while let Some(entries) = hotplug_rx.recv().await {
            sess_for_hotplug.sync_probe_entries(entries).await;
        }
    });

    let app_state = AppState {
        boot_id: boot_id.clone(),
        hostname,
        kernel,
        started_at: Instant::now(),
        data_port: data_addr.port(),
        discovery_port: discovery_addr.port(),
        tls: tls.clone(),
        store: store.clone(),
        sessions: sessions.clone(),
    };

    let state_for_metrics = app_state.clone();
    let metrics_task = tokio::spawn(async move {
        let mut ticker = tokio::time::interval(Duration::from_secs(2));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            ticker.tick().await;
            let info = state_for_metrics.build_server_info().await;
            let _ = state_for_metrics
                .sessions
                .events_sender()
                .send(WsServerEvent::MetricsUpdated(info.metrics));
        }
    });

    let cors = CorsLayer::new()
        .allow_origin(Any)
        .allow_methods(Any)
        .allow_headers(Any);

    let api_router = Router::new()
        .route("/api/v1/health", get(get_health))
        .route("/api/v1/server", get(get_server).patch(patch_server))
        .route("/api/v1/devices", get(get_devices))
        .route("/api/v1/devices/{id}", get(get_device_by_id))
        .route("/api/v1/devices/{id}/policy", patch(patch_device_policy))
        .route("/api/v1/sessions", get(get_sessions).post(create_session))
        .route(
            "/api/v1/sessions/{id}",
            get(get_session_by_id).delete(delete_session),
        )
        .route("/api/v1/sessions/{id}/heartbeat", post(heartbeat_session))
        .route(
            "/api/v1/clients",
            get(list_clients).post(admin_create_client),
        )
        .route("/api/v1/clients/register", post(register_client))
        .route(
            "/api/v1/clients/{id}",
            patch(patch_client).delete(delete_client),
        )
        .route("/api/v1/events", get(get_events))
        .route("/api/v1/stream", get(ws_stream))
        .with_state(app_state);

    let router = if let Some(web_dir) = cfg.web_dir.filter(|d| d.join("index.html").is_file()) {
        let index = web_dir.join("index.html");
        api_router
            .fallback_service(ServeDir::new(web_dir).fallback(ServeFile::new(index)))
            .layer(cors)
    } else {
        api_router
            .fallback(get(|| async {
                Html("<!doctype html><html><head><meta charset='utf-8'><title>RapiUSB Server</title></head><body><h1>RapiUSB Management API Active</h1><p>Build <code>web/dist</code> to serve the Web Dashboard.</p></body></html>")
            }))
            .layer(cors)
    };

    let http_task = tokio::spawn(async move {
        let _ = axum::serve(api_listener, router).await;
    });

    sessions.emit_audit(
        "info",
        "server_started",
        None,
        None,
        None,
        &format!(
            "RapiUSB 서버 기동 완료 (API: {api_addr}, TLS Data: {data_addr}, Discovery: {discovery_addr})"
        ),
        None,
    );

    Ok(RunningServer {
        api_addr,
        data_addr,
        discovery_addr,
        boot_id,
        server_id: store.server_id().to_owned(),
        tls_cert_sha256: tls.cert_sha256,
        tls_cert_pem: tls.cert_pem,
        secrets,
        store,
        sessions,
        tasks: vec![
            tunnel_task,
            discovery_task,
            reaper_task,
            hotplug_watcher_task,
            hotplug_consumer_task,
            metrics_task,
            http_task,
        ],
    })
}
