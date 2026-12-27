//! SQLite database for storing code graph
// Build force-recompile 2026-05-27

pub mod benchmarks;

use crate::error::{GraphError, Result};
use crate::types::{
    CodeEdge, ComplexityHotspot, EdgeType, HubNode, IndexStats, Language, LanguageCount,
    MemorySymbolLink, QueryResult, Symbol, SymbolKind,
};
use rusqlite::{params, Connection};
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::Mutex;
use tracing::{debug, info};

const DEFAULT_PROJECT_ID: &str = "default";

static DB_CACHE: std::sync::OnceLock<
    parking_lot::RwLock<std::collections::HashMap<PathBuf, Arc<Mutex<Connection>>>>,
> = std::sync::OnceLock::new();

fn db_cache(
) -> &'static parking_lot::RwLock<std::collections::HashMap<PathBuf, Arc<Mutex<Connection>>>> {
    DB_CACHE.get_or_init(|| parking_lot::RwLock::new(std::collections::HashMap::new()))
}

fn normalize_path(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
}

/// Insert into the global connection cache with a hard cap.
///
/// Every distinct path held here pins an open SQLite connection (WAL fds)
/// forever. Long test suites / servers touching many DBs exhaust the fd
/// table (ulimit 1024 -> "unable to open database file" in late tests).
/// Keeps the hot path, evicts the rest; evicted holders keep working
/// (their Arc owns the conn) and reopen transparently on next `new()`.
fn cache_insert_capped(norm_path: PathBuf, conn: Arc<Mutex<Connection>>) {
    const MAX_CACHED_DBS: usize = 64;
    let mut cache = db_cache().write();
    cache.insert(norm_path.clone(), conn);
    if cache.len() > MAX_CACHED_DBS {
        cache.retain(|p, _| *p == norm_path);
    }
}

/// Standalone helper to execute WAL checkpoint (TRUNCATE).
pub fn checkpoint_wal(conn: &Connection) {
    let _ = conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);");
}

/// Flush and checkpoint all cached CodeGraphDB connections gracefully (wal_checkpoint(TRUNCATE)).
pub fn flush_and_close_cache() {
    let mut cache = db_cache().write();
    for (path, conn_arc) in cache.drain() {
        if let Ok(conn) = conn_arc.lock() {
            checkpoint_wal(&conn);
            debug!(
                "Flushed WAL checkpoint for cached CodeGraphDB at {:?}",
                path
            );
        }
    }
}

/// Unload and checkpoint a specific CodeGraphDB connection from the cache.
pub fn unload_db(path: &Path) -> bool {
    let norm_path = normalize_path(path);
    let mut cache = db_cache().write();
    if let Some(conn_arc) = cache.remove(&norm_path) {
        if let Ok(conn) = conn_arc.lock() {
            checkpoint_wal(&conn);
            debug!(
                "Flushed WAL checkpoint and unloaded CodeGraphDB at {:?}",
                norm_path
            );
        }
        true
    } else {
        false
    }
}

/// Clear the connection cache (e.g. for testing).
pub fn clear_cache() {
    db_cache().write().clear();
}

#[derive(Clone)]
pub struct CodeGraphDB {
    conn: Arc<Mutex<Connection>>,
}

fn parse_language(value: &str) -> Language {
    serde_json::from_str(value).unwrap_or(match value {
        "Rust" => Language::Rust,
        "TypeScript" => Language::TypeScript,
        "JavaScript" => Language::JavaScript,
        "Python" => Language::Python,
        "Go" => Language::Go,
        "Java" => Language::Java,
        "C" => Language::C,
        "Cpp" => Language::Cpp,
        _ => Language::Unknown,
    })
}

fn parse_symbol_kind(value: &str) -> SymbolKind {
    serde_json::from_str(value).unwrap_or(match value {
        "Function" => SymbolKind::Function,
        "Struct" => SymbolKind::Struct,
        "Enum" => SymbolKind::Enum,
        "Trait" => SymbolKind::Trait,
        "Impl" => SymbolKind::Impl,
        "Class" => SymbolKind::Class,
        "Method" => SymbolKind::Method,
        "Variable" => SymbolKind::Variable,
        "Constant" => SymbolKind::Constant,
        "Import" => SymbolKind::Import,
        "Export" => SymbolKind::Export,
        "Module" => SymbolKind::Module,
        "File" => SymbolKind::File,
        "Route" => SymbolKind::Route,
        _ => SymbolKind::Symbol,
    })
}

pub fn serialize_embedding(embedding: &[f32]) -> Vec<u8> {
    embedding.iter().flat_map(|v| v.to_le_bytes()).collect()
}

pub fn deserialize_embedding(data: &[u8]) -> Vec<f32> {
    // MSRV 1.75 does not support `as_chunks`. Use `chunks_exact` until
    // the MSRV is bumped past 1.88.
    data.chunks_exact(4)
        .map(|chunk| f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]))
        .collect()
}

fn parse_edge_type(value: &str) -> EdgeType {
    serde_json::from_str(value).unwrap_or(match value {
        "Calls" => EdgeType::Calls,
        "Defines" => EdgeType::Defines,
        "Uses" => EdgeType::Uses,
        "Imports" => EdgeType::Imports,
        "Contains" => EdgeType::Contains,
        _ => EdgeType::References,
    })
}

fn normalize_symbol_for_insert(symbol: &Symbol) -> Symbol {
    let mut symbol = symbol.clone();
    if symbol.stable_id.as_deref().unwrap_or_default().is_empty() {
        symbol.stable_id = Some(symbol.deterministic_id(DEFAULT_PROJECT_ID));
    }
    symbol
}

fn edge_type_filter(edge_type: Option<EdgeType>) -> Option<&'static str> {
    edge_type.map(|kind| kind.as_str())
}

/// One parsed batch to persist atomically (issue #4279).
///
/// [`CodeGraphDB::apply_parsed_batch`] applies every field in a single
/// transaction, in this order: incident-edge delete for
/// `stale_stable_ids`, file-row delete for `delete_paths`, symbol insert,
/// edge insert, embedding insert, file metadata/hash upserts, stable-id
/// rewrites.
pub struct ApplyParsedBatch<'a> {
    pub stale_stable_ids: &'a [String],
    pub delete_paths: &'a [String],
    pub symbols: &'a [Symbol],
    pub project_root: Option<&'a str>,
    pub edges: &'a [CodeEdge],
    /// `(stable_id, vector)` pairs; inserted inside the same transaction
    /// (GPT-6.2 M1 on #4279: post-commit insertion left a window where the
    /// file's embeddings were deleted but its mtime/hash already looked
    /// current, so an incremental walk would skip the file forever).
    pub embeddings: &'a [(&'a str, &'a [f32])],
    pub mtimes: &'a std::collections::HashMap<String, i64>,
    pub hashes: &'a std::collections::HashMap<String, String>,
    pub rewrites: &'a [(String, String, String)],
}

fn edge_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<CodeEdge> {
    let metadata: Option<String> = row.get(7)?;
    Ok(CodeEdge {
        id: Some(row.get(0)?),
        from_symbol: row.get(1)?,
        to_symbol: row.get(2)?,
        edge_type: parse_edge_type(&row.get::<_, String>(3)?),
        file_path: row.get(4)?,
        line: row.get(5)?,
        confidence: row.get(6)?,
        metadata: metadata.and_then(|value| serde_json::from_str(&value).ok()),
    })
}

impl CodeGraphDB {
    /// Open or create a database at the given path. Uses cached connection if already opened.
    pub fn new(path: &Path) -> Result<Self> {
        let norm_path = normalize_path(path);
        {
            let cache = db_cache().read();
            if let Some(conn) = cache.get(&norm_path) {
                return Ok(Self {
                    conn: Arc::clone(conn),
                });
            }
        }

        info!("Opening database at {:?}", path);

        let conn = Connection::open(path).map_err(|e| GraphError::Database(e.to_string()))?;
        // Allow concurrent access with `xavier http` / local CLI sync.
        let _ = conn.busy_timeout(std::time::Duration::from_secs(15));
        let _ = conn.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL; PRAGMA journal_size_limit = 67108864; /* 64 * 1024 * 1024 */");

        let conn_arc = Arc::new(Mutex::new(conn));
        let db = Self {
            conn: Arc::clone(&conn_arc),
        };

        db.init_schema()?;

        cache_insert_capped(norm_path, conn_arc);
        Ok(db)
    }

    /// Create a new database (overwrite if exists)
    pub fn create_new(path: &Path) -> Result<Self> {
        let norm_path = normalize_path(path);
        db_cache().write().remove(&norm_path);

        info!("Creating NEW database at {:?}", path);

        // Remove existing file if present. SQLite in WAL mode keeps `-wal`
        // and `-shm` sidecars: leaving stale ones behind makes the fresh DB
        // open with "disk image is malformed" or resurrect old rows.
        if path.exists() {
            std::fs::remove_file(path).map_err(|e| GraphError::Database(e.to_string()))?;
        }
        for suffix in ["-wal", "-shm"] {
            let sidecar = PathBuf::from(format!("{}{}", path.display(), suffix));
            if sidecar.exists() {
                std::fs::remove_file(&sidecar).map_err(|e| GraphError::Database(e.to_string()))?;
            }
        }

        let conn = Connection::open(path).map_err(|e| GraphError::Database(e.to_string()))?;
        let _ = conn.busy_timeout(std::time::Duration::from_secs(15));
        let _ = conn.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL; PRAGMA journal_size_limit = 67108864; /* 64 * 1024 * 1024 */");

        let conn_arc = Arc::new(Mutex::new(conn));
        let db = Self {
            conn: Arc::clone(&conn_arc),
        };

        db.init_schema()?;

        cache_insert_capped(norm_path, conn_arc);
        Ok(db)
    }

    /// Create an in-memory database
    pub fn in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory().map_err(|e| GraphError::Database(e.to_string()))?;

        let db = Self {
            conn: Arc::new(Mutex::new(conn)),
        };

