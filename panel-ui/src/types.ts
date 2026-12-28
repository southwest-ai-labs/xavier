export type ThreadSummary = {
  id: string;
  title: string;
  created_at: string;
  updated_at: string;
  last_preview: string;
  message_count: number;
};

export type PanelMessage = {
  id: string;
  role: string;
  plain_text: string;
  openui_lang?: string | null;
  created_at: string;
  status?: "sending" | "sent" | "failed";
  error?: string;
  metadata?:
    | {
        confidence?: number;
        timings?: {
          system1_ms: number;
          system2_ms: number;
          system3_ms: number;
          total_ms: number;
        };
        components?: string[];
        rules?: string[];
        documents?: number;
        evidence?: number;
        provider?: string;
      }
    | string;
};

export type Bookmark = {
  id: string;
  title: string;
  url: string;
  metadata: Record<string, unknown>;
  created_at: string;
};

export type Widget = {
  id: string;
  type: string;
  config: Record<string, unknown>;
  x: number;
  y: number;
  w: number;
  h: number;
  created_at: string;
};

export interface GraphNode {
  id: string;
  label: string;
  type: "organization" | "project" | "subproject" | "session";
  description: string;
  parentId?: string;
  date?: string;
  milestone?: string;
  reason?: string;
  relatedFiles?: string[];
  decisions?: string[];
  commits?: string[];
  iterations?: string[];
}

export interface GraphLink {
  source: string;
  target: string;
  relation: string;
}

export interface GraphData {
  nodes: GraphNode[];
  links: GraphLink[];
}

export type BackendGraphData = {
  id: string;
  name: string;
  data: GraphData;
  created_at: string;
};

export type OnboardingSuggestions = {
  os: string;
  tools: { name: string; installed: boolean; version?: string }[];
  workspace: { project_type: string; indicators: string[] };
  recommendations: string[];
};

export type ThreadDetail = {
  thread: ThreadSummary;
  messages: PanelMessage[];
};

export type PanelChatResponse = {
  thread: ThreadSummary;
  messages: PanelMessage[];
};

export interface BookmarkArtifact {
  id: string;
  title: string;
  description?: string;
  type: "file" | "memory" | "document" | "agent" | string;
  url?: string;
  addedAt?: string;
  date?: string;
  category?: string;
}

export interface CanvasWidget {
  id: string;
  artifact: BookmarkArtifact;
  position: { x: number; y: number };
}

export interface MemoryEntry {
  id: string;
  content: string;
  kind: string;
  priority: string;
  source: string;
  created_at: string;
}

export interface User {
  id: string;
  email: string;
  name: string;
  role: "admin" | "user" | "readonly" | "operator";
  api_key?: string;
  created_at: number;
  updated_at: number;
}

export interface AuthState {
  user: User | null;
  /** Session credential for panel/* calls — always the operator's JWT (accessToken), sourced
   *  purely from the /auth session. Never a build-time env var baked into the JS bundle. */
  token: string | null;
  /** Operator JWT (`/auth/*` access_token), always populated after login. Required for
   *  bearer-header calls such as `/auth/2fa/setup` and `/auth/2fa/verify`. */
  accessToken: string | null;
  refreshToken: string | null;
  isAuthenticated: boolean;
  requires2FA: boolean;
  /** Backup codes returned by the most recent `/auth/2fa/setup` call, held in memory only
   *  long enough for `BackupCodesPage` to display them once; cleared once acknowledged. */
  pendingBackupCodes: string[] | null;

  login: (
    email: string,
    password: string,
    totpCode?: string,
    turnstileToken?: string,
  ) => Promise<void>;
  logout: () => Promise<void>;
  register: (email: string, name: string, password: string) => Promise<void>;
  refreshSession: () => Promise<void>;
  setPendingBackupCodes: (codes: string[] | null) => void;
}

export interface Agent {
  id: string;
  name: string;
  status: "running" | "stopped" | "error";
  last_seen: string;
  metadata?: Record<string, unknown>;
}

export interface ApiTokenMetadata {
  id: string;
  name: string;
  partial_hash: string;
  scopes: string[];
  expires_at?: string | null;
  created_at: string;
  last_used_at?: string | null;
  paused: boolean;
}

export interface ClientMemoryCount {
  client_name: string;
  token_id?: string | null;
  created_count: number;
  accessed_count: number;
}

export interface MemoryAccessLogEntry {
  id: number;
  memory_id: string;
  client_name: string;
  token_id?: string | null;
  access_type: "read" | "search" | string;
  accessed_at: string;
}

export interface ClientMemoryFilter {
  clientName: string;
  tokenId?: string | null;
  mode: "created" | "accessed";
}

export type MeshRole = "admin" | "editor" | "reader";

export type ClearanceLevel =
  | "unclassified"
  | "confidential"
  | "secret"
  | "top_secret";

export interface MeshPeer {
  node_id: string;
  alias?: string;
  endpoint_url: string;
  role: MeshRole;
  clearance: ClearanceLevel;
  last_seen_at: number | null;
  sync_enabled: boolean;
}

export interface MeshStatus {
  peers: MeshPeer[];
  local_node_id: string;
}

export interface PairingCodeResponse {
  code: string;
  secret: string;
}

/** Token-free lease view from `GET /secrets/leases`. `lease_id` is opaque. */
export interface SecretLease {
  lease_id: string;
  secret_name: string;
  agent_id: string;
  created_at: string;
  expires_at: string;
}

/** Audit row from `GET /secrets/history`; names its lease by `lease_id` only. */
export interface SecretAuditLog {
  id: number | string;
  event_type: "LEND" | "REVOKE" | string;
  timestamp: string;
  agent_id: string;
  lease_id: string;
  secret_id?: string | null;
  reason?: string | null;
}

export type OperationMode = "local" | "cloud" | "degraded";

export interface ProviderStatusResponse {
  active: string;
  strategy?: string;
  fallback_chain?: string[];
  mode?:
    | OperationMode
    | "local-healthy"
    | "local-degraded"
    | "cloud-fallback"
    | "disabled"
    | string;
  local_reachable?: boolean;
}
