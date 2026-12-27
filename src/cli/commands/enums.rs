//! CLI command enums and subcommand definitions
//!
//! This module defines the [`Command`] enum and all related subcommand enums
//! used for parsing CLI arguments via clap.

use clap::{Args, Subcommand, ValueEnum};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::LazyLock;
use std::time::Duration;

/// Global HTTP client shared across all CLI commands
pub static CLI_HTTP_CLIENT: LazyLock<reqwest::Client> = LazyLock::new(|| {
    reqwest::Client::builder()
        // Never route through HTTP_PROXY/HTTPS_PROXY: the client carries the
        // node's X-Xavier-Token and talks loopback to the local daemon (#4260).
        .no_proxy()
        .timeout(Duration::from_secs(30))
        .user_agent(concat!("xavier-cli/", env!("CARGO_PKG_VERSION")))
        .build()
        .expect("failed to build HTTP client")
});

/// Longer timeout for code-graph operations (scan/index/dump can exceed 30s).
pub static CODE_HTTP_CLIENT: LazyLock<reqwest::Client> = LazyLock::new(|| {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(600))
        .user_agent(concat!("xavier-cli/", env!("CARGO_PKG_VERSION")))
        .build()
        .expect("failed to build code HTTP client")
});

/// Placeholder arguments for experimental CLI subcommands when compiled out.
#[cfg(not(feature = "experimental-telecom"))]
#[derive(Args, Debug, Clone)]
pub struct DisabledExperimentalArgs {
    /// Experimental command arguments
    #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
    pub args: Vec<String>,
}

/// Top-level CLI commands for Xavier.
///
/// Each variant maps to a distinct subcommand exposed to the user.
#[derive(Subcommand, Debug, Clone)]
pub enum Command {
    /// Index operations
    Index {
        #[command(subcommand)]
        cmd: IndexCommand,
        #[arg(long, global = true)]
        json: bool,
    },
    /// Local snapshot backup of the Xavier data dir
    Backup {
        #[command(subcommand)]
        cmd: BackupCommand,
    },
    /// Read-only Information Audit & Data Research (SPEC-003)
    Audit(super::audit::AuditArgs),
    /// Local CLI-admin quarantine and remediation (Fase 9). Never exposed via MCP.
    Remediate(super::remediate::RemediateArgs),
    /// Manage XAVIER projects
    Projects {
        #[command(subcommand)]
        cmd: ProjectsCommand,
    },
    /// Inspect effective settings and edit runtime overrides
    Config(super::config::ConfigArgs),
    /// Initialize Xavier onboarding and interactive RAG installer wizard
    Init(InitArgs),
    /// Start Xavier HTTP server
    #[command(alias = "serve")]
    Http {
        /// Port for the main HTTP API (default: settings/XAVIER_PORT, fallback 8006)
        port: Option<u16>,
        /// Port for the MCP HTTP+SSE server (default: 8100; set to 0 to disable)
        #[arg(long)]
        mcp_port: Option<u16>,
        /// Disable the administration web panel UI and serve only the REST/MCP API
        #[arg(long)]
        no_ui: bool,
        /// Optional compatibility flag for HTTP server start
        #[arg(long)]
        http: bool,
        /// Host binding address (e.g., 0.0.0.0 or 127.0.0.1)
        #[arg(long)]
        host: Option<String>,
    },
    /// Start Xavier MCP-stdio server
    Mcp,
    /// Lifecycle hooks for agent CLIs (JSON on stdin, JSON on stdout)
    Hook {
        #[command(subcommand)]
        cmd: HookCommand,
    },
    /// Search memories
    Search {
        query: String,
        limit: Option<usize>,
        #[arg(short = 'n', long)]
        max_results: Option<usize>,
        #[arg(long)]
        cluster: Vec<String>,
        #[arg(long)]
        level: Vec<String>,
        /// Allow offline local fallback even when the server returns 401/403
        #[arg(long)]
        offline_ok: bool,
    },
    /// Interactive or direct conversational chat with Xavier memory synthesis
    Chat {
        /// Optional prompt or question. If omitted or with -i, starts interactive REPL mode.
        prompt: Option<String>,
        /// Agent or caller identifier (e.g. jules, hermes, antigravity, user)
        #[arg(short, long)]
        agent: Option<String>,
        /// Force interactive REPL mode
        #[arg(short, long)]
        interactive: bool,
        /// Output in JSON format for automated agent consumption
        #[arg(long)]
        json: bool,
        /// Maximum number of contextual memory fragments to retrieve
        #[arg(short, long, default_value_t = 5)]
        limit: usize,
        /// Override LLM model (any id your configured provider serves)
        #[arg(short, long)]
        model: Option<String>,
    },
    /// Ask a question to Xavier with memory retrieval (alias for chat)
    Ask {
        /// Question to ask
        prompt: String,
        /// Agent or caller identifier
        #[arg(short, long)]
        agent: Option<String>,
        /// Output in JSON format
        #[arg(long)]
        json: bool,
        /// Maximum number of contextual memory fragments to retrieve
        #[arg(short, long, default_value_t = 5)]
        limit: usize,
        /// Override LLM model
        #[arg(short, long)]
        model: Option<String>,
    },
    /// Add a memory
    Add {
        content: String,
        title: Option<String>,
        /// Memory type: episodic, semantic, procedural, fact, decision, etc.
        #[arg(short, long)]
        kind: Option<String>,
        #[arg(long)]
        cluster: Option<String>,
        #[arg(long)]
        level: Option<String>,
        #[arg(long)]
        relation: Option<String>,
        #[arg(long)]
        path: Option<String>,
    },
    /// Recall memories with score-based display
    Recall {
        query: String,
        #[arg(short, long, default_value_t = 10)]
        limit: usize,
        /// Output results as structured JSON
        #[arg(long)]
        json: bool,
        /// Allow offline local fallback even when the server returns 401/403
        #[arg(long)]
        offline_ok: bool,
    },
    /// Export structured context pack (.xcp) for LLMs
    ExportPack {
        #[arg(short, long)]
        topic: String,
        #[arg(short, long, default_value_t = 3)]
        max_level: usize,
        #[arg(short, long)]
        out: PathBuf,
    },
    /// Show statistics
    Stats {
        /// Allow offline local fallback even when the server returns 401/403
        #[arg(long)]
        offline_ok: bool,
    },
    /// Re-index all memories missing embeddings
    Reindex,
    /// Query Xavier code graph
    Code {
        #[command(subcommand)]
        cmd: CodeCommand,
    },
    /// Private Telecom node-to-node communications
    #[cfg(feature = "experimental-telecom")]
    Telecom(crate::cli::commands::telecom::TelecomArgs),
    #[cfg(not(feature = "experimental-telecom"))]
    Telecom(crate::cli::commands::enums::DisabledExperimentalArgs),
    /// Execute a shell command via Xavier RTK Kernel Proxy with token reduction
    Exec {
        /// Command and arguments to execute
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        command: Vec<String>,
        /// Optional session identifier for token savings tracking
        #[arg(short, long)]
        session: Option<String>,
        /// Working directory
        #[arg(short = 'C', long)]
        cwd: Option<String>,
    },
    /// Package GitHub issue context
    Issue {
        #[command(subcommand)]
        cmd: IssueCommand,
    },
    /// Save current session context to Xavier
    SessionSave { session_id: String, content: String },
    /// Spawn multiple agents with provider routing
    Spawn {
        #[arg(long, default_value_t = 1)]
        count: usize,
        #[arg(short, long)]
        provider: Vec<String>,
        #[arg(short, long)]
        model: Vec<String>,
        #[arg(short, long = "skill")]
        skills: Vec<String>,
        #[arg(short = 'x', long)]
        context: Vec<String>,
        #[arg(short, long)]
        task: Option<String>,
    },
    /// Launch parallel agents with a swarm configuration file (JSON)
    Swarm {
        #[arg(short, long)]
        config: PathBuf,
        #[arg(short, long, default_value_t = 4)]
        parallel: usize,
    },
    /// Batch spawn agents with provider/model routing
    MultiSpawn {
        #[arg(long, default_value_t = 10)]
        agents: usize,
        #[arg(long, default_value_t = 4)]
        batch: usize,
        #[arg(short, long)]
        provider: Vec<String>,
        #[arg(short, long)]
        model: Vec<String>,
        #[arg(short, long)]
        skills: Vec<String>,
        #[arg(short, long)]
        task: Option<String>,
    },
    /// Subcomando para gestionar Chronicle
    #[cfg(feature = "chronicle")]
    Chronicle {
        #[command(subcommand)]
        cmd: xavier::chronicle::cli::ChronicleCommand,
    },
    /// Manage ephemeral secrets (Clavis)
    Secrets {
        #[command(subcommand)]
        cmd: SecretsCommand,
    },
    /// Manage the hardware vault
    Vault {
        #[command(subcommand)]
        cmd: VaultCommand,
    },
    /// Generate and manage Xavier API keys stored in the vault
    Keys {
        #[command(subcommand)]
        cmd: KeysCommand,
    },
    /// Manage provider usage and rate limits
    Usage {
        #[command(subcommand)]
        cmd: UsageCommand,
    },
    /// Xavier plans, checkout and your xavier-cloud plan/usage (default: status)
    Billing {
        #[command(subcommand)]
        cmd: Option<BillingCommand>,
    },
    /// Manage the background Xavier daemon process
    Service {
        #[command(subcommand)]
        cmd: ServiceCommand,
    },
    /// View Xavier daemon logs
    Logs {
        /// Show logs newer than a relative duration (e.g. 1h, 30m) or an ISO-8601 date
        #[arg(long)]
        since: Option<String>,
        /// Filter log lines matching a pattern
        #[arg(long)]
        grep: Option<String>,
        /// Number of recent log lines to display
        #[arg(short = 'n', long)]
        lines: Option<usize>,
        /// Follow the log output continuously
        #[arg(short, long)]
        follow: bool,
        /// Output logs in JSON format
        #[arg(long)]
        json: bool,
    },
    /// List and synchronize Xavier tasks
    Tasks {
        #[command(subcommand)]
        cmd: TasksCommand,
    },
    /// Run Xavier system verification
    Verify {
        #[command(subcommand)]
        cmd: VerifyCommand,
    },
    /// Generate authentication tokens
    Token {
        #[command(subcommand)]
        cmd: TokenCommand,
    },
    /// Manage local user accounts: list, change role, reset password
    Users {
        #[command(subcommand)]
        cmd: UsersCommand,
    },
    /// Manage multi-tenant configurations
    Tenants {
        #[command(subcommand)]
        cmd: TenantsCommand,
    },
    /// Show API quotas and limits for providers
    Quota,
    /// Manage LLM providers and hot-switching
    Provider {
        #[command(subcommand)]
        cmd: ProviderCommand,
    },
    /// Manage and fetch local/offline embedding models (ADR-042)
    Models {
        #[command(subcommand)]
        cmd: ModelsCommand,
    },
    /// Configure and probe language models (general or explanation scope)
    Llm(super::llm::LlmArgs),
    /// Run interactive system detection or unattended local configuration
    #[command(after_help = "Examples:\n  xavier setup --local --model llama3.2 --yes --json")]
    Setup {
        /// Run 100% local guided flow (Ollama)
        #[arg(long)]
        local: bool,
        /// Override LLM model (any id your configured provider serves)
        #[arg(long)]
        model: Option<String>,
        /// Save supplied values without prompts or model downloads
        #[arg(long)]
        yes: bool,
        /// Emit machine-readable output (also disables prompts)
        #[arg(long)]
        json: bool,
    },

