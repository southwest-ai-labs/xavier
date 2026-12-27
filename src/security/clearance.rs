use crate::security::auth::UserRole;
use serde::{Deserialize, Serialize};

pub use xavier_core_logic::ClearanceLevel;

/// Helper that checks if a requester has a clearance level high enough
/// to access a document with a given clearance level.
/// Access is granted if requester >= doc.
pub fn can_access(requester: ClearanceLevel, doc: ClearanceLevel) -> bool {
    requester >= doc
}

/// Validate the effective clearance of a new record against the caller ceiling.
pub fn check_write_clearance(
    effective: ClearanceLevel,
    ceiling: ClearanceLevel,
) -> Result<(), &'static str> {
    if effective > ceiling {
        Err("Memory clearance exceeds caller clearance")
    } else {
        Ok(())
    }
}

/// Returns default clearance level assigned to a given user role.
pub fn role_clearance(role: UserRole) -> ClearanceLevel {
    match role {
        UserRole::Admin => ClearanceLevel::TopSecret,
        UserRole::User => ClearanceLevel::Confidential,
        UserRole::Readonly => ClearanceLevel::Internal,
    }
}

/// Matcher único de niveles conocidos; `None` si el valor no es reconocible.
fn parse_known_level(raw: &str) -> Option<ClearanceLevel> {
    match raw.trim().to_ascii_uppercase().as_str() {
        "UNCLASSIFIED" => Some(ClearanceLevel::Unclassified),
        "INTERNAL" => Some(ClearanceLevel::Internal),
        "RESTRICTED" => Some(ClearanceLevel::Restricted),
        "CONFIDENTIAL" => Some(ClearanceLevel::Confidential),
        "SECRET" => Some(ClearanceLevel::Secret),
        "TOPSECRET" | "TOP_SECRET" => Some(ClearanceLevel::TopSecret),
        _ => None,
    }
}

/// Nivel del SOLICITANTE: un valor desconocido **nunca** otorga acceso ⇒
/// `Unclassified`. (Los claims no usan esto: usan `role_clearance`.)
pub fn parse_requester_level(raw: &str) -> ClearanceLevel {
    parse_known_level(raw).unwrap_or(ClearanceLevel::Unclassified)
}

/// Nivel EXIGIDO por una ruta o por configuración: un valor desconocido
/// restringe ⇒ `TopSecret` (un typo en la política no puede degradar la protección).
pub fn parse_required_level(raw: &str) -> ClearanceLevel {
    parse_known_level(raw).unwrap_or(ClearanceLevel::TopSecret)
}

/// Variables de entorno que fijan la política de nivel por defecto.
pub const DEFAULT_CLEARANCE_ENV: &str = "XAVIER_DEFAULT_CLEARANCE";

/// Nivel por defecto para material que **no declara** uno.
///
/// Política (2026-09-15): `Internal` — el material normal no es clasificado y lo
/// clasificado es explícito. Antes el default era `TopSecret`, lo que invertía el
/// sentido de la política y (al activar el filtro) habría ocultado todo.
///
/// Override: `XAVIER_DEFAULT_CLEARANCE` (valor desconocido ⇒ `TopSecret`).
pub fn default_clearance() -> ClearanceLevel {
    std::env::var(DEFAULT_CLEARANCE_ENV)
        .ok()
        .map(|v| parse_required_level(&v))
        .unwrap_or(ClearanceLevel::Internal)
}

/// Environment variable that explicitly opts missing requester clearance in
/// context handlers into [`default_clearance()`] instead of fail-closed
/// [`ClearanceLevel::Unclassified`].
pub const MISSING_REQUESTER_USE_DEFAULT_ENV: &str = "XAVIER_CONTEXT_MISSING_CLEARANCE_USE_DEFAULT";

