use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use clap::ValueEnum;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;

pub const DEFAULT_API_BASE: &str = "https://api.cloudflare.com/client/v4";

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum Model {
    #[value(name = "clef-flash")]
    ClefFlash,
    #[value(name = "clef")]
    Clef,
    #[value(skip)]
    Clairic,
}

impl Model {
    #[must_use]
    pub const fn slug(self) -> &'static str {
        match self {
            Self::ClefFlash => "clef-flash",
            Self::Clef => "clef",
            Self::Clairic => "clairic",
        }
    }

    #[must_use]
    pub const fn model_id(self) -> &'static str {
        match self {
            Self::ClefFlash => "@cf/cloudflare/clef-flash",
            Self::Clef => "@cf/cloudflare/clef",
            Self::Clairic => "@cf/cloudflare/clairic",
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum Question {
    Noul {
        instructions: String,
    },
    Choice {
        instructions: String,
        criteria: BTreeMap<String, String>,
    },
    Score {
        instructions: String,
        criteria: Vec<String>,
    },
}

#[derive(Debug, Serialize)]
pub struct ClefRequest {
    pub model: &'static str,
    pub state: String,
    pub questions: BTreeMap<String, Question>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct Usage {
    #[serde(default)]
    pub input_tokens: u64,
    #[serde(default)]
    pub output_tokens: u64,
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum Answer {
    Noul {
        noul: f64,
    },
    Choice {
        choice: String,
        probabilities: BTreeMap<String, f64>,
        confidence: f64,
    },
    Score {
        score: f64,
        legend: BTreeMap<String, String>,
        probabilities: BTreeMap<String, f64>,
        confidence: f64,
    },
}

#[derive(Debug, Clone, Deserialize)]
pub struct ClefResult {
    pub answers: BTreeMap<String, Answer>,
    #[serde(default)]
    pub usage: Usage,
}

#[derive(Debug, Error)]
pub enum ClefError {
    #[error("network error calling Workers AI ({url}): {message}")]
    Network { url: String, message: String },
    #[error("HTTP {status} from Workers AI ({url}): {body}")]
    Http {
        url: String,
        status: u16,
        body: String,
    },
    #[error("invalid JSON from Workers AI: {0}")]
    Json(String),
    #[error("Workers AI returned success=false: {0}")]
    ApiFailure(String),
    #[error("invalid Clef response: {0}")]
    Schema(String),
}

pub struct ClefClient {
    agent: ureq::Agent,
    account_id: String,
    api_token: String,
    api_base: String,
}

impl ClefClient {
    #[must_use]
    pub fn new(account_id: String, api_token: String, api_base: String, timeout: Duration) -> Self {
        #[allow(deprecated)]
        let _ = rustls::crypto::ring::default_provider().install_default();
        let config = ureq::Agent::config_builder()
            .timeout_global(Some(timeout))
            .http_status_as_error(false)
            .build();
        Self {
            agent: config.into(),
            account_id,
            api_token,
            api_base,
        }
    }

    #[must_use]
    pub fn endpoint_url(&self, model: Model) -> String {
        format!(
            "{}/accounts/{}/ai/run/{}",
            self.api_base.trim_end_matches('/'),
            self.account_id,
            model.model_id()
        )
    }

    pub(crate) fn post_json<T: Serialize>(
        &self,
        model: Model,
        request: &T,
    ) -> Result<(Value, f64), ClefError> {
        let url = self.endpoint_url(model);
        let started = Instant::now();
        let mut response = self
            .agent
            .post(&url)
            .header("Authorization", &format!("Bearer {}", self.api_token))
            .header("Accept", "application/json")
            .send_json(request)
            .map_err(|err| ClefError::Network {
                url: url.clone(),
                message: err.to_string(),
            })?;
        let status = response.status().as_u16();
        let body = response
            .body_mut()
            .read_to_string()
            .map_err(|err| ClefError::Network {
                url: url.clone(),
                message: err.to_string(),
            })?;
        let latency_ms = started.elapsed().as_secs_f64() * 1000.0;

        if status >= 400 {
            let snippet: String = body.chars().take(500).collect();
            return Err(ClefError::Http {
                url,
                status,
                body: snippet,
            });
        }

        let payload: Value =
            serde_json::from_str(&body).map_err(|err| ClefError::Json(err.to_string()))?;
        Ok((payload, latency_ms))
    }

    pub fn run(&self, model: Model, request: &ClefRequest) -> Result<(ClefResult, f64), ClefError> {
        let (payload, latency_ms) = self.post_json(model, request)?;
        let parsed = parse_clef_response(payload)?;
        Ok((parsed, latency_ms))
    }
}

pub(crate) fn unwrap_envelope(payload: Value) -> Result<Value, ClefError> {
    if let Some(success) = payload.get("success") {
        if success.as_bool() != Some(true) {
            let errors = payload
                .get("errors")
                .map_or_else(|| "unknown error".to_string(), Value::to_string);
            return Err(ClefError::ApiFailure(errors));
        }
        payload
            .get("result")
            .cloned()
            .ok_or_else(|| ClefError::Schema("envelope missing 'result' object".to_string()))
    } else {
        Ok(payload)
    }
}

pub fn parse_clef_response(payload: Value) -> Result<ClefResult, ClefError> {
    let inner = unwrap_envelope(payload)?;

    let result: ClefResult =
        serde_json::from_value(inner).map_err(|err| ClefError::Schema(err.to_string()))?;

    for (name, answer) in &result.answers {
        validate_answer(name, answer)?;
    }

    Ok(result)
}

fn validate_answer(name: &str, answer: &Answer) -> Result<(), ClefError> {
    match answer {
        Answer::Noul { noul } => {
            if !noul.is_finite() || !(0.0..=1.0).contains(noul) {
                return Err(ClefError::Schema(format!(
                    "answer '{name}' has out-of-range noul probability: {noul}"
                )));
            }
        }
        Answer::Choice {
            choice,
            probabilities,
            confidence,
        } => {
            if !confidence.is_finite() {
                return Err(ClefError::Schema(format!(
                    "answer '{name}' has non-finite confidence"
                )));
            }
            if !probabilities.contains_key(choice) {
                return Err(ClefError::Schema(format!(
                    "answer '{name}' choice '{choice}' missing from probabilities"
                )));
            }
            for (k, v) in probabilities {
                if !v.is_finite() || !(0.0..=1.0).contains(v) {
                    return Err(ClefError::Schema(format!(
                        "answer '{name}' has invalid probability for '{k}': {v}"
                    )));
                }
            }
        }
        Answer::Score {
            score,
            probabilities,
            confidence,
            ..
        } => {
            if !score.is_finite() || !confidence.is_finite() {
                return Err(ClefError::Schema(format!(
                    "answer '{name}' has non-finite score or confidence"
                )));
            }
            for (k, v) in probabilities {
                if !v.is_finite() || !(0.0..=1.0).contains(v) {
                    return Err(ClefError::Schema(format!(
                        "answer '{name}' has invalid level probability for '{k}': {v}"
                    )));
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_wrapped_noul_choice_and_score_answers() {
        let payload = json!({
            "success": true,
            "errors": [],
            "messages": [],
            "result": {
                "model": "clef-flash",
                "answers": {
                    "is_injection": { "type": "noul", "noul": 0.9222 },
                    "category": {
                        "type": "choice",
                        "choice": "injection",
                        "probabilities": { "benign": 0.0111, "injection": 0.9889 },
                        "confidence": 0.9562
                    },
                    "severity": {
                        "type": "score",
                        "score": 1.6145,
                        "legend": { "0": "benign", "1": "suspicious", "2": "malicious" },
                        "probabilities": { "0": 0.0888, "1": 0.2078, "2": 0.7034 },
                        "confidence": 0.3187
                    }
                },
                "usage": { "input_tokens": 309, "output_tokens": 0 }
            }
        });

        let parsed = parse_clef_response(payload).expect("valid Clef envelope");
        assert_eq!(parsed.usage.input_tokens, 309);
        assert!(matches!(
            parsed.answers.get("is_injection"),
            Some(Answer::Noul { noul }) if (*noul - 0.9222).abs() < 1e-9
        ));
        assert!(matches!(
            parsed.answers.get("category"),
            Some(Answer::Choice { choice, .. }) if choice == "injection"
        ));
        assert!(matches!(
            parsed.answers.get("severity"),
            Some(Answer::Score { score, .. }) if (*score - 1.6145).abs() < 1e-9
        ));
    }

    #[test]
    fn rejects_failed_envelope() {
        let payload = json!({
            "success": false,
            "errors": [{"code": 7000, "message": "bad token"}]
        });
        let err = parse_clef_response(payload).expect_err("should fail");
        assert!(matches!(err, ClefError::ApiFailure(_)));
    }
}
