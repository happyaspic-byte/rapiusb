use std::{
    collections::BTreeMap,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use rapiusb_core::{
    AcquireSessionResponse, BlockReason, ClientRecord, ClientStatus, DeviceLifecycleState,
    DevicePolicy, DeviceView, ProbeEntry, SessionSummary, UsbDeviceSnapshot, WsServerEvent,
};
use rapiusb_linux::{ProbeError, SysfsProbeConfig, UsbIpHostBackend, probe_entries};
use tokio::sync::{Mutex, broadcast, watch};

use crate::store::{SqliteStore, constant_time_eq, now_ms, random_hex, sha256_hex};

#[derive(Debug, Clone)]
pub struct SessionTimeouts {
    pub reservation_ttl: Duration,
    pub heartbeat_timeout: Duration,
    pub reaper_interval: Duration,
}

impl Default for SessionTimeouts {
    fn default() -> Self {
        Self {
            reservation_ttl: Duration::from_secs(10),
            heartbeat_timeout: Duration::from_secs(15),
            reaper_interval: Duration::from_secs(1),
        }
    }
}

#[derive(Debug)]
pub enum SessionError {
    Forbidden(String, Option<BlockReason>),
    NotFound(String),
    Conflict(String, BlockReason),
    DeviceBlocked(String, BlockReason),
    Internal(String),
}

#[derive(Clone)]
pub struct TunnelGrant {
    pub session_id: String,
    pub snapshot: UsbDeviceSnapshot,
    pub cancel_rx: watch::Receiver<bool>,
    pub tx_counter: Arc<AtomicU64>,
    pub rx_counter: Arc<AtomicU64>,
}

struct TrackedDevice {
    snapshot: UsbDeviceSnapshot,
    removed: bool,
    recovery_reason: Option<String>,
    last_seen_ms: i64,
}

struct LiveSession {
    summary: SessionSummary,
    ticket_sha256: Option<String>,
    ticket_expires_ms: i64,
    cancel_tx: watch::Sender<bool>,
    tx_counter: Arc<AtomicU64>,
    rx_counter: Arc<AtomicU64>,
}

struct ManagerInner {
    devices: BTreeMap<String, TrackedDevice>,
    bus_to_instance: BTreeMap<String, String>,
    sessions: BTreeMap<String, LiveSession>,
}

pub struct SessionManager {
    inner: Mutex<ManagerInner>,
    store: Arc<SqliteStore>,
    probe_cfg: SysfsProbeConfig,
    host_backend: Arc<dyn UsbIpHostBackend>,
    events_tx: broadcast::Sender<WsServerEvent>,
    timeouts: SessionTimeouts,
    total_tx: AtomicU64,
    total_rx: AtomicU64,
}

fn synthetic_unreadable_snapshot(bus_id: &str, detail: &str) -> UsbDeviceSnapshot {
    UsbDeviceSnapshot {
        instance_id: format!("dev_unreadable_{bus_id}"),
        policy_key: format!("0000:0000:unreadable:{bus_id}"),
        bus_id: bus_id.to_owned(),
        devnum: 0,
        vendor_id: 0,
        product_id: 0,
        speed_mbps: 0.0,
        device_class: 0,
        interface_classes: Vec::new(),
        manufacturer: None,
        product: Some(format!("판정 불명 USB ({bus_id})")),
        serial: None,
        driver: None,
        is_storage: false,
        blocks: Vec::new(),
        safety_block: Some(BlockReason::Unknown {
            detail: detail.to_owned(),
        }),
    }
}

impl SessionManager {
    pub fn new(
        store: Arc<SqliteStore>,
        probe_cfg: SysfsProbeConfig,
        host_backend: Arc<dyn UsbIpHostBackend>,
        events_tx: broadcast::Sender<WsServerEvent>,
        timeouts: SessionTimeouts,
    ) -> Arc<Self> {
        Arc::new(Self {
            inner: Mutex::new(ManagerInner {
                devices: BTreeMap::new(),
                bus_to_instance: BTreeMap::new(),
                sessions: BTreeMap::new(),
            }),
            store,
            probe_cfg,
            host_backend,
            events_tx,
            timeouts,
            total_tx: AtomicU64::new(0),
            total_rx: AtomicU64::new(0),
        })
    }

    pub fn events_sender(&self) -> broadcast::Sender<WsServerEvent> {
        self.events_tx.clone()
    }

    pub fn subscribe(&self) -> broadcast::Receiver<WsServerEvent> {
        self.events_tx.subscribe()
    }

    pub fn host_backend_mode(&self) -> &'static str {
        self.host_backend.mode_name()
    }

    pub fn cumulative_tunnel_bytes(&self) -> (u64, u64) {
        (
            self.total_tx.load(Ordering::Relaxed),
            self.total_rx.load(Ordering::Relaxed),
        )
    }

    pub fn add_tunnel_bytes(&self, tx_delta: u64, rx_delta: u64) {
        self.total_tx.fetch_add(tx_delta, Ordering::Relaxed);
        self.total_rx.fetch_add(rx_delta, Ordering::Relaxed);
    }

    #[allow(clippy::too_many_arguments)]
    pub fn emit_audit(
        &self,
        level: &str,
        kind: &str,
        device_id: Option<&str>,
        bus_id: Option<&str>,
        client_id: Option<&str>,
        message: &str,
        detail_json: Option<&str>,
    ) {
        if let Ok(ev) = self.store.append_audit(
            level,
            kind,
            device_id,
            bus_id,
            client_id,
            message,
            detail_json,
        ) {
            let _ = self.events_tx.send(WsServerEvent::AuditLogged(ev));
        }
    }

    fn build_view(
        tracked: &TrackedDevice,
        policies: &BTreeMap<String, DevicePolicy>,
        sessions: &BTreeMap<String, LiveSession>,
    ) -> DeviceView {
        let policy = policies
            .get(&tracked.snapshot.policy_key)
            .cloned()
            .unwrap_or_else(|| DevicePolicy::default_for(&tracked.snapshot.policy_key));
        let active_session = sessions
            .values()
            .find(|s| s.summary.device_id == tracked.snapshot.instance_id)
            .map(|s| {
                let mut sum = s.summary.clone();
                sum.bytes_tx = s.tx_counter.load(Ordering::Relaxed);
                sum.bytes_rx = s.rx_counter.load(Ordering::Relaxed);
                sum
            });
        DeviceView::compose(
            &tracked.snapshot,
            &policy,
            active_session,
            tracked.recovery_reason.clone(),
            tracked.removed,
            tracked.last_seen_ms,
        )
    }

    pub async fn sync_probe_entries(&self, entries: Vec<ProbeEntry>) {
        let now = now_ms();
        let policies = self.store.list_policies().unwrap_or_default();
        let mut incoming: BTreeMap<String, UsbDeviceSnapshot> = BTreeMap::new();
        for entry in entries {
            let snap = match entry {
                ProbeEntry::Device(d) => *d,
                ProbeEntry::Unreadable { bus_id, detail } => {
                    synthetic_unreadable_snapshot(&bus_id, &detail)
                }
            };
            incoming.insert(snap.instance_id.clone(), snap);
        }

        let mut guard = self.inner.lock().await;
        let existing_ids: Vec<String> = guard
            .devices
            .iter()
            .filter(|(_, t)| !t.removed)
            .map(|(id, _)| id.clone())
            .collect();

        for old_id in existing_ids {
            if !incoming.contains_key(&old_id) {
                let bus_id = guard.devices[&old_id].snapshot.bus_id.clone();
                if let Some(tracked) = guard.devices.get_mut(&old_id) {
                    tracked.removed = true;
                    tracked.recovery_reason = None;
                }
                if guard.bus_to_instance.get(&bus_id) == Some(&old_id) {
                    guard.bus_to_instance.remove(&bus_id);
                }

                let active_sid = guard
                    .sessions
                    .iter()
                    .find(|(_, s)| s.summary.device_id == old_id)
                    .map(|(sid, _)| sid.clone());

                if let Some(sid) = active_sid
                    && let Some(sess) = guard.sessions.remove(&sid)
                {
                    let _ = sess.cancel_tx.send(true);
                    let _ = self.host_backend.unbind_device(&bus_id);
                    let _ = self.events_tx.send(WsServerEvent::SessionEnded {
                        session_id: sid.clone(),
                        device_id: old_id.clone(),
                        reason: "device_removed".into(),
                    });
                    self.emit_audit(
                        "warn",
                        "device_unplugged_mid_session",
                        Some(&old_id),
                        Some(&bus_id),
                        Some(&sess.summary.client_id),
                        &format!("USB 장치({bus_id})가 물리적으로 제거되어 활성 세션이 즉시 무효화되었습니다"),
                        None,
                    );
                }

                let _ = self.events_tx.send(WsServerEvent::DeviceRemoved {
                    device_id: old_id,
                    bus_id,
                });
            }
        }

        for (instance_id, snap) in incoming {
            let bus_id = snap.bus_id.clone();
            let safety_triggered = snap.safety_block.is_some();

            // If an active session's device suddenly became locally mounted or unsafe, revoke immediately.
            if safety_triggered {
                let unsafe_sid = guard
                    .sessions
                    .iter()
                    .find(|(_, s)| s.summary.device_id == instance_id)
                    .map(|(sid, _)| sid.clone());
                if let Some(sid) = unsafe_sid
                    && let Some(sess) = guard.sessions.remove(&sid)
                {
                    let _ = sess.cancel_tx.send(true);
                    let _ = self.host_backend.unbind_device(&bus_id);
                    let _ = self.events_tx.send(WsServerEvent::SessionEnded {
                        session_id: sid,
                        device_id: instance_id.clone(),
                        reason: "safety_blocked".into(),
                    });
                    self.emit_audit(
                        "error",
                        "safety_violation_revoked",
                        Some(&instance_id),
                        Some(&bus_id),
                        Some(&sess.summary.client_id),
                        &format!("장치({bus_id})에서 로컬 마운트 또는 안전 차단이 감지되어 세션을 회수했습니다"),
                        None,
                    );
                }
            }

            let prev_view = guard
                .devices
                .get(&instance_id)
                .map(|t| Self::build_view(t, &policies, &guard.sessions));

            let entry = guard
                .devices
                .entry(instance_id.clone())
                .or_insert_with(|| TrackedDevice {
                    snapshot: snap.clone(),
                    removed: false,
                    recovery_reason: None,
                    last_seen_ms: now,
                });
            let was_new = prev_view.is_none();
            entry.snapshot = snap;
            entry.removed = false;
            entry.last_seen_ms = now;
            guard
                .bus_to_instance
                .insert(bus_id.clone(), instance_id.clone());

            let new_view =
                Self::build_view(&guard.devices[&instance_id], &policies, &guard.sessions);
            if prev_view.as_ref() != Some(&new_view) {
                if was_new {
                    self.emit_audit(
                        "info",
                        "device_discovered",
                        Some(&instance_id),
                        Some(&bus_id),
                        None,
                        &format!("USB 장치 감지: {} ({})", new_view.display_name, bus_id),
                        None,
                    );
                }
                let _ = self
                    .events_tx
                    .send(WsServerEvent::DeviceUpserted(Box::new(new_view)));
            }
        }
    }

    pub async fn list_devices(&self) -> Vec<DeviceView> {
        let policies = self.store.list_policies().unwrap_or_default();
        let guard = self.inner.lock().await;
        let mut out: Vec<DeviceView> = guard
            .devices
            .values()
            .filter(|t| !t.removed)
            .map(|t| Self::build_view(t, &policies, &guard.sessions))
            .collect();
        out.sort_by(|a, b| a.bus_id.cmp(&b.bus_id));
        out
    }

    pub async fn get_device(&self, device_id: &str) -> Option<DeviceView> {
        let policies = self.store.list_policies().unwrap_or_default();
        let guard = self.inner.lock().await;
        guard
            .devices
            .get(device_id)
            .filter(|t| !t.removed)
            .map(|t| Self::build_view(t, &policies, &guard.sessions))
    }

    pub async fn list_sessions(&self) -> Vec<SessionSummary> {
        let guard = self.inner.lock().await;
        let mut list: Vec<SessionSummary> = guard
            .sessions
            .values()
            .map(|s| {
                let mut sum = s.summary.clone();
                sum.bytes_tx = s.tx_counter.load(Ordering::Relaxed);
                sum.bytes_rx = s.rx_counter.load(Ordering::Relaxed);
                sum
            })
            .collect();
        list.sort_by_key(|s| s.created_at_ms);
        list
    }

    pub async fn get_session(&self, session_id: &str) -> Option<SessionSummary> {
        let guard = self.inner.lock().await;
        guard.sessions.get(session_id).map(|s| {
            let mut sum = s.summary.clone();
            sum.bytes_tx = s.tx_counter.load(Ordering::Relaxed);
            sum.bytes_rx = s.rx_counter.load(Ordering::Relaxed);
            sum
        })
    }

    pub async fn notify_policy_updated(&self, device_id: &str) -> Option<DeviceView> {
        let policies = self.store.list_policies().unwrap_or_default();
        let mut revoke_sid: Option<(String, String)> = None;
        let view = {
            let guard = self.inner.lock().await;
            let tracked = guard.devices.get(device_id)?;
            let policy = policies
                .get(&tracked.snapshot.policy_key)
                .cloned()
                .unwrap_or_else(|| DevicePolicy::default_for(&tracked.snapshot.policy_key));
            if let Some((sid, sess)) = guard
                .sessions
                .iter()
                .find(|(_, s)| s.summary.device_id == device_id)
            {
                let client_denied = !policy.allowed
                    || (!policy.allowed_client_ids.is_empty()
                        && !policy.allowed_client_ids.contains(&sess.summary.client_id));
                if client_denied {
                    revoke_sid = Some((sid.clone(), sess.summary.bus_id.clone()));
                }
            }
            Self::build_view(tracked, &policies, &guard.sessions)
        };

        if let Some((sid, _)) = revoke_sid {
            let _ = self
                .release_session(&sid, None, true, "policy_revoked")
                .await;
            return self.get_device(device_id).await;
        }

        let _ = self
            .events_tx
            .send(WsServerEvent::DeviceUpserted(Box::new(view.clone())));
        Some(view)
    }

    pub async fn revoke_client_sessions(&self, client_id: &str) {
        let sids: Vec<String> = {
            let guard = self.inner.lock().await;
            guard
                .sessions
                .iter()
                .filter(|(_, s)| s.summary.client_id == client_id)
                .map(|(sid, _)| sid.clone())
                .collect()
        };
        for sid in sids {
            let _ = self
                .release_session(&sid, None, true, "client_revoked")
                .await;
        }
    }

    pub async fn acquire_session(
        &self,
        client: &ClientRecord,
        device_id: &str,
        data_port: u16,
        tls_cert_sha256: &str,
        tls_cert_pem: &str,
    ) -> Result<AcquireSessionResponse, SessionError> {
        if client.status != ClientStatus::Approved {
            return Err(SessionError::Forbidden(
                "승인된 클라이언트만 장치를 연결할 수 있습니다".into(),
                None,
            ));
        }

        let mut guard = self.inner.lock().await;
        let Some(tracked) = guard.devices.get(device_id) else {
            return Err(SessionError::NotFound(
                "요청한 USB 장치를 찾을 수 없습니다".into(),
            ));
        };
        if tracked.removed {
            return Err(SessionError::NotFound(
                "이미 물리적으로 제거된 USB 장치입니다".into(),
            ));
        }
        let bus_id = tracked.snapshot.bus_id.clone();
        let policy_key = tracked.snapshot.policy_key.clone();

        if let Some(existing) = guard
            .sessions
            .values()
            .find(|s| s.summary.device_id == device_id || s.summary.bus_id == bus_id)
        {
            let reason = BlockReason::Occupied {
                session_id: existing.summary.session_id.clone(),
                client_id: existing.summary.client_id.clone(),
                client_name: existing.summary.client_name.clone(),
            };
            return Err(SessionError::Conflict(
                format!(
                    "이미 '{}'에서 사용 중인 USB 장치입니다",
                    existing.summary.client_name
                ),
                reason,
            ));
        }

        if let Some(rec_reason) = &tracked.recovery_reason {
            let reason = BlockReason::RecoveryPending {
                reason: rec_reason.clone(),
            };
            return Err(SessionError::DeviceBlocked(
                format!("장치 복구 검증 중입니다: {rec_reason}"),
                reason,
            ));
        }

        let policy = self
            .store
            .get_policy(&policy_key)
            .map_err(SessionError::Internal)?;
        if !policy.allowed {
            let reason = BlockReason::PolicyDenied {
                reason: "관리자 정책으로 공유가 비활성화된 장치입니다".into(),
            };
            return Err(SessionError::Forbidden(
                "이 USB 장치는 공유 허용 목록에서 비활성화되어 있습니다".into(),
                Some(reason),
            ));
        }
        if !policy.allowed_client_ids.is_empty()
            && !policy.allowed_client_ids.contains(&client.client_id)
        {
            let reason = BlockReason::PolicyDenied {
                reason: "이 PC에 허용되지 않은 USB 장치입니다".into(),
            };
            return Err(SessionError::Forbidden(
                "장치 접근 권한(ACL)에서 현재 클라이언트가 허용되지 않았습니다".into(),
                Some(reason),
            ));
        }

        if let Some(safety) = &tracked.snapshot.safety_block {
            return Err(SessionError::DeviceBlocked(
                format!(
                    "안전 정책에 의해 공유가 차단되었습니다 ({})",
                    safety.cli_text()
                ),
                safety.clone(),
            ));
        }

        // Immediate TOCTOU live re-probe right before binding host driver.
        let fresh_snap = match probe_entries(&self.probe_cfg, Some(&bus_id)) {
            Ok(mut list) => match list.pop() {
                Some(ProbeEntry::Device(d)) => *d,
                Some(ProbeEntry::Unreadable { detail, .. }) => {
                    let b = BlockReason::Unknown { detail };
                    if let Some(t) = guard.devices.get_mut(device_id) {
                        t.snapshot.safety_block = Some(b.clone());
                    }
                    return Err(SessionError::DeviceBlocked(
                        "장치 상태를 판정할 수 없어 공유를 차단했습니다".into(),
                        b,
                    ));
                }
                None => {
                    if let Some(t) = guard.devices.get_mut(device_id) {
                        t.removed = true;
                    }
                    return Err(SessionError::NotFound(
                        "장치가 연결 직전 제거되었습니다".into(),
                    ));
                }
            },
            Err(ProbeError::NotFound) => {
                if let Some(t) = guard.devices.get_mut(device_id) {
                    t.removed = true;
                }
                guard.bus_to_instance.remove(&bus_id);
                let _ = self.events_tx.send(WsServerEvent::DeviceRemoved {
                    device_id: device_id.to_owned(),
                    bus_id,
                });
                return Err(SessionError::NotFound(
                    "장치가 연결 직전 제거되었습니다".into(),
                ));
            }
            Err(ProbeError::Lookup(e)) => {
                let b = BlockReason::Unknown {
                    detail: e.to_string(),
                };
                return Err(SessionError::DeviceBlocked(
                    "sysfs 재검증에 실패하여 공유를 거부했습니다".into(),
                    b,
                ));
            }
        };

        if fresh_snap.instance_id != device_id {
            if let Some(t) = guard.devices.get_mut(device_id) {
                t.removed = true;
            }
            return Err(SessionError::NotFound(
                "동일 포트의 장치가 교체·재삽입되어 이전 식별자가 만료되었습니다".into(),
            ));
        }

        if let Some(safety) = fresh_snap.safety_block.clone() {
            if let Some(t) = guard.devices.get_mut(device_id) {
                t.snapshot = fresh_snap;
            }
            return Err(SessionError::DeviceBlocked(
                format!(
                    "재검증에서 안전 차단이 감지되었습니다 ({})",
                    safety.cli_text()
                ),
                safety,
            ));
        }

        if let Err(bind_err) = self.host_backend.bind_device(&bus_id) {
            self.emit_audit(
                "error",
                "host_bind_failed",
                Some(device_id),
                Some(&bus_id),
                Some(&client.client_id),
                &format!("호스트 드라이버 전환 실패: {bind_err}"),
                None,
            );
            return Err(SessionError::Internal(format!(
                "USB/IP 호스트 바인드 실패: {bind_err}"
            )));
        }

        let now = now_ms();
        let ttl_ms = self.timeouts.reservation_ttl.as_millis() as u64;
        let session_id = format!("ses_{}", random_hex(8));
        let tunnel_ticket = random_hex(32);
        let ticket_hash = sha256_hex(tunnel_ticket.as_bytes());
        let (cancel_tx, _cancel_rx) = watch::channel(false);

        let summary = SessionSummary {
            session_id: session_id.clone(),
            device_id: device_id.to_owned(),
            bus_id: bus_id.clone(),
            client_id: client.client_id.clone(),
            client_name: client.client_name.clone(),
            state: DeviceLifecycleState::Connecting,
            created_at_ms: now,
            connected_at_ms: None,
            last_heartbeat_ms: now,
            bytes_tx: 0,
            bytes_rx: 0,
        };

        if let Some(t) = guard.devices.get_mut(device_id) {
            t.snapshot = fresh_snap;
            t.last_seen_ms = now;
        }

        guard.sessions.insert(
            session_id.clone(),
            LiveSession {
                summary: summary.clone(),
                ticket_sha256: Some(ticket_hash),
                ticket_expires_ms: now + ttl_ms as i64,
                cancel_tx,
                tx_counter: Arc::new(AtomicU64::new(0)),
                rx_counter: Arc::new(AtomicU64::new(0)),
            },
        );

        let policies = self.store.list_policies().unwrap_or_default();
        let view = Self::build_view(&guard.devices[device_id], &policies, &guard.sessions);
        drop(guard);

        let _ = self
            .events_tx
            .send(WsServerEvent::SessionChanged(summary.clone()));
        let _ = self
            .events_tx
            .send(WsServerEvent::DeviceUpserted(Box::new(view)));
        self.emit_audit(
            "info",
            "session_acquired",
            Some(device_id),
            Some(&bus_id),
            Some(&client.client_id),
            &format!(
                "'{}'에서 USB 장치({}) 점유권을 획득했습니다",
                client.client_name, bus_id
            ),
            None,
        );

        Ok(AcquireSessionResponse {
            session: summary,
            data_port,
            tunnel_ticket,
            tls_cert_sha256: tls_cert_sha256.to_owned(),
            tls_cert_pem: tls_cert_pem.to_owned(),
            reservation_ttl_ms: ttl_ms,
        })
    }

    pub async fn consume_tunnel_ticket(&self, raw_ticket: &str) -> Result<TunnelGrant, String> {
        let trimmed = raw_ticket.trim();
        if trimmed.len() != 64 || !trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err("invalid ticket format".into());
        }
        let candidate_hash = sha256_hex(trimmed.as_bytes());
        let now = now_ms();

        let mut guard = self.inner.lock().await;
        let matched_sid = guard
            .sessions
            .iter()
            .find(|(_, s)| {
                s.summary.state == DeviceLifecycleState::Connecting
                    && now <= s.ticket_expires_ms
                    && s.ticket_sha256
                        .as_ref()
                        .is_some_and(|h| constant_time_eq(h.as_bytes(), candidate_hash.as_bytes()))
            })
            .map(|(sid, _)| sid.clone());

        let Some(sid) = matched_sid else {
            return Err("expired, unknown, or already-used tunnel ticket".into());
        };

        let (grant, summary, device_id, bus_id, client_id, client_name) = {
            let sess = guard.sessions.get_mut(&sid).ok_or("session vanished")?;
            sess.ticket_sha256 = None; // strictly single-use
            sess.summary.state = DeviceLifecycleState::InUse;
            sess.summary.connected_at_ms = Some(now);
            sess.summary.last_heartbeat_ms = now;

            let device_id = sess.summary.device_id.clone();
            let bus_id = sess.summary.bus_id.clone();
            let client_id = sess.summary.client_id.clone();
            let client_name = sess.summary.client_name.clone();
            let summary = sess.summary.clone();
            let cancel_rx = sess.cancel_tx.subscribe();
            let tx_counter = sess.tx_counter.clone();
            let rx_counter = sess.rx_counter.clone();

            let snap = guard
                .devices
                .get(&device_id)
                .filter(|t| !t.removed)
                .map(|t| t.snapshot.clone())
                .ok_or_else(|| "device removed before tunnel attach".to_owned())?;

            (
                TunnelGrant {
                    session_id: sid.clone(),
                    snapshot: snap,
                    cancel_rx,
                    tx_counter,
                    rx_counter,
                },
                summary,
                device_id,
                bus_id,
                client_id,
                client_name,
            )
        };

        let policies = self.store.list_policies().unwrap_or_default();
        let view = Self::build_view(&guard.devices[&device_id], &policies, &guard.sessions);
        drop(guard);

        let _ = self.events_tx.send(WsServerEvent::SessionChanged(summary));
        let _ = self
            .events_tx
            .send(WsServerEvent::DeviceUpserted(Box::new(view)));
        self.emit_audit(
            "info",
            "tunnel_established",
            Some(&device_id),
            Some(&bus_id),
            Some(&client_id),
            &format!(
                "'{}'와 보호된 USB 데이터 터널이 연결되었습니다 ({})",
                client_name, bus_id
            ),
            None,
        );

        Ok(grant)
    }

    pub async fn heartbeat(
        &self,
        session_id: &str,
        caller_client_id: &str,
    ) -> Result<SessionSummary, SessionError> {
        let now = now_ms();
        let mut guard = self.inner.lock().await;
        let Some(sess) = guard.sessions.get_mut(session_id) else {
            return Err(SessionError::NotFound(
                "활성 세션을 찾을 수 없습니다".into(),
            ));
        };
        if sess.summary.client_id != caller_client_id {
            return Err(SessionError::Forbidden(
                "다른 클라이언트의 세션에는 하트비트를 보낼 수 없습니다".into(),
                None,
            ));
        }
        sess.summary.last_heartbeat_ms = now;
        sess.summary.bytes_tx = sess.tx_counter.load(Ordering::Relaxed);
        sess.summary.bytes_rx = sess.rx_counter.load(Ordering::Relaxed);
        Ok(sess.summary.clone())
    }

    pub async fn release_session(
        &self,
        session_id: &str,
        caller_client_id: Option<&str>,
        is_admin: bool,
        reason: &str,
    ) -> Result<(), SessionError> {
        let mut guard = self.inner.lock().await;
        let Some(existing) = guard.sessions.get(session_id) else {
            return Err(SessionError::NotFound(
                "해제할 세션을 찾을 수 없습니다".into(),
            ));
        };
        if !is_admin && caller_client_id != Some(existing.summary.client_id.as_str()) {
            return Err(SessionError::Forbidden(
                "세션 소유자 또는 관리자만 연결을 해제할 수 있습니다".into(),
                None,
            ));
        }

        let sess = guard.sessions.remove(session_id).unwrap();
        let _ = sess.cancel_tx.send(true);
        self.add_tunnel_bytes(
            sess.tx_counter.load(Ordering::Relaxed),
            sess.rx_counter.load(Ordering::Relaxed),
        );

        let device_id = sess.summary.device_id.clone();
        let bus_id = sess.summary.bus_id.clone();
        let client_id = sess.summary.client_id.clone();
        let client_name = sess.summary.client_name.clone();

        let unbind_res = self.host_backend.unbind_device(&bus_id);
        let bound_check = self.host_backend.is_bound_to_usbip(&bus_id).unwrap_or(true);

        if let Some(tracked) = guard.devices.get_mut(&device_id) {
            if let Err(err) = unbind_res {
                tracked.recovery_reason = Some(format!("드라이버 복원 실패: {err}"));
            } else if bound_check {
                tracked.recovery_reason =
                    Some("usbip-host 바인드가 아직 해제되지 않았습니다".into());
            } else {
                tracked.recovery_reason = None;
                if let Ok(mut list) = probe_entries(&self.probe_cfg, Some(&bus_id))
                    && let Some(ProbeEntry::Device(fresh)) = list.pop()
                    && fresh.instance_id == device_id
                {
                    tracked.snapshot = *fresh;
                }
            }
        }

        let policies = self.store.list_policies().unwrap_or_default();
        let maybe_view = guard
            .devices
            .get(&device_id)
            .filter(|t| !t.removed)
            .map(|t| Self::build_view(t, &policies, &guard.sessions));
        drop(guard);

        let _ = self.events_tx.send(WsServerEvent::SessionEnded {
            session_id: session_id.to_owned(),
            device_id: device_id.clone(),
            reason: reason.to_owned(),
        });
        if let Some(view) = maybe_view {
            let _ = self
                .events_tx
                .send(WsServerEvent::DeviceUpserted(Box::new(view)));
        }
        self.emit_audit(
            "info",
            "session_released",
            Some(&device_id),
            Some(&bus_id),
            Some(&client_id),
            &format!(
                "'{}'의 USB 장치({}) 연결이 안전 해제되었습니다 ({reason})",
                client_name, bus_id
            ),
            None,
        );
        Ok(())
    }

    pub async fn recover_session(&self, session_id: &str, trigger: &str) {
        let policies = self.store.list_policies().unwrap_or_default();
        let extracted = {
            let mut guard = self.inner.lock().await;
            let Some(sess) = guard.sessions.remove(session_id) else {
                return;
            };
            let _ = sess.cancel_tx.send(true);
            self.add_tunnel_bytes(
                sess.tx_counter.load(Ordering::Relaxed),
                sess.rx_counter.load(Ordering::Relaxed),
            );
            let device_id = sess.summary.device_id.clone();
            let bus_id = sess.summary.bus_id.clone();
            let updated_for_recovery = if let Some(tracked) = guard.devices.get_mut(&device_id)
                && !tracked.removed
            {
                tracked.recovery_reason = Some(format!("통신 단절 복구 중 ({trigger})"));
                true
            } else {
                false
            };
            if updated_for_recovery {
                let recovery_view =
                    Self::build_view(&guard.devices[&device_id], &policies, &guard.sessions);
                let _ = self
                    .events_tx
                    .send(WsServerEvent::DeviceUpserted(Box::new(recovery_view)));
            }
            (
                device_id,
                bus_id,
                sess.summary.client_id,
                sess.summary.client_name,
            )
        };

        let (device_id, bus_id, client_id, client_name) = extracted;
        self.emit_audit(
            "warn",
            "session_recovery_started",
            Some(&device_id),
            Some(&bus_id),
            Some(&client_id),
            &format!(
                "'{}' 세션 단절 감지({trigger}) — 장치({}) 복구 검증 진입",
                client_name, bus_id
            ),
            None,
        );

        let unbind_ok = self.host_backend.unbind_device(&bus_id).is_ok();
        let unbound_verified = self
            .host_backend
            .is_bound_to_usbip(&bus_id)
            .map(|b| !b)
            .unwrap_or(false);
        let probe_res = probe_entries(&self.probe_cfg, Some(&bus_id));

        let mut guard = self.inner.lock().await;
        if let Some(tracked) = guard.devices.get_mut(&device_id)
            && !tracked.removed
        {
            match (unbind_ok && unbound_verified, probe_res) {
                (true, Ok(mut list)) => match list.pop() {
                    Some(ProbeEntry::Device(fresh)) if fresh.instance_id == device_id => {
                        tracked.snapshot = *fresh;
                        tracked.recovery_reason = None;
                    }
                    None => {
                        tracked.removed = true;
                        guard.bus_to_instance.remove(&bus_id);
                    }
                    _ => {
                        tracked.recovery_reason = Some("복구 중 장치 식별자 또는 상태 불명".into());
                    }
                },
                (true, Err(ProbeError::NotFound)) => {
                    tracked.removed = true;
                    guard.bus_to_instance.remove(&bus_id);
                }
                _ => {
                    tracked.recovery_reason =
                        Some("복구 검증 실패 — 호스트 드라이버 점유 잔류 가능성".into());
                }
            }
        }

        let final_view = guard
            .devices
            .get(&device_id)
            .filter(|t| !t.removed)
            .map(|t| Self::build_view(t, &policies, &guard.sessions));
        let was_removed = guard.devices.get(&device_id).is_some_and(|t| t.removed);
        let recovered_clean = guard
            .devices
            .get(&device_id)
            .is_some_and(|t| !t.removed && t.recovery_reason.is_none());
        drop(guard);

        let _ = self.events_tx.send(WsServerEvent::SessionEnded {
            session_id: session_id.to_owned(),
            device_id: device_id.clone(),
            reason: format!("recovered:{trigger}"),
        });
        if was_removed {
            let _ = self.events_tx.send(WsServerEvent::DeviceRemoved {
                device_id: device_id.clone(),
                bus_id: bus_id.clone(),
            });
        } else if let Some(view) = final_view {
            let _ = self
                .events_tx
                .send(WsServerEvent::DeviceUpserted(Box::new(view)));
        }

        if recovered_clean {
            self.emit_audit(
                "info",
                "session_recovered",
                Some(&device_id),
                Some(&bus_id),
                Some(&client_id),
                &format!(
                    "장치({}) 복구 검증이 완료되어 다시 안전 상태로 전환되었습니다",
                    bus_id
                ),
                None,
            );
        }
    }

    pub fn spawn_reaper_loop(self: &Arc<Self>) -> tokio::task::JoinHandle<()> {
        let mgr = self.clone();
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(mgr.timeouts.reaper_interval);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                ticker.tick().await;
                let now = now_ms();
                let hb_limit_ms = mgr.timeouts.heartbeat_timeout.as_millis() as i64;
                let expired: Vec<(String, &'static str)> = {
                    let guard = mgr.inner.lock().await;
                    guard
                        .sessions
                        .iter()
                        .filter_map(|(sid, s)| match s.summary.state {
                            DeviceLifecycleState::Connecting | DeviceLifecycleState::Reserved
                                if now > s.ticket_expires_ms =>
                            {
                                Some((sid.clone(), "reservation_expired"))
                            }
                            DeviceLifecycleState::InUse
                                if now - s.summary.last_heartbeat_ms > hb_limit_ms =>
                            {
                                Some((sid.clone(), "heartbeat_timeout"))
                            }
                            _ => None,
                        })
                        .collect()
                };
                for (sid, reason) in expired {
                    mgr.recover_session(&sid, reason).await;
                }
            }
        })
    }
}
