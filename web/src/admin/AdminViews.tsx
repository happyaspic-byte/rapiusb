import { useEffect, useState } from 'react';
import type {
  AuditEvent,
  ClientRecord,
  ClientStatus,
  DeviceView,
  ServerInfoResponse,
  SessionSummary,
} from '../types';
import {
  StatusBadge,
  describeBlockReason,
  formatBytes,
  formatElapsed,
  formatSpeed,
} from '../components/StatusBadge';

export function DashboardView({
  server,
  devices,
  events,
  onSelectDevice,
}: {
  server: ServerInfoResponse | null;
  devices: DeviceView[];
  events: AuditEvent[];
  onSelectDevice: (d: DeviceView) => void;
}) {
  const m = server?.metrics;
  return (
    <>
      <section className="stats-grid" aria-label="USB 요약 지표">
        <div className="card">
          <div className="stat-label">전체 USB</div>
          <div className="stat-value">{m?.total_devices ?? devices.length}</div>
        </div>
        <div className="card">
          <div className="stat-label">사용 가능</div>
          <div className="stat-value" style={{ color: 'var(--success)' }}>
            {m?.available_devices ?? devices.filter((d) => d.state === 'available').length}
          </div>
        </div>
        <div className="card">
          <div className="stat-label">사용 중</div>
          <div className="stat-value" style={{ color: 'var(--info)' }}>
            {m?.in_use_devices ??
              devices.filter((d) => d.state === 'in_use' || d.state === 'connecting').length}
          </div>
        </div>
        <div className="card">
          <div className="stat-label">공유 차단</div>
          <div className="stat-value" style={{ color: 'var(--warning)' }}>
            {m?.blocked_devices ??
              devices.filter((d) => d.state === 'blocked' || d.state === 'recovery').length}
          </div>
        </div>
      </section>

      <section>
        <div className="section-header">
          <h2 className="section-title">연결된 USB 장치</h2>
        </div>
        <DeviceTable devices={devices} onSelectDevice={onSelectDevice} />
      </section>

      <section className="card">
        <h2 className="section-title" style={{ marginBottom: '0.75rem' }}>
          최근 이벤트
        </h2>
        {events.length === 0 ? (
          <div className="device-card-meta">기록된 이벤트가 없습니다.</div>
        ) : (
          <ul style={{ listStyle: 'none', padding: 0, margin: 0, display: 'grid', gap: '0.5rem' }}>
            {events.slice(0, 6).map((ev) => (
              <li
                key={ev.id}
                style={{ display: 'flex', gap: '0.75rem', alignItems: 'baseline', fontSize: '0.87rem' }}
              >
                <span className="mono" style={{ color: 'var(--muted)', flexShrink: 0 }}>
                  {new Date(ev.ts_ms).toLocaleTimeString('ko-KR', { hour12: false })}
                </span>
                <span className="badge badge-neutral mono">{ev.kind}</span>
                <span>{ev.message}</span>
              </li>
            ))}
          </ul>
        )}
      </section>
    </>
  );
}

export function DeviceTable({
  devices,
  onSelectDevice,
}: {
  devices: DeviceView[];
  onSelectDevice: (d: DeviceView) => void;
}) {
  if (devices.length === 0) {
    return (
      <div className="empty-state" role="status">
        현재 감지된 물리 USB 장치가 없습니다. Raspberry Pi에 USB 장치를 연결하면 자동으로 표시됩니다.
      </div>
    );
  }

  return (
    <div className="table-wrap">
      <table className="data-table">
        <thead>
          <tr>
            <th>장치 이름</th>
            <th>식별자 (VID:PID · Bus)</th>
            <th>속도</th>
            <th>상태</th>
            <th>사용자 / 차단 사유</th>
            <th>관리</th>
          </tr>
        </thead>
        <tbody>
          {devices.map((d) => {
            const ownerOrReason = d.active_session
              ? d.active_session.client_name
              : describeBlockReason(d.effective_block) || '—';
            return (
              <tr key={d.instance_id}>
                <td>
                  <strong>{d.display_name}</strong>
                </td>
                <td className="mono">
                  {d.vid_pid} · {d.bus_id}
                </td>
                <td>{formatSpeed(d.speed_mbps)}</td>
                <td>
                  <StatusBadge state={d.state} block={d.effective_block} />
                </td>
                <td>{ownerOrReason}</td>
                <td>
                  <button
                    type="button"
                    className="btn btn-primary"
                    aria-label={`${d.display_name} 상세 보기`}
                    onClick={() => onSelectDevice(d)}
                  >
                    상세 보기
                  </button>
                </td>
              </tr>
            );
          })}
        </tbody>
      </table>
    </div>
  );
}

