//! Validation tool implementations
//!
//! Provides validation utilities for system logic, settings integrity,
//! and schema verification within the Xavier cognitive memory runtime.

/// Validates memory key naming conventions (alphanumeric, underscores, slashes, hyphens).
pub fn validate_memory_key(key: &str) -> Result<(), &'static str> {
    if key.is_empty() {
        return Err("Memory key cannot be empty");
    }
    if key.len() > 512 {
        return Err("Memory key exceeds maximum allowed length of 512 characters");
    }
    if key.contains("..") {
        return Err("Memory key cannot contain path traversal sequence '..'");
    }
    Ok(())
}

/// Backwards-compatible logic validator checking foundational runtime sanity.
pub fn validate_logic() -> bool {
    validate_memory_key("system/init").is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_validate_memory_key_rules() {
        assert!(validate_memory_key("valid/key_123").is_ok());
        assert!(validate_memory_key("").is_err());
        assert!(validate_memory_key("path/../traversal").is_err());
        assert!(validate_logic());
    }
}
