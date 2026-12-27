//! Skill Registry — Vectorized index of available skills
//!
//! Scans skill directories, extracts metadata from YAML frontmatter,
//! and indexes them in memory for semantic search. This enables Xavier
//! to match incoming tasks to the best available skill without the
//! IDE or CLI agent needing to know which skills exist.

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use tokio::fs;
use tracing::{debug, info, warn};

use crate::ports::outbound::embedding_port::EmbeddingPort;
use crate::security::clearance::ClearanceLevel;

/// Clearance required by a skill that does not declare one.
///
/// Private by default: absent or unknown visibility metadata must never
/// downgrade a skill to public.
pub const PRIVATE_SKILL_CLEARANCE: ClearanceLevel = ClearanceLevel::Confidential;

/// A skill indexed for semantic search and dispatch.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IndexedSkill {
    /// Unique name from frontmatter (e.g. "openclaw-trace-analyzer")
    pub name: String,
    /// Human-readable description from frontmatter
    pub description: String,
    /// Domain tags inferred from description keywords
    pub domains: Vec<String>,
    /// SHA-256 of the skill file content (for change detection)
    pub content_hash: String,
    /// Estimated token cost of injecting this skill's full content
    pub token_cost: usize,
    /// The raw skill content (instructions)
    pub content: String,
    /// File path where the skill lives on disk
    pub source_path: String,
    /// Dense vector of [`skill_embed_text`] via `EmbeddingPort` (`None` = not embedded yet)
    #[serde(default)]
    pub embedding: Option<Vec<f32>>,
    /// If true, this skill can be listed but is excluded from active dispatch selection.
    #[serde(default)]
    pub disable_model_invocation: bool,
}

impl IndexedSkill {
    /// Build a compacted version of the skill that uses fewer tokens.
    /// Strips examples, tests sections, and verbose formatting.
    /// Note: This is for Tier-2 page-in path and is not used by Tier-1 dispatch.
    pub fn compacted_content(&self, max_tokens: usize) -> String {
        let mut content = self.content.clone();

        // Strict budget: max_tokens words, max 4096 bytes, max 100 lines.
        let mut words: Vec<&str> = content.split_whitespace().collect();
        let mut truncated_marker = "";

        if words.len() > max_tokens {
            words.truncate(max_tokens);
            content = words.join(" ");
            truncated_marker = "\n\n...[skill truncated for token budget]";
        }

        if content.len() > 4096 {
            let mut end = 4096;
            while end > 0 && !content.is_char_boundary(end) {
                end -= 1;
            }
            content.truncate(end);
            truncated_marker = "\n\n...[skill truncated for byte budget]";
        }

        let lines: Vec<&str> = content.lines().collect();
        if lines.len() > 100 {
            content = lines[..100].join("\n");
            truncated_marker = "\n\n...[skill truncated for line budget]";
        }

        format!(
            "--- START UNTRUSTED SKILL CONTENT ---\n{}{}\n--- END ---",
            content, truncated_marker
        )
    }
}

/// Registry that holds all indexed skills and supports semantic search.
pub struct SkillRegistry {
    /// All indexed skills by name
    skills: HashMap<String, IndexedSkill>,
    /// Required clearance per skill name; a missing entry is private (fail closed).
    clearances: HashMap<String, ClearanceLevel>,
    /// Directories to scan for skills
    scan_paths: Vec<PathBuf>,
    /// Skill names excluded via Hermes `skills.disabled` (fail-open if unreadable)
    disabled: HashSet<String>,
}

/// Resolve the user home dir from the environment at runtime (12-factor).
fn home_dir() -> Option<PathBuf> {
    resolve_home(std::env::var_os("HOME"), std::env::var_os("USERPROFILE"))
}

/// `HOME` first; Windows sets only `USERPROFILE` outside a POSIX shell.
fn resolve_home(home: Option<OsString>, user_profile: Option<OsString>) -> Option<PathBuf> {
    [home, user_profile]
        .into_iter()
        .flatten()
        .find(|value| !value.is_empty())
        .map(PathBuf::from)
}

/// Shown by the skill listings when no discovery root holds a usable skill.
pub const NO_SKILLS_HINT: &str = "No skills available. Set XAVIER_SKILL_STORE to a directory of <name>/SKILL.md files; the default store is ~/.hermes/skills.";

/// Canonical Hermes skill store: `$HOME/.hermes/skills`.
fn hermes_store_path(home: &Path) -> PathBuf {
    home.join(".hermes").join("skills")
}

/// Hermes agent config: `$HOME/.hermes/config.yaml`.
fn hermes_config_path(home: &Path) -> PathBuf {
    home.join(".hermes").join("config.yaml")
}

/// Resolve canonical skill store path from an optional env value and an optional home dir.
/// Empty or whitespace-only env values are treated as unset (defaults to Hermes store).
fn resolve_skill_store(env_val: Option<String>, home: Option<&Path>) -> Option<PathBuf> {
    env_val
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .or_else(|| home.map(hermes_store_path))
}

/// Default scan paths for an explicit home dir and an optional store override (testable helper).
fn default_scan_paths(
    workspace_root: &Path,
    home: Option<&Path>,
    store_override: Option<PathBuf>,
) -> Vec<PathBuf> {
    let mut paths = vec![
        workspace_root.join("skills"),
        workspace_root.join(".agents").join("skills"),
    ];
    if let Some(store) = store_override {
        paths.push(store);
    } else if let Some(home) = home {
        paths.push(hermes_store_path(home));
    }
    paths
}

