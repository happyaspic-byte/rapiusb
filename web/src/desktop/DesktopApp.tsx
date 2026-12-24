import { useEffect, useState } from 'react';
import { StarIcon, ThemeIcon, UsbIcon } from '../components/Icons';
import {
  describeBlockReason,
  formatElapsed,
  formatSpeed,
} from '../components/StatusBadge';
import { useTheme } from '../hooks/useTheme';
import { ServerModal } from './ServerModal';
import { useDesktopState } from './useDesktopState';

export function DesktopApp() {
  const { theme, toggleTheme } = useTheme();
  const desktop = useDesktopState();
  const [modalMode, setModalMode] = useState<'closed' | 'scan' | 'manual'>('closed');
  const [search, setSearch] = useState('');
  const [nowMs, setNowMs] = useState(() => Date.now());

  useEffect(() => {
    const t = window.setInterval(() => setNowMs(Date.now()), 1000);
    return () => window.clearInterval(t);
  }, []);

  const driver = desktop.status?.driver;
  const servers = desktop.status?.servers ?? [];
  const attachments = desktop.status?.attachments ?? [];

  const filteredDevices = desktop.devices.filter((item) => {
    const q = search.trim().toLowerCase();
    if (!q) return true;
    return (
      item.device.display_name.toLowerCase().includes(q) ||
      item.device.vid_pid.toLowerCase().includes(q) ||
      item.device.bus_id.toLowerCase().includes(q) ||
      item.server_name.toLowerCase().includes(q)
    );
  });

  return (
    <div className="desktop-shell">
      <header className="desktop-header">
        <div className="toolbar">
          <span className="brand-title">
            <UsbIcon /> RapiUSB
          </span>
          <span className="device-card-meta">Desktop Client</span>
          {driver && (
            <span className={`badge ${driver.ready ? 'badge-success' : 'badge-danger'}`}>
              {driver.ready ? '드라이버 준비됨' : '드라이버 설치 필요'}
            </span>
          )}
        </div>

        <div className="toolbar">
          <button
            type="button"
            className="btn btn-primary"
            onClick={() => setModalMode('scan')}
          >
            자동 검색
          </button>
          <button
            type="button"
            className="btn"
            onClick={() => setModalMode('manual')}
          >
            서버 직접 추가
          </button>
          <button
            type="button"
            className="btn"
            onClick={toggleTheme}
            aria-label="테마 전환"
          >
            <ThemeIcon dark={theme === 'dark'} />
          </button>
        </div>
      </header>

      <main className="desktop-body">
        {driver && !driver.ready && (
          <div className="banner banner-error" role="alert">
            <span>
              <strong>가상 USB 컨트롤러 드라이버 확인 필요:</strong> {driver.detail}
            </span>
          </div>
        )}

        {!desktop.daemonOnline && (
          <div className="banner banner-warn" role="alert">
            <span>로컬 RapiUSB 클라이언트 서비스와 연결이 끊어졌습니다. 자동 복구 중...</span>
          </div>
        )}

        {desktop.banner && (
          <div
            className={`banner ${
              desktop.banner.level === 'error'
                ? 'banner-error'
                : desktop.banner.level === 'warn'
                ? 'banner-warn'
                : 'banner-info'
            }`}
            role="status"
          >
            <span>{desktop.banner.text}</span>
            <button type="button" className="btn" onClick={desktop.clearBanner}>
              닫기
            </button>
          </div>
        )}

        {desktop.reachability.length > 0 && (
          <section style={{ display: 'flex', gap: '0.5rem', flexWrap: 'wrap' }} aria-label="등록된 서버">
            {desktop.reachability.map((srv) => (
              <div
                key={srv.server_id}
                className="card toolbar"
                style={{ padding: '0.45rem 0.75rem' }}
              >
                <span
                  style={{
                    color: srv.reachable ? 'var(--success)' : 'var(--danger)',
                    fontWeight: 700,
                  }}
                >
                  ●
                </span>
                <strong>{srv.server_name}</strong>
                <span className="mono device-card-meta">{srv.api_base_url}</span>
                {srv.client_status === 'pending' && (
                  <>
                    <span className="badge badge-warning">승인 대기</span>
                    <button
                      type="button"
                      className="btn"
                      onClick={() => void desktop.refreshServerApproval(srv.server_id)}
                    >
                      승인 확인
                    </button>
                  </>
                )}
                {!srv.reachable && srv.error_message && (
                  <span className="badge badge-danger">연결 끊김</span>
                )}
                <button
                  type="button"
                  className="btn"
                  aria-label={`${srv.server_name} 서버 제거`}
                  onClick={() => void desktop.removeServer(srv.server_id)}
                >
                  ×
                </button>
              </div>
            ))}
          </section>
        )}

        <div className="section-header" style={{ marginBottom: 0 }}>
          <h1 className="section-title">원격 USB 장치</h1>
          <div className="toolbar">
            <input
              className="input"
              type="search"
              aria-label="원격 USB 장치 검색"
              placeholder="장치 이름 또는 VID:PID 검색..."
              value={search}
              onChange={(e) => setSearch(e.target.value)}
            />
            <button
              type="button"
              className="btn"
              onClick={() => void desktop.refreshDevices()}
            >
              새로고침
            </button>
          </div>
        </div>

        {servers.length === 0 ? (
          <div className="empty-state" role="status">
            <p style={{ margin: '0 0 0.75rem 0', fontWeight: 600 }}>
              등록된 RapiUSB 서버가 없습니다.
            </p>
            <p style={{ margin: '0 0 1rem 0' }}>
              같은 네트워크의 Raspberry Pi 서버를 자동 검색하거나 주소를 추가하세요.
            </p>
            <button
              type="button"
              className="btn btn-primary"
              onClick={() => setModalMode('scan')}
            >
              RapiUSB 서버 자동 검색
            </button>
          </div>
        ) : filteredDevices.length === 0 ? (
          <div className="empty-state" role="status">
            표시할 USB 장치가 없습니다.
          </div>
        ) : (
          <div className="device-card-list" role="list">
            {filteredDevices.map((item) => {
              const d = item.device;
              const local = item.local_attachment;
              const busy = desktop.busyDeviceId === d.instance_id;
              const blockDesc = describeBlockReason(d.effective_block);

              return (
                <article key={`${item.server_id}-${d.instance_id}`} className="device-card" role="listitem">
                  <div className="device-card-main">
                    <div className="device-card-title">
                      <button
                        type="button"
                        className="btn"
                        style={{ padding: '0.2rem 0.4rem' }}
                        aria-label={`${d.display_name} 즐겨찾기`}
                        onClick={() =>
                          void desktop.toggleFavorite(d.policy_key, !item.is_favorite)
                        }
                      >
                        <StarIcon filled={item.is_favorite} />
                      </button>
                      <span>{d.display_name}</span>
                      <span className="badge badge-neutral">{item.server_name}</span>
                    </div>

                    <div className="device-card-meta mono">
                      {d.vid_pid} · Bus {d.bus_id} · {formatSpeed(d.speed_mbps)}
                      {d.is_storage ? ' · Mass Storage' : ''}
                    </div>

                    {local ? (
                      <div style={{ color: 'var(--info)', fontWeight: 600, fontSize: '0.86rem' }}>
                        이 PC에서 사용 중 · 가상 포트 #{local.virtual_port} ·{' '}
                        <span className="mono">{formatElapsed(local.connected_at_ms, nowMs)}</span>
                      </div>
                    ) : d.state === 'available' ? (
                      <div style={{ color: 'var(--success)', fontWeight: 600, fontSize: '0.86rem' }}>
                        사용 가능
                      </div>
                    ) : d.effective_block?.kind === 'occupied' ? (
                      <div style={{ color: 'var(--info)', fontWeight: 600, fontSize: '0.86rem' }}>
                        다른 PC에서 사용 중 ({d.effective_block.client_name})
                      </div>
                    ) : (
                      <div style={{ color: 'var(--warning)', fontWeight: 600, fontSize: '0.86rem' }}>
                        공유 차단 · {blockDesc}
                      </div>
                    )}
                  </div>

                  <div>
                    {local ? (
                      <button
                        type="button"
                        className="btn btn-warning"
                        aria-label={`${d.display_name} 안전 해제`}
                        disabled={busy}
                        onClick={() =>
                          void desktop.disconnectDevice(local.attachment_id, d.instance_id)
                        }
                      >
                        {busy ? '해제 중...' : '안전 해제'}
                      </button>
                    ) : d.state === 'available' ? (
                      <button
                        type="button"
                        className="btn btn-primary"
                        aria-label={`${d.display_name} 연결`}
                        disabled={busy || (driver != null && !driver.ready)}
                        onClick={() =>
                          void desktop.connectDevice(item.server_id, d.instance_id)
                        }
                      >
                        {busy ? '연결 중...' : '연결'}
                      </button>
                    ) : d.effective_block?.kind === 'occupied' ? (
                      <button
                        type="button"
                        className="btn"
                        aria-label={`${d.display_name} 사용 중`}
                        disabled
                      >
                        사용 중
                      </button>
                    ) : (
                      <button
                        type="button"
                        className="btn"
                        aria-label={`${d.display_name} 연결 불가`}
                        disabled
                      >
                        연결 불가
                      </button>
                    )}
                  </div>
                </article>
              );
            })}
          </div>
        )}
      </main>

      <footer className="desktop-footer">
        <span>
          서버 {servers.length}대 · 장치 {desktop.devices.length}개 · 연결 {attachments.length}개
        </span>
        <span style={{ color: desktop.daemonOnline ? 'var(--success)' : 'var(--warning)', fontWeight: 600 }}>
          {desktop.daemonOnline ? '서비스 정상' : '복구 중'}
        </span>
      </footer>

      {modalMode !== 'closed' && (
        <ServerModal
          initialAutoScan={modalMode === 'scan'}
          onClose={() => setModalMode('closed')}
          onDiscover={desktop.discover}
          onAddServer={desktop.addServer}
        />
      )}
    </div>
  );
}