export function DevicesView({
  devices,
  onSelectDevice,
}: {
  devices: DeviceView[];
  onSelectDevice: (d: DeviceView) => void;
}) {
  const [search, setSearch] = useState('');
  const [filter, setFilter] = useState<'all' | 'available' | 'in_use' | 'blocked'>('all');

  const filtered = devices.filter((d) => {
    if (filter === 'available' && d.state !== 'available') return false;
    if (filter === 'in_use' && d.state !== 'in_use' && d.state !== 'connecting') return false;
    if (filter === 'blocked' && d.state !== 'blocked' && d.state !== 'recovery') return false;
    const q = search.trim().toLowerCase();
    if (!q) return true;
    const mountText = d.blocks
      .flatMap((b) => b.mounts.map((m) => `${m.source} ${m.target}`))
      .join(' ')
      .toLowerCase();
    return (
      d.display_name.toLowerCase().includes(q) ||
      d.vid_pid.toLowerCase().includes(q) ||
      d.bus_id.toLowerCase().includes(q) ||
      mountText.includes(q)
    );
  });

  return (
    <section>
      <div className="section-header">
        <h2 className="section-title">USB 장치 관리 ({filtered.length})</h2>
        <div className="toolbar">
          <input
            className="input"
            type="search"
            aria-label="USB 장치 검색"
            placeholder="이름, VID:PID, Bus ID, 마운트 경로 검색..."
            value={search}
            onChange={(e) => setSearch(e.target.value)}
          />
          <select
            className="select"
            aria-label="장치 상태 필터"
            value={filter}
            onChange={(e) =>
              setFilter(e.target.value as 'all' | 'available' | 'in_use' | 'blocked')
            }
          >
            <option value="all">전체 상태</option>
            <option value="available">사용 가능</option>
            <option value="in_use">사용 중</option>
            <option value="blocked">공유 차단</option>
          </select>
        </div>
      </div>
      <DeviceTable devices={filtered} onSelectDevice={onSelectDevice} />
    </section>
  );
}

export function SessionsView({
  sessions,
  onForceRelease,
}: {
  sessions: SessionSummary[];
  onForceRelease: (sessionId: string) => Promise<void>;
}) {
  const [nowMs, setNowMs] = useState(() => Date.now());
  useEffect(() => {
    const t = window.setInterval(() => setNowMs(Date.now()), 1000);
    return () => window.clearInterval(t);
  }, []);

  if (sessions.length === 0) {
    return (
      <div className="empty-state" role="status">
        현재 활성화된 원격 USB 세션이 없습니다.
      </div>
    );
  }

  return (
    <div className="table-wrap">
      <table className="data-table">
        <thead>
          <tr>
            <th>세션 ID</th>
            <th>장치 (Bus ID)</th>
            <th>소유 클라이언트</th>
            <th>상태</th>
            <th>연결 시간</th>
            <th>전송량 (TX / RX)</th>
            <th>관리</th>
          </tr>
        </thead>
        <tbody>
          {sessions.map((s) => (
            <tr key={s.session_id}>
              <td className="mono">{s.session_id}</td>
              <td className="mono">{s.bus_id}</td>
              <td>
                <strong>{s.client_name}</strong>
              </td>
              <td>
                <StatusBadge state={s.state} />
              </td>
              <td className="mono">
                {formatElapsed(s.connected_at_ms ?? s.created_at_ms, nowMs)}
              </td>
              <td className="mono">
                {formatBytes(s.bytes_tx)} / {formatBytes(s.bytes_rx)}
              </td>
              <td>
                <button
                  type="button"
                  className="btn btn-warning"
                  onClick={() => void onForceRelease(s.session_id)}
                >
                  강제 안전 해제
                </button>
              </td>
            </tr>
          ))}
        </tbody>
      </table>
    </div>
  );
}

