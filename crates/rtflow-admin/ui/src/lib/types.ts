export interface SessionView {
  authenticated: boolean;
  title: string;
  username: string;
  csrf: string;
  readonly: boolean;
  version: string;
  features: string[];
}

export interface Overview {
  uptime_seconds: number;
  mounts: number;
  publishers: number;
  subscribers: number;
  accepted_frames: number;
  dropped_frames: number;
  rtp_packets: number;
  rtp_octets: number;
  vods: number;
}

export interface TrackView {
  kind: string;
  codec: string;
  width?: number | null;
  height?: number | null;
  frame_rate?: string | null;
  channels?: number | null;
  sample_rate: number;
}

export interface StreamView {
  path: string;
  name: string;
  publisher: boolean;
  proxy?: boolean;
  playable?: boolean;
  subscribers: number;
  accepted_frames: number;
  dropped_frames: number;
  rtp_packets: number;
  rtp_octets: number;
  video: TrackView | null;
  audio: TrackView | null;
  protocols: string[];
  hls_url: string;
  ll_hls_url: string;
  dash_url: string;
  dash_ll_url: string;
  webrtc_url: string;
  rtsp_url: string;
  rtmp_url: string;
  ice_servers: unknown[];
}

export interface StreamsWindow {
  items: StreamView[];
  total: number;
  live_total: number;
}

export interface SystemView {
  version: string;
  title: string;
  readonly: boolean;
  uptime_seconds: number;
  features: string[];
  mounts: number;
  base_path: string;
  hls_prefix: string;
  rtmp_base: string;
  rtsp_base: string;
}

export interface StorageView {
  schema_version: number;
  bytes: number;
}

export interface ConfigView {
  toml: string;
  schema_version: number;
}

export interface ConfigJsonView {
  config: Record<string, unknown> | null;
}

export interface SchemaSection {
  name: string;
  fields: { name: string; type?: string; default?: unknown }[];
}

export interface ReloadReport {
  applied: string[];
  restart_required: string[];
  error?: string | null;
  finished_at_unix_ms: number;
}

export interface VodStatus {
  id: string;
  title: string;
  duration_seconds: number;
  playlist: string;
  dash: string;
  plays: number;
  cached: boolean;
  cache_bytes: number;
  rtsp: string | null;
  created_at?: number;
  recorded_at?: number;
  recording_path?: string;
}

export interface VodsWindow {
  items: VodStatus[];
  total: number;
}

export interface PathRecord {
  name: string;
  enabled: boolean;
  publish: boolean;
  read: boolean;
  record: boolean;
  hls: boolean;
  dash: boolean;
  flv: boolean;
  webrtc: boolean;
  max_readers: number;
  tenant: string | null;
  labels: Record<string, string>;
  metadata: Record<string, unknown> | null;
  source: string;
  created_at: number;
  updated_at: number;
  expires_at: number | null;
  revision: number;
}

export interface KeyStatus {
  kid: string;
  name: string;
  roles: string[];
  protocols: string[];
  paths: string[];
  enabled: boolean;
  max_connections: number;
  created_at: number;
  expires_at: number;
}

export interface UpstreamEndpoint {
  url: string;
  transport: string;
  username?: string | null;
  password?: string | null;
  // Read view exposes *_ms numbers; write API expects humantime strings.
  request_timeout_ms?: number;
  media_idle_timeout_ms?: number;
  request_timeout?: string;
  media_idle_timeout?: string;
}

export interface ProxyOutputs {
  read: boolean;
  hls: boolean;
  dash: boolean;
  flv: boolean;
  webrtc: boolean;
  record: boolean;
  max_readers: number;
}

export interface ProxySchedule {
  days: string[];
  start: string;
  end: string;
}

export interface ProxyMount {
  path: string;
  enabled?: boolean;
  mode: string;
  idle_grace_ms?: number | null;
  description_refresh_ms?: number | null;
  managed?: boolean;
  outputs?: ProxyOutputs | null;
  schedule?: ProxySchedule | null;
  upstreams: UpstreamEndpoint[];
  revision?: number;
}

export interface ProxyStatus {
  path: string;
  state: string;
  subscribers: number;
  tracks: number;
  upstream: string;
  attempts: number;
  bytes?: number;
  retry_in_ms: number | null;
  last_error: string | null;
  schedule: ProxySchedule | null;
  recording: RecordingStatus | null;
}

export interface RecordingStatus {
  path: string;
  active: boolean;
  started_at?: number;
  segments: number;
  bytes: number;
  dropped: number;
  directory: string;
  last_error: string | null;
}

export interface SrtEndpoint {
  id: string;
  name: string;
  revision: number;
  role: string;
  direction: string;
  enabled: boolean;
  remote: string;
  stream_id: string | null;
  mount: string | null;
  pbkeylen: number;
  latency_ms: number | null;
  connected: boolean;
  encrypted?: boolean;
  bytes?: number;
  rtt_us?: number;
  last_error?: string | null;
}

export interface AuditEvent {
  ts: number;
  action: string;
  result: string;
  category?: string;
  user: string | null;
  role: string | null;
  protocol: string | null;
  path: string | null;
  key_id: string | null;
  peer: string | null;
  detail: string | null;
}

export interface AuditWindow {
  enabled: boolean;
  events: AuditEvent[];
  total: number;
  limit: number;
  offset: number;
}

export interface HaMember {
  node_id: string;
  base_url: string;
  host: string;
  active: boolean;
  rtsp_port: number;
  sessions_active: number;
  version: number;
  term: number;
  epoch: number;
  last_seen_secs_ago: number;
  mounts: string[];
}

export interface HaStatus {
  ha_enabled: boolean;
  ha_role: string;
  mode: string;
  node_id: string;
  publish_active: boolean;
  heartbeat_version: number;
  term: number;
  quorum: boolean | null;
  members: HaMember[];
}

export interface TestJobView {
  id: number;
  kind: string;
  mount: string;
  state: string;
  pid: number | null;
  started_ms: number;
  duration_secs: number;
  exit_code: number | null;
  urls: { rtsp?: string };
  stderr: string[];
}

export interface TestingView {
  enabled: boolean;
  ffmpeg: { available: boolean; version?: string; error?: string };
  max_jobs: number;
  default_duration_secs: number;
  max_duration_secs: number;
  jobs: TestJobView[];
}