    /// Diagnose local-first health (Ollama, models, DB, config, vector store)
    #[command(
        name = "doctor",
        after_long_help = "Examples:\n  xavier doctor --json\n  XAVIER_ENV_FILE=/etc/xavier/env xavier doctor --format json"
    )]
    Doctor {
        /// Emit the diagnostic report as JSON on stdout
        #[arg(long)]
        json: bool,
        /// Output format: table (default), json, markdown
        #[arg(long, default_value = "table")]
        format: String,
        /// Include soft/warning checks in output
        #[arg(long, default_value_t = false)]
        verbose: bool,
    },

    /// Manage Xavier Data Commons and fine-tuning readiness
    DataCommons {
        #[command(subcommand)]
        cmd: DataCommonsCommand,
    },

    /// Manage Xavier Governance (DAO, Voting, Council)
    Governance {
        #[command(subcommand)]
        command: GovernanceCommand,
    },
    /// Manage XP wallet and tokenomics [SKELETON — decisions pending]
    Wallet {
        #[command(subcommand)]
        cmd: WalletCommand,
    },

    /// Manage Xavier sessions
    Session {
        #[command(subcommand)]
        cmd: SessionCommand,
    },

    /// Manage Xavier Mesh P2P connections
    Mesh {
        #[command(subcommand)]
        cmd: MeshCommand,
    },

    /// SWAL node identity — create / recover / status / Polygon anchors (login F0–F2)
    Node {
        #[command(subcommand)]
        cmd: NodeCommand,
    },

    /// SWAL node provisioning (BaaS and SSH/VPS nodes)
    Nodes {
        #[command(subcommand)]
        cmd: NodesCommand,
    },

    /// Export memories to JSON
    Export {
        /// Export only public memories (exclude is_private: true)
        #[arg(long)]
        public: bool,
        /// Output file path
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// Limit the number of exported memories
        #[arg(short, long)]
        limit: Option<usize>,
    },

    /// Import memories from a Xavier or Mem0 JSON file
    Import {
        /// Path to the JSON file to import
        file: PathBuf,
        /// Input JSON format: auto, xavier, or mem0
        #[arg(long, default_value = "auto")]
        format: String,
        /// Validate and preview import counts without modifying the store
        #[arg(long)]
        dry_run: bool,
        /// Output import summary as JSON
        #[arg(long)]
        json: bool,
    },

    /// List memories with pagination and optional workspace or path filters
    List {
        /// Maximum number of memories to return
        #[arg(short = 'l', long, default_value_t = 50)]
        limit: usize,
        /// Number of memories to skip
        #[arg(long, default_value_t = 0)]
        offset: usize,
        /// Filter by workspace ID
        #[arg(short = 'w', long)]
        workspace: Option<String>,
        /// Filter by path prefix
        #[arg(short = 'p', long)]
        path: Option<String>,
        /// Output results as JSON
        #[arg(long)]
        json: bool,
        /// Allow offline local SQLite fallback even when the server returns 401/403
        #[arg(long)]
        offline_ok: bool,
    },

    /// Get a single memory by ID
    Get {
        /// Memory ID
        id: String,
        /// Comma-separated 1-based markdown section indices to extract
        #[arg(long)]
        sections: Option<String>,
        /// Character range slice (e.g. 0-500)
        #[arg(long)]
        range: Option<String>,
        /// Output memory as JSON
        #[arg(long)]
        json: bool,
        /// Allow offline local SQLite fallback even when the server returns 401/403
        #[arg(long)]
        offline_ok: bool,
    },

    /// Update an existing memory's content, path, kind, or metadata
    Update {
        /// Memory ID to update
        id: String,
        /// New memory content (optional if updating only metadata/path/kind)
        content: Option<String>,
        /// New memory content (alternative to positional content)
        #[arg(short = 'c', long = "content", conflicts_with = "content")]
        content_flag: Option<String>,
        /// Updated memory path
        #[arg(long)]
        path: Option<String>,
        /// Updated memory kind (episodic, semantic, procedural, fact, decision, etc.)
        #[arg(short, long)]
        kind: Option<String>,
        /// JSON object of metadata fields to merge into existing metadata
        #[arg(short, long)]
        metadata: Option<String>,
        /// Output result as JSON
        #[arg(long)]
        json: bool,
    },

    /// Delete a memory by ID
    Delete {
        /// Memory ID to delete
        id: String,
        /// Skip interactive confirmation prompt
        #[arg(short = 'y', long)]
        yes: bool,
        /// Output result as JSON
        #[arg(long)]
        json: bool,
    },

    /// Show chronological edit revision history for a memory
    History {
        /// Memory ID
        id: String,
        /// Output revision history as JSON
        #[arg(long)]
        json: bool,
        /// Allow offline local SQLite fallback even when the server returns 401/403
        #[arg(long)]
        offline_ok: bool,
    },

    /// List memories at current or specified path (navigation)
    Ls {
        /// Optional path to list
        path: Option<String>,
    },

    /// Change current working directory in memory (navigation)
    Cd {
        /// Path to navigate to
        path: String,
    },

    /// Show current working directory (navigation)
    Pwd,
    /// Navigation and impact analysis commands
    Nav {
        #[command(subcommand)]
        cmd: NavCommand,
    },

    /// Task management (list, run)
    Task {
        #[command(subcommand)]
        cmd: TaskCommand,
    },

    /// Sync operations (memory, tasks, mesh)
    Sync {
        #[command(subcommand)]
        cmd: SyncCommand,
    },

    /// Manage Xavier license (MIT / Mesh License)
    License {
        #[command(subcommand)]
        cmd: LicenseCommand,
    },

    /// Memory management and consolidation
    Memory {
        #[command(subcommand)]
        cmd: memory::MemoryCommand,
    },

    /// Index foundational documentation into the memory store
    IndexSelf {
        #[arg(long)]
        json: bool,
    },

    /// System & security scanning
    Scan {
        #[command(subcommand)]
        cmd: ScanCommand,
    },

    /// Run feature maturity scan and reporting
    Maturity {
        #[command(subcommand)]
        cmd: xavier::maturity::cli::MaturityCommand,
    },

    /// Manage Xavier cloud backends and synchronization
    Cloud {
        #[command(subcommand)]
        cmd: CloudCommand,
    },
    /// Manage agent memory and IDE sessions
    Agent {
        #[command(subcommand)]
        cmd: AgentCommand,
    },
    /// Manage Xavier plugins
    Plugin {
        #[command(subcommand)]
        cmd: PluginCommand,
    },
    /// Manage mini-experts
    #[command(name = "mini-expert", alias = "mini_expert")]
    MiniExpert {
        #[command(subcommand)]
        cmd: MiniExpertCommand,
    },
    /// Show system health status
    Health {
        /// Show cloud backends status
        #[arg(long)]
        cloud: bool,
    },

    /// Run the auto-improvement loop (benchmark → gaps → experiments → validate)
    Improve {
        /// Run in CI mode: autonomous, non-interactive, and fails if regression or critical gaps exist
        #[arg(long)]
        ci: bool,
        #[command(subcommand)]
        cmd: Option<ImproveCommand>,
    },

    /// Context regeneration: measure recall@k and tune RRF weights
    Regen {
        #[command(subcommand)]
        cmd: RegenCommand,
    },

    /// Cleanup empty conversation databases and legacy store
    Cleanup {
        /// Dry run mode (default: true if --apply is not set)
        #[arg(long)]
        dry_run: bool,
        /// Apply the changes (actually delete files)
        #[arg(long)]
        apply: bool,
        /// Only purge empty databases older than N days (default: 0)
        #[arg(short, long, default_value_t = 0)]
        days: u64,
    },

    /// Inspect, seal, or restore the memory-store encryption keys
    Recovery {
        #[command(subcommand)]
        command: RecoveryCommand,
    },

    /// Encrypt legacy plaintext memory records at rest (per-record envelope)
    EncryptRecords {
        /// Dry run mode (default: true if --apply is not set)
        #[arg(long)]
        dry_run: bool,
        /// Apply the migration (actually encrypt rows)
        #[arg(long)]
        apply: bool,
    },

    /// Export a neutral mirror package (JSONL: content + graph, no embeddings)
    MirrorExport {
        /// Output JSONL file
        #[arg(short, long)]
        out: PathBuf,
        /// Limit the number of exported memory records
        #[arg(short, long)]
        limit: Option<usize>,
        /// Only memories created at/after this date (ISO-8601, e.g. 2026-09-01).
        /// The graph follows the window: an edge is only exported when both of
        /// its endpoints are inside it, so no dangling references travel.
        #[arg(long)]
        since: Option<String>,
    },

    /// Import a neutral mirror package (JSONL) with content-hash dedupe
    MirrorImport {
        /// Input JSONL package file
        #[arg(short = 'i', long = "in")]
        input: PathBuf,
    },

    /// Air-gap offline storage capsule protocol (USB detection, pack, unpack, inspect)
    Airgap(crate::cli::commands::airgap::AirgapArgs),

    /// Manage the per-repo Xavier memory package (`<repo>/.xavier/config.toml`)
    #[command(name = "repo")]
    Repo {
        #[command(subcommand)]
        cmd: RepoCommand,
    },

    /// Zero-Handoff context capsule storage (Cloudflare R2)
    Capsule {
        #[command(subcommand)]
        cmd: CapsuleCommand,
    },

    /// Manage Xavier spaces
    Space {
        #[command(subcommand)]
        cmd: SpaceCommand,
    },

    /// Skill controller: build, apply, and roll back skill projection plans (D4)
    Skills {
        #[command(subcommand)]
        cmd: SkillsCommand,
    },

    /// Log in to Xavier Cloud (SWAL Mesh) via 1-click magic link or browser
    Login(super::login::LoginArgs),

    /// Authentication commands (login, status, logout)
    Auth {
        #[command(subcommand)]
        cmd: super::login::AuthCommand,
    },

    /// Log out from Xavier Cloud
    Logout {
        #[arg(long, default_value_t = false)]
        json: bool,
    },

    /// Living Knowledge Wiki operations (compile, lint, status, export)
    Wiki {
        #[command(subcommand)]
        cmd: WikiCommand,
    },
}

