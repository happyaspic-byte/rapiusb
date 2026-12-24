import type { BlockReason, DeviceLifecycleState } from '../types';
import { AlertIcon, CheckIcon, LinkIcon, LockIcon } from './Icons';

export function describeBlockReason(reason: BlockReason | null | undefined): string {
  if (!reason) return '';
  switch (reason.kind) {
    case 'hub':
      return 'USB 허브 장치 (공유 대상 아님)';
    case 'mounted': {
      const details = reason.mounts
        .map((m) => `${m.source} → ${m.target}${m.is_root ? ' (루트)' : ''} [${m.fstype}]`)
        .join(', ');
      return `Pi에서 사용 중 (로컬 마운트: ${details})`;
    }
    case 'swap_active':
      return `Pi 스왑 활성 중 (${reason.devices.join(', ')})`;
    case 'holders_active':
      return `상위 스토리지 계층(RAID/LVM/암호화) 사용 중 (/dev/${reason.device}: ${reason.holders.join(', ')})`;
    case 'policy_denied':
      return `정책 차단 · ${reason.reason}`;
    case 'occupied':
      return `'${reason.client_name}'에서 사용 중`;
    case 'recovery_pending':
      return `복구 검증 중 · ${reason.reason}`;
    case 'unknown':
      return `판정 불명 · ${reason.detail}`;
  }
}

export function formatSpeed(mbps: number): string {
  if (mbps >= 1000 && mbps % 1000 === 0) {
    return `${mbps / 1000} Gbps (${mbps} Mbit/s)`;
  }
  return `${mbps} Mbit/s`;
}

export function formatBytes(bytes: number | null | undefined): string {
  if (bytes == null) return '—';
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KiB`;
  if (bytes < 1024 * 1024 * 1024) return `${(bytes / (1024 * 1024)).toFixed(1)} MiB`;
  return `${(bytes / (1024 * 1024 * 1024)).toFixed(2)} GiB`;
}

export function formatElapsed(sinceMs: number | null | undefined, nowMs: number): string {
  if (!sinceMs) return '00:00:00';
  const totalSec = Math.max(0, Math.floor((nowMs - sinceMs) / 1000));
  const hh = String(Math.floor(totalSec / 3600)).padStart(2, '0');
  const mm = String(Math.floor((totalSec % 3600) / 60)).padStart(2, '0');
  const ss = String(totalSec % 60).padStart(2, '0');
  return `${hh}:${mm}:${ss}`;
}

export function StatusBadge({
  state,
  block,
}: {
  state: DeviceLifecycleState;
  block?: BlockReason | null;
}) {
  if (state === 'available') {
    return (
      <span className="badge badge-success">
        <CheckIcon /> 사용 가능
      </span>
    );
  }
  if (state === 'in_use') {
    return (
      <span className="badge badge-info">
        <LinkIcon /> 사용 중
      </span>
    );
  }
  if (state === 'reserved' || state === 'connecting') {
    return (
      <span className="badge badge-info">
        <LinkIcon /> 연결 중
      </span>
    );
  }
  if (state === 'disconnecting') {
    return (
      <span className="badge badge-warning">
        <AlertIcon /> 해제 중
      </span>
    );
  }
  if (state === 'recovery') {
    return (
      <span className="badge badge-warning">
        <AlertIcon /> 복구 중
      </span>
    );
  }
  if (state === 'removed') {
    return (
      <span className="badge badge-neutral">
        <AlertIcon /> 장치 제거됨
      </span>
    );
  }
  if (block?.kind === 'mounted') {
    return (
      <span className="badge badge-warning">
        <LockIcon /> 마운트 차단
      </span>
    );
  }
  if (block?.kind === 'unknown') {
    return (
      <span className="badge badge-danger">
        <AlertIcon /> 판정 불명
      </span>
    );
  }
  return (
    <span className="badge badge-warning">
      <LockIcon /> 공유 차단
    </span>
  );
}
