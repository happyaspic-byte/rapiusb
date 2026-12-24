export type DeviceLifecycleState =
  | 'discovered'
  | 'available'
  | 'blocked'
  | 'reserved'
  | 'connecting'
  | 'in_use'
  | 'disconnecting'
  | 'recovery'
  | 'removed';

export interface MountEntry {
  device: string;
  source: string;
  target: string;
  fstype: string;
  is_root: boolean;
}

export interface BlockDeviceInfo {
  name: string;
  major: number;
  minor: number;
  is_partition: boolean;
  size_bytes: number | null;
  mounts: MountEntry[];
  in_swap: boolean;
  holders: string[];
}

export type BlockReason =
  | { kind: 'hub' }
  | { kind: 'mounted'; mounts: MountEntry[] }
  | { kind: 'swap_active'; devices: string[] }
  | { kind: 'holders_active'; device: string; holders: string[] }
  | { kind: 'policy_denied'; reason: string }
  | { kind: 'occupied'; session_id: string; client_id: string; client_name: string }
  | { kind: 'recovery_pending'; reason: string }
  | { kind: 'unknown'; detail: string };

export interface SessionSummary {
  session_id: string;
  device_id: string;
  bus_id: string;
  client_id: string;
  client_name: string;
  state: DeviceLifecycleState;
  created_at_ms: number;
  connected_at_ms: number | null;
  last_heartbeat_ms: number;
  bytes_tx: number;
  bytes_rx: number;
}

export interface DeviceView {
  instance_id: string;
  policy_key: string;
  bus_id: string;
  devnum: number;
  vendor_id: number;
  product_id: number;
  vid_pid: string;
  speed_mbps: number;
  device_class: number;
  interface_classes: number[];
  manufacturer: string | null;
  product: string | null;
  serial: string | null;
  driver: string | null;
  is_storage: boolean;
  blocks: BlockDeviceInfo[];
  safety_block: BlockReason | null;
  alias: string | null;
  display_name: string;
  allowed: boolean;
  allowed_client_ids: string[];
  state: DeviceLifecycleState;
  effective_block: BlockReason | null;
  active_session: SessionSummary | null;
  last_seen_ms: number;
}

export type ClientStatus = 'approved' | 'pending' | 'revoked';

export interface ClientRecord {
  client_id: string;
  client_name: string;
  status: ClientStatus;
  created_at_ms: number;
  last_seen_ms: number | null;
}

export interface AuditEvent {
  id: number;
  ts_ms: number;
  level: string;
  kind: string;
  device_id: string | null;
  bus_id: string | null;
  client_id: string | null;
  message: string;
  detail_json: string | null;
}

export interface ServerMetrics {
  cpu_load_1m: number;
  rss_bytes: number;
  cpu_temp_celsius: number | null;
  total_devices: number;
  available_devices: number;
  in_use_devices: number;
  blocked_devices: number;
  active_sessions: number;
  tunnel_bytes_tx: number;
  tunnel_bytes_rx: number;
}

export interface ServerInfoResponse {
  server_id: string;
  boot_id: string;
  server_name: string;
  hostname: string;
  kernel: string;
  version: string;
  backend_mode: string;
  data_port: number;
  discovery_port: number;
  tls_cert_sha256: string;
  tls_cert_pem: string;
  uptime_ms: number;
  metrics: ServerMetrics;
}

export interface ApiErrorBody {
  code: string;
  message: string;
  block_reason?: BlockReason | null;
}

export type WsServerEvent =
  | {
      type: 'snapshot';
      data: {
        server: ServerInfoResponse;
        devices: DeviceView[];
        sessions: SessionSummary[];
        clients: ClientRecord[];
      };
    }
  | { type: 'device_upserted'; data: DeviceView }
  | { type: 'device_removed'; data: { device_id: string; bus_id: string } }
  | { type: 'session_changed'; data: SessionSummary }
  | { type: 'session_ended'; data: { session_id: string; device_id: string; reason: string } }
  | { type: 'client_changed'; data: ClientRecord }
  | { type: 'audit_logged'; data: AuditEvent }
  | { type: 'metrics_updated'; data: ServerMetrics };

/* Desktop Client Daemon DTOs */
export interface DriverStatus {
  ready: boolean;
  backend: string;
  detail: string;
}

export interface SavedServerPublic {
  server_id: string;
  server_name: string;
  api_base_url: string;
  data_host: string;
  data_port: number;
  client_id: string;
  client_status: ClientStatus;
  tls_cert_sha256: string;
  added_at_ms: number;
}

export interface ActiveAttachment {
  attachment_id: string;
  server_id: string;
  server_name: string;
  session_id: string;
  device_id: string;
  policy_key: string;
  bus_id: string;
  display_name: string;
  vid_pid: string;
  speed_mbps: number;
  virtual_port: number;
  connected_at_ms: number;
}

export interface DiscoveredServer {
  server_id: string;
  server_name: string;
  host: string;
  api_port: number;
  api_base_url: string;
  data_port: number;
  tls_cert_sha256: string;
  already_registered: boolean;
}

export interface ServerReachability {
  server_id: string;
  server_name: string;
  api_base_url: string;
  client_status: ClientStatus;
  reachable: boolean;
  error_message: string | null;
}

export interface ClientDeviceItem {
  server_id: string;
  server_name: string;
  device: DeviceView;
  is_favorite: boolean;
  local_attachment: ActiveAttachment | null;
}

export interface ClientDevicesResponse {
  servers: ServerReachability[];
  devices: ClientDeviceItem[];
}

export interface ClientStatusResponse {
  os: string;
  client_name: string;
  driver: DriverStatus;
  servers: SavedServerPublic[];
  attachments: ActiveAttachment[];
  favorites: string[];
}

export type WsClientEvent =
  | { type: 'snapshot'; data: ClientStatusResponse }
  | { type: 'changed'; data: ClientStatusResponse }
  | { type: 'notification'; data: { level: string; message: string } };