/// Living Knowledge Wiki subcommands.
#[derive(Subcommand, Debug, Clone)]
pub enum WikiCommand {
    /// Compiles codebase AST and docs into living wiki markdown dossiers
    Compile {
        /// Target codebase or wiki path (defaults to current directory)
        path: Option<PathBuf>,
        /// Rebuild all entities even if up to date
        #[arg(long, short)]
        force: bool,
    },
    /// Runs integrity linter over living wiki (detects broken links, orphans, drift)
    Lint {
        /// Target wiki path (defaults to .xavier/wiki or current directory)
        path: Option<PathBuf>,
        /// Output findings as structured JSON
        #[arg(long)]
        json: bool,
    },
    /// Displays living wiki health, entity counts, hubs, and status
    Status {
        /// Target wiki path
        path: Option<PathBuf>,
        /// Output as JSON
        #[arg(long)]
        json: bool,
    },
    /// Exports wiki from SQLite container to flat Markdown files for Obsidian/Git
    Export {
        /// Output directory (defaults to .xavier/wiki)
        #[arg(short, long)]
        out: Option<PathBuf>,
    },
}

/// Zero-Handoff context capsule subcommands (`xavier capsule push|pull`).
#[derive(Subcommand, Debug, Clone)]
pub enum CapsuleCommand {
    /// Push an encrypted context capsule to Cloudflare R2
    Push {
        /// Capsule ID to push
        capsule_id: String,
        /// Optional path to file containing capsule payload
        #[arg(short, long)]
        file: Option<PathBuf>,
        /// Optional inline raw/JSON data payload
        #[arg(short, long)]
        data: Option<String>,
        /// Output result in JSON format
        #[arg(long, default_value_t = false)]
        json: bool,
    },
    /// Pull and decrypt a context capsule from Cloudflare R2
    Pull {
        /// Capsule ID or swal-capsule:// token
        capsule_id: String,
        /// Optional path to save decompressed/decrypted capsule content
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// Output result in JSON format
        #[arg(long, default_value_t = false)]
        json: bool,
    },
}

/// Service management subcommands.
#[derive(Subcommand, Debug, Clone)]
pub enum ServiceCommand {
    /// Show the status of the Xavier daemon
    Status {
        /// Output in JSON format
        #[arg(long)]
        json: bool,
    },
    /// Restart the Xavier daemon and wait until it is ready
    Restart {
        /// Timeout in seconds to wait for readiness (default: 120)
        #[arg(long, default_value = "120")]
        timeout: u64,
        /// Output in JSON format
        #[arg(long)]
        json: bool,
    },
    /// Reload the Xavier daemon configuration (or restart if unavailable)
    Reload {
        /// Output in JSON format
        #[arg(long)]
        json: bool,
    },
    /// Start the Xavier daemon
    Start {
        /// Output in JSON format
        #[arg(long)]
        json: bool,
    },
    /// Stop the Xavier daemon
    Stop {
        /// Output in JSON format
        #[arg(long)]
        json: bool,
    },
}

/// Space management subcommands.
#[derive(Subcommand, Debug, Clone)]
pub enum SpaceCommand {
    /// Create a new space
    Create {
        /// The space ID
        id: String,
        /// Labels for the space
        #[arg(long)]
        label: Vec<String>,
        /// Force local mode (bypass daemon)
        #[arg(long, default_value_t = false)]
        local: bool,
    },
    /// Delete a space
    Delete {
        /// Output in JSON format
        #[arg(long, default_value_t = false)]
        json: bool,
        /// The space ID
        id: String,
        /// Force local mode (bypass daemon)
        #[arg(long, default_value_t = false)]
        local: bool,
    },
    /// Use a space (set as active)
    Use {
        /// Output in JSON format
        #[arg(long, default_value_t = false)]
        json: bool,
        /// The space ID
        id: String,
    },
    /// List all spaces
    List {
        /// Output in JSON format
        #[arg(long, default_value_t = false)]
        json: bool,
        /// Force local mode (bypass daemon)
        #[arg(long, default_value_t = false)]
        local: bool,
    },
    /// Unlock a space
    Unlock {
        /// The space ID
        id: String,
        /// Unlock mode
        #[arg(long)]
        mode: UnlockMode,
    },
    /// Check space lock status
    Status {
        /// The space ID
        id: String,
        /// Output in JSON format
        #[arg(long, default_value_t = false)]
        json: bool,
    },
    /// Manage space members
    Members {
        /// The space ID
        id: String,
        #[command(subcommand)]
        action: Option<SpaceMemberAction>,
    },
    /// Manage space invites
    Invites {
        /// The space ID
        id: String,
        #[command(subcommand)]
        action: Option<SpaceInviteAction>,
    },
    /// Accept a space invite
    Accept {
        /// The invite ID
        invite_id: String,
        /// Display name for the peer
        display: String,
    },
    /// Lock a space (Not available yet)
    Lock {
        #[arg(long)]
        json: bool,
        /// The space ID
        id: String,
    },
}

#[derive(clap::ValueEnum, Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UnlockMode {
    Node,
    Password,
    Recovery,
}

#[derive(clap::ValueEnum, Debug, Clone, Copy, PartialEq, Eq)]
pub enum CliSpaceRole {
    Admin,
    Moderator,
    Member,
    Reader,
}

impl From<CliSpaceRole> for crate::espacio::SpaceRole {
    fn from(r: CliSpaceRole) -> Self {
        match r {
            CliSpaceRole::Admin => crate::espacio::SpaceRole::Admin,
            CliSpaceRole::Moderator => crate::espacio::SpaceRole::Moderator,
            CliSpaceRole::Member => crate::espacio::SpaceRole::Member,
            CliSpaceRole::Reader => crate::espacio::SpaceRole::Reader,
        }
    }
}

impl CliSpaceRole {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Admin => "admin",
            Self::Moderator => "moderator",
            Self::Member => "member",
            Self::Reader => "reader",
        }
    }
}

#[derive(Subcommand, Debug, Clone)]
pub enum SpaceMemberAction {
    /// List space members
    List,
    /// Add a member
    Add {
        /// Node ID
        node: String,
        /// Role
        role: CliSpaceRole,
    },
    /// Remove a member
    Remove {
        /// Node ID
        node: String,
    },
}

#[derive(Subcommand, Debug, Clone)]
pub enum SpaceInviteAction {
    /// List space invites
    List,
    /// Create an invite
    Create {
        /// Node ID
        node: String,
        /// Role
        role: CliSpaceRole,
        /// TTL in hours
        #[arg(long)]
        ttl: Option<u32>,
    },
}

/// Per-repo memory package subcommands (`xavier repo …`).
///
/// `--root`/`--json` live on each action rather than on the parent, so they
/// work in the natural order (`xavier repo config show -C <dir>`) instead of
/// forcing the user to place them before the action name.
#[derive(Subcommand, Debug, Clone)]
pub enum RepoCommand {
    /// Manage `<repo>/.xavier/config.toml`
    Config {
        #[command(subcommand)]
        cmd: RepoConfigCommand,
    },
    /// Encrypt `code_graph.db` into `code_graph.db.enc`, ready to commit
    Pack {
        #[command(flatten)]
        args: RepoPackageArgs,
    },
    /// Decrypt `code_graph.db.enc` back into `code_graph.db` and show its header
    Unpack {
        #[command(flatten)]
        args: RepoPackageArgs,
    },
    /// Adopt memories from global DB into repo store (dry-run only)
    Adopt {
        /// Repository root
        #[arg(long, short = 'C')]
        root: Option<String>,
        /// Path to global database
        #[arg(long)]
        global_db: Option<String>,
        /// Must be passed to perform adopt dry-run
        #[arg(long)]
        dry_run: bool,
    },
}

/// Common options for every `xavier repo pack` / `xavier repo unpack` action.
#[derive(Args, Debug, Clone, Default)]
pub struct RepoPackageArgs {
    /// Repository root (default: the nearest `.xavier/config.toml` dir, else the git root)
    #[arg(long, short = 'C')]
    pub root: Option<PathBuf>,
    /// Output as JSON instead of human-readable text
    #[arg(long, default_value_t = false)]
    pub json: bool,
    /// Include memory database snapshot in pack
    #[arg(long, default_value_t = false)]
    pub memory: bool,
}

/// Common options for every `xavier repo config …` action.
#[derive(Args, Debug, Clone, Default)]
pub struct RepoConfigArgs {
    /// Repository root (default: the git root containing the current dir)
    #[arg(long, short = 'C')]
    pub root: Option<PathBuf>,
    /// Output as JSON instead of human-readable text
    #[arg(long, default_value_t = false)]
    pub json: bool,
}

/// `xavier repo config …` actions.
#[derive(Subcommand, Debug, Clone)]
pub enum RepoConfigCommand {
    /// Create a commented `config.toml` for this repo (refuses to clobber)
    Init {
        /// Overwrite an existing config
        #[arg(long, default_value_t = false)]
        force: bool,
        #[command(flatten)]
        args: RepoConfigArgs,
    },
    /// Show the effective config (defaults included) and where the id came from
    Show {
        #[command(flatten)]
        args: RepoConfigArgs,
    },
    /// Set one key: project_id, name, clearance, sync_codegraph,
    /// embedding_dimensions, retention_days
    Set {
        /// Key to set
        key: String,
        /// New value (sanitized and validated before writing)
        value: String,
        #[command(flatten)]
        args: RepoConfigArgs,
    },
}

/// Subcommands for the skill controller's plan/apply/rollback workflow (D4, D6, D14).
#[derive(Subcommand, Debug, Clone)]
pub enum SkillsCommand {
    /// Show read-only skill usage counts and harness acknowledgment coverage
    Usage,
    /// Run a read-only drift audit of skill packages (D02)
    Audit {
        #[arg(long)]
        manifest: String,
    },
    /// Build a projection plan from a manifest; writes nothing (D4)
    Plan {
        /// Path to the skill manifest TOML
        #[arg(long)]
        manifest: String,
    },
    /// Apply a saved plan; only mutates the filesystem when --apply is set (D4)
    Apply {
        /// Path to the skill manifest TOML
        #[arg(long)]
        manifest: String,
        /// Path to a plan JSON file previously saved from `xavier skills plan`
        #[arg(long)]
        plan: String,
        /// Actually write changes (default is dry-run)
        #[arg(long)]
        apply: bool,
    },
    /// Roll back one journaled transaction by id; conflicts are left untouched (D14)
    Rollback {
        /// Path to the skill manifest TOML
        #[arg(long)]
        manifest: String,
        /// Transaction id returned by a previous `xavier skills apply`
        #[arg(long = "tx-id")]
        tx_id: String,
        /// Actually write changes (default is dry-run)
        #[arg(long)]
        apply: bool,
    },
    /// Remove expired, inactive task leases; dry-run unless --apply
    Gc {
        /// Path to the skill manifest TOML
        #[arg(long)]
        manifest: String,
        /// Path to the worktree containing task lease directories
        #[arg(long)]
        worktree: String,
        /// Actually write changes (default is dry-run)
        #[arg(long)]
        apply: bool,
    },
}

