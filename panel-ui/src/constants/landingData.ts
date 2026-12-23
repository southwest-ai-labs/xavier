export interface FeatureItem {
  id: string;
  name: string;
  category: "core" | "search" | "code-graph" | "cognitive" | "security" | "integration" | "skills" | "experimental";
  tier: "v1_core" | "experimental_opt_in";
  status: "stable" | "active" | "deferred";
  description: string;
  cargoFeature?: string;
}

export interface RoadmapMilestone {
  phase: string;
  version: string;
  titleKey: string;
  descKey: string;
  statusKey: string;
  statusType: "completed" | "active" | "in_progress";
  highlights: string[];
}

export interface ToolItem {
  name: string;
  category: "memory" | "codegraph" | "context" | "security" | "wiki" | "pageindex" | "telecom";
  description: string;
  params: string;
  transports: string[];
}

export const CANONICAL_ROADMAP: RoadmapMilestone[] = [
  {
    phase: "01",
    version: "v0.1.0",
    titleKey: "roadmap.m1Title",
    descKey: "roadmap.m1Desc",
    statusKey: "roadmap.m1Status",
    statusType: "completed",
    highlights: [
      "Unified SQLite storage engine + sqlite-vec vector runtime",
      "Ed25519 node identity with recovery phrase",
      "REST endpoints (:8006) for vector CRUD and semantic search",
      "Connection pooling (r2d2) and atomic write transactions",
    ],
  },
  {
    phase: "02",
    version: "v0.2",
    titleKey: "roadmap.m2Title",
    descKey: "roadmap.m2Desc",
    statusKey: "roadmap.m2Status",
    statusType: "completed",
    highlights: [
      "Code graph with blast-radius analysis",
      "MCP tools over Stdio and HTTP/SSE",
      "Hybrid search: keyword and vector",
      "Embeddings from local or external providers",
    ],
  },
  {
    phase: "03",
    version: "v1.0 - v1.3",
    titleKey: "roadmap.m3Title",
    descKey: "roadmap.m3Desc",
    statusKey: "roadmap.m3Status",
    statusType: "active",
    highlights: [
      "Installers for Windows and Linux, CLI binary for macOS (Apple Silicon)",
      "Stable core separated from experimental modules",
      "Optional encrypted cloud backup",
    ],
  },
];

export const FEATURE_CATALOG: FeatureItem[] = [
  // Core Storage & Memory
  {
    id: "feat-unified-storage",
    name: "Unified SQLite Storage",
    category: "core",
    tier: "v1_core",
    status: "stable",
    description: "Unified durable storage using SQLite + SQLite-vec for vectors, graph data, and memory persistence.",
    cargoFeature: "sqlite-vec",
  },
  {
    id: "feat-hybrid-search",
    name: "BM25 + Vector Hybrid Search",
    category: "search",
    tier: "v1_core",
    status: "stable",
    description: "Hybrid search combining lexical BM25 token matching with vector similarity search.",
    cargoFeature: "sqlite-vec",
  },
  {
    id: "feat-session-management",
    name: "Agent Session Context Engine",
    category: "core",
    tier: "v1_core",
    status: "stable",
    description: "Thread isolation, memory compaction, and streaming token accounting for autonomous agent conversations.",
    cargoFeature: "headless",
  },
  {
    id: "feat-code-graph-index",
    name: "Tree-sitter AST CodeGraph",
    category: "code-graph",
    tier: "v1_core",
    status: "stable",
    description: "Multi-language AST parser, symbol call graph, blast-radius calculator, and reverse dependency indexing.",
    cargoFeature: "code-graph",
  },
  {
    id: "feat-mcp-server",
    name: "Native MCP Tool Server",
    category: "integration",
    tier: "v1_core",
    status: "stable",
    description: "Model Context Protocol server exposing 40+ canonical tools over Stdio and HTTP/SSE transports.",
    cargoFeature: "mcp",
  },
  {
    id: "feat-diff-privacy-p4",
    name: "Local Anonymizer",
    category: "security",
    tier: "v1_core",
    status: "stable",
    description: "Local anonymization that replaces credentials, paths, and PII.",
    cargoFeature: "security",
  },
  {
    id: "feat-ed25519-identity",
    name: "Ed25519 Node Identity",
    category: "security",
    tier: "v1_core",
    status: "stable",
    description: "BIP39 24-word seed recovery and Ed25519 cryptographic signing for multi-node agent federation.",
    cargoFeature: "security",
  },
  {
    id: "feat-socratic-engine",
    name: "Socratic Introspection Engine",
    category: "cognitive",
    tier: "v1_core",
    status: "stable",
    description: "Autonomous reasoning engine that executes 5-Whys root cause discovery and produces verified critic pairs.",
    cargoFeature: "cognitive",
  },
  {
    id: "feat-pageindex-trees",
    name: "PageIndex Hierarchical Reasoning",
    category: "search",
    tier: "v1_core",
    status: "stable",
    description: "Tree-structured document indexing for PDFs and codebases enabling rapid hierarchical reasoning.",
    cargoFeature: "pageindex",
  },
  {
    id: "feat-rtk-proxy",
    name: "RTK Proxy Token Compressor",
    category: "skills",
    tier: "v1_core",
    status: "stable",
    description: "Terminal CLI proxy intercepting tool output so agents read fewer tokens.",
    cargoFeature: "cli-interactive",
  },
  {
    id: "feat-shamir-backup",
    name: "Shamir 2-of-3 Secret Sharing",
    category: "security",
    tier: "v1_core",
    status: "stable",
    description: "Threshold cryptographic backup of master node keys across several nodes.",
    cargoFeature: "security",
  },
  {
    id: "feat-colab-anonymizer",
    name: "Colab P3 Anonymized Training",
    category: "experimental",
    tier: "experimental_opt_in",
    status: "active",
    description: "Scrubbed dataset generator with k-anonymity for fine-tuning micro-experts on public Colab GPUs safely.",
    cargoFeature: "experimental-training",
  },
  {
    id: "feat-mesh-telecom",
    name: "P2P Telecom Frame Codecs",
    category: "experimental",
    tier: "experimental_opt_in",
    status: "active",
    description: "Encrypted node-to-node ChaCha20-Poly1305 packet mesh and decentralized agent-to-agent channels.",
    cargoFeature: "experimental-telecom",
  },
  {
    id: "feat-wiki-vram-gpu",
    name: "GPU VRAM Knowledge Engine",
    category: "experimental",
    tier: "experimental_opt_in",
    status: "active",
    description: "Compressed Sparse Row (CSR) graph resident directly in GPU VRAM for graph traversal.",
    cargoFeature: "experimental-wiki-vram",
  },
];

