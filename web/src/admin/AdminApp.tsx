import { useState } from 'react';
import type { DeviceView } from '../types';
import { ThemeIcon, UsbIcon } from '../components/Icons';
import { useTheme } from '../hooks/useTheme';
import {
  AclView,
  ClientsView,
  DashboardView,
  DevicesView,
  EventsView,
  PerformanceView,
  SessionsView,
  SettingsView,
} from './AdminViews';
import { DeviceDrawer } from './DeviceDrawer';
import { useAdminState } from './useAdminState';

type AdminTab =
  | 'dashboard'
  | 'devices'
  | 'sessions'
  | 'clients'
  | 'acl'
  | 'events'
  | 'performance'
  | 'settings';

const MENU_ITEMS: { id: AdminTab; label: string }[] = [
  { id: 'dashboard', label: '대시보드' },
  { id: 'devices', label: 'USB 장치' },
  { id: 'sessions', label: '활성 세션' },
  { id: 'clients', label: '클라이언트' },
  { id: 'acl', label: '접근 권한' },
  { id: 'events', label: '이벤트 로그' },
  { id: 'performance', label: '성능 모니터' },
  { id: 'settings', label: '시스템 설정' },
];

export function AdminApp() {
  const { theme, toggleTheme } = useTheme();
  const admin = useAdminState();
  const [tab, setTab] = useState<AdminTab>('dashboard');
  const [tokenInput, setTokenInput] = useState('');
  const [selectedDeviceSnapshot, setSelectedDeviceSnapshot] = useState<DeviceView | null>(null);

  if (!admin.authenticated) {
    return (
      <main
        style={{
          minHeight: '100vh',
          display: 'grid',
          placeItems: 'center',
          padding: '1.5rem',
        }}
      >
        <form
          className="card"
          style={{ width: 'min(420px, 100%)', display: 'grid', gap: '1rem' }}
          onSubmit={(e) => {
            e.preventDefault();
            void admin.submitToken(tokenInput);
          }}
        >
          <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center' }}>
            <div className="brand-title">
              <UsbIcon /> RapiUSB 관리자 대시보드
            </div>
            <button
              type="button"
              className="btn"
              onClick={toggleTheme}
              aria-label="테마 전환"
            >
              <ThemeIcon dark={theme === 'dark'} />
            </button>
          </div>
          <p className="device-card-meta" style={{ margin: 0 }}>
            서버 보호를 위해 인증된 관리자 토큰이 필요합니다.
          </p>
          {admin.authError && (
            <div className="banner banner-error" role="alert">
              {admin.authError}
            </div>
          )}
          {admin.actionBanner && (
            <div className="banner banner-error" role="alert">
              {admin.actionBanner.text}
            </div>
          )}
          <div className="form-field">
            <label htmlFor="admin-token-input">인증 토큰</label>
            <input
              id="admin-token-input"
              className="input"
              type="password"
              required
              autoFocus
              value={tokenInput}
              onChange={(e) => setTokenInput(e.target.value)}
              placeholder="서버 admin.token 입력"
            />
          </div>
          <button type="submit" className="btn btn-primary" disabled={admin.loading}>
            {admin.loading ? '인증 확인 중...' : '대시보드 접속'}
          </button>
        </form>
      </main>
    );
  }

  const liveSelected = selectedDeviceSnapshot
    ? admin.devices.find((d) => d.instance_id === selectedDeviceSnapshot.instance_id) ??
      selectedDeviceSnapshot
    : null;
  const isSelectedRemoved = liveSelected
    ? Boolean(admin.removedSelectedIds[liveSelected.instance_id]) &&
      !admin.devices.some((d) => d.instance_id === liveSelected.instance_id)
    : false;

  const currentMenuLabel = MENU_ITEMS.find((m) => m.id === tab)?.label ?? '대시보드';

  return (
    <div className="admin-shell">
      <aside className="sidebar" aria-label="관리 메뉴">
        <div className="brand-row">
          <span className="brand-title">
            <UsbIcon /> RapiUSB
          </span>
        </div>
        <nav className="nav-list">
          {MENU_ITEMS.map((item) => (
            <button
              key={item.id}
              type="button"
              className="nav-btn"
              aria-current={tab === item.id ? 'page' : undefined}
              onClick={() => setTab(item.id)}
            >
              {item.label}
            </button>
          ))}
        </nav>
      </aside>

      <div className="main-area">
        <header className="topbar">
          <h1 className="topbar-title">{currentMenuLabel}</h1>
          <div className="topbar-actions">
            <span className={`badge ${admin.wsConnected ? 'badge-success' : 'badge-warning'}`}>
              ● {admin.server?.hostname ?? 'rapi.local'} ·{' '}
              {admin.wsConnected ? 'Online' : '재연결 중'}
            </span>
            <button
              type="button"
              className="btn"
              onClick={() => void admin.refreshAll()}
              aria-label="상태 새로고침"
            >
              동기화
            </button>
            <button
              type="button"
              className="btn"
              onClick={toggleTheme}
              aria-label="테마 전환"
            >
              <ThemeIcon dark={theme === 'dark'} />
              {theme === 'dark' ? '라이트 모드' : '다크 모드'}
            </button>
          </div>
        </header>

        <main className="content-wrap">
          {!admin.wsConnected && (
            <div className="banner banner-warn" role="alert">
              <span>서버와 실시간 스트림 연결이 끊어졌습니다. 자동 재동기화를 시도하고 있습니다...</span>
              <button type="button" className="btn" onClick={() => void admin.refreshAll()}>
                지금 재시도
              </button>
            </div>
          )}

          {admin.actionBanner && (
            <div
              className={`banner ${
                admin.actionBanner.level === 'error'
                  ? 'banner-error'
                  : admin.actionBanner.level === 'warn'
                  ? 'banner-warn'
                  : 'banner-info'
              }`}
              role="status"
            >
              <span>{admin.actionBanner.text}</span>
              <button type="button" className="btn" onClick={admin.clearBanner}>
                닫기
              </button>
            </div>
          )}

          {tab === 'dashboard' && (
            <DashboardView
              server={admin.server}
              devices={admin.devices}
              events={admin.events}
              onSelectDevice={setSelectedDeviceSnapshot}
            />
          )}
          {tab === 'devices' && (
            <DevicesView
              devices={admin.devices}
              onSelectDevice={setSelectedDeviceSnapshot}
            />
          )}
          {tab === 'sessions' && (
            <SessionsView
              sessions={admin.sessions}
              onForceRelease={admin.forceReleaseSession}
            />
          )}
          {tab === 'clients' && (
            <ClientsView
              clients={admin.clients}
              onCreateClient={admin.createClient}
              onSetStatus={admin.setClientStatus}
              onRemove={admin.removeClient}
            />
          )}
          {tab === 'acl' && (
            <AclView
              devices={admin.devices}
              clients={admin.clients}
              onSavePolicy={admin.updateDevicePolicy}
            />
          )}
          {tab === 'events' && (
            <EventsView
              events={admin.events}
              onSearch={admin.loadEvents}
              csvUrl={admin.exportEventsCsvUrl()}
            />
          )}
          {tab === 'performance' && <PerformanceView server={admin.server} />}
          {tab === 'settings' && (
            <SettingsView
              server={admin.server}
              onSaveName={admin.updateServerName}
              onLogout={admin.logout}
            />
          )}
        </main>
      </div>

      {liveSelected && (
        <DeviceDrawer
          device={liveSelected}
          isRemoved={isSelectedRemoved}
          onClose={() => setSelectedDeviceSnapshot(null)}
          onSavePolicy={admin.updateDevicePolicy}
        />
      )}
    </div>
  );
}