/// Resolve the effective requester clearance when a handler receives an optional
/// `ClearanceLevel` extension or caller identity.
///
/// Fails closed to [`ClearanceLevel::Unclassified`] when absent unless
/// `XAVIER_CONTEXT_MISSING_CLEARANCE_USE_DEFAULT` is explicitly set to `1`,
/// `true`, or `yes`, in which case it falls back to [`default_clearance()`].
pub fn resolve_requester_clearance(requester: Option<ClearanceLevel>) -> ClearanceLevel {
    if let Some(level) = requester {
        return level;
    }
    let opt_in = std::env::var(MISSING_REQUESTER_USE_DEFAULT_ENV)
        .is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"));
    if opt_in {
        default_clearance()
    } else {
        ClearanceLevel::Unclassified
    }
}

/// Helper that checks if a user role has clearance level high enough
/// to access a resource requiring a given clearance level.
pub fn can_access_clearance(role: UserRole, required_level: ClearanceLevel) -> bool {
    role_clearance(role) >= required_level
}

/// Read-middleware: redact content if requester clearance is insufficient.
/// Returns `REDACTED` placeholder when access is denied, otherwise original content.
pub fn redact_if_needed(
    requester: ClearanceLevel,
    doc_level: ClearanceLevel,
    content: &str,
) -> String {
    if can_access(requester, doc_level) {
        content.to_string()
    } else {
        format!("[REDACTED: requires {}]", doc_level.as_str().to_uppercase())
    }
}

/// Filter a list of (id, clearance, content) tuples by requester clearance.
/// Returns only accessible entries with redacted content for denied ones excluded.
pub fn filter_by_clearance(
    requester: ClearanceLevel,
    docs: Vec<(String, ClearanceLevel, String)>,
) -> Vec<(String, ClearanceLevel, String)> {
    docs.into_iter()
        .filter(|(_, lvl, _)| can_access(requester, *lvl))
        .collect()
}

/// Todos los niveles conocidos, de menor a mayor privilegio.
pub const ALL_LEVELS: [ClearanceLevel; 6] = [
    ClearanceLevel::Unclassified,
    ClearanceLevel::Internal,
    ClearanceLevel::Restricted,
    ClearanceLevel::Confidential,
    ClearanceLevel::Secret,
    ClearanceLevel::TopSecret,
];

/// Niveles que un solicitante puede leer (incluye el suyo).
pub fn readable_levels(requester: ClearanceLevel) -> Vec<ClearanceLevel> {
    ALL_LEVELS
        .iter()
        .copied()
        .filter(|level| can_access(requester, *level))
        .collect()
}

/// Nivel declarado por una entrada en su metadata.
///
/// Direccionalidad (F2.1): un valor **desconocido restringe** ⇒ `TopSecret`
/// (`parse_required_level`). Un typo en la metadata ("TPOSECRET") no puede
/// degradar material clasificado a público; el fallo siempre cierra.
pub fn level_from_metadata(metadata: &serde_json::Value) -> ClearanceLevel {
    metadata
        .get("clearance")
        .and_then(|v| v.as_str())
        .map(parse_required_level)
        .unwrap_or_else(default_clearance)
}

/// Intersección del filtro `clearances` pedido por el cliente con lo que el
/// solicitante puede leer.
///
/// Sin pedido explícito ⇒ techo del solicitante. Un pedido con niveles por
/// encima del techo se recorta (nunca se eleva el privilegio); un pedido en el
/// que nada es legible ⇒ conjunto vacío (no se devuelve nada).
pub fn intersect_clearance_filter(
    requested: Option<&[ClearanceLevel]>,
    requester: ClearanceLevel,
) -> Vec<ClearanceLevel> {
    let allowed = readable_levels(requester);
    match requested {
        None => allowed,
        Some(levels) => {
            let mut out: Vec<ClearanceLevel> = levels
                .iter()
                .copied()
                .filter(|level| allowed.contains(level))
                .collect();
            out.sort();
            out.dedup();
            out
        }
    }
}

