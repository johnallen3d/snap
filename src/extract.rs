use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;

use crate::clef::{ClefClient, ClefError, Model, Usage, unwrap_envelope};

fn default_list_items() -> String {
    "text".to_string()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum FieldSpec {
    Text {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        instructions: Option<String>,
    },
    Number {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        instructions: Option<String>,
    },
    List {
        #[serde(default = "default_list_items")]
        items: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        instructions: Option<String>,
    },
}

#[derive(Debug, Serialize)]
struct ClairicRequest {
    model: &'static str,
    state: String,
    fields: BTreeMap<String, FieldSpec>,
}

/// Sanitized extracted field returned to callers.
///
/// Rejected `guess` values are never exposed, and `span`/`spans` are always
/// stripped whenever the extracted value is `null`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ExtractedField {
    #[serde(rename = "type")]
    pub field_type: String,
    pub value: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub p_null: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub span: Option<[usize; 2]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub spans: Option<Vec<Option<[usize; 2]>>>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ExtractResult {
    pub fields: BTreeMap<String, ExtractedField>,
    pub truncated: bool,
    pub usage: Usage,
}

#[derive(Debug, Error)]
pub enum ExtractError {
    #[error("failed to read schema file {path}: {message}")]
    ReadSchema { path: String, message: String },
    #[error("invalid JSON schema: {0}")]
    InvalidSchema(String),
    #[error("{0}")]
    InvalidField(String),
}

#[derive(Debug, Deserialize)]
struct RawClairicAnswer {
    #[serde(rename = "type")]
    field_type: String,
    value: Value,
    #[serde(default)]
    p_null: Option<f64>,
    #[serde(default)]
    span: Option<[usize; 2]>,
    #[serde(default)]
    spans: Option<Vec<Option<[usize; 2]>>>,
}

#[derive(Debug, Deserialize)]
struct RawClairicResult {
    answers: BTreeMap<String, RawClairicAnswer>,
    #[serde(default)]
    truncated: bool,
    #[serde(default)]
    usage: Usage,
}

/// Parse a CLI `--field` flag of the form `NAME[:text|number|list][=INSTRUCTIONS]`.
pub fn parse_field_flag(raw: &str) -> Result<(String, FieldSpec), ExtractError> {
    let (lhs, instructions) = if let Some((left, right)) = raw.split_once('=') {
        (left.trim(), Some(right.trim().to_string()))
    } else {
        (raw.trim(), None)
    };

    let (name, spec) = if let Some((name_raw, type_raw)) = lhs.split_once(':') {
        let name = name_raw.trim();
        let kind = type_raw.trim().to_ascii_lowercase();
        let spec = match kind.as_str() {
            "text" => FieldSpec::Text { instructions },
            "number" => FieldSpec::Number { instructions },
            "list" => FieldSpec::List {
                items: default_list_items(),
                instructions,
            },
            _ => {
                return Err(ExtractError::InvalidField(format!(
                    "unsupported field type '{kind}' for '{name}' (expected: text, number, list)"
                )));
            }
        };
        (name, spec)
    } else {
        (lhs, FieldSpec::Text { instructions })
    };

    if name.is_empty() {
        return Err(ExtractError::InvalidField(
            "field name cannot be empty".to_string(),
        ));
    }

    Ok((name.to_string(), spec))
}

/// Parse a JSON field map (`{ "name": { "type": "text" | "number" | "list", ... } }`).
pub fn parse_schema_json(raw: &str) -> Result<BTreeMap<String, FieldSpec>, ExtractError> {
    serde_json::from_str(raw).map_err(|err| ExtractError::InvalidSchema(err.to_string()))
}

/// Load field specs from an optional JSON schema file and CLI `--field` flags.
pub fn load_fields(
    schema_path: Option<&Path>,
    field_flags: &[String],
) -> Result<BTreeMap<String, FieldSpec>, ExtractError> {
    let mut fields = if let Some(path) = schema_path {
        let raw = fs::read_to_string(path).map_err(|err| ExtractError::ReadSchema {
            path: path.display().to_string(),
            message: err.to_string(),
        })?;
        parse_schema_json(&raw)?
    } else {
        BTreeMap::new()
    };

    for flag in field_flags {
        let (name, spec) = parse_field_flag(flag)?;
        fields.insert(name, spec);
    }

    if fields.is_empty() {
        return Err(ExtractError::InvalidField(
            "snap extract requires at least one --field or --schema".to_string(),
        ));
    }

    Ok(fields)
}

/// Run structured extraction against `@cf/cloudflare/clairic` using an existing Workers AI client.
pub fn extract(
    client: &ClefClient,
    state: String,
    fields: BTreeMap<String, FieldSpec>,
) -> Result<(ExtractResult, f64), ClefError> {
    let request = ClairicRequest {
        model: Model::Clairic.slug(),
        state,
        fields,
    };
    let (payload, latency_ms) = client.post_json(Model::Clairic, &request)?;
    let parsed = parse_clairic_response(payload)?;
    Ok((parsed, latency_ms))
}

pub fn parse_clairic_response(payload: Value) -> Result<ExtractResult, ClefError> {
    let inner = unwrap_envelope(payload)?;
    let raw: RawClairicResult =
        serde_json::from_value(inner).map_err(|err| ClefError::Schema(err.to_string()))?;

    let fields = raw
        .answers
        .into_iter()
        .map(|(name, ans)| {
            // Never leak rejected guess spans when the extracted value is null.
            let is_null = ans.value.is_null();
            let span = (!is_null).then_some(ans.span).flatten();
            let spans = (!is_null).then_some(ans.spans).flatten();
            (
                name,
                ExtractedField {
                    field_type: ans.field_type,
                    value: ans.value,
                    p_null: ans.p_null,
                    span,
                    spans,
                },
            )
        })
        .collect();

    Ok(ExtractResult {
        fields,
        truncated: raw.truncated,
        usage: raw.usage,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_cli_field_flags() {
        assert_eq!(
            parse_field_flag("vendor").expect("default text"),
            ("vendor".to_string(), FieldSpec::Text { instructions: None })
        );
        assert_eq!(
            parse_field_flag("total:number=Amount due").expect("number"),
            (
                "total".to_string(),
                FieldSpec::Number {
                    instructions: Some("Amount due".to_string()),
                }
            )
        );
        assert_eq!(
            parse_field_flag("contacts:list").expect("list"),
            (
                "contacts".to_string(),
                FieldSpec::List {
                    items: "text".to_string(),
                    instructions: None,
                }
            )
        );
        assert!(parse_field_flag("").is_err());
        assert!(parse_field_flag("foo:boolean").is_err());
    }

    #[test]
    fn parses_json_schema() {
        let raw = r#"{
            "invoice_number": { "type": "text" },
            "total": { "type": "number", "instructions": "Amount due" },
            "contacts": { "type": "list" }
        }"#;
        let parsed = parse_schema_json(raw).expect("valid schema");
        assert_eq!(parsed.len(), 3);
        assert_eq!(
            parsed["contacts"],
            FieldSpec::List {
                items: "text".to_string(),
                instructions: None,
            }
        );
    }

    #[test]
    fn parses_clairic_response_and_drops_rejected_guess_spans_on_null() {
        let payload = json!({
            "success": true,
            "errors": [],
            "messages": [],
            "result": {
                "model": "clairic-27b",
                "answers": {
                    "invoice_number": {
                        "type": "text",
                        "p_null": 3.8e-10,
                        "span": [8, 16],
                        "guess": "INV-2291",
                        "confidence": 1.0,
                        "value": "INV-2291"
                    },
                    "total": {
                        "type": "number",
                        "p_null": 2.3e-08,
                        "guess": 1080,
                        "confidence": 0.9999,
                        "value": 1080
                    },
                    "contacts": {
                        "type": "list",
                        "value": ["Dana Ruiz", "Priya Shah"],
                        "spans": [[120, 129], [131, 141]],
                        "confidence": 0.9999
                    },
                    "po_number": {
                        "type": "text",
                        "p_null": 1.0,
                        "span": [8, 16],
                        "guess": "INV-2291",
                        "confidence": 0.9995,
                        "value": null
                    }
                },
                "truncated": false,
                "usage": { "input_tokens": 655, "output_tokens": 0 }
            }
        });

        let parsed = parse_clairic_response(payload).expect("valid clairic response");
        assert!(!parsed.truncated);
        assert_eq!(parsed.usage.input_tokens, 655);

        let inv = &parsed.fields["invoice_number"];
        assert_eq!(inv.value, json!("INV-2291"));
        assert_eq!(inv.span, Some([8, 16]));
        assert!((inv.p_null.unwrap() - 3.8e-10).abs() < 1e-12);

        let po = &parsed.fields["po_number"];
        assert!(po.value.is_null());
        assert_eq!(po.span, None, "must never leak rejected guess span on null");
        assert!((po.p_null.unwrap() - 1.0).abs() < 1e-12);

        let po_json = serde_json::to_value(po).expect("serialize");
        assert!(po_json.get("guess").is_none());
        assert!(po_json.get("span").is_none());

        let contacts = &parsed.fields["contacts"];
        assert_eq!(contacts.value, json!(["Dana Ruiz", "Priya Shah"]));
        assert_eq!(
            contacts.spans,
            Some(vec![Some([120, 129]), Some([131, 141])])
        );
    }
}
