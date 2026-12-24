use std::{net::SocketAddr, path::PathBuf, sync::Arc, time::Duration};

use axum::{
    Json, Router,
    extract::{
        Path as AxumPath, State,
        ws::{Message, WebSocket, WebSocketUpgrade},
    },
    http::{HeaderMap, StatusCode},
    response::{Html, IntoResponse, Redirect, Response},
    routing::{delete, get, post},
};
use rapiusb_core::{ApiErrorBody, ApiErrorCode};
use tokio::{net::TcpListener, sync::broadcast, task::JoinHandle};
use tower_http::services::{ServeDir, ServeFile};

use crate::service::{
    ActiveAttachment, AddServerRequest, ClientBackendMode, ClientDevicesResponse, ClientService,
    ClientServiceError, ClientStatusResponse, ConnectDeviceRequest, DisconnectDeviceRequest,
    DiscoverRequest, DiscoveredServer, FavoriteToggleRequest, SavedServerPublic, WsClientEvent,
};

#[derive(Debug, Clone)]
pub struct ClientDaemonConfig {
    pub listen: SocketAddr,
    pub allow_non_loopback: bool,
    pub data_dir: PathBuf,
    pub web_dir: Option<PathBuf>,
    pub backend_mode: ClientBackendMode,
    pub client_name: String,
    pub discovery_ports: Vec<u16>,
    pub heartbeat_interval: Duration,
}

impl Default for ClientDaemonConfig {
    fn default() -> Self {
        let host = std::fs::read_to_string("/etc/hostname")
            .ok()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "Desktop-PC".into());
        Self {
            listen: "127.0.0.1:8430".parse().unwrap(),
            allow_non_loopback: false,
            data_dir: PathBuf::from("./var/client"),
            web_dir: Some(PathBuf::from("./web/dist")),
            backend_mode: ClientBackendMode::Sim,
            client_name: host,
            discovery_ports: vec![8422],
            heartbeat_interval: Duration::from_secs(5),
        }
    }
}

pub struct RunningClientDaemon {
    pub listen_addr: SocketAddr,
    pub service: Arc<ClientService>,
    http_task: JoinHandle<()>,
}

impl RunningClientDaemon {
    pub fn abort(&self) {
        self.http_task.abort();
    }
}

impl Drop for RunningClientDaemon {
    fn drop(&mut self) {
        self.abort();
    }
}

impl IntoResponse for ClientServiceError {
    fn into_response(self) -> Response {
        let status = StatusCode::from_u16(self.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
        (status, Json(self.body)).into_response()
    }
}

fn verify_csrf(headers: &HeaderMap) -> Result<(), ClientServiceError> {
    let ok = headers
        .get("x-rapiusb-client")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v == "1");
    if !ok {
        return Err(ClientServiceError {
            status: 403,
            body: ApiErrorBody {
                code: ApiErrorCode::Forbidden,
                message: "로컬 클라이언트 보호 헤더(X-Rapiusb-Client: 1)가 누락되었습니다".into(),
                block_reason: None,
            },
        });
    }
    Ok(())
}

async fn get_status(State(svc): State<Arc<ClientService>>) -> Json<ClientStatusResponse> {
    Json(svc.status_snapshot().await)
}

async fn post_discover(
    State(svc): State<Arc<ClientService>>,
    headers: HeaderMap,
    body: Option<Json<DiscoverRequest>>,
) -> Result<Json<Vec<DiscoveredServer>>, ClientServiceError> {
    verify_csrf(&headers)?;
    let req = body.map(|Json(r)| r).unwrap_or_default();
    Ok(Json(svc.discover_servers(req).await?))
}

async fn post_add_server(
    State(svc): State<Arc<ClientService>>,
    headers: HeaderMap,
    Json(req): Json<AddServerRequest>,
) -> Result<(StatusCode, Json<SavedServerPublic>), ClientServiceError> {
    verify_csrf(&headers)?;
    let saved = svc.add_server(req).await?;
    Ok((StatusCode::CREATED, Json(saved)))
}

