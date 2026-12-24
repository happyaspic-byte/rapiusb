import { useCallback, useEffect, useState } from 'react';
import type {
  ApiErrorBody,
  ClientDeviceItem,
  ClientDevicesResponse,
  ClientStatusResponse,
  DiscoveredServer,
  ServerReachability,
  WsClientEvent,
} from '../types';

export function useDesktopState() {
  const [status, setStatus] = useState<ClientStatusResponse | null>(null);
  const [devices, setDevices] = useState<ClientDeviceItem[]>([]);
  const [reachability, setReachability] = useState<ServerReachability[]>([]);
  const [daemonOnline, setDaemonOnline] = useState(true);
  const [busyDeviceId, setBusyDeviceId] = useState<string | null>(null);
  const [banner, setBanner] = useState<{
    level: 'info' | 'warn' | 'error';
    text: string;
  } | null>(null);

  const clientFetch = useCallback(async (path: string, init?: RequestInit) => {
    const headers = new Headers(init?.headers ?? {});
    headers.set('X-Rapiusb-Client', '1');
    if (init?.body && !headers.has('Content-Type')) {
      headers.set('Content-Type', 'application/json');
    }
    return fetch(path, { ...init, headers });
  }, []);

  const readErr = async (res: Response): Promise<string> => {
    try {
      const b = (await res.json()) as ApiErrorBody;
      return b.message || `오류 (HTTP ${res.status})`;
    } catch {
      return `오류 (HTTP ${res.status})`;
    }
  };

  const refreshDevices = useCallback(async () => {
    try {
      const [stRes, devRes] = await Promise.all([
        fetch('/client-api/v1/status'),
        fetch('/client-api/v1/devices'),
      ]);
      if (stRes.ok) {
        setStatus((await stRes.json()) as ClientStatusResponse);
        setDaemonOnline(true);
      }
      if (devRes.ok) {
        const payload = (await devRes.json()) as ClientDevicesResponse;
        setDevices(payload.devices);
        setReachability(payload.servers);
      }
    } catch {
      setDaemonOnline(false);
    }
  }, []);

  useEffect(() => {
    void refreshDevices();
    const poll = window.setInterval(() => void refreshDevices(), 1500);
    return () => window.clearInterval(poll);
  }, [refreshDevices]);

  useEffect(() => {
    let cancelled = false;
    let ws: WebSocket | null = null;
    let timer: number | null = null;

    const connect = () => {
      if (cancelled) return;
      const proto = window.location.protocol === 'https:' ? 'wss:' : 'ws:';
      ws = new WebSocket(`${proto}//${window.location.host}/client-api/v1/stream`);

      ws.onopen = () => setDaemonOnline(true);

      ws.onmessage = (msg) => {
        try {
          const ev = JSON.parse(String(msg.data)) as WsClientEvent;
          if (ev.type === 'snapshot' || ev.type === 'changed') {
            setStatus(ev.data);
            void refreshDevices();
          } else if (ev.type === 'notification') {
            const level =
              ev.data.level === 'error'
                ? 'error'
                : ev.data.level === 'warn'
                ? 'warn'
                : 'info';
            setBanner({ level, text: ev.data.message });
          }
        } catch {
          // ignore
        }
      };

      ws.onclose = () => {
        setDaemonOnline(false);
        if (!cancelled) {
          timer = window.setTimeout(connect, 1200);
        }
      };

      ws.onerror = () => ws?.close();
    };

    connect();
    return () => {
      cancelled = true;
      if (timer != null) window.clearTimeout(timer);
      ws?.close();
    };
  }, [refreshDevices]);

  const discover = async (extraPort?: number): Promise<DiscoveredServer[]> => {
    const body = extraPort ? JSON.stringify({ ports: [extraPort, 8422] }) : JSON.stringify({});
    const res = await clientFetch('/client-api/v1/discover', {
      method: 'POST',
      body,
    });
    if (!res.ok) {
      setBanner({ level: 'error', text: await readErr(res) });
      return [];
    }
    return (await res.json()) as DiscoveredServer[];
  };

  const addServer = async (params: {
    api_base_url: string;
    client_name?: string;
    pairing_code?: string;
    client_token?: string;
    expected_tls_sha256?: string;
  }): Promise<boolean> => {
    const res = await clientFetch('/client-api/v1/servers', {
      method: 'POST',
      body: JSON.stringify(params),
    });
    if (!res.ok) {
      setBanner({ level: 'error', text: await readErr(res) });
      return false;
    }
    await refreshDevices();
    setBanner({ level: 'info', text: 'RapiUSB 서버가 등록되었습니다.' });
    return true;
  };

  const refreshServerApproval = async (serverId: string) => {
    const res = await clientFetch(`/client-api/v1/servers/${encodeURIComponent(serverId)}/refresh`, {
      method: 'POST',
    });
    if (!res.ok) {
      setBanner({ level: 'error', text: await readErr(res) });
      return;
    }
    await refreshDevices();
  };

  const removeServer = async (serverId: string) => {
    const res = await clientFetch(`/client-api/v1/servers/${encodeURIComponent(serverId)}`, {
      method: 'DELETE',
    });
    if (!res.ok) {
      setBanner({ level: 'error', text: await readErr(res) });
      return;
    }
    await refreshDevices();
  };

  const connectDevice = async (serverId: string, deviceId: string) => {
    setBusyDeviceId(deviceId);
    try {
      const res = await clientFetch('/client-api/v1/connect', {
        method: 'POST',
        body: JSON.stringify({ server_id: serverId, device_id: deviceId }),
      });
      if (!res.ok) {
        setBanner({ level: 'error', text: await readErr(res) });
        return;
      }
      await refreshDevices();
    } finally {
      setBusyDeviceId(null);
    }
  };

  const disconnectDevice = async (attachmentId: string, deviceId: string) => {
    setBusyDeviceId(deviceId);
    try {
      const res = await clientFetch('/client-api/v1/disconnect', {
        method: 'POST',
        body: JSON.stringify({ attachment_id: attachmentId }),
      });
      if (!res.ok) {
        setBanner({ level: 'error', text: await readErr(res) });
        return;
      }
      await refreshDevices();
    } finally {
      setBusyDeviceId(null);
    }
  };

  const toggleFavorite = async (policyKey: string, favorite: boolean) => {
    await clientFetch('/client-api/v1/favorites', {
      method: 'POST',
      body: JSON.stringify({ policy_key: policyKey, favorite }),
    });
    await refreshDevices();
  };

  return {
    status,
    devices,
    reachability,
    daemonOnline,
    busyDeviceId,
    banner,
    clearBanner: () => setBanner(null),
    refreshDevices,
    discover,
    addServer,
    refreshServerApproval,
    removeServer,
    connectDevice,
    disconnectDevice,
    toggleFavorite,
  };
}