/// Subcommands for the auto-improvement loop.
#[derive(Subcommand, Debug, Clone)]
pub enum ImproveCommand {
    /// Run a full improvement cycle and print the result
    Run {
        /// Allow the engine to validate experiments autonomously (re-benchmark +
        /// accept beneficial changes). Without this flag, experiments are proposed
        /// but not executed.
        #[arg(long)]
        autonomous: bool,
        /// Emit the cycle result as JSON (for scripting / scheduler capture)
        #[arg(long)]
        json: bool,
        /// Run in CI mode: autonomous, non-interactive, and fails if regression or critical gaps exist
        #[arg(long)]
        ci: bool,
    },
    /// Show the last improvement cycle and benchmark history
    Status,
}

/// Subcommands for context regeneration (recall measurement + RRF tuning).
#[derive(Subcommand, Debug, Clone)]
pub enum RegenCommand {
    /// Measure recall@k against a benchmark dataset and print the metrics
    Benchmark {
        /// Path to the benchmark dataset JSON. Defaults to the bundled dataset.
        #[arg(long)]
        dataset: Option<PathBuf>,
        /// Emit metrics as JSON
        #[arg(long)]
        json: bool,
    },
    /// Run the RRF tuner over the benchmark dataset and print the proposal
    Tune {
        /// Path to the benchmark dataset JSON. Defaults to the bundled dataset.
        #[arg(long)]
        dataset: Option<PathBuf>,
        /// Emit the tuning proposal as JSON
        #[arg(long)]
        json: bool,
    },
    /// Print the recent tuning history from .xavier/tuning-history.json
    History {
        /// Number of recent proposals to show (newest last)
        #[arg(short, long, default_value_t = 5)]
        limit: usize,
        /// Emit the history as JSON
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand, Debug, Clone)]
pub enum AgentCommand {
    /// Show endpoints, health, credential source and an MCP client configuration
    #[command(
        after_help = "Examples:\n  xavier agent onboard --client claude --json\n  xavier agent onboard --client codex"
    )]
    Onboard {
        #[arg(long)]
        json: bool,
        #[arg(long, value_enum, default_value = "generic")]
        client: OnboardClient,
        /// Export the token only to non-terminal stdout with explicit confirmation
        #[arg(long, requires = "i_understand_output_is_not_a_tty")]
        reveal: bool,
        /// Confirm that redirected output will contain a secret
        #[arg(long, requires = "reveal")]
        i_understand_output_is_not_a_tty: bool,
    },
    /// Scan for IDE agent sessions (Cursor, Windsurf, etc.)
    Scan {
        /// Filter by agent/IDE name
        #[arg(short, long)]
        agent: Option<String>,
        /// Output in JSON format
        #[arg(long)]
        json: bool,
    },
    /// Index scanned agent sessions into Xavier memory
    Index {
        /// Filter by agent/IDE name
        #[arg(short, long)]
        agent: Option<String>,
        /// Index local Codex CLI sessions (~/.codex/sessions)
        #[arg(long, default_value_t = false)]
        codex: bool,
        /// Index Jules sessions / issues
        #[arg(long, default_value_t = false)]
        jules: bool,
        /// Index Google Antigravity sessions (~/.gemini/antigravity/brain)
        #[arg(long, default_value_t = false)]
        antigravity: bool,
        /// Index OpenCode sessions (~/.local/share/opencode/opencode.db)
        #[arg(long, default_value_t = false)]
        opencode: bool,
        /// Output in JSON format
        #[arg(long)]
        json: bool,
    },
    /// Push agent memories to cloud backend
    Push {
        /// Filter by agent/IDE name
        #[arg(short, long)]
        agent: Option<String>,
        /// Output in JSON format
        #[arg(long)]
        json: bool,
    },
    /// Pull agent memories from cloud backend
    Pull {
        /// Filter by agent/IDE name
        #[arg(short, long)]
        agent: Option<String>,
        /// Output in JSON format
        #[arg(long)]
        json: bool,
    },
    /// Direct conversational chat or question to Xavier with memory retrieval
    Chat {
        /// Prompt or question
        prompt: Option<String>,
        /// Filter or declare agent name
        #[arg(short, long)]
        agent: Option<String>,
        /// Force interactive REPL mode
        #[arg(short, long)]
        interactive: bool,
        /// Output in JSON format
        #[arg(long)]
        json: bool,
        /// Memory limit
        #[arg(short, long, default_value_t = 5)]
        limit: usize,
        /// Model override
        #[arg(short, long)]
        model: Option<String>,
    },
    /// Conversational alias for chat
    Converse {
        /// Prompt or question
        prompt: Option<String>,
        /// Filter or declare agent name
        #[arg(short, long)]
        agent: Option<String>,
        /// Force interactive REPL mode
        #[arg(short, long)]
        interactive: bool,
        /// Output in JSON format
        #[arg(long)]
        json: bool,
        /// Memory limit
        #[arg(short, long, default_value_t = 5)]
        limit: usize,
        /// Model override
        #[arg(short, long)]
        model: Option<String>,
    },
}

#[derive(Subcommand, Debug, Clone)]
pub enum CloudCommand {
    /// Show cloud backend status, connection, and sync stats
    Status {
        /// Output in JSON format
        #[arg(long)]
        json: bool,
    },
    /// Change cloud backend in runtime (persists in config)
    SetBackend {
        /// Backend to use: sqlite, vec, supabase, postgres, auto
        backend: String,
        /// Output in JSON format
        #[arg(long)]
        json: bool,
    },
    /// Encrypted backup of the memory store to Xavier Cloud (same as `cloud backup`)
    Sync {
        /// Read the backup passphrase from this file instead of XAVIER_CLOUD_BACKUP_PASSPHRASE
        #[arg(long)]
        passphrase_file: Option<std::path::PathBuf>,
        /// Publish even if the backup is empty or under half the size of the previous one
        #[arg(long)]
        allow_shrink: bool,
        /// Output in JSON format
        #[arg(long)]
        json: bool,
    },
    /// Encrypt (client-side) and upload every memory to Xavier Cloud (PGHEART_*)
    Backup {
        /// Read the backup passphrase from this file instead of XAVIER_CLOUD_BACKUP_PASSPHRASE
        #[arg(long)]
        passphrase_file: Option<std::path::PathBuf>,
        /// Publish even if the backup is empty or under half the size of the previous one
        #[arg(long)]
        allow_shrink: bool,
        /// Output in JSON format
        #[arg(long)]
        json: bool,
    },
    /// Download, verify, decrypt and import the latest cloud backup
    Restore {
        /// Instance to restore from (default: PGHEART_INSTANCE_ID)
        #[arg(long)]
        instance: Option<String>,
        /// Read the backup passphrase from this file instead of XAVIER_CLOUD_BACKUP_PASSPHRASE
        #[arg(long)]
        passphrase_file: Option<std::path::PathBuf>,
        /// Output in JSON format
        #[arg(long)]
        json: bool,
    },
    /// Check the cloud backup: Worker reachable, manifest and every pack present, usage
    Verify {
        /// Also download and decrypt every pack (needs the passphrase; writes nothing)
        #[arg(long)]
        deep: bool,
        /// Read the backup passphrase from this file instead of XAVIER_CLOUD_BACKUP_PASSPHRASE
        #[arg(long)]
        passphrase_file: Option<std::path::PathBuf>,
        /// Output in JSON format
        #[arg(long)]
        json: bool,
    },
}

/// Navigation and impact analysis subcommands
#[derive(Subcommand, Debug, Clone)]
pub enum NavCommand {
    /// List memories at current or specified path
    Ls {
        /// Optional path to list
        path: Option<String>,
    },
    /// Change current working directory in memory
    Cd {
        /// Path to navigate to
        path: String,
    },
    /// Show current working directory
    Pwd,
    /// Show nodes affected by a change to a document or concept
    Affected {
        /// Path to the document or name of the concept
        path: String,
        /// Maximum depth for BFS traversal
        #[arg(short, long, default_value_t = 2)]
        depth: usize,
        /// Output format: table or json
        #[arg(short, long, default_value = "table")]
        format: String,
        /// Filter results: 'code' to exclude code-related nodes
        #[arg(long)]
        exclude_file_type: Option<String>,
    },
    /// Render memory graph for debugging (tree, edges, weights)
    Visualize {
        /// Output format: text or json
        #[arg(short, long, default_value = "text")]
        format: String,
        /// Show top navigation hotspots alongside the tree
        #[arg(long)]
        hotspots: bool,
        /// Show directory tree view with HORMER scores
        #[arg(long)]
        tree: bool,
        /// Write output to a file instead of stdout (supports .json or .txt)
        #[arg(short, long)]
        output: Option<std::path::PathBuf>,
    },
    /// Show navigation telemetry: node hotspots, path counts, avg path length.
    ///
    /// With no argument prints a summary; pass `hotspots` for the top 10 nodes.
    Telemetry {
        /// Optional sub-selector: `hotspots` to list the top-10 visited nodes.
        kind: Option<String>,
    },
}

/// Provider usage subcommands
#[derive(Subcommand, Debug, Clone)]
pub enum UsageCommand {
    /// Show current usage status for all providers
    Status,
    /// Manually update a provider's used percentage (for providers without API)
    Update { provider: String, percentage: f32 },
    /// Set a manual cooldown for a provider (in minutes)
    Cooldown { provider: String, minutes: i64 },
}

/// Task management subcommands
#[derive(Subcommand, Debug, Clone)]
pub enum TasksCommand {
    /// List tasks from Xavier
    List {
        #[arg(short, long)]
        project: Option<String>,
        #[arg(short, long)]
        status: Option<String>,
        #[arg(short = 'q', long)]
        search: Option<String>,
        #[arg(long, default_value_t = false)]
        json: bool,
    },
    /// Synchronize tasks with configured backends
    Sync,
}

/// Verification subcommands
#[derive(Subcommand, Debug, Clone)]
pub enum VerifyCommand {
    /// Run a system scan and verification summary
    Scan {
        /// Output format: table, json, or markdown
        #[arg(short, long, default_value = "table")]
        format: String,
        /// Show detailed information including masked API key status
        #[arg(short, long)]
        detailed: bool,
    },
    /// Run full system health check
    Health {
        /// Output format: table, json, or markdown
        #[arg(short, long, default_value = "table")]
        format: String,
    },
    /// Verify memory save/retrieve round-trip
    Save {
        /// Content to verify with
        #[arg(short, long, default_value = "xavier verification test content")]
        content: String,
    },
    /// Scan features.json and calculate real implementation %
    Features {
        /// Path to project root (default: current dir, walks up for .gitcore/features.json)
        #[arg(short, long)]
        path: Option<String>,
        /// Output format: table, json
        #[arg(short, long, default_value = "table")]
        format: String,
    },
}

/// Issue subcommands
#[derive(Subcommand, Debug, Clone)]
pub enum IssueCommand {
    /// Package context for a GitHub issue
    Pack {
        /// Issue ID / number
        id: String,
        /// Repository (owner/repo or repo name)
        #[arg(short, long)]
        repo: Option<String>,
    },
}