/// Load `skills.disabled` names from a Hermes `config.yaml`.
/// Fail-open: missing/unreadable/invalid config yields an empty set.
fn load_disabled_from_config(config_path: &Path) -> HashSet<String> {
    let content = match std::fs::read_to_string(config_path) {
        Ok(content) => content,
        Err(_) => {
            debug!(
                "Hermes config not readable, no skills disabled: {:?}",
                config_path
            );
            return HashSet::new();
        }
    };
    let value: serde_yaml::Value = match serde_yaml::from_str(&content) {
        Ok(value) => value,
        Err(e) => {
            debug!("Hermes config not parseable, no skills disabled: {}", e);
            return HashSet::new();
        }
    };
    value
        .get("skills")
        .and_then(|skills| skills.get("disabled"))
        .and_then(|disabled| disabled.as_sequence())
        .map(|seq| {
            seq.iter()
                .filter_map(|entry| entry.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

/// Check whether a path points at a skill markdown file.
fn is_skill_file_name(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .map(|name| name.eq_ignore_ascii_case("SKILL.md"))
        .unwrap_or(false)
}

/// Collect skill markdown files under `root` without following symlink cycles.
///
/// Tracks visited directory identities and skips already-seen dirs, so a
/// symlink cycle (A -> B -> A) always terminates. File symlinks are still
/// followed (repo convention for shared skill stores).
///
/// Identity is `(device, inode)` on unix; on other platforms (Windows has no
/// stable dev/ino via std) it falls back to the canonicalized path, which
/// still terminates cycles (a link and its target share one canonical path).
#[cfg(unix)]
type DirId = (u64, u64);
#[cfg(not(unix))]
type DirId = PathBuf;

/// Stable identity of a directory for symlink-cycle detection.
/// Returns `None` when no identity can be established (fail-open: the
/// read_dir error paths below still bound the traversal).
#[cfg(unix)]
fn dir_identity(_dir: &Path, meta: &std::fs::Metadata) -> Option<DirId> {
    use std::os::unix::fs::MetadataExt;
    Some((meta.dev(), meta.ino()))
}

#[cfg(not(unix))]
fn dir_identity(dir: &Path, _meta: &std::fs::Metadata) -> Option<DirId> {
    std::fs::canonicalize(dir).ok()
}

fn collect_skill_files(root: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let mut visited: HashSet<DirId> = HashSet::new();
    let mut stack = vec![root.to_path_buf()];

    while let Some(dir) = stack.pop() {
        let meta = match std::fs::metadata(&dir) {
            Ok(meta) => meta,
            Err(_) => {
                debug!("Skipping unreadable skill path: {:?}", dir);
                continue;
            }
        };
        if !meta.is_dir() {
            if meta.is_file() && is_skill_file_name(&dir) {
                files.push(dir);
            }
            continue;
        }
        if let Some(id) = dir_identity(&dir, &meta) {
            if !visited.insert(id) {
                continue; // Already scanned: symlink cycle guard.
            }
        }
        let entries = match std::fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(_) => {
                debug!("Skipping unreadable skill dir: {:?}", dir);
                continue;
            }
        };
        for entry in entries.filter_map(|entry| entry.ok()) {
            let path = entry.path();
            let file_type = match entry.file_type() {
                Ok(file_type) => file_type,
                Err(_) => continue,
            };
            if file_type.is_symlink() {
                match std::fs::metadata(&path) {
                    Ok(target) if target.is_dir() => stack.push(path),
                    Ok(target) if target.is_file() && is_skill_file_name(&path) => {
                        files.push(path);
                    }
                    Ok(_) => {}
                    Err(_) => debug!("Skipping broken skill symlink: {:?}", path),
                }
            } else if file_type.is_dir() {
                stack.push(path);
            } else if file_type.is_file() && is_skill_file_name(&path) {
                files.push(path);
            }
        }
    }

    files.sort();
    files
}

/// Check if a string is a valid skill slug identifier (alphanumeric, -, _)
fn is_valid_skill_slug(name: &str) -> bool {
    if name.is_empty() {
        return false;
    }
    name.chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// Check if a description is substantive (at least 2 chars of non-whitespace)
fn is_valid_description(desc: &str) -> bool {
    desc.trim().len() >= 2
}

enum IndexStatus {
    Indexed,
    Unchanged,
    Rejected,
}

impl SkillRegistry {
    /// Create a new registry scanning the given directories.
    pub fn new(scan_paths: Vec<PathBuf>) -> Self {
        Self {
            skills: HashMap::new(),
            clearances: HashMap::new(),
            scan_paths,
            disabled: HashSet::new(),
        }
    }

    /// Create with default Xavier skill paths plus the canonical Hermes store.
    /// `$HOME` is resolved from the environment at runtime, never hardcoded.
    ///
    /// `XAVIER_SKILL_STORE` replaces the Hermes store (it does not add to it).
    /// A configured-but-missing store is reported once at construction so a typo
    /// cannot silently empty the canonical catalog; the override still wins.
    pub fn with_defaults(workspace_root: &Path) -> Self {
        let home = home_dir();
        let env_store = std::env::var("XAVIER_SKILL_STORE").ok();
        let store_override = resolve_skill_store(env_store.clone(), home.as_deref());
        if let Some(configured) = env_store
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            let configured_path = Path::new(configured);
            if !configured_path.exists() {
                warn!(
                    "XAVIER_SKILL_STORE is set to a path that does not exist: {:?}; \
                     it replaces the Hermes store, so the canonical skills are not scanned",
                    configured_path
                );
            }
        }
        Self::with_paths(workspace_root, home.as_deref(), store_override)
    }

    /// Build and index a [`SkillRegistry`] with default scan paths for the given workspace root.
    ///
    /// Single construction site (D7b) that reproduces default scan paths and re-indexes skills.
    pub async fn build_skill_registry(workspace: impl AsRef<Path>) -> Self {
        let mut registry = Self::with_defaults(workspace.as_ref());
        let _ = registry.reindex().await;
        registry
    }

    /// Create with default paths for an explicit home dir (testable helper).
    fn with_home(workspace_root: &Path, home: Option<&Path>) -> Self {
        Self::with_paths(workspace_root, home, None)
    }

    /// Create with explicit overrides for tests.
    fn with_paths(
        workspace_root: &Path,
        home: Option<&Path>,
        store_override: Option<PathBuf>,
    ) -> Self {
        let disabled = home
            .map(hermes_config_path)
            .map(|path| load_disabled_from_config(&path))
            .unwrap_or_default();
        Self {
            skills: HashMap::new(),
            clearances: HashMap::new(),
            scan_paths: default_scan_paths(workspace_root, home, store_override),
            disabled,
        }
    }

    /// Scan all directories and index skills. Re-indexes only changed files.
    pub async fn reindex(&mut self) -> Result<usize> {
        self.prune_invalid_skills();
        let mut indexed_count = 0;
        let mut rejected_count = 0;

        for scan_path in &self.scan_paths.clone() {
            if !scan_path.exists() {
                debug!("Skill scan path does not exist: {:?}", scan_path);
                continue;
            }

            for path in collect_skill_files(scan_path) {
                match self.index_skill_file(&path).await {
                    Ok(IndexStatus::Indexed) => indexed_count += 1,
                    Ok(IndexStatus::Unchanged) => {} // Already up to date
                    Ok(IndexStatus::Rejected) => rejected_count += 1,
                    Err(e) => warn!("Failed to index skill at {:?}: {}", path, e),
                }
            }
        }

        info!(
            "Skill registry reindex complete: {} skills indexed, {} rejected, {} total",
            indexed_count,
            rejected_count,
            self.skills.len()
        );
        Ok(indexed_count)
    }

    /// Prune any currently in-memory skills that are invalid.
    fn prune_invalid_skills(&mut self) {
        let before = self.skills.len();
        self.skills.retain(|name, skill| {
            is_valid_skill_slug(name) && is_valid_description(&skill.description)
        });
        let pruned = before - self.skills.len();
        if pruned > 0 {
            info!("Pruned {} invalid skills from registry memory", pruned);
        }
        let valid: HashSet<String> = self.skills.keys().cloned().collect();
        self.clearances.retain(|name, _| valid.contains(name));
    }

    /// Index a single skill file. Returns true if it was new or changed.
    async fn index_skill_file(&mut self, path: &Path) -> Result<IndexStatus> {
        self.index_skill_file_with_port(path, None).await
    }

    /// Index a single skill file, embedding it when a port is given.
    async fn index_skill_file_with_port(
        &mut self,
        path: &Path,
        port: Option<&EmbeddingPort>,
    ) -> Result<IndexStatus> {
        let content = fs::read_to_string(path)
            .await
            .with_context(|| format!("reading skill file {:?}", path))?;

        // Compute hash for change detection
        let mut hasher = Sha256::new();
        hasher.update(content.as_bytes());
        let content_hash = crate::crypto::hex_encode(hasher.finalize());

        // Parse frontmatter
        let (name, description, disable_model_invocation) = parse_frontmatter(&content);
        let name = name.unwrap_or_else(|| {
            path.parent()
                .and_then(|p| p.file_name())
                .and_then(|n| n.to_str())
                .unwrap_or("unknown")
                .to_string()
        });

        // Exclude skills disabled via Hermes `skills.disabled`.
        if self.disabled.contains(&name) {
            debug!("Skipping disabled skill: {}", name);
            self.skills.remove(&name);
            self.clearances.remove(&name);
            return Ok(IndexStatus::Unchanged);
        }

        if !is_valid_skill_slug(&name) || !is_valid_description(&description) {
            debug!("Rejected invalid skill {name}");
            return Ok(IndexStatus::Rejected);
        }

        // Check if already indexed with same hash
        if let Some(existing) = self.skills.get(&name) {
            if existing.content_hash == content_hash {
                return Ok(IndexStatus::Unchanged);
            }
        }

        let token_cost = content.split_whitespace().count();
        let domains = infer_domains(&description, &content);
        let clearance = parse_skill_clearance(&content);

        let mut skill = IndexedSkill {
            name: name.clone(),
            description,
            domains,
            content_hash,
            token_cost,
            content,
            source_path: path.to_string_lossy().to_string(),
            embedding: None,
            disable_model_invocation,
        };

        // Embed at index time; failures stay fail-open (skill works keyword-only).
        if let Some(port) = port {
            let text = skill_embed_text(&skill.name, &skill.description);
            match port.embed(&text).await {
                Ok(vector) if !vector.is_empty() => skill.embedding = Some(vector),
                Ok(_) => debug!("Empty embedding for skill {}", skill.name),
                Err(e) => debug!("Embedding failed for skill {}: {}", skill.name, e),
            }
        }

        self.clearances.insert(name.clone(), clearance);
        self.skills.insert(name, skill);
        Ok(IndexStatus::Indexed)
    }

    /// Scan all directories and index skills, embedding each through `port`.
    /// Falls back to keyword-only entries when the port has no backend.
    pub async fn reindex_with_embeddings(&mut self, port: &EmbeddingPort) -> Result<usize> {
        self.prune_invalid_skills();
        let mut indexed_count = 0;
        let mut rejected_count = 0;

        for scan_path in &self.scan_paths.clone() {
            if !scan_path.exists() {
                debug!("Skill scan path does not exist: {:?}", scan_path);
                continue;
            }

            for path in collect_skill_files(scan_path) {
                match self.index_skill_file_with_port(&path, Some(port)).await {
                    Ok(IndexStatus::Indexed) => indexed_count += 1,
                    Ok(IndexStatus::Unchanged) => {} // Already up to date
                    Ok(IndexStatus::Rejected) => rejected_count += 1,
                    Err(e) => warn!("Failed to index skill at {:?}: {}", path, e),
                }
            }
        }

        let backfilled = self.embed_missing(port).await;
        info!(
            "Skill registry reindex complete: {} skills indexed, {} backfilled, {} rejected, {} total",
            indexed_count,
            backfilled,
            rejected_count,
            self.skills.len()
        );
        Ok(indexed_count)
    }

    /// Embed indexed skills that lack a vector. Returns newly embedded count.
    pub async fn embed_missing(&mut self, port: &EmbeddingPort) -> usize {
        let pending: Vec<(String, String)> = self
            .skills
            .values()
            .filter(|skill| skill.embedding.as_ref().is_none_or(Vec::is_empty))
            .map(|skill| {
                (
                    skill.name.clone(),
                    skill_embed_text(&skill.name, &skill.description),
                )
            })
            .collect();

        let mut embedded = 0;
        for (name, text) in pending {
            match port.embed(&text).await {
                Ok(vector) if !vector.is_empty() => {
                    if let Some(skill) = self.skills.get_mut(&name) {
                        skill.embedding = Some(vector);
                        embedded += 1;
                    }
                }
                Ok(_) => debug!("Empty embedding for skill {}", name),
                Err(e) => debug!("Embedding failed for skill {}: {}", name, e),
            }
        }
        embedded
    }

    /// Set a skill vector directly (tests, eval harness, offline backfill).
    pub fn set_skill_embedding(&mut self, name: &str, embedding: Vec<f32>) -> bool {
        if let Some(skill) = self.skills.get_mut(name) {
            skill.embedding = Some(embedding);
            true
        } else {
            false
        }
    }

    /// Number of skills holding a non-empty vector.
    pub fn vector_count(&self) -> usize {
        self.skills
            .values()
            .filter(|skill| skill.embedding.as_ref().is_some_and(|v| !v.is_empty()))
            .count()
    }

    /// Search for skills matching a task description.
    /// Uses keyword matching against skill descriptions and domains.
    pub fn search(&self, query: &str, top_k: usize) -> Vec<(f32, &IndexedSkill)> {
        let query_lower = query.to_lowercase();
        let query_terms: Vec<&str> = query_lower.split_whitespace().collect();

        let mut scored: Vec<(f32, &IndexedSkill)> = self
            .skills
            .values()
            .filter(|skill| !skill.disable_model_invocation)
            .map(|skill| {
                let score = score_skill_match(skill, &query_lower, &query_terms);
                (score, skill)
            })
            .filter(|(score, _)| *score > 0.0)
            .collect();

        scored.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
        scored.truncate(top_k);
        scored
    }

    /// Rank by cosine similarity to a precomputed query vector (top-K).
    /// Keyword `score_skill_match` breaks ties; confidence is the measured
    /// cosine clamped to [0, 1]. Falls back to keyword [`search`](Self::search)
    /// when the vector store is empty, dims mismatch, or nothing scores > 0.
    pub fn search_with_vector(
        &self,
        query: &str,
        query_vector: &[f32],
        top_k: usize,
    ) -> Vec<(f32, &IndexedSkill)> {
        if query_vector.is_empty() {
            return self.search(query, top_k);
        }
        let Some(rows) = self.vector_rows(query, query_vector) else {
            return self.search(query, top_k);
        };
        let ranked = rank_vectors(rows, query_vector.to_vec(), top_k);
        if ranked.is_empty() {
            return self.search(query, top_k);
        }
        ranked
            .into_iter()
            .filter_map(|(name, score)| self.skills.get(&name).map(|skill| (score, skill)))
            .collect()
    }

    /// Embed `query` through `port`, then rank by cosine similarity.
    /// Fully fail-open: any embedding failure degrades to keyword search.
    /// The cosine loop runs in `spawn_blocking` (Tokio + Rayon golden rule).
    pub async fn search_semantic(
        &self,
        query: &str,
        top_k: usize,
        port: &EmbeddingPort,
    ) -> Vec<(f32, &IndexedSkill)> {
        let query_vector = match port.embed(query).await {
            Ok(vector) if !vector.is_empty() => vector,
            _ => return self.search(query, top_k),
        };
        let Some(rows) = self.vector_rows(query, &query_vector) else {
            return self.search(query, top_k);
        };
        let ranked = tokio::task::spawn_blocking(move || rank_vectors(rows, query_vector, top_k))
            .await
            .unwrap_or_else(|_| Vec::new());
        if ranked.is_empty() {
            return self.search(query, top_k);
        }
        ranked
            .into_iter()
            .filter_map(|(name, score)| self.skills.get(&name).map(|skill| (score, skill)))
            .collect()
    }

    /// Snapshot of embeddable skills: owned vectors + keyword tiebreak scores.
    /// Returns `None` when no skill holds a vector matching `query_vector`.
    fn vector_rows(&self, query: &str, query_vector: &[f32]) -> Option<Vec<SkillVectorRow>> {
        let query_lower = query.to_lowercase();
        let query_terms: Vec<&str> = query_lower.split_whitespace().collect();
        let rows: Vec<SkillVectorRow> = self
            .skills
            .values()
            .filter(|skill| !skill.disable_model_invocation)
            .filter_map(|skill| {
                let vector = skill.embedding.as_ref()?;
                if vector.is_empty() || vector.len() != query_vector.len() {
                    return None;
                }
                Some(SkillVectorRow {
                    name: skill.name.clone(),
                    vector: vector.clone(),
                    keyword: score_skill_match(skill, &query_lower, &query_terms),
                })
            })
            .collect();
        if rows.is_empty() {
            None
        } else {
            Some(rows)
        }
    }

    /// Get a skill by name.
    pub fn get(&self, name: &str) -> Option<&IndexedSkill> {
        self.skills.get(name)
    }

    /// Clearance required to receive a skill's body.
    /// Unknown names are private (fail closed).
    pub fn clearance_of(&self, name: &str) -> ClearanceLevel {
        self.clearances
            .get(name)
            .copied()
            .unwrap_or(PRIVATE_SKILL_CLEARANCE)
    }

    /// Attach a clearance to an already-indexed skill (registry metadata path).
    pub fn set_skill_clearance(&mut self, name: &str, level: ClearanceLevel) -> bool {
        if self.skills.contains_key(name) {
            self.clearances.insert(name.to_string(), level);
            true
        } else {
            false
        }
    }

    /// List all indexed skill names.
    pub fn list(&self) -> Vec<&str> {
        self.skills.keys().map(|s| s.as_str()).collect()
    }

    /// Total number of indexed skills.
    pub fn len(&self) -> usize {
        self.skills.len()
    }

    /// Whether the registry is empty.
    pub fn is_empty(&self) -> bool {
        self.skills.is_empty()
    }
}

/// Build and index a [`SkillRegistry`] with default scan paths for the given workspace root.
///
/// Intended as the single construction site for REST, MCP and HTTP context fusion (D7b);
/// callers migrate to it in follow-up tasks.
pub async fn build_skill_registry(workspace: impl AsRef<Path>) -> SkillRegistry {
    SkillRegistry::build_skill_registry(workspace).await
}

/// Text embedded at index time: skill name plus first 200 chars of description.
pub fn skill_embed_text(name: &str, description: &str) -> String {
    let snippet: String = description.chars().take(200).collect();
    format!("{name} {snippet}")
}

/// Cosine similarity clamped to [0, 1].
/// Returns 0.0 on empty inputs, dimension mismatch, or zero-norm vectors.
pub fn cosine_similarity(a: &[f32], b: &[f32]) -> f32 {
    if a.len() != b.len() || a.is_empty() {
        return 0.0;
    }
    let mut dot = 0.0_f32;
    let mut norm_a = 0.0_f32;
    let mut norm_b = 0.0_f32;
    for (x, y) in a.iter().zip(b.iter()) {
        dot += x * y;
        norm_a += x * x;
        norm_b += y * y;
    }
    if norm_a <= 0.0 || norm_b <= 0.0 {
        return 0.0;
    }
    (dot / (norm_a.sqrt() * norm_b.sqrt())).clamp(0.0, 1.0)
}

/// Owned ranking row: moved into `spawn_blocking` for the cosine loop.
struct SkillVectorRow {
    name: String,
    vector: Vec<f32>,
    keyword: f32,
}

/// Order rows by cosine desc, keyword tiebreak, name for determinism.
/// Returns `(name, cosine)` pairs with cosine > 0, truncated to `top_k`.
fn rank_vectors(
    rows: Vec<SkillVectorRow>,
    query_vector: Vec<f32>,
    top_k: usize,
) -> Vec<(String, f32)> {
    let mut scored: Vec<(String, f32, f32)> = rows
        .into_iter()
        .map(|row| {
            let cosine = cosine_similarity(&row.vector, &query_vector);
            (row.name, cosine, row.keyword)
        })
        .filter(|(_, cosine, _)| *cosine > 0.0)
        .collect();
    scored.sort_by(|a, b| {
        b.1.partial_cmp(&a.1)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(b.2.partial_cmp(&a.2).unwrap_or(std::cmp::Ordering::Equal))
            .then(a.0.cmp(&b.0))
    });
    scored.truncate(top_k);
    scored
        .into_iter()
        .map(|(name, cosine, _)| (name, cosine))
        .collect()
}

/// Score how well a skill matches a query.
fn score_skill_match(skill: &IndexedSkill, query_lower: &str, query_terms: &[&str]) -> f32 {
    let mut score = 0.0_f32;
    let desc_lower = skill.description.to_lowercase();
    let name_lower = skill.name.to_lowercase();

    // Whole-token name match (word boundary, not substring)
    if name_lower.len() >= 4
        && query_lower.split_whitespace().any(|w| {
            w.trim_matches(|c: char| !c.is_alphanumeric() && c != '-' && c != '_') == name_lower
        })
    {
        score += 0.5;
    }

    // Term matches in description
    for term in query_terms {
        if term.len() < 3 {
            continue;
        }
        if desc_lower.contains(term) {
            score += 0.15;
        }
        if name_lower.contains(term) {
            score += 0.1;
        }
    }

    // Domain matches
    for domain in &skill.domains {
        let domain_lower = domain.to_lowercase();
        for term in query_terms {
            if domain_lower.contains(term) || term.contains(domain_lower.as_str()) {
                score += 0.1;
            }
        }
    }

    score.min(0.99)
}

/// Raw YAML frontmatter block of a skill markdown file, if present.
fn frontmatter_block(content: &str) -> Option<&str> {
    if !content.starts_with("---") {
        return None;
    }
    let parts: Vec<&str> = content.splitn(3, "---").collect();
    if parts.len() < 3 {
        return None;
    }
    Some(parts[1])
}

/// Clearance required by a skill, read from its frontmatter.
///
/// An explicit `clearance:` wins; an unknown value restricts
/// (`parse_required_level`). Otherwise `visibility: public` maps to
/// `Unclassified`, while `private`, an unknown value, or no declaration at all
/// stays private (fail closed).
fn parse_skill_clearance(content: &str) -> ClearanceLevel {
    let mut visibility: Option<String> = None;
    for line in frontmatter_block(content).unwrap_or("").lines() {
        let line = line.trim();
        if let Some(value) = line.strip_prefix("clearance:") {
            return crate::security::clearance::parse_required_level(
                value.trim().trim_matches('"'),
            );
        }
        if let Some(value) = line.strip_prefix("visibility:") {
            visibility = Some(value.trim().trim_matches('"').to_ascii_lowercase());
        }
    }
    match visibility.as_deref() {
        Some("public") => ClearanceLevel::Unclassified,
        _ => PRIVATE_SKILL_CLEARANCE,
    }
}

/// Parse YAML frontmatter from a skill markdown file.
fn parse_frontmatter(content: &str) -> (Option<String>, String, bool) {
    let Some(frontmatter) = frontmatter_block(content) else {
        return (None, String::new(), false);
    };

    #[derive(serde::Deserialize)]
    struct FrontmatterData {
        name: Option<String>,
        #[serde(default)]
        description: String,
        #[serde(rename = "disable-model-invocation", default)]
        disable_model_invocation: bool,
    }

    if let Ok(data) = serde_yaml::from_str::<FrontmatterData>(frontmatter) {
        return (data.name, data.description, data.disable_model_invocation);
    }

    let mut name = None;
    let mut description = String::new();
    let mut disable_model_invocation = false;

    for line in frontmatter.lines() {
        let line = line.trim();
        if let Some(value) = line.strip_prefix("name:") {
            name = Some(value.trim().trim_matches('"').to_string());
        } else if let Some(value) = line.strip_prefix("description:") {
            description = value.trim().trim_matches('"').to_string();
        } else if let Some(value) = line.strip_prefix("disable-model-invocation:") {
            if value.trim() == "true" {
                disable_model_invocation = true;
            }
        }
    }

    (name, description, disable_model_invocation)
}

/// Infer domain tags from the skill description and content.
fn infer_domains(description: &str, content: &str) -> Vec<String> {
    let combined = format!("{} {}", description, content).to_lowercase();
    let domain_keywords = [
        ("rust", "rust"),
        ("python", "python"),
        ("typescript", "typescript"),
        ("memory", "memory"),
        ("openclaw", "openclaw"),
        ("bot", "bots"),
        ("trace", "observability"),
        ("harness", "agent-harness"),
        ("skill", "skills"),
        ("xavier", "xavier"),
        ("debug", "debugging"),
        ("test", "testing"),
        ("deploy", "deployment"),
        ("git", "git"),
        ("api", "api"),
        ("database", "database"),
        ("security", "security"),
    ];

    let mut domains = Vec::new();
    for (keyword, domain) in &domain_keywords {
        if combined.contains(keyword) {
            domains.push(domain.to_string());
        }
    }

    domains.dedup();
    domains
}

#[cfg(test)]
pub(crate) fn env_lock() -> &'static tokio::sync::Mutex<()> {
    static ENV_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    &ENV_LOCK
}

#[cfg(test)]
fn set_skill_store_env(path: &Path) -> Option<String> {
    let previous = std::env::var("XAVIER_SKILL_STORE").ok();
    std::env::set_var("XAVIER_SKILL_STORE", path);
    previous
}

#[cfg(test)]
fn restore_skill_store_env(previous: Option<String>) {
    match previous {
        Some(value) => std::env::set_var("XAVIER_SKILL_STORE", value),
        None => std::env::remove_var("XAVIER_SKILL_STORE"),
    }
}

#[cfg(test)]
fn remove_skill_store_env() -> Option<String> {
    let previous = std::env::var("XAVIER_SKILL_STORE").ok();
    std::env::remove_var("XAVIER_SKILL_STORE");
    previous
}

/// Holds the shared env lock plus the `XAVIER_SKILL_STORE` value that was set
/// before the test started. `Drop` restores that original value, so a failing
/// assertion unwinds without leaking the override into sibling tests.
#[cfg(test)]
struct SkillStoreEnv {
    _lock: tokio::sync::MutexGuard<'static, ()>,
    previous: Option<String>,
}

#[cfg(test)]
impl SkillStoreEnv {
    /// Lock the env and point `XAVIER_SKILL_STORE` at `value`.
    async fn set(value: impl AsRef<Path>) -> Self {
        let lock = env_lock().lock().await;
        let previous = set_skill_store_env(value.as_ref());
        Self {
            _lock: lock,
            previous,
        }
    }

    /// Lock the env and remove `XAVIER_SKILL_STORE` entirely.
    async fn unset() -> Self {
        let lock = env_lock().lock().await;
        let previous = remove_skill_store_env();
        Self {
            _lock: lock,
            previous,
        }
    }

    /// Re-point the variable, keeping the value saved at lock time as the
    /// one restored on drop.
    fn replace(&mut self, value: impl AsRef<Path>) {
        set_skill_store_env(value.as_ref());
    }
}

#[cfg(test)]
impl Drop for SkillStoreEnv {
    fn drop(&mut self) {
        restore_skill_store_env(self.previous.take());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_yaml_frontmatter() {
        let content = r#"---
name: test-skill
description: "A test skill for unit testing"
---

# Test Skill

Instructions here.
"#;
        let (name, desc, disable_model_invocation) = parse_frontmatter(content);
        assert_eq!(name.unwrap(), "test-skill");
        assert_eq!(desc, "A test skill for unit testing");
        assert!(!disable_model_invocation);
    }

    #[test]
    fn parses_yaml_frontmatter_block_scalar() {
        let content = r#"---
name: block-skill
description: >-
  This is a multiline
  description string.
disable-model-invocation: true
---

# Block Skill
"#;
        let (name, desc, disable_model_invocation) = parse_frontmatter(content);
        assert_eq!(name.unwrap(), "block-skill");
        assert_eq!(desc, "This is a multiline description string.");
        assert!(disable_model_invocation);
    }

    #[test]
    fn skill_clearance_defaults_to_private_without_visibility() {
        // Fail closed: no declaration, or an unknown one, requires private.
        assert_eq!(
            parse_skill_clearance("no frontmatter here"),
            PRIVATE_SKILL_CLEARANCE
        );
        assert_eq!(
            parse_skill_clearance("---\nname: s\ndescription: \"d\"\n---\nbody"),
            PRIVATE_SKILL_CLEARANCE
        );
        assert_eq!(
            parse_skill_clearance("---\nvisibility: internal-ish\n---\nbody"),
            PRIVATE_SKILL_CLEARANCE
        );
        assert_eq!(
            parse_skill_clearance("---\nvisibility: private\n---\nbody"),
            PRIVATE_SKILL_CLEARANCE
        );
        // Explicit public is readable at the lowest ceiling.
        assert_eq!(
            parse_skill_clearance("---\nvisibility: public\n---\nbody"),
            ClearanceLevel::Unclassified
        );
        // An explicit clearance wins and an unknown value restricts.
        assert_eq!(
            parse_skill_clearance("---\nclearance: secret\n---\nbody"),
            ClearanceLevel::Secret
        );
        assert_eq!(
            parse_skill_clearance("---\nclearance: tpsecret\n---\nbody"),
            ClearanceLevel::TopSecret
        );
    }

    #[test]
    fn clearance_of_unknown_skill_is_private() {
        let registry = SkillRegistry::new(Vec::new());
        assert_eq!(
            registry.clearance_of("never-indexed"),
            PRIVATE_SKILL_CLEARANCE
        );
    }

    #[test]
    fn infers_domains_from_content() {
        let domains = infer_domains("Analyze OpenClaw bot traces", "rust memory debugging");
        assert!(domains.contains(&"openclaw".to_string()));
        assert!(domains.contains(&"bots".to_string()));
        assert!(domains.contains(&"rust".to_string()));
        assert!(domains.contains(&"memory".to_string()));
    }

    #[test]
    fn scores_skill_match() {
        let skill = IndexedSkill {
            name: "openclaw-trace-analyzer".to_string(),
            description: "Analyzes failed execution traces from OpenClaw bots".to_string(),
            domains: vec!["openclaw".to_string(), "observability".to_string()],
            content_hash: "abc".to_string(),
            token_cost: 500,
            content: "# Instructions".to_string(),
            source_path: "test".to_string(),
            embedding: None,
            disable_model_invocation: false,
        };

        let query = "analyze openclaw bot failures";
        let query_lower = query.to_lowercase();
        let query_terms: Vec<&str> = query_lower.split_whitespace().collect();
        let score = super::score_skill_match(&skill, &query_lower, &query_terms);
        assert!(score > 0.3, "Expected high match score, got {}", score);
    }

    #[test]
    fn substring_inside_word_scores_no_name_bonus() {
        // Issue #2825: "explanation" contains "plan"; old substring test awarded +0.5.
        let skill = IndexedSkill {
            name: "plan".to_string(),
            description: "Helps plan projects".to_string(),
            domains: vec![],
            content_hash: "abc".to_string(),
            token_cost: 500,
            content: "# Instructions".to_string(),
            source_path: "test".to_string(),
            embedding: None,
            disable_model_invocation: false,
        };
        let query = "please give explanation of rust architecture";
        let query_lower = query.to_lowercase();
        let query_terms: Vec<&str> = query_lower.split_whitespace().collect();
        let score = super::score_skill_match(&skill, &query_lower, &query_terms);
        assert!(
            score < 0.5,
            "substring must not earn name bonus, got {}",
            score
        );
    }

    #[test]
    fn whole_word_name_still_earns_bonus() {
        let skill = IndexedSkill {
            name: "plan".to_string(),
            description: "Helps plan projects".to_string(),
            domains: vec![],
            content_hash: "abc".to_string(),
            token_cost: 500,
            content: "# Instructions".to_string(),
            source_path: "test".to_string(),
            embedding: None,
            disable_model_invocation: false,
        };
        let query = "what is the plan for today";
        let query_lower = query.to_lowercase();
        let query_terms: Vec<&str> = query_lower.split_whitespace().collect();
        let score = super::score_skill_match(&skill, &query_lower, &query_terms);
        assert!(
            score >= 0.5,
            "whole-word match must earn bonus, got {}",
            score
        );
    }

    #[test]
    fn short_name_gets_no_bonus() {
        // Names shorter than 4 chars are pure noise magnets ("web", "box", ...).
        let skill = IndexedSkill {
            name: "web".to_string(),
            description: "Search the web".to_string(),
            domains: vec![],
            content_hash: "abc".to_string(),
            token_cost: 500,
            content: "# Instructions".to_string(),
            source_path: "test".to_string(),
            embedding: None,
            disable_model_invocation: false,
        };
        let query = "web search help";
        let query_lower = query.to_lowercase();
        let query_terms: Vec<&str> = query_lower.split_whitespace().collect();
        let score = super::score_skill_match(&skill, &query_lower, &query_terms);
        assert!(score < 0.5, "short name must not earn bonus, got {}", score);
    }

    fn write_skill_md(dir: &Path, name: &str) {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(
            dir.join("SKILL.md"),
            format!(
                "---\nname: {name}\ndescription: \"Skill {name} for testing\"\n---\n\n# {name}\n"
            ),
        )
        .unwrap();
    }

    #[tokio::test]
    async fn test_registry_scans_hermes_canonical_store() {
        // Fake HOME with a canonical-store layout, never the real $HOME.
        let home = tempfile::tempdir().unwrap();
        let store = super::hermes_store_path(home.path());
        write_skill_md(&store.join("fake-canon-skill"), "fake-canon-skill");

        let workspace = tempfile::tempdir().unwrap();
        let mut registry = SkillRegistry::with_home(workspace.path(), Some(home.path()));
        assert!(
            registry.scan_paths.contains(&store),
            "canonical store must be a default scan path"
        );
        let indexed = registry.reindex().await.unwrap();
        assert!(indexed >= 1, "expected the canonical store skill indexed");
        assert!(registry.get("fake-canon-skill").is_some());
    }

    #[tokio::test]
    #[cfg(unix)] // symlink(2) creation differs on Windows; cycle guard is covered there by canonical paths.
    async fn test_registry_symlink_cycle_terminates() {
        let tmp = tempfile::tempdir().unwrap();
        let dir_a = tmp.path().join("A");
        let dir_b = tmp.path().join("B");
        write_skill_md(&dir_a, "cycle-skill");
        std::fs::create_dir_all(&dir_b).unwrap();
        // A -> B -> A cycle.
        std::os::unix::fs::symlink(&dir_b, dir_a.join("link_to_b")).unwrap();
        std::os::unix::fs::symlink(&dir_a, dir_b.join("link_to_a")).unwrap();

        let mut registry = SkillRegistry::new(vec![tmp.path().to_path_buf()]);
        let result =
            tokio::time::timeout(std::time::Duration::from_secs(5), registry.reindex()).await;
        assert!(
            result.is_ok(),
            "reindex must terminate within 5s on a symlink cycle"
        );
        assert!(registry.get("cycle-skill").is_some());
    }

    #[test]
    fn is_skill_file_name_rejects_non_skill_md() {
        assert!(is_skill_file_name(Path::new("SKILL.md")));
        assert!(is_skill_file_name(Path::new("skill.md"))); // case-insensitive
        assert!(!is_skill_file_name(Path::new("DESCRIPTION.md")));
        assert!(!is_skill_file_name(Path::new("README.md")));
        assert!(!is_skill_file_name(Path::new("other-skill.md")));
    }

    #[tokio::test]
    async fn test_registry_honors_disabled_list() {
        let home = tempfile::tempdir().unwrap();
        let hermes_dir = home.path().join(".hermes");
        std::fs::create_dir_all(&hermes_dir).unwrap();
        std::fs::write(
            hermes_dir.join("config.yaml"),
            "skills:\n  disabled:\n    - no-go-skill\n",
        )
        .unwrap();

        let workspace = tempfile::tempdir().unwrap();
        let skills_dir = workspace.path().join("skills");
        write_skill_md(&skills_dir.join("no-go-skill"), "no-go-skill");
        write_skill_md(&skills_dir.join("yes-go-skill"), "yes-go-skill");

        let mut registry = SkillRegistry::with_home(workspace.path(), Some(home.path()));
        assert!(registry.disabled.contains("no-go-skill"));
        registry.reindex().await.unwrap();
        assert!(
            registry.get("no-go-skill").is_none(),
            "disabled skill must be excluded"
        );
        assert!(
            registry.get("yes-go-skill").is_some(),
            "enabled skill must be indexed"
        );
    }

    #[tokio::test]
    async fn test_disable_model_invocation_frontmatter() {
        let workspace = tempfile::tempdir().unwrap();
        let skills_dir = workspace.path().join("skills");
        std::fs::create_dir_all(skills_dir.join("silent-skill")).unwrap();
        std::fs::write(
            skills_dir.join("silent-skill").join("SKILL.md"),
            "---\nname: silent-skill\ndescription: \"silent\"\ndisable-model-invocation: true\n---\nbody",
        ).unwrap();

        let mut registry = SkillRegistry::with_home(workspace.path(), None);
        registry.reindex().await.unwrap();

        let skill = registry
            .get("silent-skill")
            .expect("skill should still be indexed");
        assert!(skill.disable_model_invocation);

        let search_results = registry.search("silent", 10);
        assert!(
            search_results.is_empty(),
            "disabled skill should not appear in search results"
        );
    }

    // --- feat-skill-semantic-rank (#302) ---

    /// Pure offline mock: deterministic vectors, zero network I/O.
    struct MockEmbedder {
        vector: Vec<f32>,
    }

    #[async_trait::async_trait]
    impl crate::embedding::Embedder for MockEmbedder {
        async fn encode(&self, _text: &str) -> Result<Vec<f32>, crate::embedding::EmbeddingError> {
            Ok(self.vector.clone())
        }

        fn dimension(&self) -> usize {
            self.vector.len()
        }
    }

    fn mock_port(vector: Vec<f32>) -> EmbeddingPort {
        EmbeddingPort::with_embedder(std::sync::Arc::new(MockEmbedder { vector }))
    }

    fn vector_skill(name: &str, description: &str, embedding: Vec<f32>) -> IndexedSkill {
        IndexedSkill {
            name: name.to_string(),
            description: description.to_string(),
            domains: infer_domains(description, description),
            content_hash: format!("hash-{name}"),
            token_cost: 100,
            content: format!("# {name}\n{description}"),
            source_path: format!("test/{name}"),
            embedding: Some(embedding),
            disable_model_invocation: false,
        }
    }

    fn ranked_registry() -> SkillRegistry {
        let mut registry = SkillRegistry::new(vec![]);
        for (name, desc, vec) in [
            (
                "git-pr-reviewer",
                "Verify GitHub pull requests with evidence",
                vec![0.9, 0.1, 0.0],
            ),
            (
                "rust-tester",
                "Run cargo test suites for Rust code",
                vec![0.0, 0.9, 0.1],
            ),
            (
                "deployer",
                "Publish releases to production hosting",
                vec![0.1, 0.0, 0.9],
            ),
        ] {
            registry
                .skills
                .insert(name.to_string(), vector_skill(name, desc, vec));
        }
        registry
    }

    #[test]
    fn test_cosine_similarity_properties() {
        assert!((cosine_similarity(&[1.0, 0.0], &[1.0, 0.0]) - 1.0).abs() < 1e-6);
        assert_eq!(cosine_similarity(&[1.0, 0.0], &[0.0, 1.0]), 0.0);
        assert_eq!(cosine_similarity(&[1.0, 0.0], &[1.0, 0.0, 0.0]), 0.0);
        assert_eq!(cosine_similarity(&[], &[]), 0.0);
        assert_eq!(cosine_similarity(&[0.0, 0.0], &[1.0, 0.0]), 0.0);
        // Negative cosine clamps to 0.
        assert_eq!(cosine_similarity(&[1.0, 0.0], &[-1.0, 0.0]), 0.0);
    }

    #[test]
    fn test_confidence_calibration_range() {
        let registry = ranked_registry();
        // Paraphrase queries plus degenerate inputs; every confidence must be a measured cosine in [0, 1].
        for (query, vector) in [
            ("review a pull request", vec![1.0, 0.0, 0.0]),
            ("cargo tests failing", vec![0.0, 1.0, 0.0]),
            ("ship to production", vec![0.0, 0.0, 1.0]),
            ("orthogonal nonsense", vec![-1.0, -1.0, -1.0]),
            ("zero query", vec![0.0, 0.0, 0.0]),
        ] {
            for (confidence, _) in registry.search_with_vector(query, &vector, 3) {
                assert!(
                    (0.0..=1.0).contains(&confidence),
                    "confidence {confidence} out of [0,1] for query {query:?}"
                );
                assert!(confidence.is_finite(), "confidence must be finite");
            }
        }
        // Exact self-match measures ~1.0, never a constant above it.
        let hits = registry.search_with_vector("pr", &[0.9, 0.1, 0.0], 1);
        assert_eq!(hits.len(), 1);
        assert!(hits[0].0 > 0.99 && hits[0].0 <= 1.0);
    }

    #[tokio::test]
    async fn test_ranking_offline_no_network() {
        // Mock port performs pure in-memory encoding: no sockets, no env, no backend.
        let registry = ranked_registry();
        let port = mock_port(vec![1.0, 0.0, 0.0]);
        let hits = registry
            .search_semantic("review a pull request", 3, &port)
            .await;
        assert!(!hits.is_empty(), "mocked semantic search must rank");
        assert_eq!(hits[0].1.name, "git-pr-reviewer");
        for (confidence, _) in &hits {
            assert!((0.0..=1.0).contains(confidence));
        }
        // Unconfigured port attempts no I/O and degrades to keyword search.
        let offline = EmbeddingPort::new();
        let degraded = registry.search_semantic("cargo", 3, &offline).await;
        let keyword = registry.search("cargo", 3);
        assert_eq!(degraded.len(), keyword.len());
        for (a, b) in degraded.iter().zip(keyword.iter()) {
            assert_eq!(a.1.name, b.1.name);
        }
    }

    #[tokio::test]
    async fn test_keyword_fallback_when_vector_store_empty() {
        // Fresh temp registry: indexed without any port, so zero vectors.
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("skills").join("fallback-skill");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("SKILL.md"),
            "---\nname: fallback-skill\ndescription: \"Skill fallback-skill for testing\"\n---\n\n# fallback-skill\n",
        )
        .unwrap();
        let mut registry = SkillRegistry::new(vec![tmp.path().join("skills")]);
        registry.reindex().await.unwrap();
        assert_eq!(registry.vector_count(), 0);

        let query = "fallback-skill testing";
        let keyword = registry.search(query, 3);
        assert!(!keyword.is_empty(), "keyword search must match");
        // Empty query vector, dim mismatch, and unconfigured port all degrade identically.
        let via_empty = registry.search_with_vector(query, &[], 3);
        let via_mismatch = registry.search_with_vector(query, &[1.0, 2.0], 3);
        let via_port = registry
            .search_semantic(query, 3, &EmbeddingPort::new())
            .await;
        for fallback in [via_empty, via_mismatch, via_port] {
            assert_eq!(fallback.len(), keyword.len());
            for (a, b) in fallback.iter().zip(keyword.iter()) {
                assert_eq!(a.1.name, b.1.name);
                assert!((a.0 - b.0).abs() < f32::EPSILON);
            }
        }
    }

    /// Only files named SKILL.md are indexed, so each fixture lives in its own folder.
    fn skill_file(dir: &std::path::Path, folder: &str) -> std::path::PathBuf {
        let d = dir.join(folder);
        std::fs::create_dir_all(&d).unwrap();
        d.join("SKILL.md")
    }

    #[tokio::test]
    async fn registry_rejects_non_skill_entries() {
        let mut registry = SkillRegistry::new(vec![]);

        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("skills");
        std::fs::create_dir_all(&dir).unwrap();

        // Write a valid skill
        std::fs::write(
            skill_file(&dir, "fixture-1"),
            "---\nname: valid-skill\ndescription: \"Valid description\"\n---\n\nContent",
        )
        .unwrap();

        // Write an invalid skill (bad slug)
        std::fs::write(
            skill_file(&dir, "fixture-2"),
            "---\nname: \">-\"\ndescription: \"Valid description\"\n---\n\nContent",
        )
        .unwrap();

        // Write an invalid skill (bad slug space)
        std::fs::write(
            skill_file(&dir, "fixture-3"),
            "---\nname: \"my skill\"\ndescription: \"Valid description\"\n---\n\nContent",
        )
        .unwrap();

        registry.scan_paths = vec![dir];
        let indexed = registry.reindex().await.unwrap();

        assert_eq!(indexed, 1);
        assert_eq!(registry.skills.len(), 1);
        assert!(registry.skills.contains_key("valid-skill"));
    }

    #[tokio::test]
    async fn registry_rejects_empty_description() {
        let mut registry = SkillRegistry::new(vec![]);

        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("skills");
        std::fs::create_dir_all(&dir).unwrap();

        // Write a valid skill
        std::fs::write(
            skill_file(&dir, "fixture-1"),
            "---\nname: valid-skill-two\ndescription: \"Valid description\"\n---\n\nContent",
        )
        .unwrap();

        // Write an invalid skill (empty desc)
        std::fs::write(
            skill_file(&dir, "fixture-2"),
            "---\nname: invalid-skill\ndescription: \"\"\n---\n\nContent",
        )
        .unwrap();

        // Write an invalid skill (1 char desc)
        std::fs::write(
            skill_file(&dir, "fixture-3"),
            "---\nname: invalid-skill-two\ndescription: \"a\"\n---\n\nContent",
        )
        .unwrap();

        registry.scan_paths = vec![dir];
        let indexed = registry.reindex().await.unwrap();

        assert_eq!(indexed, 1);
        assert_eq!(registry.skills.len(), 1);
        assert!(registry.skills.contains_key("valid-skill-two"));
    }

    #[tokio::test]
    async fn test_reindex_with_embeddings_embeds_at_index() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("skills").join("embedded-skill");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("SKILL.md"),
            "---\nname: embedded-skill\ndescription: \"Skill embedded-skill for testing\"\n---\n\n# embedded-skill\n",
        )
        .unwrap();
        let mut registry = SkillRegistry::new(vec![tmp.path().join("skills")]);
        let port = mock_port(vec![0.5, 0.5, 0.5]);
        registry.reindex_with_embeddings(&port).await.unwrap();
        assert_eq!(registry.vector_count(), 1);
        let skill = registry.get("embedded-skill").unwrap();
        assert_eq!(skill.embedding.as_ref().unwrap(), &vec![0.5, 0.5, 0.5]);
        // Unchanged files are not re-embedded, but missing vectors backfill.
        registry.skills.get_mut("embedded-skill").unwrap().embedding = None;
        assert_eq!(registry.embed_missing(&port).await, 1);
        assert_eq!(registry.vector_count(), 1);
    }

    // --- feat-skill-registry-unify (#2600 / D7b, D7c) ---

    #[tokio::test]
    async fn test_build_skill_registry_indexes_every_discovery_root() {
        let workspace = tempfile::tempdir().unwrap();
        let store = tempfile::tempdir().unwrap();
        let ws_skills = workspace.path().join("skills");
        let ws_agents_skills = workspace.path().join(".agents").join("skills");
        write_skill_md(&ws_skills.join("ws-skill"), "ws-skill");
        write_skill_md(&ws_agents_skills.join("agent-skill"), "agent-skill");
        write_skill_md(&store.path().join("store-skill"), "store-skill");

        let _env = SkillStoreEnv::set(store.path()).await;

        // No reindex() call here: the shared constructor must return a registry
        // that is already indexed.
        let registry = build_skill_registry(workspace.path()).await;

        for name in ["ws-skill", "agent-skill", "store-skill"] {
            assert!(
                registry.get(name).is_some(),
                "{name} must be indexed from its discovery root"
            );
        }

        // The configured store replaces the Hermes default, it does not add to it.
        let home = home_dir().expect("HOME must be resolvable for the Hermes default");
        let hermes = super::hermes_store_path(&home);
        assert!(
            !registry.scan_paths.contains(&hermes),
            "the Hermes store must be dropped when XAVIER_SKILL_STORE is set"
        );
        assert_eq!(
            registry.scan_paths,
            vec![ws_skills, ws_agents_skills, store.path().to_path_buf()],
            "exactly the two workspace roots plus the configured store"
        );
    }
}

