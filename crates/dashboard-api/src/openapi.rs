//! OpenAPI 3.1 document describing the Phase 1 HTTP API.

use serde_json::Value;

const OPENAPI_JSON: &str = include_str!("openapi.json");

/// Returns the OpenAPI 3.1 JSON specification for all Phase 1 endpoints.
#[must_use]
pub fn openapi_document() -> Value {
    serde_json::from_str(OPENAPI_JSON).unwrap_or(Value::Null)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_openapi_spec_is_valid_json() {
        let doc = openapi_document();
        assert_eq!(doc["openapi"], "3.1.0");
        assert!(doc["paths"]["/api/v1/auth/login"]["post"].is_object());
        assert!(doc["paths"]["/api/v1/secrets/{name}/reveal"]["get"].is_object());
    }
}