/// Code graph query subcommands
#[derive(Subcommand, Debug, Clone)]
pub enum CodeCommand {
    /// Install and verify the CodeGraph sidecar
    #[command(
        after_help = "Examples:\n  xavier code install --json\n  xavier code install --from-source --json"
    )]
    Install {
        /// Build/install from local source repository instead of pre-built release binary
        #[arg(long)]
        from_source: bool,
        /// Force re-installation even if already present and up to date
        #[arg(long)]
        force: bool,
        /// Output one JSON status object (diagnostics go to stderr)
        #[arg(long)]
        json: bool,
    },
    /// Scan and index a codebase path
    Scan {
        path: String,
        /// Re-prompt for Colby CodeGraph sidecar install (ignores prior consent).
        /// Also: `XAVIER_CODEGRAPH_REPROMPT=1`.
        #[arg(long)]
        reprompt_codegraph: bool,
    },
    /// Find symbols by name
    Find {
        query: String,
        #[arg(short, long, default_value_t = 10)]
        limit: usize,
        #[arg(short, long)]
        kind: Option<String>,
    },
    /// Find outgoing dependencies for a symbol/query
    Dependencies {
        query: String,
        #[arg(short, long, default_value_t = 3)]
        depth: usize,
        #[arg(short, long, default_value_t = 50)]
        limit: usize,
        #[arg(short, long)]
        edge_type: Option<String>,
    },
    /// Find incoming dependencies for a symbol/query
    ReverseDependencies {
        query: String,
        #[arg(short, long, default_value_t = 3)]
        depth: usize,
        #[arg(short, long, default_value_t = 50)]
        limit: usize,
        #[arg(short, long)]
        edge_type: Option<String>,
    },
    /// Trace a basic call chain
    CallChain {
        query: String,
        #[arg(short, long, default_value_t = 3)]
        depth: usize,
        #[arg(short, long, default_value_t = 50)]
        limit: usize,
    },
    /// Calculate blast radius of a symbol (call graph BFS traversal)
    BlastRadius {
        query: String,
        #[arg(short, long, default_value_t = 3)]
        depth: usize,
    },
    /// Show highly connected symbols
    Hubs,
    /// Show complexity hotspots
    Hotspots,
    /// Show code graph stats
    Stats,
    /// Dump portable code graph to .xavier/codegraph.json
    Dump {
        /// Optional path to the codebase (defaults to '.')
        path: Option<String>,
    },
    /// Load portable code graph from .xavier/codegraph.json
    Load {
        /// Optional path to the codebase (defaults to '.')
        path: Option<String>,
    },
    /// Sync CodeGraph from git deltas (incremental; no full tree walk)
    Sync {
        /// Use git diff against the last sync checkpoint (or --base)
        #[arg(long)]
        git: bool,
        /// Base commit-ish (default: `.xavier/codegraph-sync-commit`, else HEAD~1)
        #[arg(long)]
        base: Option<String>,
        /// Diff staged changes (`git diff --cached`) instead of commit range
        #[arg(long)]
        staged: bool,
        /// Upsert short symbol summaries into Xavier memory (`code/{repo}/{stable_id}`)
        #[arg(long, default_value_t = false)]
        memory: bool,
    },
    /// Incrementally reindex changed files in a codebase path
    Reindex {
        /// Optional path to the codebase (defaults to .)
        #[arg(short, long)]
        path: Option<String>,
    },
    /// Index the current workspace or running repo root
    IndexSelf,
    /// Repository management (list, add, remove)
    Repos {
        #[command(subcommand)]
        cmd: CodeReposCommand,
    },
}

/// Subcommands for `xavier code repos`
#[derive(Subcommand, Debug, Clone)]
pub enum CodeReposCommand {
    /// List code graph projects
    List {
        /// Output result in JSON format
        #[arg(long)]
        json: bool,
    },
}

/// Provider management subcommands
#[derive(Subcommand, Debug, Clone)]
pub enum ProviderCommand {
    /// Show current provider status
    Status,
    /// List all available providers and strategies
    List {
        #[arg(long)]
        json: bool,
    },
    /// Manually switch to a provider
    Set { name: String },
    /// Set an automatic selection strategy
    Auto { strategy: String },
    /// Set the fallback chain of providers
    Fallback { providers: Vec<String> },
}

/// System scan and discovery subcommands
#[derive(Subcommand, Debug, Clone)]
pub enum SystemCommand {
    /// Scan for local AI services, CLI tools, GPU, and environment
    Scan {
        /// Output format: table, json, or markdown
        #[arg(short, long, default_value = "table")]
        format: String,
        /// Show detailed information including API key status (masked)
        #[arg(short, long)]
        detailed: bool,
    },
    /// Show system health summary
    Health,
    /// Detect available GPU and compute resources
    Gpu,
}

/// Token generation subcommands
#[derive(Subcommand, Debug, Clone)]
pub enum TokenCommand {
    /// Issue an expiring scoped REST token; the secret is delivered only once
    #[command(
        after_help = "Examples:\n  xavier token issue --agent reader --scope read --ttl 1h --out-file reader.key --json\n  xavier token issue --agent indexer --scope write --ttl 2h --out-file indexer.key"
    )]
    Issue {
        #[arg(long)]
        agent: String,
        #[arg(long, value_enum)]
        scope: TokenScope,
        /// Positive duration: seconds, or an integer with s/m/h/d/w suffix
        #[arg(long)]
        ttl: String,
        /// Write metadata JSON; requires a separate secret output file
        #[arg(long, requires = "out_file")]
        json: bool,
        /// Create a new private file for the secret (never overwrites)
        #[arg(long)]
        out_file: Option<PathBuf>,
        /// Allow secret-only stdout when stdout is not a terminal
        #[arg(long)]
        i_understand_output_is_not_a_tty: bool,
    },
    /// Generate a new random token for XAVIER_TOKEN
    New,
    /// Generate a signed HMAC token for a user
    Gen { user_id: String },
}

#[derive(Subcommand, Debug, Clone)]
pub enum HookCommand {
    /// Print the memories of the current repository as session context
    SessionStart {
        #[arg(long, value_enum)]
        client: HookClient,
    },
}

#[derive(ValueEnum, Debug, Clone, Copy)]
pub enum HookClient {
    Claude,
    Codex,
}

#[derive(ValueEnum, Debug, Clone, Copy)]
pub enum OnboardClient {
    Claude,
    Codex,
    Opencode,
    Generic,
}

#[derive(ValueEnum, Debug, Clone, Copy)]
pub enum TokenScope {
    Read,
    Write,
}

#[derive(Subcommand, Debug, Clone)]
pub enum TenantsCommand {
    /// List all tenants
    List {
        /// Output as JSON
        #[arg(long)]
        json: bool,
        /// Force local mode (bypass daemon)
        #[arg(long, default_value_t = false)]
        local: bool,
    },
    /// Show a specific tenant
    Show {
        /// Tenant ID
        id: String,
        /// Output as JSON
        #[arg(long)]
        json: bool,
        /// Force local mode (bypass daemon)
        #[arg(long, default_value_t = false)]
        local: bool,
    },
}

/// Subcommands for `xavier models` (ADR-042)
#[derive(Subcommand, Debug, Clone)]
pub enum ModelsCommand {
    /// Fetch and verify an embedding model asset into the local model store
    Fetch {
        /// Name of the model to download (e.g. embeddinggemma)
        #[arg(long)]
        model: String,
    },
    /// List configured local model directories and status
    List {
        /// Output as JSON
        #[arg(long, default_value_t = false)]
        json: bool,
    },
}

/// Local user account administration subcommands (operador con acceso al nodo).
///
/// Leen y escriben directamente `<estado>/.xavier/auth.db`, la misma base que
/// usa el servidor HTTP: no requieren que el servidor este en marcha.
#[derive(Subcommand, Debug, Clone)]
pub enum UsersCommand {
    /// List local accounts (id, email, role). Never shows password hashes.
    List {
        /// Output as JSON instead of a human-readable table
        #[arg(long, default_value_t = false)]
        json: bool,
    },
    /// Change the role of an account by email (e.g. `user` or `admin`)
    SetRole {
        /// Account email (case-insensitive, as in registration)
        email: String,
        /// New role: `user` or `admin`
        role: String,
        /// Output as JSON instead of human-readable text
        #[arg(long, default_value_t = false)]
        json: bool,
    },
    /// Reset an account password by email: generates a strong random password,
    /// stores it with the standard Argon2id hash and prints it ONCE.
    ResetPassword {
        /// Account email (case-insensitive, as in registration)
        email: String,
        /// Output as JSON instead of human-readable text
        #[arg(long, default_value_t = false)]
        json: bool,
        /// Allow printing the one-time recovery phrase even when stdout is not a TTY
        /// (e.g. piped/redirected). Off by default: secrets are never dumped to a
        /// non-interactive stdout unless you explicitly opt in.
        #[arg(long, default_value_t = false)]
        i_understand_output_is_not_a_tty: bool,
    },
    /// Mint a one-time login code (6 digits, 120 s, single use) and print it with a panel link.
    LoginCode {
        /// Account email (defaults to the oldest account with role admin)
        email: Option<String>,
        /// Output as JSON instead of human-readable text
        #[arg(long, default_value_t = false)]
        json: bool,
        /// Allow printing the code even when stdout is not a TTY
        #[arg(long, default_value_t = false)]
        i_understand_output_is_not_a_tty: bool,
    },
    /// Create the first (or a new) local account interactively, with no server running.
    ///
    /// Prompts for the password twice (hidden input), applies the same validation,
    /// Argon2id hashing and 24-word Spanish BIP39 recovery phrase generation as
    /// `POST /auth/register`. Prints the recovery phrase ONCE — write it down, it is
    /// never shown again.
    Create {
        /// Account email (normalized to lowercase, must be unique)
        #[arg(long)]
        email: String,
        /// Initial role: `user` (default) or `admin`
        #[arg(long, default_value = "user")]
        role: String,
        /// Display name (defaults to the email if omitted)
        #[arg(long)]
        name: Option<String>,
        /// Allow printing the one-time recovery phrase even when stdout is not a TTY
        /// (e.g. piped/redirected). Off by default: secrets are never dumped to a
        /// non-interactive stdout unless you explicitly opt in.
        #[arg(long, default_value_t = false)]
        i_understand_output_is_not_a_tty: bool,
    },
    /// Enroll TOTP 2FA for an existing account: prints a QR (Unicode, scannable from
    /// the terminal) + the base32 secret, asks for a 6-digit code to confirm, then
    /// shows the 10 one-time backup codes. Compatible with Google Authenticator and
    /// Microsoft Authenticator (SHA1, 6 digits, 30s step, issuer "Xavier").
    ///
    /// Uses the exact same secret/QR generation and code verification as
    /// `POST /auth/2fa/setup` + `POST /auth/2fa/verify` — no server required.
    TotpEnroll {
        /// Account email (case-insensitive, as in registration)
        #[arg(long)]
        email: String,
        /// Allow printing the QR/secret/backup codes even when stdout is not a TTY.
        #[arg(long, default_value_t = false)]
        i_understand_output_is_not_a_tty: bool,
    },
    /// Disable TOTP 2FA for an account. Requires a valid current TOTP code OR an
    /// unused backup code (consumed on use); refuses to disable otherwise.
    TotpDisable {
        /// Account email (case-insensitive, as in registration)
        #[arg(long)]
        email: String,
        /// TOTP code or backup code. Prompted interactively (hidden) if omitted.
        #[arg(long)]
        code: Option<String>,
    },
}