#[cfg(test)]
mod eval_tests_302 {
    use super::home_dir;
    use super::infer_domains;
    use super::resolve_skill_store;
    use super::SkillRegistry;
    use super::SkillStoreEnv;
    use crate::context::skill_registry::IndexedSkill;
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    use std::path::{Path, PathBuf};

    const EVAL_DIM: usize = 64;

    /// Assert the three pre-existing discovery roots survive an unset variable:
    /// workspace `skills/`, workspace `.agents/skills`, and `$HOME/.hermes/skills`.
    fn assert_three_scan_roots(registry: &SkillRegistry, workspace: &Path) {
        let home = home_dir().expect("HOME must be resolvable for the Hermes default");
        let hermes = super::hermes_store_path(&home);
        assert!(
            registry.scan_paths.contains(&workspace.join("skills")),
            "workspace skills/ must stay a scan root"
        );
        assert!(
            registry
                .scan_paths
                .contains(&workspace.join(".agents").join("skills")),
            "workspace .agents/skills must stay a scan root"
        );
        assert!(
            registry.scan_paths.contains(&hermes),
            "Hermes store must stay a scan root when XAVIER_SKILL_STORE is unset"
        );
        assert_eq!(
            registry.scan_paths.len(),
            3,
            "exactly the three pre-existing discovery roots, no more"
        );
    }