async fn post_refresh_server(
    State(svc): State<Arc<ClientService>>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<SavedServerPublic>, ClientServiceError> {
    verify_csrf(&headers)?;
    Ok(Json(svc.refresh_server(&id).await?))
}

async fn delete_server(
    State(svc): State<Arc<ClientService>>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<serde_json::Value>, ClientServiceError> {
    verify_csrf(&headers)?;
    svc.remove_server(&id).await?;
    Ok(Json(serde_json::json!({ "ok": true })))
}

async fn get_devices(State(svc): State<Arc<ClientService>>) -> Json<ClientDevicesResponse> {
    Json(svc.list_aggregated_devices().await)
}

async fn post_favorites(
    State(svc): State<Arc<ClientService>>,
    headers: HeaderMap,
    Json(req): Json<FavoriteToggleRequest>,
) -> Result<Json<Vec<String>>, ClientServiceError> {
    verify_csrf(&headers)?;
    Ok(Json(
        svc.toggle_favorite(&req.policy_key, req.favorite).await?,
    ))
}

async fn post_connect(
    State(svc): State<Arc<ClientService>>,
    headers: HeaderMap,
    Json(req): Json<ConnectDeviceRequest>,
) -> Result<(StatusCode, Json<ActiveAttachment>), ClientServiceError> {
    verify_csrf(&headers)?;
    let att = svc.connect_device(req).await?;
    Ok((StatusCode::CREATED, Json(att)))
}

async fn post_disconnect(
    State(svc): State<Arc<ClientService>>,
    headers: HeaderMap,
    Json(req): Json<DisconnectDeviceRequest>,
) -> Result<Json<serde_json::Value>, ClientServiceError> {
    verify_csrf(&headers)?;
    svc.disconnect_device(&req.attachment_id).await?;
    Ok(Json(serde_json::json!({ "ok": true })))
}

async fn ws_client_stream(ws: WebSocketUpgrade, State(svc): State<Arc<ClientService>>) -> Response {
    ws.on_upgrade(move |socket| handle_client_ws(socket, svc))
}

async fn handle_client_ws(mut socket: WebSocket, svc: Arc<ClientService>) {
    let initial = WsClientEvent::Snapshot(svc.status_snapshot().await);
    if let Ok(json) = serde_json::to_string(&initial)
        && socket.send(Message::Text(json.into())).await.is_err()
    {
        return;
    }

    let mut rx = svc.subscribe();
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
                        if let Ok(json) = serde_json::to_string(&event)
                            && socket.send(Message::Text(json.into())).await.is_err()
                        {
                            break;
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        let resync = WsClientEvent::Snapshot(svc.status_snapshot().await);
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

pub async fn start_client_daemon(cfg: ClientDaemonConfig) -> Result<RunningClientDaemon, String> {
    if !cfg.allow_non_loopback && !cfg.listen.ip().is_loopback() {
        return Err(format!(
            "보안상 rapiusb clientd는 기본적으로 루프백(127.0.0.1)에만 바인드할 수 있습니다 (요청: {})",
            cfg.listen
        ));
    }

    let service = ClientService::new(
        &cfg.data_dir,
        cfg.client_name,
        cfg.backend_mode,
        cfg.discovery_ports,
        cfg.heartbeat_interval,
    )?;

    let listener = TcpListener::bind(cfg.listen)
        .await
        .map_err(|e| format!("failed to bind client daemon on {}: {e}", cfg.listen))?;
    let listen_addr = listener.local_addr().map_err(|e| e.to_string())?;

    let api_router = Router::new()
        .route("/", get(|| async { Redirect::temporary("/desktop") }))
        .route("/client-api/v1/status", get(get_status))
        .route("/client-api/v1/discover", post(post_discover))
        .route("/client-api/v1/servers", post(post_add_server))
        .route(
            "/client-api/v1/servers/{id}/refresh",
            post(post_refresh_server),
        )
        .route("/client-api/v1/servers/{id}", delete(delete_server))
        .route("/client-api/v1/devices", get(get_devices))
        .route("/client-api/v1/favorites", post(post_favorites))
        .route("/client-api/v1/connect", post(post_connect))
        .route("/client-api/v1/disconnect", post(post_disconnect))
        .route("/client-api/v1/stream", get(ws_client_stream))
        .with_state(service.clone());

    let router = if let Some(web_dir) = cfg.web_dir.filter(|d| d.join("index.html").is_file()) {
        let index = web_dir.join("index.html");
        api_router.fallback_service(ServeDir::new(web_dir).fallback(ServeFile::new(index)))
    } else {
        api_router.fallback(get(|| async {
            Html("<!doctype html><html><head><meta charset='utf-8'><title>RapiUSB Desktop Client</title></head><body><h1>RapiUSB Desktop Client Service Active</h1><p>Build <code>web/dist</code> to open the Desktop GUI.</p></body></html>")
        }))
    };

    let http_task = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });

    Ok(RunningClientDaemon {
        listen_addr,
        service,
        http_task,
    })
}