/// API key management subcommands
#[derive(Subcommand, Debug, Clone)]
pub enum KeysCommand {
    /// Generate a new API key and store it in the hardware vault.
    ///
    /// The value is never printed: only the name, the sha256 fingerprint, the
    /// expiry and the rotation count are shown. Retrieve the plaintext with
    /// `xavier keys export --name <NAME>` or use `xavier secrets exec`.
    Generate {
        /// Logical name for the key (1-64 chars of [A-Za-z0-9_-])
        #[arg(long)]
        name: String,
        /// Key lifetime in seconds (0 = use XAVIER_DEFAULT_KEY_TTL_SECS)
        #[arg(long)]
        ttl_secs: Option<u64>,
        /// Issue a test-scope key (`xavier_test_...`) instead of live
        #[arg(long, default_value_t = false)]
        test: bool,
    },
    /// Print the plaintext of an existing key to stdout.
    ///
    /// Refuses to run when stdout is not a TTY unless --yes is passed, and
    /// masks the value from the log stream.
    Export {
        /// Name of the key to export
        #[arg(long)]
        name: String,
        /// Skip the interactive confirmation (required for non-TTY stdout)
        #[arg(long, default_value_t = false)]
        yes: bool,
    },
    /// List server token metadata, or inspect a named local vault key
    #[command(
        after_help = "Examples:\n  xavier keys list --json\n  xavier keys list --name existing-key --json"
    )]
    List {
        /// Inspect this local vault key instead of listing server tokens
        #[arg(long)]
        name: Option<String>,
        /// Output metadata as JSON, without secret values
        #[arg(long)]
        json: bool,
    },
    /// Revoke a key and its metadata from the vault
    Revoke {
        /// Name of the key to revoke
        #[arg(long)]
        name: String,
    },
}

/// Vault management subcommands
#[derive(Subcommand, Debug, Clone)]
pub enum VaultCommand {
    /// Store a secret in the hardware vault
    Set { key: String },
    /// Retrieve a secret from the hardware vault
    Get { key: String },
    /// Delete a secret from the hardware vault
    Delete { key: String },
}

/// SWAL decentralized login / node identity CLI (F0 vault + F2 anchors).
#[derive(Subcommand, Debug, Clone)]
pub enum NodeCommand {
    /// Create BIP39-24 identity, Shamir 2-of-3 shares, sealed vault
    Create {
        #[arg(long)]
        pin: Option<String>,
        #[arg(long)]
        passphrase: Option<String>,
        /// 64-hex device key (WebAuthn PRF / OS keystore)
        #[arg(long)]
        device_key_hex: Option<String>,
        #[arg(long, default_value_t = false)]
        force: bool,
        #[arg(long)]
        data_dir: Option<PathBuf>,
        /// Write Shamir shares JSON to this path (0600)
        #[arg(long)]
        shares_out: Option<PathBuf>,
        /// Allow printing the one-time recovery phrase even when stdout is not a TTY
        /// (e.g. piped/redirected). Off by default: secrets are never dumped to a
        /// non-interactive stdout unless you explicitly opt in.
        #[arg(long, default_value_t = false)]
        i_understand_output_is_not_a_tty: bool,
    },
    /// Recover from ≥2 Shamir shares + ordered check-code challenge
    Recover {
        #[arg(long)]
        pin: Option<String>,
        #[arg(long)]
        passphrase: Option<String>,
        #[arg(long)]
        device_key_hex: Option<String>,
        #[arg(long)]
        shares_file: PathBuf,
        #[arg(long, default_value = "asc")]
        challenge_mode: String,
        #[arg(long)]
        response: String,
        #[arg(long, default_value_t = false)]
        force: bool,
        #[arg(long)]
        data_dir: Option<PathBuf>,
    },
    /// Show public identity / vault presence
    Status {
        #[arg(long)]
        pin: Option<String>,
        #[arg(long)]
        device_key_hex: Option<String>,
        #[arg(long)]
        data_dir: Option<PathBuf>,
        /// Unlock vault with PIN to verify (never prints seed)
        #[arg(long, default_value_t = false)]
        unlock: bool,
    },
    /// Anchor public identity content_hash on Polygon (dry-run by default)
    Anchor {
        #[arg(long)]
        data_dir: Option<PathBuf>,
        #[arg(long, default_value_t = false)]
        dry_run: bool,
    },
    /// Anchor sealed-pack content_hash only (ciphertext stays off-chain)
    AnchorPack {
        #[arg(long)]
        ciphertext_hex: Option<String>,
        #[arg(long)]
        cipher_file: Option<PathBuf>,
        #[arg(long, default_value = "{}")]
        meta: String,
        #[arg(long, default_value_t = false)]
        dry_run: bool,
        #[arg(long)]
        data_dir: Option<PathBuf>,
    },
}

/// SWAL node provisioning (BaaS and SSH/VPS nodes) subcommands
#[derive(Subcommand, Debug, Clone)]
pub enum NodesCommand {
    /// Provision and register a new node (supabase, neon, or vps)
    Add {
        /// Node provider: supabase, neon, or vps
        #[arg(short, long)]
        provider: String,
        /// Authentication token (permitted via flag ONLY if XAVIER_ALLOW_CLI_TOKEN=1)
        #[arg(short, long)]
        token: Option<String>,
        /// SSH connection target in format user@host (for VPS provider)
        #[arg(long)]
        ssh: Option<String>,
        /// Visibility in mesh directory: public or private (default: private)
        #[arg(short, long, default_value = "private")]
        visibility: String,
        /// Expected SSH host key fingerprint (for VPS provider)
        #[arg(long)]
        host_key: Option<String>,
        /// Personal SSH key path (strictly prohibited; will be rejected)
        #[arg(short, long)]
        key: Option<String>,
        /// Certificate validity TTL in seconds (default: 30 days)
        #[arg(long, default_value_t = 2592000)]
        cert_ttl: u64,
        /// Ephemeral secret lease TTL in seconds (default: 24h)
        #[arg(long, default_value_t = 86400)]
        lease_ttl: u64,
    },
    /// List all registered nodes in the local registry
    List {
        /// Filter by visibility: public or private
        #[arg(short, long)]
        visibility: Option<String>,
        /// Filter by status: active, degraded, revoked, partial_revocation
        #[arg(short, long)]
        status: Option<String>,
        /// Output as JSON instead of formatted table
        #[arg(long, default_value_t = false)]
        json: bool,
    },
    /// Show detailed metadata for a specific node
    Show {
        /// Target node ID
        node_id: String,
        /// Output as JSON
        #[arg(long, default_value_t = false)]
        json: bool,
    },
    /// Rotate credentials/token for an existing node
    Rotate {
        /// Target node ID
        node_id: String,
        /// New token (permitted via flag ONLY if XAVIER_ALLOW_CLI_TOKEN=1; else env/stdin)
        #[arg(short, long)]
        token: Option<String>,
        /// New secret lease TTL in seconds (default: 24h)
        #[arg(long, default_value_t = 86400)]
        lease_ttl: u64,
    },
    /// Remove/deprovision a node
    Remove {
        /// Target node ID
        node_id: String,
    },
    /// Check lifecycle status and certificate health for a node
    Status {
        /// Target node ID
        node_id: String,
    },
}

/// Mesh network management subcommands
#[derive(Subcommand, Debug, Clone)]
pub enum MeshCommand {
    /// Show this node's identity (NodeID + public key)
    Id,
    /// Add a trusted peer node
    AddPeer {
        node_id: String,
        endpoint: String,
        #[arg(long)]
        alias: Option<String>,
        #[arg(long)]
        cloud: bool,
    },
    /// List all known peers
    List,
    /// Remove a peer
    RemovePeer { node_id: String },
    /// Ping a peer (handshake test)
    Ping { node_id: String },
    /// Sync memories with a specific peer
    Sync {
        node_id: String,
        #[arg(long, default_value = "bidirectional")]
        mode: String,
    },
    /// Initiate private mesh sync with a same-wallet peer node
    PrivateSync {
        #[arg(long)]
        wallet_id: String,
        #[arg(long)]
        target_node: String,
    },
    /// Generate a temporary pairing code
    PairingCode {
        #[arg(long)]
        endpoint: Option<String>,
    },
    /// Join a mesh using a pairing code
    Join { code: String },
    /// Show mesh network status
    Status,
}

/// Secrets management subcommands
#[derive(Subcommand, Debug, Clone)]
pub enum SessionCommand {
    /// Export a session to a JSON bundle
    Export {
        /// ID of the session to export
        session_id: String,
        /// Output file path
        #[arg(short, long)]
        output: Option<PathBuf>,
    },
    /// Import a session from a JSON bundle
    Import {
        /// Path to the session bundle file
        input: PathBuf,
    },
    /// Share a session with a peer via mesh
    Share {
        /// ID of the session to share
        session_id: String,
        /// Node ID of the peer to share with
        #[arg(short, long)]
        peer: String,
    },
}

#[derive(Subcommand, Debug, Clone)]
pub enum SecretsCommand {
    /// Store a secret in the vault from stdin
    Put {
        /// Secret key name
        name: String,
    },
    /// Import secrets from a .env file into the hardware vault
    #[command(group(
        clap::ArgGroup::new("mode")
            .required(true)
            .args(["dry_run", "apply"]),
    ))]
    ImportEnv {
        /// Path to .env file to import
        #[arg(long)]
        from: PathBuf,
        /// Parse and validate without storing in the vault
        #[arg(long)]
        dry_run: bool,
        /// Store parsed secrets in the hardware vault
        #[arg(long)]
        apply: bool,
    },
    /// Lend a secret to an agent.
    ///
    /// Internal-only and value-free: it returns a lease token and never the
    /// secret. Use `secrets exec` to run a command with the secret injected
    /// into its environment.
    #[command(hide = true)]
    Lend {
        secret_name: String,
        agent: String,
        /// Time to live in seconds (default 3600)
        #[arg(short, long, default_value_t = 3600)]
        ttl: u64,
    },
    /// Run a command with a vault secret injected into its environment
    Exec {
        /// Secret key name resolved in the vault
        secret_name: String,
        /// Agent identity recorded in the lease and audit rows
        agent: String,
        /// Lease TTL and child watchdog in seconds (default 3600)
        #[arg(short, long, default_value_t = 3600)]
        ttl: u64,
        /// Command to run followed by its arguments, taken verbatim after a
        /// `--` separator. The first element is the program itself, so a
        /// zero-argument command is `-- /bin/true`.
        #[arg(last = true, required = true, num_args = 1..)]
        argv: Vec<String>,
    },
    /// List all active secret leases
    ListLeases,
    /// Revoke a specific lease by its opaque lease id (see `list-leases`)
    Revoke { lease_id: String },
    /// Check the status of a lease by its opaque lease id (see `list-leases`)
    Status { lease_id: String },
}