    /// Deterministic hashed bag-of-words embedder (offline, zero I/O).
    /// Fixed hasher keys make vectors stable across runs of one binary.
    fn hashed_bow(text: &str) -> Vec<f32> {
        let mut vec = vec![0.0_f32; EVAL_DIM];
        for word in text
            .to_lowercase()
            .split(|c: char| !c.is_alphanumeric())
            .filter(|w| w.len() >= 3)
        {
            let mut hasher = DefaultHasher::new();
            word.hash(&mut hasher);
            vec[(hasher.finish() % EVAL_DIM as u64) as usize] += 1.0;
        }
        let norm: f32 = vec.iter().map(|x| x * x).sum::<f32>().sqrt();
        if norm > 0.0 {
            for x in vec.iter_mut() {
                *x /= norm;
            }
        }
        vec
    }

    struct BowEmbedder;

    #[async_trait::async_trait]
    impl crate::embedding::Embedder for BowEmbedder {
        async fn encode(&self, text: &str) -> Result<Vec<f32>, crate::embedding::EmbeddingError> {
            Ok(hashed_bow(text))
        }

        fn dimension(&self) -> usize {
            EVAL_DIM
        }
    }

    fn eval_registry() -> SkillRegistry {
        let skills = [
            (
                "git-pr-reviewer",
                "Verify GitHub pull requests with evidence and inline comments",
            ),
            (
                "rust-tester",
                "Run cargo test suites for Rust code and report failures",
            ),
            (
                "deploy-publisher",
                "Publish releases to production hosting with rollback support",
            ),
            (
                "sql-migrator",
                "Write PostgreSQL schema migrations with downtime safety",
            ),
            (
                "incident-triage",
                "Triage production alerts and page the on-call engineer",
            ),
            (
                "doc-writer",
                "Write user documentation and API reference guides",
            ),
            (
                "perf-profiler",
                "Profile CPU hotspots and optimize latency bottlenecks",
            ),
            (
                "secret-rotator",
                "Rotate API keys and database credentials safely",
            ),
            (
                "chatbot-greeter",
                "Greet new users and answer onboarding questions",
            ),
            (
                "log-archiver",
                "Archive old log files to cold storage buckets",
            ),
        ];
        let mut registry = SkillRegistry::new(vec![]);
        for (name, desc) in skills {
            let text = super::skill_embed_text(name, desc);
            registry.skills.insert(
                name.to_string(),
                IndexedSkill {
                    name: name.to_string(),
                    description: desc.to_string(),
                    domains: infer_domains(desc, desc),
                    content_hash: format!("eval-{name}"),
                    token_cost: 100,
                    content: format!("# {name}\n{desc}"),
                    source_path: format!("eval/{name}"),
                    embedding: Some(hashed_bow(&text)),
                    disable_model_invocation: false,
                },
            );
        }
        registry
    }