/// Aplica el techo de lectura a un lote de resultados.
///
/// Devuelve `(visibles, ocultos)`. Los `ocultos` solo se cuentan (telemetría):
/// **la búsqueda no revela existencia** de material por encima del techo; la
/// redacción se reserva para la lectura directa por id, donde el id ya actúa
/// como capacidad.
pub fn split_by_clearance<T>(
    requester: ClearanceLevel,
    items: Vec<T>,
    level_of: impl Fn(&T) -> ClearanceLevel,
) -> (Vec<T>, usize) {
    let mut visible = Vec::with_capacity(items.len());
    let mut hidden = 0usize;
    for item in items {
        if can_access(requester, level_of(&item)) {
            visible.push(item);
        } else {
            hidden += 1;
        }
    }
    (visible, hidden)
}

/// Clearance enforcer middleware — wraps read paths.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClearanceEnforcer {
    pub requester_level: ClearanceLevel,
}

impl ClearanceEnforcer {
    pub fn new(requester_level: ClearanceLevel) -> Self {
        Self { requester_level }
    }

    pub fn from_role(role: UserRole) -> Self {
        Self::new(role_clearance(role))
    }

    pub fn can_read(&self, doc_level: ClearanceLevel) -> bool {
        can_access(self.requester_level, doc_level)
    }