export const MCP_TOOLS_SUITE: ToolItem[] = [
  // Memory
  {
    name: "create_memory",
    category: "memory",
    description: "Persists a new structured memory fragment with semantic embeddings and provenance tags.",
    params: "{ content: string, title?: string, tags?: string[], project?: string }",
    transports: ["Stdio", "HTTP/SSE", "REST"],
  },
  {
    name: "search_memory",
    category: "memory",
    description: "Executes hybrid BM25 + cosine vector similarity search across all stored memory fragments.",
    params: "{ query: string, limit?: number, min_score?: number, project?: string }",
    transports: ["Stdio", "HTTP/SSE", "REST"],
  },
  {
    name: "memoryfragment_recent",
    category: "memory",
    description: "Retrieves recently recorded episodic memory fragments with chronological ordering.",
    params: "{ limit?: number, project?: string }",
    transports: ["Stdio", "HTTP/SSE"],
  },
  // CodeGraph
  {
    name: "get_code_graph",
    category: "codegraph",
    description: "Extracts complete symbol graph, AST hierarchy, and function call relations for a codebase.",
    params: "{ path?: string, max_depth?: number }",
    transports: ["Stdio", "HTTP/SSE"],
  },
  {
    name: "codegraph_explore",
    category: "codegraph",
    description: "Performs deep graph exploration on a target symbol to identify blast radius and affected files.",
    params: "{ symbol: string, direction?: 'callers' | 'callees' }",
    transports: ["Stdio", "HTTP/SSE"],
  },
  {
    name: "trace_path",
    category: "codegraph",
    description: "Finds shortest execution or dependency path between two functions or AST symbols.",
    params: "{ from_symbol: string, to_symbol: string }",
    transports: ["Stdio", "HTTP/SSE"],
  },
  // Context & Skills
  {
    name: "xavier_context_save",
    category: "context",
    description: "Saves agent reasoning context, task status, and architectural decisions to persistent storage.",
    params: "{ context_key: string, data: object, ttl_days?: number }",
    transports: ["Stdio", "HTTP/SSE"],
  },
  {
    name: "xavier_context_restore",
    category: "context",
    description: "Restores saved agent context by key, eliminating conversational amnesia across runs.",
    params: "{ context_key: string }",
    transports: ["Stdio", "HTTP/SSE"],
  },
  {
    name: "xavier_token_savings",
    category: "context",
    description: "Audits prompt token consumption and calculates RTK proxy savings over time.",
    params: "{ timeframe_days?: number }",
    transports: ["Stdio", "HTTP/SSE"],
  },
  {
    name: "xavier_skill_dispatch",
    category: "context",
    description: "Dispatches dynamic specialized skills to CLI agents and verifies execution.",
    params: "{ skill_name: string, payload?: object }",
    transports: ["Stdio", "HTTP/SSE"],
  },
  // Security
  {
    name: "secret_lend",
    category: "security",
    description: "Lends a cryptographic token or secret with granular TTL without exposing plain-text keys.",
    params: "{ secret_id: string, ttl_seconds: number }",
    transports: ["Stdio", "HTTP/SSE"],
  },
  {
    name: "secret_exec",
    category: "security",
    description: "Executes a sandboxed command requiring credentials without leaking variables to stdout.",
    params: "{ command: string, env_secrets: string[] }",
    transports: ["Stdio", "HTTP/SSE"],
  },
  {
    name: "sys_health",
    category: "security",
    description: "Verifies node uptime, memory database integrity, and available storage engines.",
    params: "{}",
    transports: ["Stdio", "HTTP/SSE", "REST"],
  },
  // Wiki & Knowledge
  {
    name: "wiki_read_page",
    category: "wiki",
    description: "Reads structured markdown knowledge page with backlinks and AST relationship metadata.",
    params: "{ page_name: string }",
    transports: ["Stdio", "HTTP/SSE"],
  },
  {
    name: "wiki_search_graph",
    category: "wiki",
    description: "Traverses wiki topic graph to find connected conceptual notes and architectural decisions.",
    params: "{ query: string, hops?: number }",
    transports: ["Stdio", "HTTP/SSE"],
  },
  // PageIndex
  {
    name: "pageindex_search",
    category: "pageindex",
    description: "Executes hierarchical tree search on structured technical documents and manuals.",
    params: "{ doc_id: string, query: string, top_k?: number }",
    transports: ["Stdio", "HTTP/SSE"],
  },
  {
    name: "pageindex_index_document",
    category: "pageindex",
    description: "Indexes a markdown or PDF document into a navigable hierarchical reasoning tree.",
    params: "{ document_path: string }",
    transports: ["Stdio", "HTTP/SSE"],
  },
];