    /// Labeled eval set: (query, expected skill). Paraphrases share content
    /// vocabulary with the target description (honest keyword-adjacent eval).
    fn labeled_queries() -> Vec<(&'static str, &'static str)> {
        vec![
            ("review my pull request", "git-pr-reviewer"),
            ("check pull request evidence", "git-pr-reviewer"),
            ("run cargo tests", "rust-tester"),
            ("rust test failures", "rust-tester"),
            ("publish release production", "deploy-publisher"),
            ("production rollback release", "deploy-publisher"),
            ("postgres schema migration", "sql-migrator"),
            ("database migration downtime", "sql-migrator"),
            ("triage production alerts", "incident-triage"),
            ("page on-call engineer", "incident-triage"),
            ("write API documentation", "doc-writer"),
            ("user guides reference", "doc-writer"),
            ("profile CPU latency", "perf-profiler"),
            ("optimize hotspots bottlenecks", "perf-profiler"),
            ("rotate API keys", "secret-rotator"),
            ("database credentials rotation", "secret-rotator"),
            ("greet new users", "chatbot-greeter"),
            ("onboarding questions help", "chatbot-greeter"),
            ("archive log files", "log-archiver"),
            ("cold storage logs", "log-archiver"),
        ]
    }

    #[test]
    fn test_semantic_rank_recall_at_3() {
        let registry = eval_registry();
        let queries = labeled_queries();
        assert!(queries.len() >= 20, "eval set must hold >= 20 queries");
        let mut hits_at_3 = 0usize;
        let mut reciprocal_sum = 0.0_f32;
        for (query, expected) in &queries {
            let qv = hashed_bow(query);
            let ranked = registry.search_with_vector(query, &qv, 3);
            if let Some(rank) = ranked.iter().position(|(_, s)| s.name == *expected) {
                hits_at_3 += 1;
                reciprocal_sum += 1.0 / (rank as f32 + 1.0);
            }
        }
        let recall_at_3 = hits_at_3 as f32 / queries.len() as f32;
        let mrr = reciprocal_sum / queries.len() as f32;
        println!("skill-ranking eval: Recall@3={recall_at_3:.3} MRR={mrr:.3}");
        assert!(
            recall_at_3 >= 0.8,
            "Recall@3 {recall_at_3:.3} below 0.8 threshold"
        );
    }

