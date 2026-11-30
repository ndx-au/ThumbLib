//! Strict allow-listed `--fields` validation and JSON token-saving projection.

use serde_json::{Map, Value};

#[derive(Debug)]
pub struct ProjectionError {
    pub code: &'static str,
    pub message: String,
}

/// Parse a comma-separated `--fields` list and verify every requested field is in `allowed`.
pub fn parse_and_validate_fields(
    raw: Option<&str>,
    allowed: &[&str],
) -> Result<Option<Vec<String>>, ProjectionError> {
    let Some(raw) = raw else {
        return Ok(None);
    };
    let fields: Vec<String> = raw
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .collect();
    if fields.is_empty() {
        return Err(ProjectionError {
            code: "empty_fields",
            message: "--fields cannot be empty".to_owned(),
        });
    }
    for field in &fields {
        if !allowed.iter().any(|ok| ok == field) {
            return Err(ProjectionError {
                code: "unknown_field",
                message: format!(
                    "unknown field {field:?}; allowed fields: {}",
                    allowed.join(", ")
                ),
            });
        }
    }
    Ok(Some(fields))
}

/// Project a serialized `serde_json::Value` (object or array of objects) strictly to `fields`.
pub fn project_value(value: Value, fields: &[String]) -> Value {
    match value {
        Value::Array(items) => Value::Array(
            items
                .into_iter()
                .map(|item| project_object(item, fields))
                .collect(),
        ),
        other => project_object(other, fields),
    }
}

fn project_object(value: Value, fields: &[String]) -> Value {
    let Value::Object(map) = value else {
        return value;
    };
    let mut projected = Map::with_capacity(fields.len());
    for field in fields {
        let resolved = map.get(field).cloned().or_else(|| {
            if field == "path" {
                map.get("primary_path").cloned()
            } else {
                None
            }
        });
        projected.insert(field.clone(), resolved.unwrap_or(Value::Null));
    }
    Value::Object(projected)
}
