import { useEffect, useRef, useState } from 'react';
import type { DeviceView } from '../types';
import {
  StatusBadge,
  describeBlockReason,
  formatBytes,
  formatSpeed,
} from '../components/StatusBadge';

export function DeviceDrawer({
  device,
  isRemoved,
  onClose,
  onSavePolicy,
}: {
  device: DeviceView;
  isRemoved: boolean;
  onClose: () => void;
  onSavePolicy: (
    deviceId: string,
    patch: { alias?: string; allowed?: boolean }
  ) => Promise<boolean>;
}) {
  const closeBtnRef = useRef<HTMLButtonElement>(null);
  const [alias, setAlias] = useState(device.alias ?? '');
  const [allowed, setAllowed] = useState(device.allowed);
  const [saving, setSaving] = useState(false);

  useEffect(() => {
    setAlias(device.alias ?? '');
    setAllowed(device.allowed);
  }, [device]);

  useEffect(() => {
    closeBtnRef.current?.focus();
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === 'Escape') onClose();
    };
    window.addEventListener('keydown', onKeyDown);
    return () => window.removeEventListener('keydown', onKeyDown);
  }, [onClose]);

  const effectiveState = isRemoved ? 'removed' : device.state;
  const blockText = describeBlockReason(device.effective_block);
  const disks = device.blocks.filter((b) => !b.is_partition);
  const partitions = device.blocks.filter((b) => b.is_partition);

  const handleSave = async (e: React.FormEvent) => {
    e.preventDefault();
    if (isRemoved) return;
    setSaving(true);
    await onSavePolicy(device.instance_id, { alias, allowed });
    setSaving(false);
  };

  return (
    <div
      className="overlay"
      onClick={(e) => {
        if (e.target === e.currentTarget) onClose();
      }}
    >
      <aside
        className="drawer"
        role="dialog"
        aria-modal="true"
        aria-labelledby="drawer-device-title"
      >
        <div className="section-header">
          <div>
            <h2 id="drawer-device-title" className="section-title">
              {device.display_name}
            </h2>
            <div className="device-card-meta mono">
              {device.vid_pid} · Bus {device.bus_id}
            </div>
          </div>
          <button
            ref={closeBtnRef}
            type="button"
            className="btn"
            onClick={onClose}
            aria-label="상세 창 닫기"
          >
            닫기
          </button>
        </div>

        <div className="toolbar">
          <StatusBadge state={effectiveState} block={device.effective_block} />
          {isRemoved && (
            <span className="banner banner-warn">
              물리적으로 제거된 장치입니다. 정책 및 연결 작업이 비활성화되었습니다.
            </span>
          )}
        </div>

        {blockText && (
          <div className="banner banner-warn" role="status">
            <span>
              <strong>공유 차단 사유:</strong> {blockText}
            </span>
          </div>
        )}

        <section className="card">
          <h3 className="section-title" style={{ marginBottom: '0.75rem' }}>
            물리 USB 식별 정보
          </h3>
          <div className="kv-grid">
            <span className="kv-key">VID:PID</span>
            <span className="mono">{device.vid_pid}</span>

            <span className="kv-key">Bus ID</span>
            <span className="mono">{device.bus_id}</span>

            <span className="kv-key">연결 속도</span>
            <span>{formatSpeed(device.speed_mbps)}</span>

            <span className="kv-key">제조사</span>
            <span>{device.manufacturer ?? '—'}</span>

            <span className="kv-key">제품명</span>
            <span>{device.product ?? '—'}</span>

            <span className="kv-key">시리얼</span>
            <span className="mono">{device.serial ?? '—'}</span>

            <span className="kv-key">커널 드라이버</span>
            <span className="mono">{device.driver ?? '—'}</span>

            <span className="kv-key">장치 인스턴스</span>
            <span className="mono">{device.instance_id}</span>
          </div>
        </section>

        {device.blocks.length > 0 && (
          <section className="card">
            <h3 className="section-title" style={{ marginBottom: '0.75rem' }}>
              저장장치 · 파티션 · 마운트 상태
            </h3>
            <div className="kv-grid">
              <span className="kv-key">디스크</span>
              <span className="mono">
                {disks.length > 0
                  ? disks
                      .map(
                        (d) =>
                          `/dev/${d.name}${d.size_bytes ? ` (${formatBytes(d.size_bytes)})` : ''}`
                      )
                      .join(', ')
                  : '—'}
              </span>

              <span className="kv-key">파티션</span>
              <span className="mono">
                {partitions.length > 0
                  ? partitions
                      .map(
                        (p) =>
                          `/dev/${p.name}${p.size_bytes ? ` (${formatBytes(p.size_bytes)})` : ''}`
                      )
                      .join(', ')
                  : '—'}
              </span>
            </div>

            {device.blocks.flatMap((b) => b.mounts).length > 0 && (
              <div className="table-wrap" style={{ marginTop: '0.75rem' }}>
                <table className="data-table">
                  <thead>
                    <tr>
                      <th>노드</th>
                      <th>파일시스템</th>
                      <th>마운트 경로</th>
                    </tr>
                  </thead>
                  <tbody>
                    {device.blocks
                      .flatMap((b) => b.mounts)
                      .map((m, idx) => (
                        <tr key={`${m.source}-${m.target}-${idx}`}>
                          <td className="mono">/dev/{m.device}</td>
                          <td className="mono">{m.fstype}</td>
                          <td className="mono">
                            {m.target}
                            {m.is_root ? ' (루트)' : ''}
                          </td>
                        </tr>
                      ))}
                  </tbody>
                </table>
              </div>
            )}
          </section>
        )}

        <form className="card" onSubmit={handleSave}>
          <h3 className="section-title" style={{ marginBottom: '0.75rem' }}>
            공유 정책 설정
          </h3>
          <div className="form-field" style={{ marginBottom: '0.75rem' }}>
            <label htmlFor="device-alias-input">장치 별명 (선택)</label>
            <input
              id="device-alias-input"
              className="input"
              type="text"
              value={alias}
              disabled={isRemoved || saving}
              onChange={(e) => setAlias(e.target.value)}
              placeholder={device.product ?? device.vid_pid}
            />
          </div>
          <label style={{ display: 'flex', alignItems: 'center', gap: '0.5rem', marginBottom: '1rem' }}>
            <input
              type="checkbox"
              checked={allowed}
              disabled={isRemoved || saving}
              onChange={(e) => setAllowed(e.target.checked)}
            />
            <span>이 USB 장치 네트워크 공유 허용 (안전 조건 통과 시에만 활성)</span>
          </label>
          <button
            type="submit"
            className="btn btn-primary"
            disabled={isRemoved || saving}
          >
            {saving ? '저장 중...' : '정책 저장'}
          </button>
        </form>
      </aside>
    </div>
  );
}