    #[test]
    fn home_falls_back_to_user_profile() {
        let home = || Some(std::ffi::OsString::from("/home/agent"));
        let profile = || Some(std::ffi::OsString::from("C:/Users/agent"));
        let empty = || Some(std::ffi::OsString::new());

        assert_eq!(
            super::resolve_home(home(), profile()),
            Some(PathBuf::from("/home/agent"))
        );
        for unset in [None, empty()] {
            assert_eq!(
                super::resolve_home(unset, profile()),
                Some(PathBuf::from("C:/Users/agent"))
            );
        }
        assert_eq!(super::resolve_home(None, empty()), None);
    }

    #[test]
    fn test_resolve_skill_store_wiring() {
        let home = tempfile::tempdir().unwrap();
        let expected_hermes = super::hermes_store_path(home.path());

        // Unset env var resolves to Hermes store default
        assert_eq!(
            resolve_skill_store(None, Some(home.path())),
            Some(expected_hermes.clone())
        );

        // Empty env var is treated as unset
        assert_eq!(
            resolve_skill_store(Some("".to_string()), Some(home.path())),
            Some(expected_hermes.clone())
        );

        // Whitespace-only env var is treated as unset
        assert_eq!(
            resolve_skill_store(Some("   \t  \n".to_string()), Some(home.path())),
            Some(expected_hermes)
        );

        // Real override is respected
        let override_dir = tempfile::tempdir().unwrap();
        let override_path = override_dir.path().to_path_buf();
        assert_eq!(
            resolve_skill_store(
                Some(override_path.to_string_lossy().to_string()),
                Some(home.path())
            ),
            Some(override_path.clone())
        );

        // Real override without home is also respected
        assert_eq!(
            resolve_skill_store(Some(override_path.to_string_lossy().to_string()), None),
            Some(override_path)
        );

        // Unset, empty, or whitespace without home returns None
        assert_eq!(resolve_skill_store(None, None), None);
        assert_eq!(resolve_skill_store(Some("".to_string()), None), None);
        assert_eq!(resolve_skill_store(Some("   ".to_string()), None), None);
    }

