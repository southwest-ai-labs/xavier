//! Canonical memory write service shared across HTTP, MCP, and CLI surfaces.

use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::adapters::inbound::http::middleware::rate_limit::check_memory_write_rate;
use crate::memory::schema::{normalize_metadata, MemoryLevel, TypedMemoryPayload};
use crate::memory::store::MemoryRecord;
use crate::ports::inbound::{InputSecurityPort, MemoryQueryPort};
use crate::security::clearance::{check_write_clearance, level_from_metadata, ClearanceLevel};

pub const MAX_MEMORY_PATH_CHARS: usize = 1024;
pub const MAX_MEMORY_CONTENT_CHARS: usize = 1_000_000;
pub const MAX_MEMORY_TITLE_CHARS: usize = 512;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UpsertMode {
    #[default]
    Append,
    UpsertByPath,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AddMemoryAction {
    Created,
    Updated,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AddMemoryMessage {
    pub role: String,
    pub content: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AddMemoryRequest {
    pub content: Option<String>,
    pub text: Option<String>,
    pub messages: Option<Vec<AddMemoryMessage>>,
    pub path: Option<String>,
    pub title: Option<String>,
    pub metadata: Option<Value>,
    pub clearance: Option<ClearanceLevel>,
    pub typed: Option<TypedMemoryPayload>,
    pub upsert_mode: Option<UpsertMode>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AddMemorySecurityInfo {
    pub scanned: bool,
    pub sanitized: bool,
    pub attack_type: String,
}

#[derive(Debug, Clone)]
pub struct PreparedMemoryWrite {
    pub path: String,
    pub content: String,
    pub metadata: Value,
    pub normalized_metadata: Value,
    pub clearance: ClearanceLevel,
    pub typed: Option<TypedMemoryPayload>,
    pub upsert_mode: UpsertMode,
    pub security: AddMemorySecurityInfo,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AddMemoryResponse {
    pub status: String,
    pub id: String,
    pub path: String,
    pub action: AddMemoryAction,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub security: Option<AddMemorySecurityInfo>,
}

#[derive(Debug, thiserror::Error)]
pub enum AddMemoryError {
    #[error("Memory write rate limit exceeded; retry after {}s", retry_after.as_secs().max(1))]
    RateLimited { retry_after: Duration },
    #[error("{0}")]
    Validation(String),
    #[error("Memory write blocked: attack_type={attack_type}, confidence={confidence:.2}")]
    SecurityBlocked {
        is_injection: bool,
        confidence: f32,
        attack_type: String,
    },
    #[error("{0}")]
    ClearanceDenied(String),
    #[error("{0}")]
    Internal(String),
}

#[derive(Debug, Clone)]
pub struct AddMemoryContext {
    pub workspace_id: String,
    pub caller_key: String,
    pub caller_clearance: ClearanceLevel,
    pub default_upsert_mode: UpsertMode,
    pub default_path_prefix: String,
    pub enforce_rate_limit: bool,
}

impl AddMemoryContext {
    pub fn new(ws: &str, caller: &str, clearance: ClearanceLevel) -> Self {
        Self {
            workspace_id: ws.into(),
            caller_key: caller.into(),
            caller_clearance: clearance,
            default_upsert_mode: UpsertMode::Append,
            default_path_prefix: "memory".into(),
            enforce_rate_limit: true,
        }
    }
}

/// Validate and normalize an explicitly supplied memory path.
pub fn validate_and_normalize_path(raw: &str) -> Result<String, AddMemoryError> {
    let err = |m: &str| AddMemoryError::Validation(format!("Invalid argument 'path': {m}"));
    if raw.chars().count() > MAX_MEMORY_PATH_CHARS {
        return Err(err(&format!("exceeds {MAX_MEMORY_PATH_CHARS} char limit")));
    }
    if raw.chars().any(char::is_control) {
        return Err(err("path cannot contain NUL or control characters"));
    }
    if raw.starts_with('/') || raw.starts_with('\\') {
        return Err(err("path cannot be absolute"));
    }
    let norm = raw.replace('\\', "/");
    if norm.split('/').any(|s| s == "..") {
        return Err(err("path cannot contain '..' traversal segments"));
    }
    let segs: Vec<_> = norm
        .split('/')
        .filter(|s| !s.trim().is_empty() && *s != ".")
        .collect();
    if raw.trim().is_empty() || segs.is_empty() {
        return Err(err("path cannot be empty"));
    }
    Ok(segs.join("/"))
}

/// Resolve content from `content`, `text`, or `messages` aliases and enforce bounds.
pub fn resolve_and_validate_content(req: &AddMemoryRequest) -> Result<String, AddMemoryError> {
    let raw = match (&req.content, &req.text, &req.messages) {
        (Some(c), _, _) => c.clone(),
        (_, Some(t), _) => t.clone(),
        (_, _, Some(ms)) => ms
            .iter()
            .map(|m| format!("{}: {}", m.role, m.content))
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    };
    if raw.trim().is_empty() {
        return Err(AddMemoryError::Validation("content cannot be empty".into()));
    }
    if raw.chars().count() > MAX_MEMORY_CONTENT_CHARS {
        return Err(AddMemoryError::Validation(format!(
            "content exceeds {MAX_MEMORY_CONTENT_CHARS} chars"
        )));
    }
    Ok(raw)
}

fn validate_title(title: &str) -> Result<(), AddMemoryError> {
    if title.chars().count() > MAX_MEMORY_TITLE_CHARS {
        return Err(AddMemoryError::Validation(format!(
            "title exceeds {MAX_MEMORY_TITLE_CHARS} chars"
        )));
    }
    Ok(())
}

pub struct AddMemoryService {
    security: Arc<dyn InputSecurityPort>,
}

impl AddMemoryService {
    pub fn new(security: Arc<dyn InputSecurityPort>) -> Self {
        Self { security }
    }

    /// Screen raw content through `InputSecurityPort`, failing closed on errors or blocks.
    pub async fn screen_content(
        &self,
        raw_content: &str,
    ) -> Result<(String, AddMemorySecurityInfo), AddMemoryError> {
        let sec = self
            .security
            .process_input(raw_content)
            .await
            .map_err(|_| AddMemoryError::SecurityBlocked {
                is_injection: true,
                confidence: 1.0,
                attack_type: "security_screening_unavailable".into(),
            })?;
        if !sec.allowed {
            return Err(AddMemoryError::SecurityBlocked {
                is_injection: sec.is_injection,
                confidence: sec.detection_confidence,
                attack_type: sec.attack_type,
            });
        }
        let info = AddMemorySecurityInfo {
            scanned: true,
            sanitized: sec.sanitized_input.is_some(),
            attack_type: sec.attack_type,
        };
        let content = sec.sanitized_input.unwrap_or(sec.original_input);
        Ok((content, info))
    }

    /// Validate, screen, normalize metadata, and enforce write clearance without persisting.
    ///
    /// Surfaces with custom persistence (such as MCP background embedding or repo-store routing)
    /// call `prepare_write` to share the exact validation, security, and clearance contract.
    pub async fn prepare_write(
        &self,
        ctx: &AddMemoryContext,
        req: AddMemoryRequest,
    ) -> Result<PreparedMemoryWrite, AddMemoryError> {
        if ctx.enforce_rate_limit {
            check_memory_write_rate(&ctx.caller_key)
                .map_err(|retry_after| AddMemoryError::RateLimited { retry_after })?;
        }
        let raw_content = resolve_and_validate_content(&req)?;
        let meta_title = req
            .metadata
            .as_ref()
            .and_then(|m| m.get("title"))
            .and_then(Value::as_str);
        for title in [req.title.as_deref(), meta_title].into_iter().flatten() {
            validate_title(title)?;
        }
        let path = match req.path.as_deref() {
            Some(p) => validate_and_normalize_path(p)?,
            None => format!("{}/{}", ctx.default_path_prefix, ulid::Ulid::new()),
        };

        let (content, security) = self.screen_content(&raw_content).await?;

        let mut metadata = match req.metadata {
            Some(Value::Object(map)) => Value::Object(map),
            Some(Value::Null) | None => serde_json::json!({}),
            Some(_) => {
                return Err(AddMemoryError::Validation(
                    "metadata must be an object".into(),
                ))
            }
        };
        if let (Some(obj), Some(title)) = (metadata.as_object_mut(), req.title) {
            obj.insert("title".into(), title.into());
        }

        let mut typed = req.typed;
        if let Some(c) = req.clearance {
            typed.get_or_insert_with(Default::default).clearance = Some(c);
        }
        let normalized_metadata =
            normalize_metadata(&path, metadata.clone(), &ctx.workspace_id, typed.as_ref())
                .map_err(|e| AddMemoryError::Validation(e.to_string()))?;
        let clearance = level_from_metadata(&normalized_metadata);
        check_write_clearance(clearance, ctx.caller_clearance)
            .map_err(|m| AddMemoryError::ClearanceDenied(m.to_string()))?;

        Ok(PreparedMemoryWrite {
            path,
            content,
            metadata,
            normalized_metadata,
            clearance,
            typed,
            upsert_mode: req.upsert_mode.unwrap_or(ctx.default_upsert_mode),
            security,
        })
    }

    pub async fn execute(
        &self,
        memory: &dyn MemoryQueryPort,
        ctx: &AddMemoryContext,
        req: AddMemoryRequest,
    ) -> Result<AddMemoryResponse, AddMemoryError> {
        let prepared = self.prepare_write(ctx, req).await?;
        let PreparedMemoryWrite {
            path,
            content,
            normalized_metadata: normalized,
            clearance,
            typed,
            upsert_mode,
            security: sec_info,
            ..
        } = prepared;

        let upsert = upsert_mode == UpsertMode::UpsertByPath;
        let existing = match upsert {
            true => memory.get(&path).await.ok().flatten(),
            false => None,
        }
        .filter(|r| r.path == path);
        let level = typed
            .as_ref()
            .and_then(|t| t.level)
            .unwrap_or(MemoryLevel::Raw);
        let cluster_id = typed.as_ref().and_then(|t| t.cluster_id.clone());
        let relation = typed.and_then(|t| t.relation);
        let (now, internal) = (jiff::Timestamp::now(), |e: anyhow::Error| {
            AddMemoryError::Internal(e.to_string())
        });

        let (id, action) = if let Some(mut rec) = existing {
            let target_id = rec.id.clone();
            rec.content = content;
            rec.metadata = normalized;
            rec.updated_at = now;
            rec.revision = rec.revision.saturating_add(1);
            rec.level = level;
            rec.clearance = clearance;
            rec.cluster_id = cluster_id.or(rec.cluster_id);
            rec.relation = relation.or(rec.relation);
            let saved = memory.update(&target_id, rec).await.map_err(internal)?;
            (saved.id, AddMemoryAction::Updated)
        } else {
            let rec = MemoryRecord {
                workspace_id: ctx.workspace_id.clone(),
                path: path.clone(),
                content,
                metadata: normalized,
                created_at: now,
                updated_at: now,
                revision: 1,
                primary: true,
                cluster_id,
                level,
                relation,
                clearance,
                ..Default::default()
            };
            (
                memory.add(rec).await.map_err(internal)?,
                AddMemoryAction::Created,
            )
        };

        Ok(AddMemoryResponse {
            status: "ok".into(),
            id,
            path,
            action,
            security: Some(sec_info),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::memory::MemoryQueryFilters as Filters;
    use crate::memory::qmd::types::NavEntry;
    use crate::ports::inbound::input_security_port::SecureInputResult;
    use async_trait::async_trait;
    use std::sync::Mutex;

    type Res<T> = anyhow::Result<T>;
    type Rec = MemoryRecord;

    /// None = scanner error, Some(Ok(())) = allow, Some(Err(kind)) = block
    struct StubSec(Option<Result<(), &'static str>>);

    #[async_trait]
    impl InputSecurityPort for StubSec {
        async fn process_input(&self, input: &str) -> Res<SecureInputResult> {
            let (allowed, conf, inj, atk) = match self.0 {
                Some(Ok(())) => (true, 0.0, false, "none"),
                Some(Err(k)) => (false, 0.99, true, k),
                None => return Err(anyhow::anyhow!("scanner offline")),
            };
            Ok(SecureInputResult {
                allowed,
                sanitized_input: None,
                original_input: input.into(),
                detection_confidence: conf,
                is_injection: inj,
                attack_type: atk.into(),
            })
        }
        async fn process_output(&self, out: &str) -> Res<String> {
            Ok(out.into())
        }
    }

    #[derive(Default)]
    struct MemPort(Mutex<Vec<Rec>>);

    #[async_trait]
    impl MemoryQueryPort for MemPort {
        async fn search(&self, _: &str, _: usize, _: Option<Filters>) -> Res<Vec<Rec>> {
            Ok(vec![])
        }
        async fn expand_depth(&self, _: &[Rec], _: usize, _: Option<Filters>) -> Res<Vec<Rec>> {
            Ok(vec![])
        }
        async fn add(&self, mut r: Rec) -> Res<String> {
            let mut g = self.0.lock().unwrap();
            r.id = format!("mem_{}", g.len() + 1);
            let id = r.id.clone();
            g.push(r);
            Ok(id)
        }
        async fn update(&self, id: &str, r: Rec) -> Res<Rec> {
            if let Some(s) = self.0.lock().unwrap().iter_mut().find(|x| x.id == id) {
                *s = r.clone();
            }
            Ok(r)
        }
        async fn delete(&self, _: &str) -> Res<Option<Rec>> {
            Ok(None)
        }
        async fn get(&self, k: &str) -> Res<Option<Rec>> {
            let g = self.0.lock().unwrap();
            Ok(g.iter().find(|r| r.id == k || r.path == k).cloned())
        }
        async fn list(&self, _: &str, _: usize) -> Res<Vec<Rec>> {
            Ok(vec![])
        }
        async fn export(&self, _: bool) -> Res<Vec<Rec>> {
            Ok(vec![])
        }
        async fn ls(&self, _: &str) -> Res<Vec<NavEntry>> {
            Ok(vec![])
        }
    }

    fn ctx(c: ClearanceLevel) -> AddMemoryContext {
        let mut x = AddMemoryContext::new("default", "unit-test", c);
        x.enforce_rate_limit = false;
        x
    }

    fn svc(s: Option<Result<(), &'static str>>) -> AddMemoryService {
        AddMemoryService::new(Arc::new(StubSec(s)))
    }

    fn is_val<T>(r: Result<T, AddMemoryError>) -> bool {
        matches!(r, Err(AddMemoryError::Validation(_)))
    }

    #[test]
    fn path_content_and_title_validation() {
        let norm = validate_and_normalize_path;
        let rc = resolve_and_validate_content;
        assert_eq!(norm("a/b/diseño.md").unwrap(), "a/b/diseño.md");
        assert_eq!(norm(r"notes\a.md").unwrap(), "notes/a.md");
        assert!(norm(&"p".repeat(MAX_MEMORY_PATH_CHARS)).is_ok());
        let long_p = "p".repeat(MAX_MEMORY_PATH_CHARS + 1);
        for bad in [
            "", " ", "/a", "\\a", "../x", "a/../b", "a\0b", "a\nb", &long_p,
        ] {
            assert!(is_val(norm(bad)));
        }
        let mk = |c: Option<&str>, t: Option<&str>| AddMemoryRequest {
            content: c.map(Into::into),
            text: t.map(Into::into),
            ..Default::default()
        };
        assert_eq!(rc(&mk(Some("hi"), None)).unwrap(), "hi");
        assert_eq!(rc(&mk(None, Some("txt"))).unwrap(), "txt");
        let msgs = AddMemoryRequest {
            messages: Some(vec![AddMemoryMessage {
                role: "u".into(),
                content: "hi".into(),
            }]),
            ..Default::default()
        };
        assert_eq!(rc(&msgs).unwrap(), "u: hi");
        assert!(is_val(rc(&AddMemoryRequest::default())));
        let long_c = "x".repeat(MAX_MEMORY_CONTENT_CHARS + 1);
        assert!(is_val(rc(&mk(Some(&long_c), None))));
        assert!(is_val(validate_title(
            &"t".repeat(MAX_MEMORY_TITLE_CHARS + 1)
        )));
    }

    #[tokio::test]
    async fn execute_upsert_append_security_clearance_and_metadata() {
        use AddMemoryAction::{Created, Updated};
        use ClearanceLevel::{Confidential, Unclassified};
        use UpsertMode::{Append, UpsertByPath};

        let (p, s) = (MemPort::default(), svc(Some(Ok(()))));
        let c = ctx(crate::security::clearance::default_clearance());
        let mk = |t: &str, m| AddMemoryRequest {
            content: Some(t.into()),
            path: Some("notes/doc.md".into()),
            upsert_mode: Some(m),
            ..Default::default()
        };
        let r1 = s.execute(&p, &c, mk("v1", UpsertByPath)).await.unwrap();
        assert_eq!((r1.status.as_str(), r1.action), ("ok", Created));
        let r2 = s.execute(&p, &c, mk("v2", UpsertByPath)).await.unwrap();
        assert_eq!((r2.id, r2.action), (r1.id.clone(), Updated));
        assert_eq!(p.get("notes/doc.md").await.unwrap().unwrap().revision, 2);
        let r3 = s.execute(&p, &c, mk("v3", Append)).await.unwrap();
        assert_eq!(r3.action, Created);
        assert_ne!(r3.id, r1.id);

        let base = AddMemoryRequest {
            content: Some("ok".into()),
            ..Default::default()
        };
        let u = ctx(Unclassified);
        let blk = svc(Some(Err("inj"))).execute(&p, &u, base.clone()).await;
        assert!(
            matches!(blk, Err(AddMemoryError::SecurityBlocked { attack_type, .. }) if attack_type == "inj")
        );
        let err = svc(None).execute(&p, &u, base.clone()).await;
        assert!(
            matches!(err, Err(AddMemoryError::SecurityBlocked { attack_type, .. }) if attack_type == "security_screening_unavailable")
        );
        let hi = AddMemoryRequest {
            clearance: Some(Confidential),
            ..base.clone()
        };
        assert!(matches!(
            s.execute(&p, &u, hi.clone()).await,
            Err(AddMemoryError::ClearanceDenied(_))
        ));
        let bad = AddMemoryRequest {
            metadata: Some(serde_json::json!(["x"])),
            ..base
        };
        assert!(is_val(s.execute(&p, &u, bad).await));
        assert!(s.execute(&p, &ctx(Confidential), hi).await.is_ok());

        let prep = s
            .prepare_write(
                &ctx(Confidential),
                AddMemoryRequest {
                    content: Some("hello".into()),
                    path: Some("notes/./prep.md".into()),
                    clearance: Some(Confidential),
                    ..Default::default()
                },
            )
            .await
            .expect("prepare_write");
        assert_eq!(prep.path, "notes/prep.md");
        assert_eq!(prep.content, "hello");
        assert_eq!(prep.clearance, Confidential);
    }
}