    pub fn redact(&self, doc_level: ClearanceLevel, content: &str) -> String {
        redact_if_needed(self.requester_level, doc_level, content)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_write_clearance_respects_ceiling() {
        for ceiling in ALL_LEVELS {
            for effective in ALL_LEVELS {
                assert_eq!(
                    check_write_clearance(effective, ceiling).is_ok(),
                    effective <= ceiling
                );
            }
        }
    }

    #[test]
    fn test_clearance_ordering() {
        assert!(ClearanceLevel::Unclassified < ClearanceLevel::Internal);
        assert!(ClearanceLevel::Internal < ClearanceLevel::Restricted);
        assert!(ClearanceLevel::Restricted < ClearanceLevel::Confidential);
        assert!(ClearanceLevel::Confidential < ClearanceLevel::Secret);
        assert!(ClearanceLevel::Secret < ClearanceLevel::TopSecret);
    }

    // ── F2.2: techo de lectura e intersección de filtros ─────────────────────

    #[test]
    fn test_readable_levels_capped_by_requester() {
        assert_eq!(
            readable_levels(ClearanceLevel::Internal),
            vec![ClearanceLevel::Unclassified, ClearanceLevel::Internal]
        );
        assert_eq!(readable_levels(ClearanceLevel::TopSecret).len(), 6);
        assert_eq!(
            readable_levels(ClearanceLevel::Unclassified),
            vec![ClearanceLevel::Unclassified]
        );
    }

    #[test]
    fn test_intersect_filter_never_elevates() {
        // Operator (Secret) pide Internal + TopSecret: TopSecret se recorta.
        let pedido = vec![ClearanceLevel::Internal, ClearanceLevel::TopSecret];
        assert_eq!(
            intersect_clearance_filter(Some(&pedido), ClearanceLevel::Secret),
            vec![ClearanceLevel::Internal]
        );
        // Sin pedido ⇒ techo del solicitante completo.
        assert_eq!(
            intersect_clearance_filter(None, ClearanceLevel::Confidential).len(),
            4
        );
        // Todo por encima del techo ⇒ vacío, no elevación.
        let solo_alto = vec![ClearanceLevel::TopSecret];
        assert!(intersect_clearance_filter(Some(&solo_alto), ClearanceLevel::Internal).is_empty());
    }

    #[test]
    fn test_level_from_metadata_fail_closed() {
        let typo = serde_json::json!({ "clearance": "tposedcret" });
        assert_eq!(level_from_metadata(&typo), ClearanceLevel::TopSecret);

        let explicito = serde_json::json!({ "clearance": "secret" });
        assert_eq!(level_from_metadata(&explicito), ClearanceLevel::Secret);

        let sin_nivel = serde_json::json!({ "kind": "document" });
        assert_eq!(level_from_metadata(&sin_nivel), default_clearance());

        let no_string = serde_json::json!({ "clearance": 4 });
        assert_eq!(level_from_metadata(&no_string), default_clearance());
    }

    #[test]
    fn test_split_by_clearance_hides_above_ceiling() {
        let docs = vec![
            (
                "publico".to_string(),
                ClearanceLevel::Internal,
                "contenido normal".to_string(),
            ),
            (
                "segmento-10".to_string(),
                ClearanceLevel::Secret,
                "PLAN INTERNO LAB: reparto por segmentos".to_string(),
            ),
        ];
        let (visibles, ocultos) =
            split_by_clearance(ClearanceLevel::Confidential, docs, |(_, lvl, _)| *lvl);
        assert_eq!(visibles.len(), 1);
        assert_eq!(ocultos, 1);
        assert_eq!(visibles[0].0, "publico");

        // Un Admin (TopSecret) sí ve los dos.
        let docs2 = vec![
            ("a".to_string(), ClearanceLevel::Secret, "x".to_string()),
            ("b".to_string(), ClearanceLevel::TopSecret, "y".to_string()),
        ];
        let (v2, h2) = split_by_clearance(ClearanceLevel::TopSecret, docs2, |(_, lvl, _)| *lvl);
        assert_eq!(v2.len(), 2);
        assert_eq!(h2, 0);
    }

    #[test]
    fn test_clearance_from_u8() {
        assert_eq!(ClearanceLevel::from(0), ClearanceLevel::Unclassified);
        assert_eq!(ClearanceLevel::from(1), ClearanceLevel::Internal);
        assert_eq!(ClearanceLevel::from(2), ClearanceLevel::Restricted);
        assert_eq!(ClearanceLevel::from(3), ClearanceLevel::Confidential);
        assert_eq!(ClearanceLevel::from(4), ClearanceLevel::Secret);
        assert_eq!(ClearanceLevel::from(5), ClearanceLevel::TopSecret);
        assert_eq!(ClearanceLevel::from(100), ClearanceLevel::Unclassified); // Fallback
    }

    #[test]
    fn test_clearance_into_u8() {
        assert_eq!(u8::from(ClearanceLevel::Unclassified), 0);
        assert_eq!(u8::from(ClearanceLevel::Internal), 1);
        assert_eq!(u8::from(ClearanceLevel::Restricted), 2);
        assert_eq!(u8::from(ClearanceLevel::Confidential), 3);
        assert_eq!(u8::from(ClearanceLevel::Secret), 4);
        assert_eq!(u8::from(ClearanceLevel::TopSecret), 5);
    }

    #[test]
    fn test_clearance_from_str() {
        assert_eq!(
            ClearanceLevel::from("unclassified"),
            ClearanceLevel::Unclassified
        );
        assert_eq!(ClearanceLevel::from("INTERNAL"), ClearanceLevel::Internal);
        assert_eq!(
            ClearanceLevel::from("Restricted"),
            ClearanceLevel::Restricted
        );
        assert_eq!(
            ClearanceLevel::from("confidential"),
            ClearanceLevel::Confidential
        );
        assert_eq!(ClearanceLevel::from("SECRET"), ClearanceLevel::Secret);
        assert_eq!(ClearanceLevel::from("topsecret"), ClearanceLevel::TopSecret);
        assert_eq!(
            ClearanceLevel::from("TOP_SECRET"),
            ClearanceLevel::TopSecret
        );
        assert_eq!(ClearanceLevel::from("BOGUS"), ClearanceLevel::Unclassified);
        // Fallback
    }

    #[test]
    fn test_can_access_logic() {
        // Equal clearance can access
        assert!(can_access(
            ClearanceLevel::Internal,
            ClearanceLevel::Internal
        ));
        // Higher clearance can access lower clearance
        assert!(can_access(
            ClearanceLevel::TopSecret,
            ClearanceLevel::Secret
        ));
        assert!(can_access(
            ClearanceLevel::Secret,
            ClearanceLevel::Unclassified
        ));
        // Lower clearance CANNOT access higher clearance
        assert!(!can_access(
            ClearanceLevel::Unclassified,
            ClearanceLevel::Internal
        ));
        assert!(!can_access(
            ClearanceLevel::Confidential,
            ClearanceLevel::TopSecret
        ));
    }

    #[test]
    fn test_clearance_serialization() {
        let serialized = serde_json::to_string(&ClearanceLevel::Unclassified).unwrap();
        assert_eq!(serialized, "\"UNCLASSIFIED\"");

        let deserialized: ClearanceLevel = serde_json::from_str("\"UNCLASSIFIED\"").unwrap();
        assert_eq!(deserialized, ClearanceLevel::Unclassified);

        let serialized_ts = serde_json::to_string(&ClearanceLevel::TopSecret).unwrap();
        assert_eq!(serialized_ts, "\"TOPSECRET\"");

        let deserialized_ts: ClearanceLevel = serde_json::from_str("\"TOPSECRET\"").unwrap();
        assert_eq!(deserialized_ts, ClearanceLevel::TopSecret);
    }

    #[test]
    fn test_clearance_role_inheritance_matrix() {
        assert_eq!(role_clearance(UserRole::Admin), ClearanceLevel::TopSecret);
        assert_eq!(role_clearance(UserRole::User), ClearanceLevel::Confidential);
        assert_eq!(role_clearance(UserRole::Readonly), ClearanceLevel::Internal);

        // Admin (TopSecret) can access all levels
        assert!(can_access_clearance(
            UserRole::Admin,
            ClearanceLevel::Unclassified
        ));
        assert!(can_access_clearance(
            UserRole::Admin,
            ClearanceLevel::Internal
        ));
        assert!(can_access_clearance(
            UserRole::Admin,
            ClearanceLevel::Restricted
        ));
        assert!(can_access_clearance(
            UserRole::Admin,
            ClearanceLevel::Confidential
        ));
        assert!(can_access_clearance(
            UserRole::Admin,
            ClearanceLevel::Secret
        ));
        assert!(can_access_clearance(
            UserRole::Admin,
            ClearanceLevel::TopSecret
        ));

        // User (Confidential) can access up to Confidential, cannot access Secret or TopSecret
        assert!(can_access_clearance(
            UserRole::User,
            ClearanceLevel::Unclassified
        ));
        assert!(can_access_clearance(
            UserRole::User,
            ClearanceLevel::Internal
        ));
        assert!(can_access_clearance(
            UserRole::User,
            ClearanceLevel::Restricted
        ));
        assert!(can_access_clearance(
            UserRole::User,
            ClearanceLevel::Confidential
        ));
        assert!(!can_access_clearance(
            UserRole::User,
            ClearanceLevel::Secret
        ));
        assert!(!can_access_clearance(
            UserRole::User,
            ClearanceLevel::TopSecret
        ));

        // Readonly (Internal) can access Unclassified and Internal, cannot access Restricted+
        assert!(can_access_clearance(
            UserRole::Readonly,
            ClearanceLevel::Unclassified
        ));
        assert!(can_access_clearance(
            UserRole::Readonly,
            ClearanceLevel::Internal
        ));
        assert!(!can_access_clearance(
            UserRole::Readonly,
            ClearanceLevel::Restricted
        ));
        assert!(!can_access_clearance(
            UserRole::Readonly,
            ClearanceLevel::Confidential
        ));
        assert!(!can_access_clearance(
            UserRole::Readonly,
            ClearanceLevel::Secret
        ));
        assert!(!can_access_clearance(
            UserRole::Readonly,
            ClearanceLevel::TopSecret
        ));
    }

    #[test]
    fn test_redact_middleware() {
        let enforcer = ClearanceEnforcer::new(ClearanceLevel::Confidential);
        // Can read its own level
        assert_eq!(
            enforcer.redact(ClearanceLevel::Confidential, "secret data"),
            "secret data"
        );
        // Cannot read higher level -> REDACTED
        let redacted = enforcer.redact(ClearanceLevel::TopSecret, "top secret");
        assert!(redacted.contains("REDACTED"));
        assert!(redacted.contains("TOP_SECRET"));
        // standalone helpers
        assert_eq!(
            redact_if_needed(ClearanceLevel::Internal, ClearanceLevel::Unclassified, "ok"),
            "ok"
        );
        assert!(
            redact_if_needed(ClearanceLevel::Unclassified, ClearanceLevel::Secret, "x")
                .contains("REDACTED")
        );
        // filter_by_clearance
        let docs = vec![
            ("a".into(), ClearanceLevel::Unclassified, "a".into()),
            ("b".into(), ClearanceLevel::TopSecret, "b".into()),
            ("c".into(), ClearanceLevel::Confidential, "c".into()),
        ];
        let filtered = filter_by_clearance(ClearanceLevel::Confidential, docs);
        assert_eq!(filtered.len(), 2);
        assert!(filtered.iter().any(|(id, _, _)| id == "a"));
        assert!(filtered.iter().any(|(id, _, _)| id == "c"));
    }

    // ── F2.1: parseo direccional y política por defecto ─────────────────────

    #[test]
    fn requester_parser_never_grants_on_unknown() {
        // Un valor raro NUNCA debe elevar el privilegio del solicitante.
        assert_eq!(
            parse_requester_level("banana"),
            ClearanceLevel::Unclassified
        );
        assert_eq!(parse_requester_level(""), ClearanceLevel::Unclassified);
        assert_eq!(
            parse_requester_level("top_secret"),
            ClearanceLevel::TopSecret
        );
        assert_eq!(
            parse_requester_level(" Confidential "),
            ClearanceLevel::Confidential
        );
    }

    #[test]
    fn required_parser_fails_closed_on_unknown() {
        // Un typo en la política debe restringir, no degradar la protección.
        assert_eq!(parse_required_level("banana"), ClearanceLevel::TopSecret);
        assert_eq!(parse_required_level(""), ClearanceLevel::TopSecret);
        assert_eq!(parse_required_level("internal"), ClearanceLevel::Internal);
    }

    #[test]
    fn default_clearance_is_internal_unless_overridden() {
        if std::env::var(DEFAULT_CLEARANCE_ENV).is_ok() {
            eprintln!("skip: {DEFAULT_CLEARANCE_ENV} activo en este entorno");
            return;
        }
        assert_eq!(default_clearance(), ClearanceLevel::Internal);
    }

    #[test]
    #[serial_test::serial]
    fn resolve_requester_clearance_fails_closed_unless_opt_in() {
        let prev_opt_in = std::env::var_os(MISSING_REQUESTER_USE_DEFAULT_ENV);
        let prev_default = std::env::var_os(DEFAULT_CLEARANCE_ENV);
        std::env::remove_var(MISSING_REQUESTER_USE_DEFAULT_ENV);
        std::env::remove_var(DEFAULT_CLEARANCE_ENV);

        // Explicit requester level is always preserved.
        assert_eq!(
            resolve_requester_clearance(Some(ClearanceLevel::Secret)),
            ClearanceLevel::Secret
        );
        // Missing requester fails closed to Unclassified by default.
        assert_eq!(
            resolve_requester_clearance(None),
            ClearanceLevel::Unclassified
        );

        // Explicit opt-in delegates missing requester to default_clearance() (Internal).
        std::env::set_var(MISSING_REQUESTER_USE_DEFAULT_ENV, "1");
        assert_eq!(resolve_requester_clearance(None), ClearanceLevel::Internal);
        assert_eq!(
            resolve_requester_clearance(Some(ClearanceLevel::Unclassified)),
            ClearanceLevel::Unclassified
        );

        match prev_opt_in {
            Some(v) => std::env::set_var(MISSING_REQUESTER_USE_DEFAULT_ENV, v),
            None => std::env::remove_var(MISSING_REQUESTER_USE_DEFAULT_ENV),
        }
        match prev_default {
            Some(v) => std::env::set_var(DEFAULT_CLEARANCE_ENV, v),
            None => std::env::remove_var(DEFAULT_CLEARANCE_ENV),
        }
    }
}