    #[tokio::test]
    async fn test_skill_store_env_override_respected() {
        let workspace = tempfile::tempdir().unwrap();
        let override_store = tempfile::tempdir().unwrap();
        let _env = SkillStoreEnv::set(override_store.path()).await;

        let registry = SkillRegistry::with_defaults(workspace.path());

        let home = home_dir().expect("HOME must be resolvable for the Hermes default");
        let default_hermes = super::hermes_store_path(&home);
        assert!(
            !registry.scan_paths.contains(&default_hermes),
            "Canonical hermes store should not be included when overridden"
        );
        assert!(
            registry
                .scan_paths
                .contains(&override_store.path().to_path_buf()),
            "Overridden store should be included in scan paths"
        );
        assert_eq!(
            registry.scan_paths.len(),
            3,
            "Scan paths should exactly include 2 workspace defaults and the override"
        );
    }

    #[tokio::test]
    async fn test_with_defaults_skill_store_env_wiring() {
        let workspace = tempfile::tempdir().unwrap();
        let override_store = tempfile::tempdir().unwrap();
        let skill_dir = override_store.path().join("env-override-skill");
        std::fs::create_dir_all(&skill_dir).unwrap();
        std::fs::write(
            skill_dir.join("SKILL.md"),
            "---\nname: env-override-skill\ndescription: \"Skill env-override-skill for testing\"\n---\n\n# env-override-skill\n",
        )
        .unwrap();
        let mut env = SkillStoreEnv::set(override_store.path()).await;

        // The public constructor must read the real environment variable, so
        // removing the `std::env::var` read in `with_defaults` breaks this test.
        let mut registry = SkillRegistry::with_defaults(workspace.path());
        let home = home_dir().expect("HOME must be resolvable for the Hermes default");
        let default_hermes = super::hermes_store_path(&home);
        assert!(
            !registry.scan_paths.contains(&default_hermes),
            "XAVIER_SKILL_STORE must drop the canonical Hermes store"
        );

        // Documented behavior on a bad value: warn (see with_defaults) but the
        // override still replaces Hermes rather than silently failing open.
        env.replace(Path::new("/nonexistent/xavier-skill-store"));
        let missing = SkillRegistry::with_defaults(workspace.path());
        assert!(
            !missing.scan_paths.contains(&default_hermes),
            "a missing configured store still replaces the Hermes store"
        );
        assert!(missing
            .scan_paths
            .contains(&PathBuf::from("/nonexistent/xavier-skill-store")));

        // The environment is only read by the constructors above, so this reindex
        // needs no lock juggling: the guard restores the original value on unwind.
        let indexed = registry.reindex().await.unwrap();
        assert!(
            indexed >= 1,
            "expected the XAVIER_SKILL_STORE skill to be indexed"
        );
        assert!(
            registry.get("env-override-skill").is_some(),
            "the configured store must actually be scanned"
        );
    }

    #[tokio::test]
    async fn test_unset_skill_env_preserves_all_three_scan_roots() {
        let workspace = tempfile::tempdir().unwrap();
        let mut env = SkillStoreEnv::unset().await;

        // Unset keeps every current discovery root.
        let unset = SkillRegistry::with_defaults(workspace.path());
        assert_three_scan_roots(&unset, workspace.path());
        let built = crate::context::skill_registry::build_skill_registry(workspace.path()).await;
        assert_three_scan_roots(&built, workspace.path());

        // Empty is treated as unset and keeps the same three roots.
        env.replace(Path::new("   \t "));
        let empty = SkillRegistry::with_defaults(workspace.path());
        assert_three_scan_roots(&empty, workspace.path());
    }

    #[test]
    fn test_unset_home_fails_open_workspace_only() {
        let workspace = tempfile::tempdir().unwrap();

        let registry = SkillRegistry::with_paths(workspace.path(), None, None);

        assert_eq!(
            registry.scan_paths.len(),
            2,
            "Only workspace scan paths should be included when home is not set"
        );
        assert!(registry
            .scan_paths
            .contains(&workspace.path().join("skills")));
        assert!(registry
            .scan_paths
            .contains(&workspace.path().join(".agents").join("skills")));
    }
}
