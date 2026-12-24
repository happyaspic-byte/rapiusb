import { useCallback, useEffect, useRef, useState } from 'react';
import type {
  ApiErrorBody,
  AuditEvent,
  ClientRecord,
  ClientStatus,
  DeviceView,
  ServerInfoResponse,
  SessionSummary,
  WsServerEvent,
} from '../types';

const TOKEN_KEY = 'rapiusb.adminToken';

export interface AdminState {
  token: string;
  authenticated: boolean;
  loading: boolean;
  wsConnected: boolean;
  authError: string | null;
  actionBanner: { level: 'info' | 'warn' | 'error'; text: string } | null;
  server: ServerInfoResponse | null;
  devices: DeviceView[];
  sessions: SessionSummary[];
  clients: ClientRecord[];
  events: AuditEvent[];
  removedSelectedIds: Record<string, boolean>;
  submitToken: (rawToken: string) => Promise<void>;
  logout: () => void;
  clearBanner: () => void;
  refreshAll: () => Promise<void>;
  updateDevicePolicy: (
    deviceId: string,
    patch: { alias?: string; allowed?: boolean; allowed_client_ids?: string[] }
  ) => Promise<boolean>;
  forceReleaseSession: (sessionId: string) => Promise<void>;
  createClient: (name: string, approved: boolean) => Promise<string | null>;
  setClientStatus: (clientId: string, status: ClientStatus) => Promise<void>;
  removeClient: (clientId: string) => Promise<void>;
  updateServerName: (serverName: string) => Promise<void>;
  loadEvents: (query?: string, kind?: string) => Promise<void>;
  exportEventsCsvUrl: () => string;
}