#[derive(Subcommand, Debug, Clone)]
pub enum GovernanceCommand {
    /// List active proposals
    List {
        #[arg(long, default_value_t = false)]
        json: bool,
    },
    /// Create a new proposal
    Create {
        /// Proposal title
        title: String,
        /// Proposal description
        description: String,
    },
    /// Show status of a proposal
    Status {
        /// Proposal ID
        proposal_id: String,
        #[arg(long, default_value_t = false)]
        json: bool,
    },
    /// Cast a vote on a proposal
    Vote {
        /// Proposal ID
        proposal_id: String,
        /// Vote in favor
        #[arg(long)]
        approve: bool,
    },
    /// Show council members
    Council,
}

#[derive(Subcommand, Debug, Clone)]
pub enum DataCommonsCommand {
    /// Export anonymized telemetry to a training bundle
    ExportTrainingBundle {
        /// Output file path
        #[arg(short, long)]
        output: PathBuf,
        /// Seed for deterministic split and anonymization
        #[arg(short, long, default_value_t = 42)]
        seed: u64,
        /// Ratio for eval split (0.0 to 1.0)
        #[arg(short, long, default_value_t = 0.2)]
        eval_ratio: f32,
    },
    /// Validate a training bundle for fine-tuning readiness
    Validate {
        /// Path to the bundle directory
        bundle_path: PathBuf,
    },
}

/// `xavier billing` subcommands
#[derive(Subcommand, Debug, Clone)]
pub enum BillingCommand {
    /// Show the resolved billing URL and check its reachability
    Status {
        /// Print the outcome as JSON
        #[arg(long)]
        json: bool,
    },
    /// Xavier plans served by swal-billing (GET /v1/xavier/plans)
    Plans {
        /// Print the raw JSON returned by swal-billing
        #[arg(long)]
        json: bool,
    },
    /// Start a checkout for a plan (POST /v1/xavier/checkout)
    Checkout {
        /// Plan id from `xavier billing plans` (e.g. fundador, respaldo)
        plan: String,
        /// Email for the payment receipt / waitlist
        #[arg(long)]
        email: Option<String>,
        /// xavier-cloud tenant; defaults to the tenant of PGHEART_TOKEN
        #[arg(long)]
        tenant: Option<String>,
        /// Print the outcome as JSON
        #[arg(long)]
        json: bool,
    },
}

/// Task management subcommands
#[derive(Subcommand, Debug, Clone)]
pub enum TaskCommand {
    /// List all tasks with optional filters
    List {
        /// Filter by project name
        #[arg(short, long)]
        project: Option<String>,
        /// Filter by status: backlog, in_progress, done
        #[arg(short, long)]
        status: Option<String>,
        /// Search query
        #[arg(short = 'q', long)]
        search: Option<String>,
        /// Output format: table or json
        #[arg(short, long, default_value = "table")]
        format: String,
    },
    /// Create a new task
    Create {
        /// Task title
        title: String,
        /// Project name
        #[arg(short, long, default_value = "Xavier")]
        project: String,
        /// Description
        #[arg(short, long)]
        description: Option<String>,
    },
    /// Run / execute a task by ID
    Run {
        /// Task ID
        id: String,
    },
    /// Move a task to a different status
    Move {
        /// Task ID
        id: String,
        /// New status: backlog, in_progress, done
        status: String,
    },
}

/// Sync operations subcommands
#[derive(Subcommand, Debug, Clone)]
pub enum SyncCommand {
    /// Show sync status
    Status,
    /// Trigger a full sync now
    Now {
        /// Sync mode: push, pull, bidirectional
        #[arg(short, long, default_value = "bidirectional")]
        mode: String,
    },
    /// Check last sync result
    Check,
}

/// System scanning subcommands
#[derive(Subcommand, Debug, Clone)]
pub enum ScanCommand {
    /// Scan system (Ollama, CLI agents, GPU, Docker, env vars)
    System {
        /// Output format: table, json, or markdown
        #[arg(short, long, default_value = "table")]
        format: String,
        /// Show detailed information
        #[arg(short, long)]
        detailed: bool,
    },
    /// Security scan (threat detection, token audit, suspicious activity)
    Security {
        /// Output format: table or json
        #[arg(short, long, default_value = "table")]
        format: String,
    },
}

/// License management subcommands
#[derive(Subcommand, Debug, Clone)]
pub enum LicenseCommand {
    /// Show current license status
    Status,
    /// Accept the Xavier Mesh License (enables mesh features)
    Accept,
    /// Show license terms
    Show,
}

pub mod memory {
    use clap::Subcommand;
    use std::path::PathBuf;

    #[derive(Subcommand, Debug, Clone)]
    pub enum MemoryCommand {
        /// Load memory from a file or directory
        Load { path: std::path::PathBuf },
        /// Index foundational documentation into the memory store
        IndexSelf {
            #[arg(long)]
            json: bool,
        },

        /// Consolidate memories and run TGD
        Consolidate {
            /// Start background scheduler
            #[arg(long)]
            start: bool,
            /// Stop background scheduler
            #[arg(long)]
            stop: bool,
            /// Show current consolidation status
            #[arg(long)]
            status: bool,
            /// Enable nightly consolidation with full TGD pipeline
            #[arg(long)]
            nightly: bool,
        },

        /// Import markdown files and Obsidian vaults (.zip or folder) into Xavier memory
        #[command(name = "import-markdown", alias = "import_markdown")]
        ImportMarkdown {
            /// Path to directory or .zip archive containing markdown notes
            dir: PathBuf,
        },

        /// Export workspace memories as structured markdown notes with YAML frontmatter
        #[command(name = "export-markdown", alias = "export_markdown")]
        ExportMarkdown {
            /// Target directory path for exported markdown files
            dir: PathBuf,
            /// Export only public memories
            #[arg(long)]
            public_only: Option<bool>,
        },

        /// Encrypt private rows of the default workspace under the default-space key.
        ///
        /// Private = everything EXCEPT records explicitly marked public
        /// (metadata.clearance UNCLASSIFIED/PUBLIC). INTERNAL (the default) is
        /// private; missing or garbled metadata is private (fail closed).
        /// Default is --dry-run: counts only, no writes, no key creation.
        /// --apply needs --backup-path (verified VACUUM INTO backup with
        /// SHA-256, quick_check and row-count check; abort on any mismatch),
        /// works in batches of 200 in IMMEDIATE transactions with a resumable
        /// cursor, verifies every migrated row, rebuilds FTS, truncates the WAL
        /// and runs VACUUM. A new keystore prints its recovery code ONCE.
        ///
        /// The revisions column is sealed with the record. Derived graph links,
        /// timeline details and chain hashes of migrated rows are removed or
        /// re-keyed. Plaintext that stays (listed by --dry-run and by the end
        /// of --apply): embeddings (local only, owner-accepted), paths and
        /// timestamps, and tables not keyed to a memory id (belief_states,
        /// checkpoint_records, notifications, conversations, bus_events). The
        /// mandatory backup is a PLAINTEXT copy: it is refused inside cloud
        /// synced directories (--allow-synced-backup overrides); keep it
        /// offline and shred it after verification. The job ends as
        /// "incomplete" (non-zero exit) if any private row is still not sealed.
        #[command(name = "encrypt-private")]
        EncryptPrivate {
            /// Count only (default unless --apply)
            #[arg(long)]
            dry_run: bool,
            /// Actually encrypt
            #[arg(long)]
            apply: bool,
            /// Backup file (or existing directory); required for --apply (not for --resume)
            #[arg(long)]
            backup_path: Option<PathBuf>,
            /// Rows per transaction
            #[arg(long, default_value_t = 200)]
            batch: usize,
            /// Stop after this many encrypted rows (resume later)
            #[arg(long)]
            max_rows: Option<u64>,
            /// Sleep between batches (ms)
            #[arg(long, default_value_t = 0)]
            rate_limit_ms: u64,
            /// Continue the unfinished job from its cursor
            #[arg(long)]
            resume: bool,
            /// Refuse to run while another process holds the DB (default)
            #[arg(long, conflicts_with = "online")]
            offline: bool,
            /// Run while the daemon is up (busy timeout + IMMEDIATE batches)
            #[arg(long)]
            online: bool,
            /// Allow the plaintext backup inside a cloud-synced directory
            #[arg(long)]
            allow_synced_backup: bool,
        },

        /// Restore XDK2 rows of the default workspace to plaintext columns.
        ///
        /// By key (node unlock, or --recovery-code) or --from-backup <file>,
        /// which copies the original columns byte-for-byte from a plaintext
        /// backup (the path when the key is lost). Default is --dry-run.
        /// --apply also requires --backup-path (a verified backup first).
        #[command(name = "decrypt-private")]
        DecryptPrivate {
            /// Count only (default unless --apply)
            #[arg(long)]
            dry_run: bool,
            /// Actually decrypt
            #[arg(long)]
            apply: bool,
            /// Backup file (or existing directory); required for --apply (not for --resume)
            #[arg(long)]
            backup_path: Option<PathBuf>,
            /// Restore from this plaintext backup instead of using the key
            #[arg(long)]
            from_backup: Option<PathBuf>,
            /// Unlock with the recovery code instead of the node key; the code
            /// is read from stdin (never passed as an argument)
            #[arg(long)]
            recovery_code: bool,
            /// Overwrite rows edited since the backup / accept a backup without manifest
            #[arg(long)]
            force: bool,
            /// Allow the plaintext pre-restore backup inside a cloud-synced directory
            #[arg(long)]
            allow_synced_backup: bool,
            /// Rows per transaction
            #[arg(long, default_value_t = 200)]
            batch: usize,
            /// Continue the unfinished job from its cursor
            #[arg(long)]
            resume: bool,
            /// Run while the daemon is up (busy timeout + IMMEDIATE batches)
            #[arg(long)]
            online: bool,
        },

        /// Check the memory_fts index for corruption. Exits 0 on ok, 1 on corruption, 2 on operational errors.
        FtsCheck {
            /// Path to the memory SQLite database (defaults to the resolved data directory)
            #[arg(long)]
            db: Option<PathBuf>,
            /// Output result in JSON format
            #[arg(long)]
            json: bool,
        },

        /// Rebuild the memory_fts index. Exits 0 on ok, 2 on missing DB or operational errors.
        #[command(name = "fts-rebuild")]
        FtsRebuild {
            /// Path to the memory SQLite database (defaults to the resolved data directory)
            #[arg(long)]
            db: Option<PathBuf>,
            /// Output result in JSON format
            #[arg(long)]
            json: bool,
        },

        /// Prune low-utility or stale memories
        Prune {
            /// Filter memories by path prefix
            #[arg(long)]
            prefix: Option<String>,
            /// Only prune memories older than this number of days
            #[arg(long)]
            older_than_days: Option<u64>,
            /// Perform a dry run without deleting memories
            #[arg(long)]
            dry_run: bool,
            /// Skip confirmation prompt
            #[arg(short = 'y', long)]
            yes: bool,
            /// Output result in JSON format
            #[arg(long)]
            json: bool,
        },
    }
}