        db.init_schema()?;
        Ok(db)
    }

    /// Checkpoint the WAL log for this database instance using wal_checkpoint(TRUNCATE).
    pub fn checkpoint_wal(&self) -> Result<()> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| GraphError::Database(format!("lock poisoned: {}", e)))?;
        checkpoint_wal(&conn);
        debug!("Flushed WAL checkpoint (TRUNCATE) for CodeGraphDB instance");
        Ok(())
    }

    /// Initialize database schema
    fn init_schema(&self) -> Result<()> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| GraphError::Database(format!("lock poisoned: {}", e)))?;

        conn.execute_batch(
            r#"
            CREATE TABLE IF NOT EXISTS symbols (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                stable_id TEXT NOT NULL DEFAULT '',
                name TEXT NOT NULL,
                kind TEXT NOT NULL,
                lang TEXT NOT NULL,
                file_path TEXT NOT NULL,
                start_line INTEGER NOT NULL,
                end_line INTEGER NOT NULL,
                start_col INTEGER NOT NULL,
                end_col INTEGER NOT NULL,
                signature TEXT,
                parent TEXT,
                complexity REAL,
                created_at DATETIME DEFAULT CURRENT_TIMESTAMP
            );

            CREATE INDEX IF NOT EXISTS idx_symbols_name ON symbols(name);
            CREATE INDEX IF NOT EXISTS idx_symbols_kind ON symbols(kind);
            CREATE INDEX IF NOT EXISTS idx_symbols_lang ON symbols(lang);
            CREATE INDEX IF NOT EXISTS idx_symbols_file ON symbols(file_path);

            CREATE TABLE IF NOT EXISTS refs (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                symbol_id INTEGER NOT NULL,
                file_path TEXT NOT NULL,
                line INTEGER NOT NULL,
                col INTEGER NOT NULL,
                context TEXT,
                FOREIGN KEY (symbol_id) REFERENCES symbols(id)
            );

            CREATE INDEX IF NOT EXISTS idx_refs_symbol ON refs(symbol_id);

            CREATE TABLE IF NOT EXISTS imports (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                from_path TEXT NOT NULL,
                to_path TEXT NOT NULL,
                file_path TEXT NOT NULL,
                line INTEGER NOT NULL
            );

            CREATE INDEX IF NOT EXISTS idx_imports_file ON imports(file_path);

            CREATE TABLE IF NOT EXISTS edges (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                from_symbol TEXT NOT NULL,
                to_symbol TEXT NOT NULL,
                edge_type TEXT NOT NULL,
                file_path TEXT NOT NULL,
                line INTEGER NOT NULL,
                confidence REAL NOT NULL DEFAULT 1.0,
                metadata TEXT,
                created_at DATETIME DEFAULT CURRENT_TIMESTAMP,
                UNIQUE(from_symbol, to_symbol, edge_type, file_path, line)
            );

            CREATE INDEX IF NOT EXISTS idx_edges_from ON edges(from_symbol);
            CREATE INDEX IF NOT EXISTS idx_edges_to ON edges(to_symbol);
            CREATE INDEX IF NOT EXISTS idx_edges_type ON edges(edge_type);
            CREATE INDEX IF NOT EXISTS idx_edges_file ON edges(file_path);

            CREATE TABLE IF NOT EXISTS metadata (
                key TEXT PRIMARY KEY,
                value TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS projects (
                root TEXT PRIMARY KEY,
                name TEXT NOT NULL,
                created_at DATETIME DEFAULT CURRENT_TIMESTAMP
            );

            CREATE TABLE IF NOT EXISTS file_metadata (
                path TEXT PRIMARY KEY,
                mtime INTEGER NOT NULL,
                project_root TEXT
            );

            CREATE TABLE IF NOT EXISTS file_hashes (
                path TEXT PRIMARY KEY,
                hash TEXT NOT NULL
            );

            -- O4: legacy default-project stable_id -> current project-scoped id.
            CREATE TABLE IF NOT EXISTS stable_id_rewrites (
                legacy_id TEXT PRIMARY KEY,
                current_id TEXT NOT NULL,
                project_id TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS symbol_embeddings (
                stable_id TEXT PRIMARY KEY,
                embedding BLOB NOT NULL,
                created_at DATETIME DEFAULT CURRENT_TIMESTAMP
            );

            CREATE INDEX IF NOT EXISTS idx_symbol_embeddings_stable_id ON symbol_embeddings(stable_id);

            CREATE TABLE IF NOT EXISTS memory_symbol_links (
                memory_id TEXT NOT NULL,
                symbol_id TEXT NOT NULL,
                confidence REAL NOT NULL DEFAULT 1.0,
                created_at DATETIME DEFAULT CURRENT_TIMESTAMP,
                PRIMARY KEY (memory_id, symbol_id)
            );

            CREATE INDEX IF NOT EXISTS idx_msl_symbol ON memory_symbol_links(symbol_id);
            CREATE INDEX IF NOT EXISTS idx_msl_memory ON memory_symbol_links(memory_id);
            "#,
        )
        .map_err(|e| GraphError::Database(e.to_string()))?;

        drop(conn);
        self.ensure_column("symbols", "stable_id", "TEXT NOT NULL DEFAULT ''")?;
        self.ensure_column("symbols", "signature", "TEXT")?;
        self.ensure_column("symbols", "parent", "TEXT")?;
        self.ensure_column("symbols", "complexity", "REAL")?;
        self.ensure_column("symbols", "project_root", "TEXT")?;
        self.ensure_column("edges", "project_root", "TEXT")?;
        self.ensure_column("file_metadata", "project_root", "TEXT")?;

        // Create indexes that might depend on added columns
        {
            let conn = self
                .conn
                .lock()
                .map_err(|e| GraphError::Database(format!("lock poisoned: {}", e)))?;
            conn.execute_batch(
                "CREATE UNIQUE INDEX IF NOT EXISTS idx_symbols_stable_id ON symbols(stable_id);",
            )
            .map_err(|e| GraphError::Database(e.to_string()))?;
        }

        // Initialize FTS5 virtual table for symbols (upgrade legacy schemas without stable_id).
        {
            let conn = self
                .conn
                .lock()
                .map_err(|e| GraphError::Database(format!("lock poisoned: {}", e)))?;
            self.ensure_symbols_fts(&conn)?;
        }

        // Cleanup bloated legacy memory_symbol_links if present (> 100,000 rows)
        {
            let conn = self
                .conn
                .lock()
                .map_err(|e| GraphError::Database(format!("lock poisoned: {}", e)))?;
            let count: i64 = conn
                .query_row("SELECT COUNT(*) FROM memory_symbol_links", [], |row| {
                    row.get(0)
                })
                .unwrap_or(0);
            if count > 100_000 {
                info!(
                    "Bloated memory_symbol_links table detected ({} rows); purging and vacuuming",
                    count
                );
                let _ = conn.execute_batch("DELETE FROM memory_symbol_links; VACUUM;");
            }
        }

        info!("Database schema initialized");
        Ok(())
    }

    /// Ensure `symbols_fts` has the current schema (name + stable_id + file_path).
    ///
    /// Older DBs created FTS with content='symbols' and no `stable_id` column.
    /// `CREATE VIRTUAL TABLE IF NOT EXISTS` is a no-op on those — drop & rebuild.
    fn ensure_symbols_fts(&self, conn: &rusqlite::Connection) -> Result<()> {
        let fts_exists: i64 = conn
            .query_row(
                "SELECT count(*) FROM sqlite_master WHERE type='table' AND name='symbols_fts'",
                [],
                |row: &rusqlite::Row| row.get(0),
            )
            .map_err(|e| GraphError::Database(e.to_string()))?;

        let needs_rebuild = if fts_exists > 0 {
            // fts5 exposes columns via pragma_table_info
            let has_stable: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM pragma_table_info('symbols_fts') WHERE name='stable_id'",
                    [],
                    |row: &rusqlite::Row| row.get(0),
                )
                .unwrap_or(0);
            has_stable == 0
        } else {
            false
        };

        if needs_rebuild {
            // Drop content-sync triggers from the old content='symbols' FTS, if any.
            let _ = conn.execute_batch(
                "DROP TRIGGER IF EXISTS symbols_ai;
                 DROP TRIGGER IF EXISTS symbols_ad;
                 DROP TRIGGER IF EXISTS symbols_au;
                 DROP TABLE IF EXISTS symbols_fts;",
            );
        }

        conn.execute_batch(
            r#"
            CREATE VIRTUAL TABLE IF NOT EXISTS symbols_fts USING fts5(
                name,
                stable_id UNINDEXED,
                file_path UNINDEXED
            );
            "#,
        )
        .map_err(|e| GraphError::Database(e.to_string()))?;

        // Rebuild / fill FTS from symbols (safe after drop or on fresh table).
        if needs_rebuild || fts_exists == 0 {
            conn.execute_batch(
                r#"
                INSERT INTO symbols_fts (name, stable_id, file_path)
                SELECT s.name, s.stable_id, s.file_path FROM symbols s;
                "#,
            )
            .map_err(|e| GraphError::Database(e.to_string()))?;
        } else {
            // Incremental fill for any symbols missing from FTS.
            conn.execute_batch(
                r#"
                INSERT INTO symbols_fts (name, stable_id, file_path)
                SELECT s.name, s.stable_id, s.file_path FROM symbols s
                LEFT JOIN symbols_fts f ON s.stable_id = f.stable_id
                WHERE 0;
                "#,
            )
            .map_err(|e| GraphError::Database(e.to_string()))?;
        }

        Ok(())
    }

    fn ensure_column(&self, table: &str, column: &str, definition: &str) -> Result<()> {
        let allowed_tables = ["symbols", "edges", "file_metadata"];
        let allowed_columns = [
            "stable_id",
            "signature",
            "parent",
            "complexity",
            "project_root",
        ];

        if !allowed_tables.contains(&table) {
            return Err(GraphError::Database(format!(
                "Invalid table name: {}",
                table
            )));
        }
        if !allowed_columns.contains(&column) {
            return Err(GraphError::Database(format!(
                "Invalid column name: {}",
                column
            )));
        }

        let conn = self
            .conn
            .lock()
            .map_err(|e| GraphError::Database(format!("lock poisoned: {}", e)))?;
        let mut stmt = conn
            .prepare(&format!("PRAGMA table_info({})", table))
            .map_err(|e| GraphError::Database(e.to_string()))?;
        let exists = stmt
            .query_map([], |row| row.get::<_, String>(1))
            .map_err(|e| GraphError::Database(e.to_string()))?
            .filter_map(|value| value.ok())
            .any(|name| name == column);
        drop(stmt);

        if !exists {
            conn.execute_batch(&format!(
                "ALTER TABLE {} ADD COLUMN {} {};",
                table, column, definition
            ))
            .map_err(|e| GraphError::Database(e.to_string()))?;
        }
        Ok(())
    }

    /// Insert a symbol
    pub fn insert_symbol(&self, symbol: &Symbol) -> Result<i64> {
        self.insert_symbol_with_root(symbol, symbol.project_root.as_deref())
    }

    /// Insert a symbol with an explicit project root
    pub fn insert_symbol_with_root(
        &self,
        symbol: &Symbol,
        project_root: Option<&str>,
    ) -> Result<i64> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| GraphError::Database(format!("lock poisoned: {}", e)))?;
        let symbol = normalize_symbol_for_insert(symbol);
        let stable_id = symbol.stable_id.clone().unwrap_or_default();
        let root = project_root.or(symbol.project_root.as_deref());

        conn.execute(
            r#"INSERT INTO symbols (stable_id, name, kind, lang, file_path, start_line, end_line, start_col, end_col, signature, parent, complexity, project_root)
               VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)
               ON CONFLICT(stable_id) DO UPDATE SET
                 name=excluded.name,
                 kind=excluded.kind,
                 lang=excluded.lang,
                 file_path=excluded.file_path,
                 start_line=excluded.start_line,
                 end_line=excluded.end_line,
                 start_col=excluded.start_col,
                 end_col=excluded.end_col,
                 signature=excluded.signature,
                 parent=excluded.parent,
                 complexity=excluded.complexity,
                 project_root=excluded.project_root"#,
            params![
                &stable_id,
                symbol.name,
                format!("{:?}", symbol.kind),
                format!("{:?}", symbol.lang),
                symbol.file_path,
                symbol.start_line,
                symbol.end_line,
                symbol.start_col,
                symbol.end_col,
                symbol.signature,
                symbol.parent,
                symbol.complexity,
                root,
            ],
        )
        .map_err(|e| GraphError::Database(e.to_string()))?;

        // Sync FTS5 virtual table
        conn.execute(
            "DELETE FROM symbols_fts WHERE stable_id = ?1",
            params![&stable_id],
        )
        .map_err(|e| GraphError::Database(e.to_string()))?;

        conn.execute(
            "INSERT INTO symbols_fts (name, stable_id, file_path) VALUES (?1, ?2, ?3)",
            params![&symbol.name, &stable_id, &symbol.file_path],
        )
        .map_err(|e| GraphError::Database(e.to_string()))?;

        conn.query_row(
            "SELECT id FROM symbols WHERE stable_id = ?1",
            params![&stable_id],
            |row: &rusqlite::Row| row.get(0),
        )
        .map_err(|e| GraphError::Database(e.to_string()))
    }

    /// Insert multiple symbols in a batch
    pub fn insert_symbols(&self, symbols: &[Symbol]) -> Result<()> {
        self.insert_symbols_with_root(symbols, None)
    }

    pub fn insert_symbols_with_root(
        &self,
        symbols: &[Symbol],
        project_root: Option<&str>,
    ) -> Result<()> {
        let mut conn = self
            .conn
            .lock()
            .map_err(|e| GraphError::Database(format!("lock poisoned: {}", e)))?;

        let tx = conn
            .transaction()
            .map_err(|e| GraphError::Database(e.to_string()))?;

        Self::insert_symbols_with_root_in_tx(&tx, symbols, project_root)?;

        tx.commit()
            .map_err(|e| GraphError::Database(e.to_string()))?;

        debug!("Inserted {} symbols", symbols.len());
        Ok(())
    }

    fn insert_symbols_with_root_in_tx(
        tx: &rusqlite::Transaction<'_>,
        symbols: &[Symbol],
        project_root: Option<&str>,
    ) -> Result<()> {
        {
            let mut stmt = tx
                .prepare(
                    r#"INSERT INTO symbols (stable_id, name, kind, lang, file_path, start_line, end_line, start_col, end_col, signature, parent, complexity, project_root)
                       VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)
                       ON CONFLICT(stable_id) DO UPDATE SET
                         name=excluded.name,
                         kind=excluded.kind,
                         lang=excluded.lang,
                         file_path=excluded.file_path,
                         start_line=excluded.start_line,
                         end_line=excluded.end_line,
                         start_col=excluded.start_col,
                         end_col=excluded.end_col,
                         signature=excluded.signature,
                         parent=excluded.parent,
                         complexity=excluded.complexity,
                         project_root=excluded.project_root"#,
                )
                .map_err(|e| GraphError::Database(e.to_string()))?;

            let mut insert_fts_stmt = tx
                .prepare("INSERT INTO symbols_fts (name, stable_id, file_path) VALUES (?1, ?2, ?3)")
                .map_err(|e| GraphError::Database(e.to_string()))?;

            // A repeated id keeps its last row, like the upsert below.
            let mut fts_rows = std::collections::HashMap::new();
            for (position, symbol) in symbols.iter().enumerate() {
                let symbol = normalize_symbol_for_insert(symbol);
                let stable_id = symbol.stable_id.clone().unwrap_or_default();
                let root = project_root.or(symbol.project_root.as_deref());
                stmt.execute(params![
                    &stable_id,
                    symbol.name,
                    format!("{:?}", symbol.kind),
                    format!("{:?}", symbol.lang),
                    symbol.file_path,
                    symbol.start_line,
                    symbol.end_line,
                    symbol.start_col,
                    symbol.end_col,
                    symbol.signature,
                    symbol.parent,
                    symbol.complexity,
                    root,
                ])
                .map_err(|e| GraphError::Database(e.to_string()))?;

                fts_rows.insert(
                    stable_id,
                    (position, symbol.name.clone(), symbol.file_path.clone()),
                );
            }

            Self::delete_fts_rows_in_tx(tx, "stable_id", fts_rows.keys())?;
            let mut fts_rows: Vec<_> = fts_rows.into_iter().collect();
            fts_rows.sort_unstable_by_key(|(_, (position, _, _))| *position);
            for (stable_id, (_, name, file_path)) in &fts_rows {
                insert_fts_stmt
                    .execute(params![name, stable_id, file_path])
                    .map_err(|e| GraphError::Database(e.to_string()))?;
            }
        }

        Ok(())
    }

    /// Delete the FTS rows whose `column` is one of `values`.
    ///
    /// Only `name` is indexed in `symbols_fts`, so each DELETE scans the whole
    /// table: one statement per batch, never one per row.
    fn delete_fts_rows_in_tx<'a>(
        tx: &rusqlite::Transaction<'_>,
        column: &'static str,
        values: impl Iterator<Item = &'a String>,
    ) -> Result<()> {
        let values: Vec<&String> = values.collect();
        if values.is_empty() {
            return Ok(());
        }
        let values =
            serde_json::to_string(&values).map_err(|e| GraphError::Database(e.to_string()))?;
        tx.execute(
            &format!("DELETE FROM symbols_fts WHERE {column} IN (SELECT value FROM json_each(?1))"),
            params![values],
        )
        .map_err(|e| GraphError::Database(e.to_string()))?;
        Ok(())
    }

    /// Calculate search score for ranking results
    /// exact = 10, prefix = 5, fuzzy = 1, bonus for public/exports
    fn calculate_score(symbol_name: &str, query: &str) -> i32 {
        let name_lower = symbol_name.to_lowercase();
        let query_lower = query.to_lowercase();

        // Exact match (case insensitive)
        if name_lower == query_lower {
            return 10;
        }

        // Prefix match
        if name_lower.starts_with(&query_lower) {
            return 5;
        }

        // Contains match
        if name_lower.contains(&query_lower) {
            return 1;
        }

        // Fuzzy - check if all chars exist in order
        let mut query_chars = query_lower.chars().peekable();
        for c in name_lower.chars() {
            if query_chars.peek() == Some(&c) {
                query_chars.next();
            }
        }
        if query_chars.peek().is_none() {
            return 1;
        }

        0
    }

    /// Helper to build an FTS token-wise query matching multiple words
    fn build_fts_query(query: &str) -> Option<String> {
        let tokens: Vec<String> = query
            .split_whitespace()
            .filter(|s| !s.is_empty())
            // Cap at 8 tokens: intentional bound on FTS query cost.
            .take(8)
            .map(|t| format!("\"{}\"*", t.replace('"', "\"\"")))
            .collect();

        if tokens.is_empty() {
            None
        } else {
            Some(tokens.join(" AND "))
        }
    }

    /// Find symbols by name with hybrid ranking
    pub fn find_symbols(&self, query: &str, limit: usize) -> Result<QueryResult> {
        self.find_symbols_with_root(query, limit, None)
    }

    pub fn find_symbols_with_root(
        &self,
        query: &str,
        limit: usize,
        project_root: Option<&str>,
    ) -> Result<QueryResult> {
        let start = std::time::Instant::now();
        let conn = self
            .conn
            .lock()
            .map_err(|e| GraphError::Database(format!("lock poisoned: {}", e)))?;

        let mut symbols: Vec<Symbol>;

        if query.is_empty() {
            let mut stmt = conn
                .prepare(
                    r#"SELECT id, stable_id, name, kind, lang, file_path, start_line, end_line, start_col, end_col, signature, parent, complexity, project_root
                       FROM symbols
                       WHERE name LIKE ?1 AND (project_root = ?2 OR ?2 IS NULL)"#,
                )
                .map_err(|e| GraphError::Database(e.to_string()))?;

            let pattern = format!("%{}%", query);
            symbols = stmt
                .query_map(params![pattern, project_root], |row| {
                    Ok(Symbol {
                        id: Some(row.get(0)?),
                        stable_id: Some(row.get(1)?),
                        name: row.get(2)?,
                        kind: parse_symbol_kind(&row.get::<_, String>(3)?),
                        lang: parse_language(&row.get::<_, String>(4)?),
                        file_path: row.get(5)?,
                        start_line: row.get(6)?,
                        end_line: row.get(7)?,
                        start_col: row.get(8)?,
                        end_col: row.get(9)?,
                        signature: row.get(10)?,
                        parent: row.get(11)?,
                        complexity: row.get(12)?,
                        project_root: row.get(13).ok(),
                    })
                })
                .map_err(|e| GraphError::Database(e.to_string()))?
                .filter_map(|r| r.ok())
                .collect();
        } else if let Some(fts_query) = Self::build_fts_query(query) {
            // MATCH query with BM25 rank
            let mut stmt = conn
                    .prepare(
                        r#"SELECT s.id, s.stable_id, s.name, s.kind, s.lang, s.file_path, s.start_line, s.end_line, s.start_col, s.end_col, s.signature, s.parent, s.complexity, s.project_root
                           FROM symbols s
                           JOIN symbols_fts ON s.stable_id = symbols_fts.stable_id
                           WHERE symbols_fts MATCH ?1 AND (s.project_root = ?3 OR ?3 IS NULL)
                           ORDER BY bm25(symbols_fts)
                           LIMIT ?2"#,
                    )
                    .map_err(|e| GraphError::Database(e.to_string()))?;

            symbols = stmt
                .query_map(params![fts_query, limit as isize, project_root], |row| {
                    Ok(Symbol {
                        id: Some(row.get(0)?),
                        stable_id: Some(row.get(1)?),
                        name: row.get(2)?,
                        kind: parse_symbol_kind(&row.get::<_, String>(3)?),
                        lang: parse_language(&row.get::<_, String>(4)?),
                        file_path: row.get(5)?,
                        start_line: row.get(6)?,
                        end_line: row.get(7)?,
                        start_col: row.get(8)?,
                        end_col: row.get(9)?,
                        signature: row.get(10)?,
                        parent: row.get(11)?,
                        complexity: row.get(12)?,
                        project_root: row.get(13).ok(),
                    })
                })
                .map_err(|e| GraphError::Database(e.to_string()))?
                .filter_map(|r| r.ok())
                .collect();
        } else {
            symbols = Vec::new();
        }

        // Apply scoring and ranking without mutating semantic fields.
        if !query.is_empty() {
            symbols.sort_by(|a, b| {
                let score_for = |symbol: &Symbol| {
                    let score = Self::calculate_score(&symbol.name, query);
                    let bonus = match symbol.kind {
                        SymbolKind::Function | SymbolKind::Struct => 1,
                        _ => 0,
                    };
                    score + bonus
                };
                score_for(b).cmp(&score_for(a))
            });
        }

        // Apply limit
        symbols.truncate(limit);

        let total = symbols.len();
        let query_time_ms = start.elapsed().as_millis() as u64;

        Ok(QueryResult {
            symbols,
            total,
            query_time_ms,
        })
    }

    /// Find symbols by exact name match
    pub fn find_by_name(&self, name: &str, limit: usize) -> Result<Vec<Symbol>> {
        self.find_by_name_with_root(name, limit, None)
    }

    pub fn find_by_name_with_root(
        &self,
        name: &str,
        limit: usize,
        project_root: Option<&str>,
    ) -> Result<Vec<Symbol>> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| GraphError::Database(format!("lock poisoned: {}", e)))?;

        let mut stmt = conn
            .prepare(
                r#"SELECT id, stable_id, name, kind, lang, file_path, start_line, end_line, start_col, end_col, signature, parent, complexity, project_root
                   FROM symbols
                   WHERE name = ?1 AND (project_root = ?3 OR ?3 IS NULL)
                   LIMIT ?2"#,
            )
            .map_err(|e| GraphError::Database(e.to_string()))?;

        let symbols = stmt
            .query_map(params![name, limit as isize, project_root], |row| {
                Ok(Symbol {
                    id: Some(row.get(0)?),
                    stable_id: Some(row.get(1)?),
                    name: row.get(2)?,
                    kind: parse_symbol_kind(&row.get::<_, String>(3)?),
                    lang: parse_language(&row.get::<_, String>(4)?),
                    file_path: row.get(5)?,
                    start_line: row.get(6)?,
                    end_line: row.get(7)?,
                    start_col: row.get(8)?,
                    end_col: row.get(9)?,
                    signature: row.get(10)?,
                    parent: row.get(11)?,
                    complexity: row.get(12)?,
                    project_root: row.get(13).ok(),
                })
            })
            .map_err(|e| GraphError::Database(e.to_string()))?
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(|e| GraphError::Database(e.to_string()))?;

        Ok(symbols)
    }

    /// Find symbols in a specific file
    pub fn find_by_file(&self, file_path: &str) -> Result<Vec<Symbol>> {
        self.find_by_file_with_root(file_path, None)
    }

    /// Find symbols in a specific file, optionally filtered by project_root
    pub fn find_by_file_with_root(
        &self,
        file_path: &str,
        project_root: Option<&str>,
    ) -> Result<Vec<Symbol>> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| GraphError::Database(format!("lock poisoned: {}", e)))?;

        let mut stmt = conn
            .prepare(
                r#"SELECT id, stable_id, name, kind, lang, file_path, start_line, end_line, start_col, end_col, signature, parent, complexity, project_root
                   FROM symbols
                   WHERE file_path = ?1 AND (project_root = ?2 OR ?2 IS NULL)"#,
            )
            .map_err(|e| GraphError::Database(e.to_string()))?;

        let symbols = stmt
            .query_map(params![file_path, project_root], |row| {
                Ok(Symbol {
                    id: Some(row.get(0)?),
                    stable_id: Some(row.get(1)?),
                    name: row.get(2)?,
                    kind: parse_symbol_kind(&row.get::<_, String>(3)?),
                    lang: parse_language(&row.get::<_, String>(4)?),
                    file_path: row.get(5)?,
                    start_line: row.get(6)?,
                    end_line: row.get(7)?,
                    start_col: row.get(8)?,
                    end_col: row.get(9)?,
                    signature: row.get(10)?,
                    parent: row.get(11)?,
                    complexity: row.get(12)?,
                    project_root: row.get(13).ok(),
                })
            })
            .map_err(|e| GraphError::Database(e.to_string()))?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(|e| GraphError::Database(e.to_string()))?;

        Ok(symbols)
    }

    /// Alias for find_by_file
    pub fn get_symbols_by_file(&self, file_path: &str) -> Result<Vec<Symbol>> {
        self.find_by_file_with_root(file_path, None)
    }

    /// Alias for find_by_file_with_root
    pub fn get_symbols_by_file_with_root(
        &self,
        file_path: &str,
        project_root: Option<&str>,
    ) -> Result<Vec<Symbol>> {
        self.find_by_file_with_root(file_path, project_root)
    }

    /// Find symbols by kind
    pub fn find_by_kind(&self, kind: SymbolKind, limit: usize) -> Result<Vec<Symbol>> {
        self.find_by_kind_with_root(kind, limit, None)
    }

    pub fn find_by_kind_with_root(
        &self,
        kind: SymbolKind,
        limit: usize,
        project_root: Option<&str>,
    ) -> Result<Vec<Symbol>> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| GraphError::Database(format!("lock poisoned: {}", e)))?;

        let mut stmt = conn
            .prepare(
                r#"SELECT id, stable_id, name, kind, lang, file_path, start_line, end_line, start_col, end_col, signature, parent, complexity, project_root
                   FROM symbols
                   WHERE kind = ?1 AND (project_root = ?3 OR ?3 IS NULL)
                   LIMIT ?2"#,
            )
            .map_err(|e| GraphError::Database(e.to_string()))?;

        let kind_str = format!("{:?}", kind);
        let symbols = stmt
            .query_map(params![kind_str, limit as isize, project_root], |row| {
                Ok(Symbol {
                    id: Some(row.get(0)?),
                    stable_id: Some(row.get(1)?),
                    name: row.get(2)?,
                    kind: parse_symbol_kind(&row.get::<_, String>(3)?),
                    lang: parse_language(&row.get::<_, String>(4)?),
                    file_path: row.get(5)?,
                    start_line: row.get(6)?,
                    end_line: row.get(7)?,
                    start_col: row.get(8)?,
                    end_col: row.get(9)?,
                    signature: row.get(10)?,
                    parent: row.get(11)?,
                    complexity: row.get(12)?,
                    project_root: row.get(13).ok(),
                })
            })
            .map_err(|e| GraphError::Database(e.to_string()))?
            .filter_map(|r| r.ok())
            .collect();

        Ok(symbols)
    }

    /// Get statistics
    pub fn stats(&self) -> Result<IndexStats> {
        self.stats_for_project(None)
    }

    /// Get statistics for a specific project
    pub fn stats_for_project(&self, project_root: Option<&str>) -> Result<IndexStats> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| GraphError::Database(format!("lock poisoned: {}", e)))?;

        let (files_query, symbols_query, imports_query, lang_query, query_params): (
            &str,
            &str,
            &str,
            &str,
            Vec<&str>,
        ) = if let Some(root) = project_root {
            (
                "SELECT COUNT(DISTINCT file_path) FROM symbols WHERE project_root = ?1 OR ?1 IS NULL",
                "SELECT COUNT(*) FROM symbols WHERE project_root = ?1 OR ?1 IS NULL",
                "SELECT COUNT(*) FROM edges WHERE edge_type = 'Imports' AND (project_root = ?1 OR ?1 IS NULL)",
                "SELECT lang, COUNT(*) FROM symbols WHERE project_root = ?1 OR ?1 IS NULL GROUP BY lang",
                vec![root],
            )
        } else {
            (
                "SELECT COUNT(DISTINCT file_path) FROM symbols",
                "SELECT COUNT(*) FROM symbols",
                "SELECT COUNT(*) FROM edges WHERE edge_type = 'Imports'",
                "SELECT lang, COUNT(*) FROM symbols GROUP BY lang",
                vec![],
            )
        };

        let total_files: u64 = conn
            .query_row(
                files_query,
                rusqlite::params_from_iter(query_params.iter()),
                |row| row.get::<_, i64>(0).map(|v| v as u64),
            )
            .unwrap_or(0);

        let total_symbols: u64 = conn
            .query_row(
                symbols_query,
                rusqlite::params_from_iter(query_params.iter()),
                |row| row.get::<_, i64>(0).map(|v| v as u64),
            )
            .unwrap_or(0);

        let total_imports: u64 = conn
            .query_row(
                imports_query,
                rusqlite::params_from_iter(query_params.iter()),
                |row| row.get::<_, i64>(0).map(|v| v as u64),
            )
            .unwrap_or(0);

        let mut stmt = conn
            .prepare(lang_query)
            .map_err(|e| GraphError::Database(e.to_string()))?;

        let languages = stmt
            .query_map(rusqlite::params_from_iter(query_params.iter()), |row| {
                let lang_str: String = row.get(0)?;
                let count: u64 = row.get::<_, i64>(1)? as u64;
                Ok(LanguageCount {
                    lang: parse_language(&lang_str),
                    count,
                })
            })
            .map_err(|e| GraphError::Database(e.to_string()))?
            .filter_map(|r| r.ok())
            .collect();

        Ok(IndexStats {
            total_files,
            total_symbols,
            total_imports,
            languages,
            duration_ms: 0,
        })
    }

    pub fn insert_edge(&self, edge: &CodeEdge) -> Result<i64> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| GraphError::Database(format!("lock poisoned: {}", e)))?;
        let metadata = edge.metadata.as_ref().map(|value| value.to_string());
        conn.execute(
            r#"INSERT OR IGNORE INTO edges (from_symbol, to_symbol, edge_type, file_path, line, confidence, metadata)
               VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)"#,
            params![
                edge.from_symbol,
                edge.to_symbol,
                edge.edge_type.as_str(),
                edge.file_path,
                edge.line,
                edge.confidence,
                metadata,
            ],
        )
        .map_err(|e| GraphError::Database(e.to_string()))?;
        Ok(conn.last_insert_rowid())
    }

    pub fn insert_edges(&self, edges: &[CodeEdge]) -> Result<()> {
        let mut conn = self
            .conn
            .lock()
            .map_err(|e| GraphError::Database(format!("lock poisoned: {}", e)))?;
        let tx = conn
            .transaction()
            .map_err(|e| GraphError::Database(e.to_string()))?;
        Self::insert_edges_in_tx(&tx, edges)?;
        tx.commit()
            .map_err(|e| GraphError::Database(e.to_string()))?;
        Ok(())
    }

    fn insert_edges_in_tx(tx: &rusqlite::Transaction<'_>, edges: &[CodeEdge]) -> Result<()> {
        {
            let mut stmt = tx
                .prepare(
                    r#"INSERT OR IGNORE INTO edges (from_symbol, to_symbol, edge_type, file_path, line, confidence, metadata)
                       VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)"#,
                )
                .map_err(|e| GraphError::Database(e.to_string()))?;

            for edge in edges {
                let metadata = edge.metadata.as_ref().map(|value| value.to_string());
                stmt.execute(params![
                    edge.from_symbol,
                    edge.to_symbol,
                    edge.edge_type.as_str(),
                    edge.file_path,
                    edge.line,
                    edge.confidence,
                    metadata,
                ])
                .map_err(|e| GraphError::Database(e.to_string()))?;
            }
        }
        Ok(())
    }

    /// Apply a whole parsed batch in ONE transaction (issue #4279).
    ///
    /// Incident-edge delete, file-row delete, symbol insert, edge insert,
    /// embedding insert, metadata/hash upserts and stable-id rewrites
    /// either all commit or all roll back: a failure (or a kill) after the
    /// deletes can no longer leave a caller edge deleted without its
    /// replacement, which would hide that caller from the next sync's
    /// re-diff.
    ///
    /// Semantics change (GPT-6.2 M1 on #4279): embedding inserts are part
    /// of the transaction and their errors propagate — previously the
    /// indexer inserted embeddings after commit with \`let _ =\`, so a
    /// failure (or a kill) there left the file looking current by
    /// mtime/hash while its vectors were gone. A failed embedding insert
    /// now fails the whole persist, and the caller holds its checkpoint /
    /// retries instead.
    ///
    /// Returns the number of incident edges removed.
    pub fn apply_parsed_batch(&self, batch: &ApplyParsedBatch<'_>) -> Result<usize> {
        let mut conn = self
            .conn
            .lock()
            .map_err(|e| GraphError::Database(format!("lock poisoned: {}", e)))?;
        let tx = conn
            .transaction()
            .map_err(|e| GraphError::Database(e.to_string()))?;

        let removed = Self::delete_edges_referencing_symbols_in_tx(&tx, batch.stale_stable_ids)?;
        Self::batch_delete_file_data_in_tx(&tx, batch.delete_paths)?;
        Self::insert_symbols_with_root_in_tx(&tx, batch.symbols, batch.project_root)?;
        Self::insert_edges_in_tx(&tx, batch.edges)?;
        Self::insert_symbol_embeddings_batch_in_tx(&tx, batch.embeddings)?;
        Self::batch_upsert_file_metadata_in_tx(&tx, batch.mtimes)?;
        Self::batch_upsert_file_hashes_in_tx(&tx, batch.hashes)?;
        Self::record_stable_id_rewrites_in_tx(&tx, batch.rewrites)?;

        tx.commit()
            .map_err(|e| GraphError::Database(e.to_string()))?;

        debug!(
            "Applied parsed batch atomically: {} incident edges removed, {} symbols, {} edges",
            removed,
            batch.symbols.len(),
            batch.edges.len()
        );
        Ok(removed)
    }

    pub fn find_edges_from(
        &self,
        from_symbol: &str,
        edge_type: Option<EdgeType>,
        limit: usize,
    ) -> Result<Vec<CodeEdge>> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| GraphError::Database(format!("lock poisoned: {}", e)))?;
        let edge_type = edge_type_filter(edge_type);
        let sql = if edge_type.is_some() {
            r#"SELECT id, from_symbol, to_symbol, edge_type, file_path, line, confidence, metadata
               FROM edges WHERE from_symbol = ?1 AND edge_type = ?2 LIMIT ?3"#
        } else {
            r#"SELECT id, from_symbol, to_symbol, edge_type, file_path, line, confidence, metadata
               FROM edges WHERE from_symbol = ?1 LIMIT ?2"#
        };
        let mut stmt = conn
            .prepare(sql)
            .map_err(|e| GraphError::Database(e.to_string()))?;
        let rows = if let Some(edge_type) = edge_type {
            stmt.query_map(
                params![from_symbol, edge_type, limit as isize],
                edge_from_row,
            )
            .map_err(|e| GraphError::Database(e.to_string()))?
        } else {
            stmt.query_map(params![from_symbol, limit as isize], edge_from_row)
                .map_err(|e| GraphError::Database(e.to_string()))?
        };
        let collected_rows = rows
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(|e| GraphError::Database(e.to_string()))?;
        Ok(collected_rows)
    }

    pub fn find_edges_to(
        &self,
        to_symbol: &str,
        edge_type: Option<EdgeType>,
        limit: usize,
    ) -> Result<Vec<CodeEdge>> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| GraphError::Database(format!("lock poisoned: {}", e)))?;
        let edge_type = edge_type_filter(edge_type);
        let sql = if edge_type.is_some() {
            r#"SELECT id, from_symbol, to_symbol, edge_type, file_path, line, confidence, metadata
               FROM edges WHERE to_symbol = ?1 AND edge_type = ?2 LIMIT ?3"#
        } else {
            r#"SELECT id, from_symbol, to_symbol, edge_type, file_path, line, confidence, metadata
               FROM edges WHERE to_symbol = ?1 LIMIT ?2"#
        };
        let mut stmt = conn
            .prepare(sql)
            .map_err(|e| GraphError::Database(e.to_string()))?;
        let rows = if let Some(edge_type) = edge_type {
            stmt.query_map(params![to_symbol, edge_type, limit as isize], edge_from_row)
                .map_err(|e| GraphError::Database(e.to_string()))?
        } else {
            stmt.query_map(params![to_symbol, limit as isize], edge_from_row)
                .map_err(|e| GraphError::Database(e.to_string()))?
        };
        let collected_rows = rows
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(|e| GraphError::Database(e.to_string()))?;
        Ok(collected_rows)
    }

    /// O3 situ core: all symbols defined in one file (exact path match).
    pub fn symbols_in_file(&self, file_path: &str) -> Result<Vec<Symbol>> {
        self.symbols_in_file_with_root(file_path, None)
    }

    /// O3 situ core: all symbols defined in one file, optionally filtered by project_root.
    pub fn symbols_in_file_with_root(
        &self,
        file_path: &str,
        project_root: Option<&str>,
    ) -> Result<Vec<Symbol>> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| GraphError::Database(format!("lock poisoned: {}", e)))?;
        let mut stmt = conn
            .prepare(
                r#"SELECT id, stable_id, name, kind, lang, file_path, start_line, end_line, start_col, end_col, signature, parent, complexity, project_root
                   FROM symbols WHERE file_path = ?1 AND (project_root = ?2 OR ?2 IS NULL)"#,
            )
            .map_err(|e| GraphError::Database(e.to_string()))?;
        let rows = stmt
            .query_map(params![file_path, project_root], |row| {
                Ok(Symbol {
                    id: Some(row.get(0)?),
                    stable_id: Some(row.get(1)?),
                    name: row.get(2)?,
                    kind: parse_symbol_kind(&row.get::<_, String>(3)?),
                    lang: parse_language(&row.get::<_, String>(4)?),
                    file_path: row.get(5)?,
                    start_line: row.get(6)?,
                    end_line: row.get(7)?,
                    start_col: row.get(8)?,
                    end_col: row.get(9)?,
                    signature: row.get(10)?,
                    parent: row.get(11)?,
                    complexity: row.get(12)?,
                    project_root: row.get(13).ok(),
                })
            })
            .map_err(|e| GraphError::Database(e.to_string()))?;
        let collected_rows = rows
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(|e| GraphError::Database(e.to_string()))?;
        Ok(collected_rows)
    }

    pub fn symbol_by_stable_id(&self, stable_id: &str) -> Result<Option<Symbol>> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| GraphError::Database(format!("lock poisoned: {}", e)))?;
        let mut stmt = conn
            .prepare(
                r#"SELECT id, stable_id, name, kind, lang, file_path, start_line, end_line, start_col, end_col, signature, parent, complexity, project_root
                   FROM symbols WHERE stable_id = ?1"#,
            )
            .map_err(|e| GraphError::Database(e.to_string()))?;
        let mut rows = stmt
            .query_map(params![stable_id], |row| {
                Ok(Symbol {
                    id: Some(row.get(0)?),
                    stable_id: Some(row.get(1)?),
                    name: row.get(2)?,
                    kind: parse_symbol_kind(&row.get::<_, String>(3)?),
                    lang: parse_language(&row.get::<_, String>(4)?),
                    file_path: row.get(5)?,
                    start_line: row.get(6)?,
                    end_line: row.get(7)?,
                    start_col: row.get(8)?,
                    end_col: row.get(9)?,
                    signature: row.get(10)?,
                    parent: row.get(11)?,
                    complexity: row.get(12)?,
                    project_root: row.get(13).ok(),
                })
            })
            .map_err(|e| GraphError::Database(e.to_string()))?;
        Ok(rows.next().and_then(|row| row.ok()))
    }

    pub fn hub_nodes(&self, min_degree: u64, limit: usize) -> Result<Vec<HubNode>> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| GraphError::Database(format!("lock poisoned: {}", e)))?;
        let mut stmt = conn
            .prepare(
                r#"
                SELECT s.stable_id,
                       COALESCE(incoming.count, 0) AS incoming,
                       COALESCE(outgoing.count, 0) AS outgoing
                FROM symbols s
                LEFT JOIN (SELECT to_symbol AS stable_id, COUNT(*) AS count FROM edges GROUP BY to_symbol) incoming
                  ON incoming.stable_id = s.stable_id
                LEFT JOIN (SELECT from_symbol AS stable_id, COUNT(*) AS count FROM edges GROUP BY from_symbol) outgoing
                  ON outgoing.stable_id = s.stable_id
                WHERE COALESCE(incoming.count, 0) + COALESCE(outgoing.count, 0) >= ?1
                ORDER BY COALESCE(incoming.count, 0) + COALESCE(outgoing.count, 0) DESC
                LIMIT ?2
                "#,
            )
            .map_err(|e| GraphError::Database(e.to_string()))?;
        let ids: Vec<(String, u64, u64)> = stmt
            .query_map(params![min_degree as i64, limit as isize], |row| {
                Ok((
                    row.get(0)?,
                    row.get::<_, i64>(1)? as u64,
                    row.get::<_, i64>(2)? as u64,
                ))
            })
            .map_err(|e| GraphError::Database(e.to_string()))?
            .filter_map(|row| row.ok())
            .collect();
        drop(stmt);
        drop(conn);

        let mut hubs = Vec::new();
        for (stable_id, incoming, outgoing) in ids {
            if let Some(symbol) = self.symbol_by_stable_id(&stable_id)? {
                hubs.push(HubNode {
                    symbol,
                    incoming,
                    outgoing,
                    total: incoming + outgoing,
                });
            }
        }
        Ok(hubs)
    }

    pub fn complexity_hotspots(
        &self,
        min_complexity: f32,
        limit: usize,
    ) -> Result<Vec<ComplexityHotspot>> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| GraphError::Database(format!("lock poisoned: {}", e)))?;
        let mut stmt = conn
            .prepare(
                r#"
                SELECT s.stable_id,
                       COALESCE(incoming.count, 0) AS incoming,
                       COALESCE(outgoing.count, 0) AS outgoing,
                       COALESCE(s.complexity, 0.0) * (COALESCE(incoming.count, 0) + 1) AS risk
                FROM symbols s
                LEFT JOIN (SELECT to_symbol AS stable_id, COUNT(*) AS count FROM edges GROUP BY to_symbol) incoming
                  ON incoming.stable_id = s.stable_id
                LEFT JOIN (SELECT from_symbol AS stable_id, COUNT(*) AS count FROM edges GROUP BY from_symbol) outgoing
                  ON outgoing.stable_id = s.stable_id
                WHERE COALESCE(s.complexity, 0.0) >= ?1
                ORDER BY risk DESC, s.complexity DESC
                LIMIT ?2
                "#,
            )
            .map_err(|e| GraphError::Database(e.to_string()))?;
        let rows: Vec<(String, u64, u64, f32)> = stmt
            .query_map(params![min_complexity, limit as isize], |row| {
                Ok((
                    row.get(0)?,
                    row.get::<_, i64>(1)? as u64,
                    row.get::<_, i64>(2)? as u64,
                    row.get(3)?,
                ))
            })
            .map_err(|e| GraphError::Database(e.to_string()))?
            .filter_map(|row| row.ok())
            .collect();
        drop(stmt);
        drop(conn);

        let mut hotspots = Vec::new();
        for (stable_id, incoming, outgoing, risk_score) in rows {
            if let Some(symbol) = self.symbol_by_stable_id(&stable_id)? {
                hotspots.push(ComplexityHotspot {
                    symbol,
                    incoming,
                    outgoing,
                    risk_score,
                });
            }
        }
        Ok(hotspots)
    }

    /// Get all symbols in the database
    pub fn get_all_symbols(&self) -> Result<Vec<Symbol>> {
        self.get_all_symbols_with_root(None)
    }

    /// Get all symbols in the database, optionally filtered by project_root
    pub fn get_all_symbols_with_root(&self, project_root: Option<&str>) -> Result<Vec<Symbol>> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| GraphError::Database(format!("lock poisoned: {}", e)))?;

        let (sql, params): (&str, Vec<&str>) = if let Some(root) = project_root {
            (
                r#"SELECT id, stable_id, name, kind, lang, file_path, start_line, end_line, start_col, end_col, signature, parent, complexity, project_root
                   FROM symbols WHERE project_root = ?1"#,
                vec![root],
            )
        } else {
            (
                r#"SELECT id, stable_id, name, kind, lang, file_path, start_line, end_line, start_col, end_col, signature, parent, complexity, project_root
                   FROM symbols"#,
                vec![],
            )
        };

        let mut stmt = conn
            .prepare(sql)
            .map_err(|e| GraphError::Database(e.to_string()))?;

        let symbols = stmt
            .query_map(rusqlite::params_from_iter(params.iter()), |row| {
                Ok(Symbol {
                    id: Some(row.get(0)?),
                    stable_id: Some(row.get(1)?),
                    name: row.get(2)?,
                    kind: parse_symbol_kind(&row.get::<_, String>(3)?),
                    lang: parse_language(&row.get::<_, String>(4)?),
                    file_path: row.get(5)?,
                    start_line: row.get(6)?,
                    end_line: row.get(7)?,
                    start_col: row.get(8)?,
                    end_col: row.get(9)?,
                    signature: row.get(10)?,
                    parent: row.get(11)?,
                    complexity: row.get(12)?,
                    project_root: row.get(13).ok(),
                })
            })
            .map_err(|e| GraphError::Database(e.to_string()))?
            .filter_map(|r| r.ok())
            .collect();

        Ok(symbols)
    }

    /// Get all edges in the database
    pub fn get_all_edges(&self) -> Result<Vec<CodeEdge>> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| GraphError::Database(format!("lock poisoned: {}", e)))?;

        let mut stmt = conn
            .prepare(
                r#"SELECT id, from_symbol, to_symbol, edge_type, file_path, line, confidence, metadata
                   FROM edges"#,
            )
            .map_err(|e| GraphError::Database(e.to_string()))?;

        let edges = stmt
            .query_map([], edge_from_row)
            .map_err(|e| GraphError::Database(e.to_string()))?
            .filter_map(|r| r.ok())
            .collect();

        Ok(edges)
    }

    pub fn get_all_file_metadata(&self) -> Result<std::collections::HashMap<String, i64>> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| GraphError::Database(format!("lock poisoned: {}", e)))?;

        let mut stmt = conn
            .prepare("SELECT path, mtime FROM file_metadata")
            .map_err(|e| GraphError::Database(e.to_string()))?;

        let rows = stmt
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
            })
            .map_err(|e| GraphError::Database(e.to_string()))?;

        let mut metadata = std::collections::HashMap::new();
        for (path, mtime) in rows.flatten() {
            metadata.insert(path, mtime);
        }

        Ok(metadata)
    }

    /// Update or insert file metadata in batch
    pub fn batch_upsert_file_metadata(
        &self,
        metadata: std::collections::HashMap<String, i64>,
    ) -> Result<()> {
        let mut conn = self
            .conn
            .lock()
            .map_err(|e| GraphError::Database(format!("lock poisoned: {}", e)))?;

        let tx = conn
            .transaction()
            .map_err(|e| GraphError::Database(e.to_string()))?;

        Self::batch_upsert_file_metadata_in_tx(&tx, &metadata)?;

        tx.commit()
            .map_err(|e| GraphError::Database(e.to_string()))?;

        Ok(())
    }

    fn batch_upsert_file_metadata_in_tx(
        tx: &rusqlite::Transaction<'_>,
        metadata: &std::collections::HashMap<String, i64>,
    ) -> Result<()> {
        {
            let mut stmt = tx
                .prepare(
                    "INSERT INTO file_metadata (path, mtime) VALUES (?1, ?2)
                     ON CONFLICT(path) DO UPDATE SET mtime = excluded.mtime",
                )
                .map_err(|e| GraphError::Database(e.to_string()))?;

            for (path, mtime) in metadata {
                stmt.execute(params![path, mtime])
                    .map_err(|e| GraphError::Database(e.to_string()))?;
            }
        }

        Ok(())
    }

    /// Collect stable_ids for symbols that currently live in `file_paths`.
    pub fn stable_ids_for_files(&self, file_paths: &[String]) -> Result<Vec<String>> {
        if file_paths.is_empty() {
            return Ok(Vec::new());
        }

        let conn = self
            .conn
            .lock()
            .map_err(|e| GraphError::Database(format!("lock poisoned: {}", e)))?;

        let mut ids = Vec::new();
        let mut stmt = conn
            .prepare("SELECT stable_id FROM symbols WHERE file_path = ?1 AND stable_id != ''")
            .map_err(|e| GraphError::Database(e.to_string()))?;

        for path in file_paths {
            let rows = stmt
                .query_map(params![path], |row| row.get::<_, String>(0))
                .map_err(|e| GraphError::Database(e.to_string()))?;
            for id in rows.flatten() {
                ids.push(id);
            }
        }

        Ok(ids)
    }

    /// Files that currently have outgoing edges targeting any of `stable_ids`.
    ///
    /// Used as a best-effort pass to reparse callers when a callee's stable_id
    /// changes after a reindex (stable_id includes start_line today).
    pub fn files_with_edges_to(&self, stable_ids: &[String]) -> Result<Vec<String>> {
        if stable_ids.is_empty() {
            return Ok(Vec::new());
        }

        let conn = self
            .conn
            .lock()
            .map_err(|e| GraphError::Database(format!("lock poisoned: {}", e)))?;

        let mut files = std::collections::HashSet::new();
        let mut stmt = conn
            .prepare("SELECT DISTINCT file_path FROM edges WHERE to_symbol = ?1")
            .map_err(|e| GraphError::Database(e.to_string()))?;

        for id in stable_ids {
            let rows = stmt
                .query_map(params![id], |row| row.get::<_, String>(0))
                .map_err(|e| GraphError::Database(e.to_string()))?;
            for path in rows.flatten() {
                if !path.is_empty() {
                    files.insert(path);
                }
            }
        }

        Ok(files.into_iter().collect())
    }

    /// Delete edges whose `to_symbol` **or** `from_symbol` matches any of the
    /// given stable_ids (full incident-edge cleanup when symbols are replaced).
    pub fn delete_edges_referencing_symbols(&self, stable_ids: &[String]) -> Result<usize> {
        if stable_ids.is_empty() {
            return Ok(0);
        }

        let mut conn = self
            .conn
            .lock()
            .map_err(|e| GraphError::Database(format!("lock poisoned: {}", e)))?;

        let tx = conn
            .transaction()
            .map_err(|e| GraphError::Database(e.to_string()))?;

        let deleted = Self::delete_edges_referencing_symbols_in_tx(&tx, stable_ids)?;

        tx.commit()
            .map_err(|e| GraphError::Database(e.to_string()))?;

        Ok(deleted)
    }

    fn delete_edges_referencing_symbols_in_tx(
        tx: &rusqlite::Transaction<'_>,
        stable_ids: &[String],
    ) -> Result<usize> {
        let mut deleted = 0usize;
        {
            let mut stmt = tx
                .prepare("DELETE FROM edges WHERE to_symbol = ?1 OR from_symbol = ?1")
                .map_err(|e| GraphError::Database(e.to_string()))?;
            for id in stable_ids {
                deleted += stmt
                    .execute(params![id])
                    .map_err(|e| GraphError::Database(e.to_string()))?;
            }
        }

        Ok(deleted)
    }

    /// O4 (G3): all stored content hashes (sha256 hex) by relative path.
    pub fn get_file_paths_for_project(
        &self,
        project_root: &str,
    ) -> Result<std::collections::HashSet<String>> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| GraphError::Database(format!("lock poisoned: {}", e)))?;

        let mut stmt = conn
            .prepare("SELECT DISTINCT file_path FROM symbols WHERE project_root = ?1")
            .map_err(|e| GraphError::Database(e.to_string()))?;

        let rows = stmt
            .query_map(params![project_root], |row| row.get::<_, String>(0))
            .map_err(|e| GraphError::Database(e.to_string()))?;

        let mut paths = std::collections::HashSet::new();
        for path in rows.flatten() {
            paths.insert(path);
        }

        Ok(paths)
    }

    pub fn get_all_file_hashes(&self) -> Result<std::collections::HashMap<String, String>> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| GraphError::Database(format!("lock poisoned: {}", e)))?;

        let mut stmt = conn
            .prepare("SELECT path, hash FROM file_hashes")
            .map_err(|e| GraphError::Database(e.to_string()))?;

        let rows = stmt
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .map_err(|e| GraphError::Database(e.to_string()))?;

        let mut hashes = std::collections::HashMap::new();
        for (path, hash) in rows.flatten() {
            hashes.insert(path, hash);
        }

        Ok(hashes)
    }

    /// O4 (G3): upsert content hashes in batch.
    pub fn batch_upsert_file_hashes(
        &self,
        hashes: &std::collections::HashMap<String, String>,
    ) -> Result<()> {
        if hashes.is_empty() {
            return Ok(());
        }
        let mut conn = self
            .conn
            .lock()
            .map_err(|e| GraphError::Database(format!("lock poisoned: {}", e)))?;

        let tx = conn
            .transaction()
            .map_err(|e| GraphError::Database(e.to_string()))?;

        Self::batch_upsert_file_hashes_in_tx(&tx, hashes)?;

        tx.commit()
            .map_err(|e| GraphError::Database(e.to_string()))?;

        Ok(())
    }

    fn batch_upsert_file_hashes_in_tx(
        tx: &rusqlite::Transaction<'_>,
        hashes: &std::collections::HashMap<String, String>,
    ) -> Result<()> {
        {
            let mut stmt = tx
                .prepare(
                    "INSERT INTO file_hashes (path, hash) VALUES (?1, ?2)
                     ON CONFLICT(path) DO UPDATE SET hash = excluded.hash",
                )
                .map_err(|e| GraphError::Database(e.to_string()))?;

            for (path, hash) in hashes {
                stmt.execute(params![path, hash])
                    .map_err(|e| GraphError::Database(e.to_string()))?;
            }
        }

        Ok(())
    }

    /// O4: delete only `file_hashes` rows (symbols/edges untouched).
    ///
    /// Used by hash-parity repair for files missing on disk: the index rows
    /// were already pruned by [`Self::batch_delete_file_data`], only the
    /// stale hash row remains.
    pub fn delete_file_hash_rows(&self, paths: &[String]) -> Result<()> {
        if paths.is_empty() {
            return Ok(());
        }
        let mut conn = self
            .conn
            .lock()
            .map_err(|e| GraphError::Database(format!("lock poisoned: {}", e)))?;

        let tx = conn
            .transaction()
            .map_err(|e| GraphError::Database(e.to_string()))?;

        {
            let mut stmt = tx
                .prepare("DELETE FROM file_hashes WHERE path = ?1")
                .map_err(|e| GraphError::Database(e.to_string()))?;

            for path in paths {
                stmt.execute(params![path])
                    .map_err(|e| GraphError::Database(e.to_string()))?;
            }
        }

        tx.commit()
            .map_err(|e| GraphError::Database(e.to_string()))?;

        Ok(())
    }

    /// O4: record legacy (`default` project) stable_id -> current id rewrites.
    ///
    /// Written on every persist for non-default projects so old references
    /// (edges, memory links, external callers) keep resolving after a
    /// project rename or multi-project split.
    pub fn record_stable_id_rewrites(&self, rows: &[(String, String, String)]) -> Result<()> {
        if rows.is_empty() {
            return Ok(());
        }
        let mut conn = self
            .conn
            .lock()
            .map_err(|e| GraphError::Database(format!("lock poisoned: {}", e)))?;

        let tx = conn
            .transaction()
            .map_err(|e| GraphError::Database(e.to_string()))?;

        Self::record_stable_id_rewrites_in_tx(&tx, rows)?;

        tx.commit()
            .map_err(|e| GraphError::Database(e.to_string()))?;

        Ok(())
    }

    fn record_stable_id_rewrites_in_tx(
        tx: &rusqlite::Transaction<'_>,
        rows: &[(String, String, String)],
    ) -> Result<()> {
        {
            let mut stmt = tx
                .prepare(
                    "INSERT INTO stable_id_rewrites (legacy_id, current_id, project_id)
                     VALUES (?1, ?2, ?3)
                     ON CONFLICT(legacy_id) DO UPDATE SET
                       current_id = excluded.current_id,
                       project_id = excluded.project_id",
                )
                .map_err(|e| GraphError::Database(e.to_string()))?;

            for (legacy_id, current_id, project_id) in rows {
                stmt.execute(params![legacy_id, current_id, project_id])
                    .map_err(|e| GraphError::Database(e.to_string()))?;
            }
        }

        Ok(())
    }

    /// O4: resolve a legacy stable_id to `(current_id, project_id), if known.
    pub fn resolve_stable_id_rewrite(&self, legacy_id: &str) -> Result<Option<(String, String)>> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| GraphError::Database(format!("lock poisoned: {}", e)))?;

        let mut stmt = conn
            .prepare("SELECT current_id, project_id FROM stable_id_rewrites WHERE legacy_id = ?1")
            .map_err(|e| GraphError::Database(e.to_string()))?;

        let mut rows = stmt
            .query_map(params![legacy_id], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .map_err(|e| GraphError::Database(e.to_string()))?;

        match rows.next() {
            Some(Ok(pair)) => Ok(Some(pair)),
            Some(Err(error)) => Err(GraphError::Database(error.to_string())),
            None => Ok(None),
        }
    }

    /// Delete edges whose `to_symbol` matches any of the given stable_ids.
    ///
    /// Prefer [`Self::delete_edges_referencing_symbols`] for full incident cleanup.
    pub fn delete_edges_to_symbols(&self, stable_ids: &[String]) -> Result<usize> {
        self.delete_edges_referencing_symbols(stable_ids)
    }

    /// Remove edges pointing at symbol ids that no longer exist in `symbols`.
    /// Pseudo-nodes (`file:…`, `module:…`) are kept.
    pub fn prune_dangling_edges(&self) -> Result<usize> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| GraphError::Database(format!("lock poisoned: {}", e)))?;

        let deleted = conn
            .execute(
                r#"
                DELETE FROM edges
                WHERE
                  (from_symbol NOT LIKE 'file:%' AND from_symbol NOT LIKE 'module:%'
                    AND from_symbol NOT IN (SELECT stable_id FROM symbols))
                  OR
                  (to_symbol NOT LIKE 'file:%' AND to_symbol NOT LIKE 'module:%'
                    AND to_symbol NOT IN (SELECT stable_id FROM symbols))
                "#,
                [],
            )
            .map_err(|e| GraphError::Database(e.to_string()))?;

        Ok(deleted)
    }

    /// Insert an embedding vector for a symbol by stable_id
    pub fn insert_symbol_embedding(&self, stable_id: &str, embedding: &[f32]) -> Result<()> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| GraphError::Database(format!("lock poisoned: {}", e)))?;
        let blob = serialize_embedding(embedding);
        conn.execute(
            "INSERT INTO symbol_embeddings (stable_id, embedding) VALUES (?1, ?2)
             ON CONFLICT(stable_id) DO UPDATE SET embedding = excluded.embedding",
            params![stable_id, blob],
        )
        .map_err(|e| GraphError::Database(e.to_string()))?;
        Ok(())
    }

    /// Insert multiple symbol embeddings in a batch
    pub fn insert_symbol_embeddings_batch(&self, embeddings: &[(&str, &[f32])]) -> Result<()> {
        let mut conn = self
            .conn
            .lock()
            .map_err(|e| GraphError::Database(format!("lock poisoned: {}", e)))?;

        let tx = conn
            .transaction()
            .map_err(|e| GraphError::Database(e.to_string()))?;

        Self::insert_symbol_embeddings_batch_in_tx(&tx, embeddings)?;

        tx.commit()
            .map_err(|e| GraphError::Database(e.to_string()))?;
        Ok(())
    }

    fn insert_symbol_embeddings_batch_in_tx(
        tx: &rusqlite::Transaction<'_>,
        embeddings: &[(&str, &[f32])],
    ) -> Result<()> {
        {
            let mut stmt = tx
                .prepare(
                    "INSERT INTO symbol_embeddings (stable_id, embedding) VALUES (?1, ?2)
                     ON CONFLICT(stable_id) DO UPDATE SET embedding = excluded.embedding",
                )
                .map_err(|e| GraphError::Database(e.to_string()))?;

            for (stable_id, embedding) in embeddings {
                let blob = serialize_embedding(embedding);
                stmt.execute(params![stable_id, blob])
                    .map_err(|e| GraphError::Database(e.to_string()))?;
            }
        }

        Ok(())
    }

    /// Retrieve all symbol embeddings from the database
    pub fn get_all_symbol_embeddings(&self) -> Result<Vec<(String, Vec<f32>)>> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| GraphError::Database(format!("lock poisoned: {}", e)))?;

        let mut stmt = conn
            .prepare("SELECT stable_id, embedding FROM symbol_embeddings")
            .map_err(|e| GraphError::Database(e.to_string()))?;

        let rows = stmt
            .query_map([], |row| {
                let stable_id: String = row.get(0)?;
                let blob: Vec<u8> = row.get(1)?;
                Ok((stable_id, deserialize_embedding(&blob)))
            })
            .map_err(|e| GraphError::Database(e.to_string()))?;

        Ok(rows.filter_map(|r| r.ok()).collect())
    }

    /// Delete all data associated with multiple file paths in a single transaction
    pub fn batch_delete_file_data(&self, file_paths: &[String]) -> Result<()> {
        if file_paths.is_empty() {
            return Ok(());
        }

        let mut conn = self
            .conn
            .lock()
            .map_err(|e| GraphError::Database(format!("lock poisoned: {}", e)))?;

        let tx = conn
            .transaction()
            .map_err(|e| GraphError::Database(e.to_string()))?;

        Self::batch_delete_file_data_in_tx(&tx, file_paths)?;

        tx.commit()
            .map_err(|e| GraphError::Database(e.to_string()))?;

        Ok(())
    }

    fn batch_delete_file_data_in_tx(
        tx: &rusqlite::Transaction<'_>,
        file_paths: &[String],
    ) -> Result<()> {
        {
            let mut stmt_embeddings = tx
                .prepare("DELETE FROM symbol_embeddings WHERE stable_id IN (SELECT stable_id FROM symbols WHERE file_path = ?1)")
                .map_err(|e| GraphError::Database(e.to_string()))?;
            let mut stmt_symbols = tx
                .prepare("DELETE FROM symbols WHERE file_path = ?1")
                .map_err(|e| GraphError::Database(e.to_string()))?;
            let mut stmt_edges = tx
                .prepare("DELETE FROM edges WHERE file_path = ?1")
                .map_err(|e| GraphError::Database(e.to_string()))?;
            let mut stmt_refs = tx
                .prepare("DELETE FROM refs WHERE file_path = ?1")
                .map_err(|e| GraphError::Database(e.to_string()))?;
            let mut stmt_imports = tx
                .prepare("DELETE FROM imports WHERE file_path = ?1")
                .map_err(|e| GraphError::Database(e.to_string()))?;
            let mut stmt_meta = tx
                .prepare("DELETE FROM file_metadata WHERE path = ?1")
                .map_err(|e| GraphError::Database(e.to_string()))?;
            Self::delete_fts_rows_in_tx(tx, "file_path", file_paths.iter())?;
            // O4: hashes live beside metadata; stale rows must go with the file.
            let mut stmt_hashes = tx
                .prepare("DELETE FROM file_hashes WHERE path = ?1")
                .map_err(|e| GraphError::Database(e.to_string()))?;

            for path in file_paths {
                stmt_embeddings
                    .execute(params![path])
                    .map_err(|e| GraphError::Database(e.to_string()))?;
                // refs first: refs.symbol_id REFERENCES symbols(id) with FK
                // enforcement on, so deleting the symbol before its refs
                // fails the whole delete (surfaced by the #4279 L3 seed).
                stmt_refs
                    .execute(params![path])
                    .map_err(|e| GraphError::Database(e.to_string()))?;
                stmt_symbols
                    .execute(params![path])
                    .map_err(|e| GraphError::Database(e.to_string()))?;
                stmt_edges
                    .execute(params![path])
                    .map_err(|e| GraphError::Database(e.to_string()))?;
                stmt_imports
                    .execute(params![path])
                    .map_err(|e| GraphError::Database(e.to_string()))?;
                stmt_meta
                    .execute(params![path])
                    .map_err(|e| GraphError::Database(e.to_string()))?;
                stmt_hashes
                    .execute(params![path])
                    .map_err(|e| GraphError::Database(e.to_string()))?;
            }
        }

        Ok(())
    }

    /// Insert a memory symbol link
    pub fn insert_memory_symbol_link(
        &self,
        memory_id: &str,
        symbol_id: &str,
        confidence: f64,
    ) -> Result<()> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| GraphError::Database(format!("lock poisoned: {}", e)))?;
        conn.execute(
            r#"INSERT OR REPLACE INTO memory_symbol_links (memory_id, symbol_id, confidence)
               VALUES (?1, ?2, ?3)"#,
            params![memory_id, symbol_id, confidence],
        )
        .map_err(|e| GraphError::Database(e.to_string()))?;
        Ok(())
    }

    /// Batch insert memory symbol links
    pub fn batch_insert_memory_symbol_links(&self, links: &[MemorySymbolLink]) -> Result<()> {
        let mut conn = self
            .conn
            .lock()
            .map_err(|e| GraphError::Database(format!("lock poisoned: {}", e)))?;
        let tx = conn
            .transaction()
            .map_err(|e| GraphError::Database(e.to_string()))?;
        {
            let mut stmt = tx
                .prepare(
                    r#"INSERT OR REPLACE INTO memory_symbol_links (memory_id, symbol_id, confidence)
                       VALUES (?1, ?2, ?3)"#,
                )
                .map_err(|e| GraphError::Database(e.to_string()))?;
            for link in links {
                stmt.execute(params![link.memory_id, link.symbol_id, link.confidence])
                    .map_err(|e| GraphError::Database(e.to_string()))?;
            }
        }
        tx.commit()
            .map_err(|e| GraphError::Database(e.to_string()))?;
        Ok(())
    }

    /// Find memory links for a symbol name or stable_id
    pub fn find_memories_for_symbol(
        &self,
        symbol: &str,
        limit: usize,
    ) -> Result<Vec<MemorySymbolLink>> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| GraphError::Database(format!("lock poisoned: {}", e)))?;

        let mut stmt = conn
            .prepare(
                r#"SELECT msl.memory_id, msl.symbol_id, msl.confidence
                   FROM memory_symbol_links msl
                   WHERE msl.symbol_id = ?1
                      OR msl.symbol_id IN (SELECT stable_id FROM symbols WHERE name = ?1 OR stable_id = ?1)
                      OR msl.symbol_id IN (SELECT name FROM symbols WHERE name = ?1)
                   ORDER BY msl.confidence DESC
                   LIMIT ?2"#,
            )
            .map_err(|e| GraphError::Database(e.to_string()))?;

        let links = stmt
            .query_map(params![symbol, limit as isize], |row| {
                Ok(MemorySymbolLink {
                    memory_id: row.get(0)?,
                    symbol_id: row.get(1)?,
                    confidence: row.get(2)?,
                })
            })
            .map_err(|e| GraphError::Database(e.to_string()))?
            .filter_map(|r| r.ok())
            .collect();

        Ok(links)
    }

    /// Find symbols linked to a specific memory_id
    pub fn find_symbols_for_memory(&self, memory_id: &str) -> Result<Vec<Symbol>> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| GraphError::Database(format!("lock poisoned: {}", e)))?;

        let mut stmt = conn
            .prepare(
                r#"SELECT DISTINCT s.id, s.stable_id, s.name, s.kind, s.lang, s.file_path, s.start_line, s.end_line, s.start_col, s.end_col, s.signature, s.parent, s.complexity, s.project_root
                   FROM symbols s
                   JOIN memory_symbol_links msl ON (msl.symbol_id = s.stable_id OR msl.symbol_id = s.name)
                   WHERE msl.memory_id = ?1"#,
            )
            .map_err(|e| GraphError::Database(e.to_string()))?;

        let symbols = stmt
            .query_map(params![memory_id], |row| {
                Ok(Symbol {
                    id: Some(row.get(0)?),
                    stable_id: Some(row.get(1)?),
                    name: row.get(2)?,
                    kind: parse_symbol_kind(&row.get::<_, String>(3)?),
                    lang: parse_language(&row.get::<_, String>(4)?),
                    file_path: row.get(5)?,
                    start_line: row.get(6)?,
                    end_line: row.get(7)?,
                    start_col: row.get(8)?,
                    end_col: row.get(9)?,
                    signature: row.get(10)?,
                    parent: row.get(11)?,
                    complexity: row.get(12)?,
                    project_root: row.get(13).ok(),
                })
            })
            .map_err(|e| GraphError::Database(e.to_string()))?
            .filter_map(|r| r.ok())
            .collect();

        Ok(symbols)
    }

    /// Detect code symbols mentioned in memory content and create links asynchronously/at index time
    pub fn link_memory_to_symbols(
        &self,
        memory_id: &str,
        content: &str,
    ) -> Result<Vec<MemorySymbolLink>> {
        if content.is_empty() {
            return Ok(Vec::new());
        }

        // Tokenize content into candidate words (alphanumeric and underscores, len >= 4)
        let candidates: std::collections::HashSet<&str> = content
            .split(|c: char| !c.is_alphanumeric() && c != '_')
            .filter(|w| w.len() >= 4)
            .collect();

        if candidates.is_empty() {
            return Ok(Vec::new());
        }

        let conn = self
            .conn
            .lock()
            .map_err(|e| GraphError::Database(format!("lock poisoned: {}", e)))?;

        let mut links = Vec::new();
        let mut seen = std::collections::HashSet::new();

        for candidate in candidates {
            let mut stmt = conn
                .prepare("SELECT stable_id, name FROM symbols WHERE name = ?1 LIMIT 1")
                .map_err(|e| GraphError::Database(e.to_string()))?;

            let rows = stmt.query_map(params![candidate], |row| {
                let stable_id: String = row.get(0)?;
                let name: String = row.get(1)?;
                Ok((stable_id, name))
            });

            if let Ok(rows) = rows {
                for row in rows.flatten() {
                    let (stable_id, name) = row;
                    let symbol_key = if !stable_id.is_empty() {
                        stable_id
                    } else {
                        name
                    };
                    if seen.insert(symbol_key.clone()) {
                        links.push(MemorySymbolLink {
                            memory_id: memory_id.to_string(),
                            symbol_id: symbol_key,
                            confidence: 1.0,
                        });
                    }
                }
            }
        }

        drop(conn);

        // Sort by confidence DESC and limit to top-10 max links per memory
        links.sort_by(|a, b| {
            b.confidence
                .partial_cmp(&a.confidence)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        links.truncate(10);

        if !links.is_empty() {
            self.batch_insert_memory_symbol_links(&links)?;
        }

        Ok(links)
    }

    /// Prune stale memory symbol links (>30 days) and enforce max 10 links per memory
    pub fn prune_stale_memory_symbol_links(&self) -> Result<usize> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| GraphError::Database(format!("lock poisoned: {}", e)))?;

        let deleted = conn
            .execute(
                r#"
                DELETE FROM memory_symbol_links
                WHERE created_at < datetime('now', '-30 days')
                   OR rowid NOT IN (
                    SELECT rowid FROM (
                        SELECT rowid, ROW_NUMBER() OVER (PARTITION BY memory_id ORDER BY confidence DESC, created_at DESC) as rn
                        FROM memory_symbol_links
                    ) WHERE rn <= 10
                )
                "#,
                [],
            )
            .map_err(|e| GraphError::Database(e.to_string()))?;

        Ok(deleted)
    }

    /// Register a project root and human readable name in projects table
    pub fn register_project(&self, root: &str, name: &str) -> Result<()> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| GraphError::Database(format!("lock poisoned: {}", e)))?;
        conn.execute(
            r#"INSERT INTO projects (root, name) VALUES (?1, ?2)
               ON CONFLICT(root) DO UPDATE SET name = excluded.name"#,
            params![root, name],
        )
        .map_err(|e| GraphError::Database(e.to_string()))?;
        Ok(())
    }

    /// List all registered projects as (root, name) pairs sorted by root
    pub fn list_projects(&self) -> Result<Vec<(String, String)>> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| GraphError::Database(format!("lock poisoned: {}", e)))?;
        let mut stmt = conn
            .prepare("SELECT root, name FROM projects ORDER BY root ASC")
            .map_err(|e| GraphError::Database(e.to_string()))?;
        let rows = stmt
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .map_err(|e| GraphError::Database(e.to_string()))?;
        Ok(rows.filter_map(|r| r.ok()).collect())
    }

    /// Drop a registered project by root path
    pub fn drop_project(&self, root: &str) -> Result<()> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| GraphError::Database(format!("lock poisoned: {}", e)))?;
        conn.execute("DELETE FROM projects WHERE root = ?1", params![root])
            .map_err(|e| GraphError::Database(e.to_string()))?;
        Ok(())
    }

    /// Clear all data
    pub fn clear(&self) -> Result<()> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| GraphError::Database(format!("lock poisoned: {}", e)))?;

        conn.execute_batch(
            r#"
            DELETE FROM refs;
            DELETE FROM imports;
            DELETE FROM edges;
            DELETE FROM symbol_embeddings;
            DELETE FROM symbols;
            DELETE FROM symbols_fts;
            DELETE FROM file_metadata;
            "#,
        )
        .map_err(|e| GraphError::Database(e.to_string()))?;

        info!("Database cleared");
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn test_insert_symbols_project_root() {
        let db = CodeGraphDB::in_memory().unwrap();

        let sym1 = Symbol {
            stable_id: Some("func1".to_string()),
            name: "func1".to_string(),
            file_path: "src/lib.rs".to_string(),
            ..Default::default()
        };

        let sym2 = Symbol {
            stable_id: Some("func2".to_string()),
            name: "func2".to_string(),
            file_path: "src/lib.rs".to_string(),
            ..Default::default()
        };

        // 1. insert_symbols leaves it NULL
        db.insert_symbols(std::slice::from_ref(&sym1)).unwrap();

        let conn = db.conn.lock().unwrap();
        let root1: Option<String> = conn
            .query_row(
                "SELECT project_root FROM symbols WHERE stable_id = ?1",
                params![sym1.stable_id.as_deref().unwrap()],
                |row: &rusqlite::Row| row.get(0),
            )
            .unwrap();
        assert_eq!(root1, None);
        drop(conn);

        // 2. insert_symbols_with_root writes the root
        db.insert_symbols_with_root(std::slice::from_ref(&sym2), Some("/path/to/proj"))
            .unwrap();
        let conn = db.conn.lock().unwrap();
        let root2: Option<String> = conn
            .query_row(
                "SELECT project_root FROM symbols WHERE stable_id = ?1",
                params![sym2.stable_id.as_deref().unwrap()],
                |row: &rusqlite::Row| row.get(0),
            )
            .unwrap();
        assert_eq!(root2, Some("/path/to/proj".to_string()));
        drop(conn);

        // 3. re-inserting same stable_id updates the root
        db.insert_symbols_with_root(std::slice::from_ref(&sym1), Some("/new/root"))
            .unwrap();
        let conn = db.conn.lock().unwrap();
        let root1_updated: Option<String> = conn
            .query_row(
                "SELECT project_root FROM symbols WHERE stable_id = ?1",
                params![sym1.stable_id.as_deref().unwrap()],
                |row: &rusqlite::Row| row.get(0),
            )
            .unwrap();
        assert_eq!(root1_updated, Some("/new/root".to_string()));
        drop(conn);

        // 4. verify symbols preserve project_root via db query methods
        assert_eq!(
            db.find_by_name("func2", 10).unwrap()[0].project_root,
            Some("/path/to/proj".to_string())
        );
        assert_eq!(
            db.symbol_by_stable_id("func2")
                .unwrap()
                .unwrap()
                .project_root,
            Some("/path/to/proj".to_string())
        );
        assert_eq!(
            db.find_by_name("func1", 10).unwrap()[0].project_root,
            Some("/new/root".to_string())
        );
        assert!(db
            .find_by_file("src/lib.rs")
            .unwrap()
            .iter()
            .any(|s| s.project_root.as_deref() == Some("/path/to/proj")));
        assert!(db
            .find_by_file("src/lib.rs")
            .unwrap()
            .iter()
            .any(|s| s.project_root.as_deref() == Some("/new/root")));
    }

    #[test]
    fn test_find_by_file_propagates_row_errors() {
        let db = CodeGraphDB::in_memory().unwrap();
        // Insert a row with an invalid string into a TEXT column that cannot be parsed as a known kind
        {
            let conn = db.conn.lock().unwrap();
            // SQLite lets us insert TEXT where we expect INTEGER if we disable strict constraints or use untyped functions,
            // but the easiest way to cause a decoding failure is a mismatched type. Since it didn't like NULL because of a NOT NULL constraint,
            // we will bypass the normal schema by dropping and creating a non-strict version of the table
            conn.execute_batch("
                DROP TABLE symbols;
                CREATE TABLE symbols (
                    id TEXT, stable_id TEXT, name TEXT, kind TEXT, lang TEXT, file_path TEXT, start_line TEXT, end_line TEXT, start_col TEXT, end_col TEXT, signature TEXT, parent TEXT, complexity TEXT, project_root TEXT
                );
                INSERT INTO symbols (id, stable_id, name, kind, lang, file_path, start_line, end_line, start_col, end_col, signature, parent, complexity, project_root)
                VALUES ('this_should_be_an_int', 'stable_id', 'name', 'Function', 'Rust', 'test.rs', 'not_int', 'not_int', 'not_int', 'not_int', 'fn()', 'parent', 'not_float', NULL);
            ").unwrap();
        }

        let result = db.find_by_file("test.rs");
        assert!(result.is_err());

        // Healthy empty DB
        let db2 = CodeGraphDB::in_memory().unwrap();
        let result2 = db2.find_by_file("test.rs");
        assert!(result2.is_ok());
        assert_eq!(result2.unwrap().len(), 0);
    }

    #[test]
    fn test_find_edges_to_propagates_row_errors() {
        let db = CodeGraphDB::in_memory().unwrap();
        // Insert a row with an invalid type
        {
            let conn = db.conn.lock().unwrap();
            conn.execute_batch("
                DROP TABLE edges;
                CREATE TABLE edges (
                    id TEXT, from_symbol TEXT, to_symbol TEXT, edge_type TEXT, file_path TEXT, line TEXT, confidence TEXT, metadata TEXT
                );
                INSERT INTO edges (id, from_symbol, to_symbol, edge_type, file_path, line, confidence, metadata)
                VALUES ('this_should_be_an_int', 'from', 'symbol_id', 'Calls', 'test.rs', 'not_int', 'not_float', '{}');
            ").unwrap();
        }

        let result = db.find_edges_to("symbol_id", None, 10);
        assert!(result.is_err());

        // Healthy empty DB
        let db2 = CodeGraphDB::in_memory().unwrap();
        let result2 = db2.find_edges_to("symbol_id", None, 10);
        assert!(result2.is_ok());
        assert_eq!(result2.unwrap().len(), 0);
    }

    #[test]
    fn parses_plain_text_language_values_from_sqlite() {
        assert_eq!(parse_language("Rust"), Language::Rust);
        assert_eq!(parse_language("TypeScript"), Language::TypeScript);
        assert_eq!(parse_language("unknown-value"), Language::Unknown);
    }

    #[test]
    fn parses_plain_text_symbol_kind_values_from_sqlite() {
        assert_eq!(parse_symbol_kind("Struct"), SymbolKind::Struct);
        assert_eq!(parse_symbol_kind("Function"), SymbolKind::Function);
        assert_eq!(parse_symbol_kind("unknown-value"), SymbolKind::Symbol);
    }

    #[test]
    fn deterministic_symbol_ids_upsert_on_reindex() {
        let db = CodeGraphDB::in_memory().expect("db");
        let symbol = Symbol {
            id: None,
            stable_id: None,
            name: "main".to_string(),
            kind: SymbolKind::Function,
            lang: Language::Rust,
            file_path: "src/main.rs".to_string(),
            start_line: 1,
            end_line: 3,
            start_col: 0,
            end_col: 1,
            signature: Some("fn main()".to_string()),
            parent: None,
            complexity: Some(1.0),
            project_root: None,
        };

        db.insert_symbol(&symbol).expect("first insert");
        db.insert_symbol(&symbol).expect("second insert");

        let results = db.find_symbols("main", 10).expect("find");
        assert_eq!(results.symbols.len(), 1);
        assert!(results.symbols[0].stable_id.is_some());
    }

    #[test]
    fn handles_schema_migration_from_missing_stable_id() {
        let temp_dir = tempfile::tempdir().expect("failed to create temp dir");
        let db_path = temp_dir.path().join("test.db");

        // Create a database with old schema (no stable_id)
        {
            let conn = Connection::open(&db_path).expect("failed to open db");
            conn.execute_batch(
                "CREATE TABLE symbols (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    name TEXT NOT NULL,
                    kind TEXT NOT NULL,
                    lang TEXT NOT NULL,
                    file_path TEXT NOT NULL,
                    start_line INTEGER NOT NULL,
                    end_line INTEGER NOT NULL,
                    start_col INTEGER NOT NULL,
                    end_col INTEGER NOT NULL
                );",
            )
            .expect("failed to create old schema");
        }

        // Try to initialize CodeGraphDB, which should trigger schema migration
        let db = CodeGraphDB::new(&db_path);

        assert!(
            db.is_ok(),
            "Failed to initialize CodeGraphDB with old schema: {:?}",
            db.err()
        );

        let db = db.unwrap();
        // Check if stable_id was added
        let symbol = Symbol {
            id: None,
            stable_id: None,
            name: "test".to_string(),
            kind: SymbolKind::Function,
            lang: Language::Rust,
            file_path: "test.rs".to_string(),
            start_line: 1,
            end_line: 1,
            start_col: 0,
            end_col: 0,
            signature: None,
            parent: None,
            complexity: None,
            project_root: None,
        };

        db.insert_symbol(&symbol).expect("failed to insert symbol");
        let results = db.find_symbols("test", 1).expect("failed to find symbols");
        assert_eq!(results.symbols.len(), 1);
        assert!(results.symbols[0].stable_id.is_some());
    }

    #[test]
    fn test_build_fts_query() {
        assert_eq!(CodeGraphDB::build_fts_query(""), None);
        assert_eq!(CodeGraphDB::build_fts_query("   "), None);
        assert_eq!(
            CodeGraphDB::build_fts_query("token"),
            Some("\"token\"*".to_string())
        );
        assert_eq!(
            CodeGraphDB::build_fts_query("calculate total"),
            Some("\"calculate\"* AND \"total\"*".to_string())
        );
        assert_eq!(
            CodeGraphDB::build_fts_query("multi   space"),
            Some("\"multi\"* AND \"space\"*".to_string())
        );
        assert_eq!(
            CodeGraphDB::build_fts_query("quote\"me"),
            Some("\"quote\"\"me\"*".to_string())
        );
        assert!(CodeGraphDB::build_fts_query("a b")
            .unwrap()
            .contains(" AND "));
        let many = "1 2 3 4 5 6 7 8 9 10";
        let expected_many =
            "\"1\"* AND \"2\"* AND \"3\"* AND \"4\"* AND \"5\"* AND \"6\"* AND \"7\"* AND \"8\"*";
        assert_eq!(
            CodeGraphDB::build_fts_query(many),
            Some(expected_many.to_string())
        );
    }

    #[test]
    fn test_fts5_symbols_multi_word_search() {
        let db = CodeGraphDB::in_memory().expect("db");

        let sym1 = Symbol {
            id: None,
            stable_id: None,
            name: "calculate_total".to_string(),
            kind: SymbolKind::Function,
            lang: Language::Rust,
            file_path: "src/calc.rs".to_string(),
            start_line: 10,
            end_line: 15,
            start_col: 0,
            end_col: 0,
            signature: Some("fn calculate_total()".to_string()),
            parent: None,
            complexity: None,
            project_root: None,
        };

        db.insert_symbol(&sym1).expect("insert sym1");

        // Non-adjacent tokens: the old phrase-prefix query cannot match this.
        let sym2 = Symbol {
            id: None,
            stable_id: None,
            name: "calculate_running_total".to_string(),
            kind: SymbolKind::Function,
            lang: Language::Rust,
            file_path: "src/calc.rs".to_string(),
            start_line: 20,
            end_line: 25,
            start_col: 0,
            end_col: 0,
            signature: Some("fn calculate_running_total()".to_string()),
            parent: None,
            complexity: None,
            project_root: None,
        };
        db.insert_symbol(&sym2).expect("insert sym2");

        // Should match "calculate total" on both adjacent and non-adjacent names
        let res = db.find_symbols("calculate total", 10).expect("find");
        assert_eq!(res.symbols.len(), 2);

        // Reordered query matches regardless of token order
        let res = db.find_symbols("total calculate", 10).expect("find");
        assert_eq!(res.symbols.len(), 2);

        // Should match single word "calculate"
        let res = db.find_symbols("calculate", 10).expect("find");
        assert_eq!(res.symbols.len(), 2);

        // Should handle empty query (fallback to LIKE and return everything)
        let res = db.find_symbols("", 10).expect("find");
        assert_eq!(res.symbols.len(), 2);

        // Should handle all whitespace query (returns empty)
        let res = db.find_symbols("   ", 10).expect("find");
        assert_eq!(res.symbols.len(), 0);
    }

    #[test]
    fn test_fts5_symbols_search_and_sync() {
        let db = CodeGraphDB::in_memory().expect("db");

        let sym1 = Symbol {
            id: None,
            stable_id: None,
            name: "process_data".to_string(),
            kind: SymbolKind::Function,
            lang: Language::Rust,
            file_path: "src/processor.rs".to_string(),
            start_line: 1,
            end_line: 5,
            start_col: 0,
            end_col: 0,
            signature: Some("fn process_data()".to_string()),
            parent: None,
            complexity: None,
            project_root: None,
        };

        let sym2 = Symbol {
            id: None,
            stable_id: None,
            name: "calculate_total".to_string(),
            kind: SymbolKind::Function,
            lang: Language::Rust,
            file_path: "src/calc.rs".to_string(),
            start_line: 10,
            end_line: 15,
            start_col: 0,
            end_col: 0,
            signature: Some("fn calculate_total()".to_string()),
            parent: None,
            complexity: None,
            project_root: None,
        };

        db.insert_symbol(&sym1).expect("insert sym1");
        db.insert_symbol(&sym2).expect("insert sym2");

        // Exact match
        let res = db.find_symbols("process_data", 10).expect("find");
        assert_eq!(res.symbols.len(), 1);
        assert_eq!(res.symbols[0].name, "process_data");

        // Token match (FTS5 tokenizes on non-alphanumeric, so "calculate" matches "calculate_total")
        let res = db.find_symbols("calculate", 10).expect("find");
        assert_eq!(res.symbols.len(), 1);
        assert_eq!(res.symbols[0].name, "calculate_total");

        // Case-insensitive match
        let res = db.find_symbols("PROCESS", 10).expect("find");
        assert_eq!(res.symbols.len(), 1);
        assert_eq!(res.symbols[0].name, "process_data");

        // Empty query should fallback to LIKE and return everything
        let res = db.find_symbols("", 10).expect("find");
        assert!(res.symbols.len() >= 2);

        // Delete file sync verification
        db.batch_delete_file_data(&["src/processor.rs".to_string()])
            .expect("delete file");
        let res = db.find_symbols("process", 10).expect("find");
        assert_eq!(res.symbols.len(), 0);

        let res = db.find_symbols("calculate", 10).expect("find");
        assert_eq!(res.symbols.len(), 1);
    }

    #[test]
    fn test_code_graph_db_connection_caching() {
        let temp_dir = tempfile::tempdir().expect("tempdir");
        let db_path = temp_dir.path().join("cached_test.db");

        let db1 = CodeGraphDB::new(&db_path).expect("first open");
        let db2 = CodeGraphDB::new(&db_path).expect("second open");

        // Verify both instances point to the exact same underlying Arc<Mutex<Connection>>
        assert!(Arc::ptr_eq(&db1.conn, &db2.conn));

        // Insert symbol in db1 and verify it is visible in db2 immediately
        let sym = Symbol {
            id: None,
            stable_id: None,
            name: "cached_symbol".to_string(),
            kind: SymbolKind::Function,
            lang: Language::Rust,
            file_path: "src/cached.rs".to_string(),
            start_line: 1,
            end_line: 5,
            start_col: 0,
            end_col: 0,
            signature: None,
            parent: None,
            complexity: None,
            project_root: None,
        };
        db1.insert_symbol(&sym).expect("insert via db1");

        let found = db2.find_by_name("cached_symbol", 1).expect("find via db2");
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].name, "cached_symbol");
    }

    #[test]
    fn test_project_registry_db_methods_and_coexistence() {
        let db = CodeGraphDB::in_memory().expect("in-memory db");

        db.register_project("/app/service-a", "Service A")
            .expect("register A");
        db.register_project("/app/service-b", "Service B")
            .expect("register B");

        let projects = db.list_projects().expect("list projects");
        assert_eq!(projects.len(), 2);
        assert_eq!(
            projects,
            vec![
                ("/app/service-a".to_string(), "Service A".to_string()),
                ("/app/service-b".to_string(), "Service B".to_string())
            ]
        );

        // Test multi-project symbols coexisting in same path with different project_root
        let mut sym_a = Symbol {
            id: None,
            stable_id: None,
            name: "init".to_string(),
            kind: SymbolKind::Function,
            lang: Language::Rust,
            file_path: "src/lib.rs".to_string(),
            start_line: 1,
            end_line: 10,
            start_col: 0,
            end_col: 0,
            signature: Some("fn init()".to_string()),
            parent: None,
            complexity: Some(1.0),
            project_root: None,
        };

        let mut sym_b = sym_a.clone();

        sym_a.stable_id = Some(sym_a.deterministic_id("/app/service-a"));
        sym_b.stable_id = Some(sym_b.deterministic_id("/app/service-b"));

        db.insert_symbol(&sym_a).expect("insert sym A");
        db.insert_symbol(&sym_b).expect("insert sym B");

        let found = db.find_symbols("init", 10).expect("find init");
        assert_eq!(found.symbols.len(), 2);

        // Drop project
        db.drop_project("/app/service-a").expect("drop A");
        let remaining = db.list_projects().expect("list remaining");
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].0, "/app/service-b");
    }

    #[test]
    fn test_wal_checkpoint_and_journal_size_limit() {
        let temp_dir = tempfile::tempdir().expect("tempdir");
        let db_path = temp_dir.path().join("wal_test.db");

        let db = CodeGraphDB::new(&db_path).expect("open db");

        // Verify journal_size_limit PRAGMA setting
        {
            let conn = db.conn.lock().expect("lock");
            let size_limit: i64 = conn
                .query_row("PRAGMA journal_size_limit;", [], |row: &rusqlite::Row| {
                    row.get(0)
                })
                .expect("query pragma");
            assert_eq!(size_limit, 64 * 1024 * 1024);
        }

        // Insert symbols to generate WAL entries
        let symbols: Vec<Symbol> = (0..100)
            .map(|i| Symbol {
                project_root: None,
                id: None,
                stable_id: None,
                name: format!("sym_{}", i),
                kind: SymbolKind::Function,
                lang: Language::Rust,
                file_path: "src/lib.rs".to_string(),
                start_line: i,
                end_line: i + 1,
                start_col: 0,
                end_col: 0,
                signature: None,
                parent: None,
                complexity: None,
            })
            .collect();

        db.insert_symbols(&symbols).expect("insert symbols");

        // Execute WAL checkpoint helper
        db.checkpoint_wal().expect("checkpoint wal");

        let wal_path = temp_dir.path().join("wal_test.db-wal");
        if wal_path.exists() {
            let wal_size = std::fs::metadata(&wal_path).map(|m| m.len()).unwrap_or(0);
            assert!(
                wal_size < 64 * 1024 * 1024,
                "WAL file size {} bytes exceeds 64MB limit",
                wal_size
            );
        }
    }

    /// Seed: `main.rs` caller -> `lib.rs` callee_old, plus lib
    /// metadata/hash, a refs row, an imports row and callee_old's embedding
    /// (the secondary rows `batch_delete_file_data` must clean up, L3).
    fn seed_atomic_batch_db(db: &CodeGraphDB) {
        let caller = Symbol {
            stable_id: Some("caller1".to_string()),
            name: "caller".to_string(),
            file_path: "main.rs".to_string(),
            ..Default::default()
        };
        let callee_old = Symbol {
            stable_id: Some("callee_old".to_string()),
            name: "callee".to_string(),
            file_path: "lib.rs".to_string(),
            ..Default::default()
        };
        db.insert_symbols_with_root(&[caller, callee_old], Some("/proj"))
            .unwrap();
        db.insert_edges(&[CodeEdge {
            id: None,
            from_symbol: "caller1".to_string(),
            to_symbol: "callee_old".to_string(),
            edge_type: EdgeType::Calls,
            file_path: "main.rs".to_string(),
            line: 3,
            confidence: 1.0,
            metadata: None,
        }])
        .unwrap();
        db.batch_upsert_file_metadata(
            [
                ("lib.rs".to_string(), 100i64),
                ("main.rs".to_string(), 100i64),
            ]
            .into(),
        )
        .unwrap();
        db.batch_upsert_file_hashes(
            &[
                ("lib.rs".to_string(), "oldhash".to_string()),
                ("main.rs".to_string(), "mainhash".to_string()),
            ]
            .into_iter()
            .collect(),
        )
        .unwrap();
        db.insert_symbol_embedding("callee_old", &[0.1, 0.2])
            .unwrap();
        {
            let conn = db.conn.lock().unwrap();
            let callee_rowid: i64 = conn
                .query_row(
                    "SELECT id FROM symbols WHERE stable_id = 'callee_old'",
                    [],
                    |row| row.get(0),
                )
                .unwrap();
            conn.execute(
                "INSERT INTO refs (symbol_id, file_path, line, col, context)
                 VALUES (?1, 'lib.rs', 1, 0, 'ctx')",
                params![callee_rowid],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO imports (from_path, to_path, file_path, line)
                 VALUES ('main.rs', 'lib.rs', 'lib.rs', 1)",
                [],
            )
            .unwrap();
        }
    }

    #[test]
    fn batch_insert_replaces_fts_rows_with_few_statements() {
        let symbol = |id: usize, name: &str| Symbol {
            stable_id: Some(format!("id{id}")),
            name: name.to_string(),
            file_path: "lib.rs".to_string(),
            ..Default::default()
        };
        let db = CodeGraphDB::in_memory().unwrap();
        let first: Vec<Symbol> = (0..200).map(|id| symbol(id, "before")).collect();
        db.insert_symbols(&first).unwrap();

        // Every id again, the first one twice: the last row wins.
        let mut second = first.clone();
        second.iter_mut().for_each(|s| s.name = "after".into());
        second.push(symbol(0, "latest"));

        static FTS_DELETES: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        fn count_fts_deletes(event: rusqlite::trace::TraceEvent<'_>) {
            if let rusqlite::trace::TraceEvent::Stmt(_, sql) = event {
                if sql.starts_with("DELETE FROM symbols_fts") {
                    FTS_DELETES.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                }
            }
        }
        db.conn
            .lock()
            .unwrap()
            .trace_v2(
                rusqlite::trace::TraceEventCodes::SQLITE_TRACE_STMT,
                Some(count_fts_deletes),
            )
            .unwrap();
        db.insert_symbols(&second).unwrap();
        assert_eq!(FTS_DELETES.load(std::sync::atomic::Ordering::SeqCst), 1);

        let conn = db.conn.lock().unwrap();
        let count = |name: &str| -> i64 {
            conn.query_row(
                "SELECT COUNT(*) FROM symbols_fts WHERE symbols_fts MATCH ?1",
                params![name],
                |row| row.get(0),
            )
            .unwrap()
        };
        assert_eq!(count("before"), 0);
        assert_eq!(count("after"), 199);
        assert_eq!(count("latest"), 1);
    }

    #[test]
    fn apply_parsed_batch_applies_whole_batch_atomically() {
        let db = CodeGraphDB::in_memory().unwrap();
        seed_atomic_batch_db(&db);

        let new_symbol = Symbol {
            stable_id: Some("callee_new".to_string()),
            name: "callee".to_string(),
            file_path: "lib.rs".to_string(),
            ..Default::default()
        };
        let new_edge = CodeEdge {
            id: None,
            from_symbol: "caller1".to_string(),
            to_symbol: "callee_new".to_string(),
            edge_type: EdgeType::Calls,
            file_path: "main.rs".to_string(),
            line: 3,
            confidence: 1.0,
            metadata: None,
        };
        let mtimes = [("lib.rs".to_string(), 200i64)].into_iter().collect();
        let hashes = [("lib.rs".to_string(), "newhash".to_string())]
            .into_iter()
            .collect();
        let rewrites = vec![(
            "legacy1".to_string(),
            "callee_new".to_string(),
            "proj1".to_string(),
        )];
        let new_vector = vec![0.3f32, 0.4];
        let embeddings: Vec<(&str, &[f32])> = vec![("callee_new", new_vector.as_slice())];

        let removed = db
            .apply_parsed_batch(&ApplyParsedBatch {
                stale_stable_ids: &["callee_old".to_string()],
                delete_paths: &["lib.rs".to_string()],
                symbols: std::slice::from_ref(&new_symbol),
                project_root: Some("/proj"),
                edges: std::slice::from_ref(&new_edge),
                embeddings: &embeddings,
                mtimes: &mtimes,
                hashes: &hashes,
                rewrites: &rewrites,
            })
            .unwrap();

        assert_eq!(removed, 1, "the incident caller edge was replaced");
        assert!(db.symbol_by_stable_id("callee_old").unwrap().is_none());
        let replaced = db.symbol_by_stable_id("callee_new").unwrap().unwrap();
        assert_eq!(replaced.project_root.as_deref(), Some("/proj"));
        let incoming = db.find_edges_to("callee_new", None, 10).unwrap();
        assert_eq!(incoming.len(), 1);
        assert_eq!(incoming[0].from_symbol, "caller1");
        assert!(db.find_edges_to("callee_old", None, 10).unwrap().is_empty());
        assert_eq!(db.get_all_file_metadata().unwrap()["lib.rs"], 200);
        assert_eq!(db.get_all_file_hashes().unwrap()["lib.rs"], "newhash");
        assert_eq!(
            db.resolve_stable_id_rewrite("legacy1").unwrap(),
            Some(("callee_new".to_string(), "proj1".to_string()))
        );
        // M1: the embedding lands inside the same transaction.
        let embeddings_after = db.get_all_symbol_embeddings().unwrap();
        assert!(
            embeddings_after
                .iter()
                .any(|(id, vec)| id == "callee_new" && vec == &new_vector),
            "callee_new embedding must be stored: {embeddings_after:?}"
        );
        // L3: secondary cleanup — callee_old embedding, lib.rs refs/imports
        // rows and the stale FTS row are gone.
        assert!(
            !embeddings_after.iter().any(|(id, _)| id == "callee_old"),
            "callee_old embedding must be deleted with its file rows"
        );
        {
            let conn = db.conn.lock().unwrap();
            let count = |sql: &str| -> i64 { conn.query_row(sql, [], |row| row.get(0)).unwrap() };
            assert_eq!(
                count("SELECT COUNT(*) FROM refs WHERE file_path = 'lib.rs'"),
                0,
                "lib.rs refs must be deleted"
            );
            assert_eq!(
                count("SELECT COUNT(*) FROM imports WHERE file_path = 'lib.rs'"),
                0,
                "lib.rs imports must be deleted"
            );
            assert_eq!(
                count(
                    "SELECT COUNT(*) FROM symbols_fts \
                     WHERE stable_id = 'callee_old'"
                ),
                0,
                "callee_old FTS row must be replaced"
            );
            assert_eq!(
                count(
                    "SELECT COUNT(*) FROM symbols_fts \
                     WHERE stable_id = 'callee_new'"
                ),
                1,
                "callee_new FTS row must exist"
            );
        }
    }

    /// #4279: a failure after the deletes and before the inserts must roll
    /// the whole batch back, caller edges included.
    #[test]
    fn apply_parsed_batch_rolls_back_deletes_on_insert_failure() {
        let db = CodeGraphDB::in_memory().unwrap();
        seed_atomic_batch_db(&db);

        // Injected failure (M2 + Low round 2): the abort can only fire once
        // callee_old AND the incident caller edge into it are gone, i.e.
        // after both deletes ran inside the transaction. If either delete
        // regresses (or inserts are reordered before deletes), the trigger
        // never fires, the batch succeeds, and the is_err/message asserts
        // below fail instead of passing vacuously on some early error.
        {
            let conn = db.conn.lock().unwrap();
            conn.execute_batch(
                "CREATE TRIGGER injected_apply_failure BEFORE INSERT ON symbols
                 WHEN NOT EXISTS (
                   SELECT 1 FROM symbols WHERE stable_id = 'callee_old'
                 )
                 AND NOT EXISTS (
                   SELECT 1 FROM edges WHERE to_symbol = 'callee_old'
                 )
                 BEGIN SELECT RAISE(ABORT, 'injected apply_parsed_batch failure'); END;",
            )
            .unwrap();
        }

        let new_symbol = Symbol {
            stable_id: Some("callee_new".to_string()),
            name: "callee".to_string(),
            file_path: "lib.rs".to_string(),
            ..Default::default()
        };
        let new_edge = CodeEdge {
            id: None,
            from_symbol: "caller1".to_string(),
            to_symbol: "callee_new".to_string(),
            edge_type: EdgeType::Calls,
            file_path: "main.rs".to_string(),
            line: 3,
            confidence: 1.0,
            metadata: None,
        };
        let mtimes = [("lib.rs".to_string(), 200i64)].into_iter().collect();
        let hashes = [("lib.rs".to_string(), "newhash".to_string())]
            .into_iter()
            .collect();
        let rewrites = vec![(
            "legacy1".to_string(),
            "callee_new".to_string(),
            "proj1".to_string(),
        )];
        let new_vector = vec![0.3f32, 0.4];
        let embeddings: Vec<(&str, &[f32])> = vec![("callee_new", new_vector.as_slice())];

        let result = db.apply_parsed_batch(&ApplyParsedBatch {
            stale_stable_ids: &["callee_old".to_string()],
            delete_paths: &["lib.rs".to_string()],
            symbols: std::slice::from_ref(&new_symbol),
            project_root: Some("/proj"),
            edges: std::slice::from_ref(&new_edge),
            embeddings: &embeddings,
            mtimes: &mtimes,
            hashes: &hashes,
            rewrites: &rewrites,
        });
        let error = result.expect_err("injected insert failure must surface");
        assert!(
            error
                .to_string()
                .contains("injected apply_parsed_batch failure"),
            "error must be the injected fault, got: {error}"
        );

        {
            let conn = db.conn.lock().unwrap();
            conn.execute_batch("DROP TRIGGER injected_apply_failure")
                .unwrap();
        }

        // Previous rows intact, including the caller edge into callee_old.
        assert!(db.symbol_by_stable_id("callee_old").unwrap().is_some());
        assert!(db.symbol_by_stable_id("callee_new").unwrap().is_none());
        let incoming = db.find_edges_to("callee_old", None, 10).unwrap();
        assert_eq!(incoming.len(), 1, "caller edge must survive the rollback");
        assert_eq!(incoming[0].from_symbol, "caller1");
        assert_eq!(
            db.files_with_edges_to(&["callee_old".to_string()]).unwrap(),
            vec!["main.rs".to_string()]
        );
        assert_eq!(db.get_all_file_metadata().unwrap()["lib.rs"], 100);
        assert_eq!(db.get_all_file_hashes().unwrap()["lib.rs"], "oldhash");
        assert!(db.resolve_stable_id_rewrite("legacy1").unwrap().is_none());
        let embeddings_after = db.get_all_symbol_embeddings().unwrap();
        assert!(
            embeddings_after.iter().any(|(id, _)| id == "callee_old"),
            "callee_old embedding must survive the rollback"
        );
        assert!(
            !embeddings_after.iter().any(|(id, _)| id == "callee_new"),
            "callee_new embedding must not be stored on rollback"
        );
    }

    /// #4279/M2: a failure on the LAST step (stable-id rewrites, after
    /// deletes + symbol/edge/embedding inserts + metadata/hash upserts)
    /// must still roll the whole batch back.
    #[test]
    fn apply_parsed_batch_rolls_back_on_rewrite_insert_failure() {
        let db = CodeGraphDB::in_memory().unwrap();
        seed_atomic_batch_db(&db);

        // Gated (Low rounds 2+3): the abort can only fire once the
        // replacement symbol, its edge, its embedding and the new
        // metadata/hash rows all exist, proving the failure lands after
        // deletes+inserts+upserts — moving the rewrite insert earlier
        // cannot stay green without exercising embedding/metadata
        // rollback too.
        {
            let conn = db.conn.lock().unwrap();
            conn.execute_batch(
                "CREATE TRIGGER injected_rewrite_failure
                 BEFORE INSERT ON stable_id_rewrites
                 WHEN EXISTS (
                   SELECT 1 FROM symbols WHERE stable_id = 'callee_new'
                 )
                 AND EXISTS (
                   SELECT 1 FROM edges WHERE to_symbol = 'callee_new'
                 )
                 AND EXISTS (
                   SELECT 1 FROM symbol_embeddings
                   WHERE stable_id = 'callee_new'
                 )
                 AND EXISTS (
                   SELECT 1 FROM file_metadata
                   WHERE path = 'lib.rs' AND mtime = 200
                 )
                 AND EXISTS (
                   SELECT 1 FROM file_hashes
                   WHERE path = 'lib.rs' AND hash = 'newhash'
                 )
                 BEGIN SELECT RAISE(ABORT, 'injected rewrite failure'); END;",
            )
            .unwrap();
        }

        let new_symbol = Symbol {
            stable_id: Some("callee_new".to_string()),
            name: "callee".to_string(),
            file_path: "lib.rs".to_string(),
            ..Default::default()
        };
        let new_edge = CodeEdge {
            id: None,
            from_symbol: "caller1".to_string(),
            to_symbol: "callee_new".to_string(),
            edge_type: EdgeType::Calls,
            file_path: "main.rs".to_string(),
            line: 3,
            confidence: 1.0,
            metadata: None,
        };
        let mtimes = [("lib.rs".to_string(), 200i64)].into_iter().collect();
        let hashes = [("lib.rs".to_string(), "newhash".to_string())]
            .into_iter()
            .collect();
        let rewrites = vec![(
            "legacy1".to_string(),
            "callee_new".to_string(),
            "proj1".to_string(),
        )];
        let new_vector = vec![0.3f32, 0.4];
        let embeddings: Vec<(&str, &[f32])> = vec![("callee_new", new_vector.as_slice())];

        let result = db.apply_parsed_batch(&ApplyParsedBatch {
            stale_stable_ids: &["callee_old".to_string()],
            delete_paths: &["lib.rs".to_string()],
            symbols: std::slice::from_ref(&new_symbol),
            project_root: Some("/proj"),
            edges: std::slice::from_ref(&new_edge),
            embeddings: &embeddings,
            mtimes: &mtimes,
            hashes: &hashes,
            rewrites: &rewrites,
        });
        let error = result.expect_err("injected rewrite failure must surface");
        assert!(
            error.to_string().contains("injected rewrite failure"),
            "error must be the injected fault, got: {error}"
        );

        {
            let conn = db.conn.lock().unwrap();
            conn.execute_batch("DROP TRIGGER injected_rewrite_failure")
                .unwrap();
        }

        // Everything rolled back, including steps that ran before the
        // rewrite insert: deletes, symbol/edge/embedding inserts, upserts.
        assert!(db.symbol_by_stable_id("callee_old").unwrap().is_some());
        assert!(db.symbol_by_stable_id("callee_new").unwrap().is_none());
        assert!(
            db.find_edges_to("callee_new", None, 10).unwrap().is_empty(),
            "replacement edge must not survive the rollback"
        );
        let incoming = db.find_edges_to("callee_old", None, 10).unwrap();
        assert_eq!(incoming.len(), 1, "caller edge must survive the rollback");
        assert_eq!(incoming[0].from_symbol, "caller1");
        assert_eq!(db.get_all_file_metadata().unwrap()["lib.rs"], 100);
        assert_eq!(db.get_all_file_hashes().unwrap()["lib.rs"], "oldhash");
        assert!(db.resolve_stable_id_rewrite("legacy1").unwrap().is_none());
        let embeddings_after = db.get_all_symbol_embeddings().unwrap();
        assert!(
            embeddings_after.iter().any(|(id, _)| id == "callee_old"),
            "callee_old embedding must survive the rollback"
        );
        assert!(
            !embeddings_after.iter().any(|(id, _)| id == "callee_new"),
            "callee_new embedding must not be stored on rollback"
        );
        {
            let conn = db.conn.lock().unwrap();
            let count = |sql: &str| -> i64 { conn.query_row(sql, [], |row| row.get(0)).unwrap() };
            assert_eq!(
                count("SELECT COUNT(*) FROM refs WHERE file_path = 'lib.rs'"),
                1,
                "lib.rs refs row must survive the rollback"
            );
            assert_eq!(
                count("SELECT COUNT(*) FROM imports WHERE file_path = 'lib.rs'"),
                1,
                "lib.rs imports row must survive the rollback"
            );
        }
    }

    /// Fixed-vector embedder so scanner tests exercise the embedding path
    /// of `apply_parsed_batch` without a model.
    struct FixedEmbedder;

    #[async_trait::async_trait]
    impl crate::types::SymbolEmbedder for FixedEmbedder {
        async fn embed(
            &self,
            _text: &str,
        ) -> std::result::Result<Vec<f32>, crate::error::GraphError> {
            Ok(vec![0.5, 0.25])
        }
    }

    /// #4279 round 2 (scanner hole): `index()` defers its deletes into the
    /// batch transaction, so an embedding-write failure during a rescan
    /// must leave the previous rows — symbols, metadata and hash — intact
    /// instead of committing a hole where the file used to be. The next
    /// successful scan then replaces them in one transaction.
    #[tokio::test]
    async fn scanner_index_keeps_old_rows_when_embedding_insert_fails() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.rs");
        std::fs::write(&file, "pub fn alpha() {}\n").unwrap();

        let db = Arc::new(CodeGraphDB::in_memory().unwrap());
        let indexer =
            crate::indexer::Indexer::with_embedder(Arc::clone(&db), Arc::new(FixedEmbedder));

        indexer.index(dir.path(), true).await.unwrap();
        let old_symbols = db.symbols_in_file("a.rs").unwrap();
        assert_eq!(old_symbols.len(), 1);
        assert_eq!(old_symbols[0].name, "alpha");
        let alpha_id = old_symbols[0].stable_id.clone().unwrap();
        let old_mtime = db.get_all_file_metadata().unwrap()["a.rs"];
        let old_hash = db.get_all_file_hashes().unwrap()["a.rs"].clone();
        let old_embeddings = db.get_all_symbol_embeddings().unwrap();
        assert!(
            old_embeddings.iter().any(|(id, _)| id == &alpha_id),
            "first scan must store alpha's embedding: {old_embeddings:?}"
        );

        // Modify the file with a clearly newer mtime so the walk reindexes.
        std::fs::write(&file, "pub fn beta() {}\n").unwrap();
        let new_mtime = std::time::SystemTime::UNIX_EPOCH
            + std::time::Duration::from_secs(old_mtime as u64 + 10);
        std::fs::File::options()
            .write(true)
            .open(&file)
            .unwrap()
            .set_modified(new_mtime)
            .unwrap();

        // Injected failure at the embedding step of the batch transaction.
        {
            let conn = db.conn.lock().unwrap();
            conn.execute_batch(
                "CREATE TRIGGER injected_embedding_failure
                 BEFORE INSERT ON symbol_embeddings
                 BEGIN SELECT RAISE(ABORT, 'injected embedding failure'); END;",
            )
            .unwrap();
        }

        let result = indexer.index(dir.path(), true).await;
        let error = result.expect_err("embedding failure must fail the scan");
        assert!(
            error.to_string().contains("injected embedding failure"),
            "error must be the injected fault, got: {error}"
        );

        {
            let conn = db.conn.lock().unwrap();
            conn.execute_batch("DROP TRIGGER injected_embedding_failure")
                .unwrap();
        }

        // Previous rows intact — not absent: symbols, metadata, hash and
        // the old embedding all survived the rolled-back batch.
        let kept = db.symbols_in_file("a.rs").unwrap();
        assert_eq!(kept.len(), 1, "old symbols must survive: {kept:?}");
        assert_eq!(kept[0].name, "alpha");
        assert_eq!(db.get_all_file_metadata().unwrap()["a.rs"], old_mtime);
        assert_eq!(db.get_all_file_hashes().unwrap()["a.rs"], old_hash);
        let kept_embeddings = db.get_all_symbol_embeddings().unwrap();
        assert!(
            kept_embeddings.iter().any(|(id, _)| id == &alpha_id),
            "alpha's embedding must survive the rollback: {kept_embeddings:?}"
        );

        // Without the fault the next scan lands the replacement atomically.
        indexer.index(dir.path(), true).await.unwrap();
        let replaced = db.symbols_in_file("a.rs").unwrap();
        assert_eq!(replaced.len(), 1);
        assert_eq!(replaced[0].name, "beta");
        let beta_id = replaced[0].stable_id.clone().unwrap();
        assert_eq!(db.get_all_file_metadata().unwrap()["a.rs"], old_mtime + 10);
        assert_ne!(db.get_all_file_hashes().unwrap()["a.rs"], old_hash);
        let new_embeddings = db.get_all_symbol_embeddings().unwrap();
        assert!(
            new_embeddings.iter().any(|(id, _)| id == &beta_id),
            "beta's embedding must be stored: {new_embeddings:?}"
        );
        assert!(
            !new_embeddings.iter().any(|(id, _)| id == &alpha_id),
            "alpha's embedding must be replaced: {new_embeddings:?}"
        );
    }
}