export function useAdminState(): AdminState {
  const [token, setToken] = useState<string>(() => window.sessionStorage.getItem(TOKEN_KEY) ?? '');
  const [authenticated, setAuthenticated] = useState(false);
  const [loading, setLoading] = useState(false);
  const [wsConnected, setWsConnected] = useState(false);
  const [authError, setAuthError] = useState<string | null>(null);
  const [actionBanner, setActionBanner] = useState<{
    level: 'info' | 'warn' | 'error';
    text: string;
  } | null>(null);

  const [server, setServer] = useState<ServerInfoResponse | null>(null);
  const [devices, setDevices] = useState<DeviceView[]>([]);
  const [sessions, setSessions] = useState<SessionSummary[]>([]);
  const [clients, setClients] = useState<ClientRecord[]>([]);
  const [events, setEvents] = useState<AuditEvent[]>([]);
  const [removedSelectedIds, setRemovedSelectedIds] = useState<Record<string, boolean>>({});

  const bootIdRef = useRef<string | null>(null);

  const apiFetch = useCallback(
    async (path: string, authToken: string, init?: RequestInit): Promise<Response> => {
      const headers = new Headers(init?.headers ?? {});
      headers.set('Authorization', `Bearer ${authToken}`);
      if (init?.body && !headers.has('Content-Type')) {
        headers.set('Content-Type', 'application/json');
      }
      return fetch(path, { ...init, headers });
    },
    []
  );

  const parseError = async (res: Response): Promise<string> => {
    try {
      const body = (await res.json()) as ApiErrorBody;
      return body.message || `요청 실패 (HTTP ${res.status})`;
    } catch {
      return `요청 실패 (HTTP ${res.status})`;
    }
  };

  const fetchAllWithToken = useCallback(
    async (candidateToken: string) => {
      const trimmed = candidateToken.trim();
      if (!trimmed) {
        setAuthenticated(false);
        return;
      }
      setLoading(true);
      try {
        const srvRes = await apiFetch('/api/v1/server', trimmed);
        if (srvRes.status === 401) {
          setAuthenticated(false);
          setAuthError('유효하지 않은 인증 토큰입니다.');
          return;
        }
        if (srvRes.status === 403) {
          const msg = await parseError(srvRes);
          setAuthenticated(false);
          setAuthError(`접근 거부 (403): ${msg}`);
          return;
        }
        if (!srvRes.ok) {
          setActionBanner({ level: 'error', text: await parseError(srvRes) });
          return;
        }

        const srvInfo = (await srvRes.json()) as ServerInfoResponse;
        if (bootIdRef.current && bootIdRef.current !== srvInfo.boot_id) {
          setActionBanner({
            level: 'info',
            text: '서버 재시작이 감지되어 최신 상태로 다시 동기화했습니다.',
          });
        }
        bootIdRef.current = srvInfo.boot_id;
        setServer(srvInfo);

        const [devRes, sesRes, cliRes, evRes] = await Promise.all([
          apiFetch('/api/v1/devices', trimmed),
          apiFetch('/api/v1/sessions', trimmed),
          apiFetch('/api/v1/clients', trimmed),
          apiFetch('/api/v1/events?limit=200', trimmed),
        ]);

        if (devRes.ok) setDevices((await devRes.json()) as DeviceView[]);
        if (sesRes.ok) setSessions((await sesRes.json()) as SessionSummary[]);
        if (cliRes.ok) {
          setClients((await cliRes.json()) as ClientRecord[]);
        } else if (cliRes.status === 403) {
          setActionBanner({
            level: 'warn',
            text: '현재 클라이언트 토큰으로 접속 중입니다. 정책·클라이언트·감사 로그 관리는 관리자 토큰이 필요합니다.',
          });
        }
        if (evRes.ok) setEvents((await evRes.json()) as AuditEvent[]);

        window.sessionStorage.setItem(TOKEN_KEY, trimmed);
        setToken(trimmed);
        setAuthError(null);
        setAuthenticated(true);
      } catch {
        setActionBanner({
          level: 'error',
          text: 'RapiUSB 서버에 연결할 수 없습니다. 네트워크 및 서비스 상태를 확인하세요.',
        });
      } finally {
        setLoading(false);
      }
    },
    [apiFetch]
  );

  useEffect(() => {
    if (token) {
      void fetchAllWithToken(token);
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  useEffect(() => {
    if (!authenticated || !token) {
      setWsConnected(false);
      return;
    }

    let cancelled = false;
    let ws: WebSocket | null = null;
    let retryTimer: number | null = null;
    let attempt = 0;

    const connect = () => {
      if (cancelled) return;
      const proto = window.location.protocol === 'https:' ? 'wss:' : 'ws:';
      const url = `${proto}//${window.location.host}/api/v1/stream?token=${encodeURIComponent(token)}`;
      ws = new WebSocket(url);

      ws.onopen = () => {
        attempt = 0;
        setWsConnected(true);
      };

      ws.onmessage = (msg) => {
        try {
          const ev = JSON.parse(String(msg.data)) as WsServerEvent;
          switch (ev.type) {
            case 'snapshot': {
              if (bootIdRef.current && bootIdRef.current !== ev.data.server.boot_id) {
                setActionBanner({
                  level: 'info',
                  text: '서버 재시작이 감지되어 최신 상태로 다시 동기화했습니다.',
                });
              }
              bootIdRef.current = ev.data.server.boot_id;
              setServer(ev.data.server);
              setDevices(ev.data.devices);
              setSessions(ev.data.sessions);
              if (ev.data.clients.length > 0) setClients(ev.data.clients);
              break;
            }
            case 'device_upserted': {
              const incoming = ev.data;
              setDevices((prev) => {
                const filtered = prev.filter((d) => d.instance_id !== incoming.instance_id);
                const merged = [...filtered, incoming];
                merged.sort((a, b) => a.bus_id.localeCompare(b.bus_id));
                return merged;
              });
              break;
            }
            case 'device_removed': {
              setRemovedSelectedIds((prev) => ({ ...prev, [ev.data.device_id]: true }));
              setDevices((prev) => prev.filter((d) => d.instance_id !== ev.data.device_id));
              break;
            }
            case 'session_changed': {
              const s = ev.data;
              setSessions((prev) => {
                const rest = prev.filter((x) => x.session_id !== s.session_id);
                return [...rest, s];
              });
              break;
            }
            case 'session_ended': {
              setSessions((prev) => prev.filter((x) => x.session_id !== ev.data.session_id));
              break;
            }
            case 'client_changed': {
              const c = ev.data;
              setClients((prev) => {
                const rest = prev.filter((x) => x.client_id !== c.client_id);
                return [c, ...rest];
              });
              break;
            }
            case 'audit_logged': {
              setEvents((prev) => [ev.data, ...prev].slice(0, 200));
              break;
            }
            case 'metrics_updated': {
              setServer((prev) => (prev ? { ...prev, metrics: ev.data } : prev));
              break;
            }
          }
        } catch {
          // ignore malformed event frame
        }
      };

      ws.onclose = () => {
        setWsConnected(false);
        if (!cancelled) {
          const delay = Math.min(5000, 400 * Math.pow(1.6, attempt));
          attempt += 1;
          retryTimer = window.setTimeout(connect, delay);
        }
      };

      ws.onerror = () => {
        ws?.close();
      };
    };

    connect();

    return () => {
      cancelled = true;
      if (retryTimer != null) window.clearTimeout(retryTimer);
      ws?.close();
    };
  }, [authenticated, token]);

  const submitToken = async (rawToken: string) => {
    await fetchAllWithToken(rawToken);
  };

  const logout = () => {
    window.sessionStorage.removeItem(TOKEN_KEY);
    setToken('');
    setAuthenticated(false);
    setServer(null);
    setDevices([]);
    setSessions([]);
    setClients([]);
    setEvents([]);
  };

  const updateDevicePolicy = async (
    deviceId: string,
    patch: { alias?: string; allowed?: boolean; allowed_client_ids?: string[] }
  ): Promise<boolean> => {
    const res = await apiFetch(`/api/v1/devices/${encodeURIComponent(deviceId)}/policy`, token, {
      method: 'PATCH',
      body: JSON.stringify(patch),
    });
    if (!res.ok) {
      setActionBanner({ level: 'error', text: await parseError(res) });
      return false;
    }
    const updated = (await res.json()) as DeviceView;
    setDevices((prev) =>
      prev
        .map((d) => (d.instance_id === updated.instance_id ? updated : d))
        .sort((a, b) => a.bus_id.localeCompare(b.bus_id))
    );
    setActionBanner({ level: 'info', text: '장치 공유 정책이 저장되었습니다.' });
    return true;
  };

  const forceReleaseSession = async (sessionId: string) => {
    const res = await apiFetch(`/api/v1/sessions/${encodeURIComponent(sessionId)}`, token, {
      method: 'DELETE',
    });
    if (!res.ok) {
      setActionBanner({ level: 'error', text: await parseError(res) });
      return;
    }
    setActionBanner({ level: 'info', text: '세션을 안전 해제했습니다.' });
  };

  const createClient = async (name: string, approved: boolean): Promise<string | null> => {
    const res = await apiFetch('/api/v1/clients', token, {
      method: 'POST',
      body: JSON.stringify({ client_name: name, approved }),
    });
    if (!res.ok) {
      setActionBanner({ level: 'error', text: await parseError(res) });
      return null;
    }
    const data = (await res.json()) as { client: ClientRecord; client_token: string };
    setClients((prev) => [data.client, ...prev.filter((c) => c.client_id !== data.client.client_id)]);
    return data.client_token;
  };

  const setClientStatus = async (clientId: string, status: ClientStatus) => {
    const res = await apiFetch(`/api/v1/clients/${encodeURIComponent(clientId)}`, token, {
      method: 'PATCH',
      body: JSON.stringify({ status }),
    });
    if (!res.ok) {
      setActionBanner({ level: 'error', text: await parseError(res) });
      return;
    }
    const updated = (await res.json()) as ClientRecord;
    setClients((prev) => prev.map((c) => (c.client_id === updated.client_id ? updated : c)));
  };

  const removeClient = async (clientId: string) => {
    const res = await apiFetch(`/api/v1/clients/${encodeURIComponent(clientId)}`, token, {
      method: 'DELETE',
    });
    if (!res.ok) {
      setActionBanner({ level: 'error', text: await parseError(res) });
      return;
    }
    setClients((prev) => prev.filter((c) => c.client_id !== clientId));
  };

  const updateServerName = async (serverName: string) => {
    const res = await apiFetch('/api/v1/server', token, {
      method: 'PATCH',
      body: JSON.stringify({ server_name: serverName }),
    });
    if (!res.ok) {
      setActionBanner({ level: 'error', text: await parseError(res) });
      return;
    }
    setServer((await res.json()) as ServerInfoResponse);
    setActionBanner({ level: 'info', text: '서버 표시 이름이 저장되었습니다.' });
  };

  const loadEvents = async (query?: string, kind?: string) => {
    const params = new URLSearchParams({ limit: '200' });
    if (query?.trim()) params.set('query', query.trim());
    if (kind?.trim()) params.set('kind', kind.trim());
    const res = await apiFetch(`/api/v1/events?${params.toString()}`, token);
    if (!res.ok) {
      setActionBanner({ level: 'error', text: await parseError(res) });
      return;
    }
    setEvents((await res.json()) as AuditEvent[]);
  };

  const exportEventsCsvUrl = () =>
    `/api/v1/events?format=csv&limit=1000&token=${encodeURIComponent(token)}`;

  return {
    token,
    authenticated,
    loading,
    wsConnected,
    authError,
    actionBanner,
    server,
    devices,
    sessions,
    clients,
    events,
    removedSelectedIds,
    submitToken,
    logout,
    clearBanner: () => setActionBanner(null),
    refreshAll: () => fetchAllWithToken(token),
    updateDevicePolicy,
    forceReleaseSession,
    createClient,
    setClientStatus,
    removeClient,
    updateServerName,
    loadEvents,
    exportEventsCsvUrl,
  };
}