/// Options for the interactive CLI onboarding installer (`xavier init`)
#[derive(Args, Debug, Clone, Default)]
pub struct InitArgs {
    /// Data modality profiles to initialize (e.g., legal, code, video, image, audio)
    #[arg(short, long, value_delimiter = ',')]
    pub profile: Vec<String>,

    /// Maximum storage quota allocated in Gigabytes (GB)
    #[arg(long)]
    pub storage_quota_gb: Option<u32>,

    /// Restrict system to local-only operation without cloud backends
    #[arg(long)]
    pub local_only: bool,

    /// Output path for the generated configuration file
    #[arg(short, long)]
    pub output_path: Option<PathBuf>,

    /// Run in non-interactive / headless mode using default or flag parameters
    #[arg(long)]
    pub non_interactive: bool,
}

/// XP wallet subcommands [SKELETON — decisions pending with BELA]
#[derive(Subcommand, Debug, Clone)]
pub enum WalletCommand {
    /// Show XP wallet balance
    Balance,
    /// Show recent transactions
    Transactions {
        /// Limit number of transactions to show
        #[arg(short, long, default_value_t = 10)]
        limit: usize,
    },
}

/// Xavier plugin subcommands
#[derive(Subcommand, Debug, Clone)]
pub enum PluginCommand {
    /// Install a plugin
    Install { name: String },
    /// List plugins
    List {
        #[arg(long, default_value_t = false)]
        json: bool,
    },
}

/// Mini-expert subcommands
#[derive(Subcommand, Debug, Clone)]
pub enum MiniExpertCommand {
    /// Add a mini-expert to the registry
    Add {
        #[arg(long)]
        name: String,
        #[arg(long, default_value = "general")]
        segment: String,
        #[arg(long, default_value = "en")]
        language: String,
        #[arg(long, default_value_t = 0)]
        clearance: u8,
        #[arg(long, default_value = "default")]
        source_dataset: String,
        #[arg(long, default_value = "")]
        model_gguf_path: String,
        #[arg(long, default_value = "local")]
        provider: String,
        #[arg(long, default_value = "http://localhost:11434/v1")]
        endpoint: String,
        /// Version label (default: auto vN)
        #[arg(long)]
        version: Option<String>,
        /// JSON file with eval metrics to store with this version
        #[arg(long)]
        metrics_file: Option<std::path::PathBuf>,
        /// Routing domain description (default: the segment)
        #[arg(long)]
        domain: Option<String>,
        /// Register as candidate instead of activating it
        #[arg(long)]
        candidate: bool,
    },
    /// List registered mini-experts (all versions)
    List {
        #[arg(long, default_value_t = false)]
        json: bool,
    },
    /// Make a version the single active one (rollback = activate an older version)
    Activate { name: String, version: String },
    /// Retire a version (the active one when --version is omitted)
    Retire {
        name: String,
        #[arg(long)]
        version: Option<String>,
    },
    /// Ensure active mini-experts exist in Ollama (creates from GGUF if missing)
    Serve {
        #[arg(long)]
        name: Option<String>,
        /// Unsupported (rejected): Ollama's address comes from XAVIER_LOCAL_LLM_URL
        #[arg(long)]
        port: Option<u16>,
    },
}
/// Arguments of `xavier recovery`.
#[derive(Args, Debug)]
pub struct RecoveryArgs {
    #[command(subcommand)]
    pub command: RecoveryCommand,
}

/// Subcommands of `xavier recovery`.
///
/// Scope: the node record key (which unwraps every per-record DEK) and the Drive
/// connection status. This is a different domain from `security::recovery`
/// (auth seed phrase and backup codes) — see ADR-038.
#[derive(Subcommand, Debug, Clone)]
pub enum RecoveryCommand {
    /// Report whether the memory store can actually be recovered.
    #[command(after_help = "Example: xavier recovery status --json")]
    Status {
        /// Emit the versioned recovery status schema on stdout.
        #[arg(long)]
        json: bool,
        /// Confirm the rclone crypt passphrase is stored outside this host.
        /// Without it the encrypted snapshots are unreadable even with the key.
        #[arg(long)]
        crypt_passphrase_backed_up: bool,
    },
    /// Seal the current record key under a passphrase and/or a 24-word mnemonic.
    #[command(
        after_help = "Examples:\n  xavier recovery seal --mnemonic --words-out /secure/recovery-words.txt\n  xavier recovery seal --passphrase --passphrase-file /secure/passphrase.txt\n  xavier recovery seal --mnemonic --words-out /secure/recovery-words.txt --offline-i-know-the-key-is-live"
    )]
    Seal {
        /// Acknowledge the selected key is live when the daemon cannot be reached.
        /// Never bypasses a reachable daemon's response or a stored KCV mismatch.
        #[arg(long)]
        offline_i_know_the_key_is_live: bool,
        /// Seal under a freshly generated BIP39 mnemonic delivered to the TTY or --words-out.
        #[arg(long)]
        mnemonic: bool,
        /// Seal under an interactively-entered passphrase.
        #[arg(long)]
        passphrase: bool,
        /// Read the passphrase without prompting.
        #[arg(long, requires = "passphrase")]
        passphrase_file: Option<std::path::PathBuf>,
        /// Write the new mnemonic to a new private file instead of the controlling TTY.
        #[arg(long, requires = "mnemonic")]
        words_out: Option<std::path::PathBuf>,
        /// Explicitly replace an existing mnemonic seal.
        #[arg(long, requires = "mnemonic")]
        replace_mnemonic: bool,
        /// Explicitly replace an existing passphrase seal.
        #[arg(long, requires = "passphrase")]
        replace_passphrase: bool,
        /// Allow sealing a key different from the stored KCV.
        #[arg(long)]
        rekey: bool,
    },
    /// Install a recovered record key. Refuses to overwrite an existing one.
    Restore {
        /// Read the recovered hex key from a file, or stdin with `-`.
        #[arg(long)]
        key_file: std::path::PathBuf,
        /// Expected key-check value. Defaults to the stored one.
        #[arg(long)]
        kcv: Option<String>,
    },
    /// Unseal a record key from a mnemonic or passphrase seal.
    Unseal {
        /// Unseal using the 24-word mnemonic seal.
        #[arg(long)]
        mnemonic: bool,
        /// Unseal using the passphrase seal.
        #[arg(long)]
        passphrase: bool,
        /// Path to a file containing the 24 words (for scripts and non-interactive use).
        #[arg(long)]
        words_file: Option<std::path::PathBuf>,
        /// Path to a file containing the passphrase (for scripts and non-interactive use).
        #[arg(long)]
        passphrase_file: Option<std::path::PathBuf>,
        /// Optional path to write the unsealed key in hex (0600) instead of installing it.
        #[arg(long)]
        out: Option<std::path::PathBuf>,
    },
    /// Report the Google Drive connection used for encrypted backups.
    Drive,
    /// Authorize Google Drive for encrypted backups.
    Connect {
        /// Request full Drive access for this authorization only.
        #[arg(long)]
        full_scope: bool,
    },
    /// Disconnect the local Google Drive credential.
    Disconnect,
}

/// Local backup operations
#[derive(Subcommand, Debug, Clone)]
pub enum BackupCommand {
    /// Create a local snapshot backup of the Xavier data directory
    Create {
        /// Output directory (defaults to <data_dir>/backups/<UTC timestamp YYYYmmddTHHMMSSZ>)
        #[arg(long)]
        out: Option<std::path::PathBuf>,
        /// Output in JSON format
        #[arg(long)]
        json: bool,
    },
    /// Restore a local snapshot backup to the Xavier data directory
    Restore {
        /// Backup directory to restore from
        #[arg(long)]
        from: std::path::PathBuf,
        /// Restore even if a daemon answers on XAVIER_PORT
        #[arg(long)]
        force: bool,
    },
}

#[derive(Subcommand, Debug, Clone)]
pub enum ProjectsCommand {
    /// List all projects (workspaces)
    List {
        /// Output in JSON format
        #[arg(long)]
        json: bool,
        /// Show all projects, including scratch/temp workspaces
        #[arg(long)]
        all: bool,
    },
}

#[derive(Subcommand, Debug, Clone)]
pub enum IndexCommand {
    /// Add path to index
    Add { path: String },
    /// Show index status
    Status,
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[derive(Parser, Debug)]
    struct CliTest {
        #[command(subcommand)]
        command: Command,
    }

    #[test]
    fn test_models_command_parsing() {
        let args = vec!["xavier", "models", "fetch", "--model", "embeddinggemma"];
        let cli = CliTest::try_parse_from(args).expect("Should parse models fetch");
        match cli.command {
            Command::Models { cmd } => match cmd {
                ModelsCommand::Fetch { model } => assert_eq!(model, "embeddinggemma"),
                _ => panic!("Expected ModelsCommand::Fetch"),
            },
            _ => panic!("Expected Command::Models"),
        }

        let args_list = vec!["xavier", "models", "list", "--json"];
        let cli_list = CliTest::try_parse_from(args_list).expect("Should parse models list");
        match cli_list.command {
            Command::Models { cmd } => match cmd {
                ModelsCommand::List { json } => assert!(json),
                _ => panic!("Expected ModelsCommand::List"),
            },
            _ => panic!("Expected Command::Models"),
        }
    }

    #[test]
    fn test_login_command_totp_code_parsing() {
        let args = vec!["xavier", "login", "--totp-code", "123456"];
        let cli = CliTest::try_parse_from(args).expect("Should parse login --totp-code");
        match cli.command {
            Command::Login(login_args) => {
                assert_eq!(login_args.totp_code, Some("123456".to_string()));
            }
            _ => panic!("Expected Command::Login"),
        }
    }

    #[test]
    fn test_capsule_command_parsing() {
        let push_args = vec![
            "xavier",
            "capsule",
            "push",
            "session-cap-123",
            "--data",
            "{\"state\":1}",
        ];
        let cli_push = CliTest::try_parse_from(push_args).expect("Should parse capsule push");
        match cli_push.command {
            Command::Capsule { cmd } => match cmd {
                CapsuleCommand::Push {
                    capsule_id, data, ..
                } => {
                    assert_eq!(capsule_id, "session-cap-123");
                    assert_eq!(data, Some("{\"state\":1}".to_string()));
                }
                _ => panic!("Expected CapsuleCommand::Push"),
            },
            _ => panic!("Expected Command::Capsule"),
        }

        let pull_args = vec![
            "xavier",
            "capsule",
            "pull",
            "swal-capsule://session-cap-123",
            "--json",
        ];
        let cli_pull = CliTest::try_parse_from(pull_args).expect("Should parse capsule pull");
        match cli_pull.command {
            Command::Capsule { cmd } => match cmd {
                CapsuleCommand::Pull {
                    capsule_id, json, ..
                } => {
                    assert_eq!(capsule_id, "swal-capsule://session-cap-123");
                    assert!(json);
                }
                _ => panic!("Expected CapsuleCommand::Pull"),
            },
            _ => panic!("Expected Command::Capsule"),
        }
    }
}