export function ClientsView({
  clients,
  onCreateClient,
  onSetStatus,
  onRemove,
}: {
  clients: ClientRecord[];
  onCreateClient: (name: string, approved: boolean) => Promise<string | null>;
  onSetStatus: (clientId: string, status: ClientStatus) => Promise<void>;
  onRemove: (clientId: string) => Promise<void>;
}) {
  const [newName, setNewName] = useState('');
  const [issuedToken, setIssuedToken] = useState<string | null>(null);

  const handleAdd = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!newName.trim()) return;
    const tok = await onCreateClient(newName.trim(), true);
    if (tok) {
      setIssuedToken(tok);
      setNewName('');
    }
  };

  return (
    <div style={{ display: 'grid', gap: '1rem' }}>
      <form className="card toolbar" onSubmit={handleAdd}>
        <label htmlFor="new-client-name" style={{ fontWeight: 600 }}>
          클라이언트 직접 승인 등록:
        </label>
        <input
          id="new-client-name"
          className="input"
          type="text"
          placeholder="예: Office-Workstation"
          value={newName}
          onChange={(e) => setNewName(e.target.value)}
        />
        <button type="submit" className="btn btn-primary">
          토큰 발급 및 승인
        </button>
      </form>

      {issuedToken && (
        <div className="banner banner-info" role="status">
          <div>
            <strong>1회용 클라이언트 토큰 발급 완료:</strong>{' '}
            <code className="mono">{issuedToken}</code> (다시 표시되지 않습니다)
          </div>
          <button type="button" className="btn" onClick={() => setIssuedToken(null)}>
            확인
          </button>
        </div>
      )}

      {clients.length === 0 ? (
        <div className="empty-state" role="status">
          등록된 클라이언트 PC가 없습니다.
        </div>
      ) : (
        <div className="table-wrap">
          <table className="data-table">
            <thead>
              <tr>
                <th>클라이언트 이름</th>
                <th>ID</th>
                <th>상태</th>
                <th>마지막 접속</th>
                <th>권한 작업</th>
              </tr>
            </thead>
            <tbody>
              {clients.map((c) => (
                <tr key={c.client_id}>
                  <td>
                    <strong>{c.client_name}</strong>
                  </td>
                  <td className="mono">{c.client_id}</td>
                  <td>
                    <span
                      className={`badge ${
                        c.status === 'approved'
                          ? 'badge-success'
                          : c.status === 'pending'
                          ? 'badge-warning'
                          : 'badge-danger'
                      }`}
                    >
                      {c.status === 'approved'
                        ? '승인됨'
                        : c.status === 'pending'
                        ? '승인 대기'
                        : '차단됨'}
                    </span>
                  </td>
                  <td>
                    {c.last_seen_ms
                      ? new Date(c.last_seen_ms).toLocaleString('ko-KR')
                      : '—'}
                  </td>
                  <td className="toolbar">
                    {c.status !== 'approved' && (
                      <button
                        type="button"
                        className="btn btn-primary"
                        onClick={() => void onSetStatus(c.client_id, 'approved')}
                      >
                        승인
                      </button>
                    )}
                    {c.status !== 'revoked' && (
                      <button
                        type="button"
                        className="btn btn-warning"
                        onClick={() => void onSetStatus(c.client_id, 'revoked')}
                      >
                        차단
                      </button>
                    )}
                    <button
                      type="button"
                      className="btn btn-danger"
                      onClick={() => void onRemove(c.client_id)}
                    >
                      삭제
                    </button>
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      )}
    </div>
  );
}

export function AclView({
  devices,
  clients,
  onSavePolicy,
}: {
  devices: DeviceView[];
  clients: ClientRecord[];
  onSavePolicy: (
    deviceId: string,
    patch: { allowed?: boolean; allowed_client_ids?: string[] }
  ) => Promise<boolean>;
}) {
  const approvedClients = clients.filter((c) => c.status === 'approved');
  if (devices.length === 0) {
    return <div className="empty-state">권한을 설정할 USB 장치가 없습니다.</div>;
  }

  return (
    <div style={{ display: 'grid', gap: '1rem' }}>
      {devices.map((d) => (
        <div key={d.instance_id} className="card">
          <div className="section-header">
            <div>
              <strong>{d.display_name}</strong>{' '}
              <span className="mono device-card-meta">
                ({d.vid_pid} · Bus {d.bus_id})
              </span>
            </div>
            <label style={{ display: 'flex', alignItems: 'center', gap: '0.5rem' }}>
              <input
                type="checkbox"
                checked={d.allowed}
                onChange={(e) =>
                  void onSavePolicy(d.instance_id, { allowed: e.target.checked })
                }
              />
              <span>공유 허용</span>
            </label>
          </div>
          <div className="device-card-meta" style={{ marginBottom: '0.5rem' }}>
            허용 클라이언트 제한 (모두 해제 시 승인된 모든 PC에 허용):
          </div>
          {approvedClients.length === 0 ? (
            <div className="device-card-meta">승인된 클라이언트가 아직 없습니다.</div>
          ) : (
            <div className="toolbar">
              {approvedClients.map((c) => {
                const checked = d.allowed_client_ids.includes(c.client_id);
                return (
                  <label
                    key={c.client_id}
                    className="badge badge-neutral"
                    style={{ cursor: 'pointer', padding: '0.35rem 0.65rem' }}
                  >
                    <input
                      type="checkbox"
                      checked={checked}
                      onChange={(e) => {
                        const next = e.target.checked
                          ? [...d.allowed_client_ids, c.client_id]
                          : d.allowed_client_ids.filter((id) => id !== c.client_id);
                        void onSavePolicy(d.instance_id, { allowed_client_ids: next });
                      }}
                    />
                    <span>{c.client_name}</span>
                  </label>
                );
              })}
            </div>
          )}
        </div>
      ))}
    </div>
  );
}

export function EventsView({
  events,
  onSearch,
  csvUrl,
}: {
  events: AuditEvent[];
  onSearch: (query?: string, kind?: string) => Promise<void>;
  csvUrl: string;
}) {
  const [query, setQuery] = useState('');
  const [kind, setKind] = useState('');

  return (
    <section>
      <div className="section-header">
        <h2 className="section-title">감사 및 이벤트 로그</h2>
        <div className="toolbar">
          <input
            className="input"
            type="search"
            aria-label="이벤트 검색"
            placeholder="메시지, Bus ID, 클라이언트 검색..."
            value={query}
            onChange={(e) => setQuery(e.target.value)}
          />
          <input
            className="input"
            type="text"
            aria-label="이벤트 종류 필터"
            placeholder="종류 (예: session_acquired)"
            value={kind}
            onChange={(e) => setKind(e.target.value)}
          />
          <button
            type="button"
            className="btn"
            onClick={() => void onSearch(query, kind)}
          >
            조회
          </button>
          <a className="btn btn-primary" href={csvUrl} download="rapiusb-events.csv">
            CSV 내보내기
          </a>
        </div>
      </div>

      {events.length === 0 ? (
        <div className="empty-state">조건에 일치하는 이벤트가 없습니다.</div>
      ) : (
        <div className="table-wrap">
          <table className="data-table">
            <thead>
              <tr>
                <th>시각</th>
                <th>수준</th>
                <th>종류</th>
                <th>Bus ID</th>
                <th>내용</th>
              </tr>
            </thead>
            <tbody>
              {events.map((ev) => (
                <tr key={ev.id}>
                  <td className="mono">
                    {new Date(ev.ts_ms).toLocaleString('ko-KR', { hour12: false })}
                  </td>
                  <td>
                    <span
                      className={`badge ${
                        ev.level === 'error'
                          ? 'badge-danger'
                          : ev.level === 'warn'
                          ? 'badge-warning'
                          : 'badge-neutral'
                      }`}
                    >
                      {ev.level.toUpperCase()}
                    </span>
                  </td>
                  <td className="mono">{ev.kind}</td>
                  <td className="mono">{ev.bus_id ?? '—'}</td>
                  <td>{ev.message}</td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      )}
    </section>
  );
}

export function PerformanceView({ server }: { server: ServerInfoResponse | null }) {
  if (!server) return <div className="empty-state">성능 데이터를 불러오는 중...</div>;
  const m = server.metrics;
  return (
    <div className="stats-grid">
      <div className="card">
        <div className="stat-label">CPU 1분 평균 부하</div>
        <div className="stat-value">{m.cpu_load_1m.toFixed(2)}</div>
      </div>
      <div className="card">
        <div className="stat-label">서버 메모리 (RSS)</div>
        <div className="stat-value">{formatBytes(m.rss_bytes)}</div>
      </div>
      <div className="card">
        <div className="stat-label">CPU 온도</div>
        <div className="stat-value">
          {m.cpu_temp_celsius != null ? `${m.cpu_temp_celsius.toFixed(1)} °C` : '센서 없음'}
        </div>
      </div>
      <div className="card">
        <div className="stat-label">누적 USB 터널 처리량</div>
        <div className="stat-value" style={{ fontSize: '1.2rem' }}>
          TX {formatBytes(m.tunnel_bytes_tx)} / RX {formatBytes(m.tunnel_bytes_rx)}
        </div>
      </div>
    </div>
  );
}

export function SettingsView({
  server,
  onSaveName,
  onLogout,
}: {
  server: ServerInfoResponse | null;
  onSaveName: (name: string) => Promise<void>;
  onLogout: () => void;
}) {
  const [name, setName] = useState(server?.server_name ?? '');
  useEffect(() => {
    if (server) setName(server.server_name);
  }, [server]);

  if (!server) return null;

  return (
    <div style={{ display: 'grid', gap: '1rem', maxWidth: '680px' }}>
      <form
        className="card"
        onSubmit={(e) => {
          e.preventDefault();
          void onSaveName(name);
        }}
      >
        <h2 className="section-title" style={{ marginBottom: '0.75rem' }}>
          서버 기본 설정
        </h2>
        <div className="form-field" style={{ marginBottom: '0.75rem' }}>
          <label htmlFor="server-name-input">서버 표시 이름</label>
          <input
            id="server-name-input"
            className="input"
            type="text"
            value={name}
            onChange={(e) => setName(e.target.value)}
          />
        </div>
        <button type="submit" className="btn btn-primary">
          이름 저장
        </button>
      </form>

      <section className="card">
        <h2 className="section-title" style={{ marginBottom: '0.75rem' }}>
          보안 · 런타임 상태
        </h2>
        <div className="kv-grid">
          <span className="kv-key">서버 ID</span>
          <span className="mono">{server.server_id}</span>
          <span className="kv-key">호스트명</span>
          <span className="mono">{server.hostname}</span>
          <span className="kv-key">커널</span>
          <span className="mono">{server.kernel}</span>
          <span className="kv-key">USB/IP 백엔드</span>
          <span className="mono">{server.backend_mode}</span>
          <span className="kv-key">보호 데이터 포트</span>
          <span className="mono">TCP {server.data_port} (TLS 1.3 + 일회용 티켓)</span>
          <span className="kv-key">자동 검색 포트</span>
          <span className="mono">UDP {server.discovery_port}</span>
          <span className="kv-key">TLS SHA-256</span>
          <span className="mono" style={{ wordBreak: 'break-all' }}>
            {server.tls_cert_sha256}
          </span>
        </div>
        <div style={{ marginTop: '1rem' }}>
          <button type="button" className="btn btn-danger" onClick={onLogout}>
            관리자 세션 로그아웃
          </button>
        </div>
      </section>
    </div>
  );
}
