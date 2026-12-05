use std::collections::BTreeMap;

use serde::Serialize;
use thiserror::Error;

pub const EXIT_OK: i32 = 0;
pub const EXIT_NEGATIVE: i32 = 1;
pub const EXIT_ERROR: i32 = 2;
pub const EXIT_ESCALATE: i32 = 3;

#[derive(Debug, Error)]
pub enum DecisionError {
    #[error("{name} must be a finite number between 0.0 and 1.0, got {value}")]
    OutOfUnitRange { name: &'static str, value: f64 },
    #[error("--low ({low}) must be <= --high ({high})")]
    InvertedBand { low: f64, high: f64 },
    #[error("--min-score ({value}) must be between 0.0 and {max_score}")]
    InvalidMinScore { value: f64, max_score: f64 },
    #[error("{0}")]
    InvalidOptions(String),
}

pub fn validate_unit(name: &'static str, value: f64) -> Result<(), DecisionError> {
    if !value.is_finite() || !(0.0..=1.0).contains(&value) {
        return Err(DecisionError::OutOfUnitRange { name, value });
    }
    Ok(())
}

pub fn validate_band(low: f64, high: f64) -> Result<(), DecisionError> {
    validate_unit("--low", low)?;
    validate_unit("--high", high)?;
    if low > high {
        return Err(DecisionError::InvertedBand { low, high });
    }
    Ok(())
}

pub fn parse_options(raw: &[String]) -> Result<BTreeMap<String, String>, DecisionError> {
    if raw.len() < 2 {
        return Err(DecisionError::InvalidOptions(
            "snap switch requires at least 2 --option entries".to_string(),
        ));
    }

    let mut map = BTreeMap::new();
    for item in raw {
        let (key, desc) = if let Some((k, v)) = item.split_once('=') {
            (k.trim(), v.trim())
        } else {
            let k = item.trim();
            (k, k)
        };
        if key.is_empty() {
            return Err(DecisionError::InvalidOptions(format!(
                "option key cannot be empty in '{item}'"
            )));
        }
        if desc.is_empty() {
            return Err(DecisionError::InvalidOptions(format!(
                "option description cannot be empty for '{key}'"
            )));
        }
        if map.insert(key.to_string(), desc.to_string()).is_some() {
            return Err(DecisionError::InvalidOptions(format!(
                "duplicate option key '{key}'"
            )));
        }
    }
    Ok(map)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum IfDecision {
    Yes,
    No,
    Escalate,
}

impl IfDecision {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Yes => "yes",
            Self::No => "no",
            Self::Escalate => "escalate",
        }
    }

    #[must_use]
    pub const fn exit_code(self) -> i32 {
        match self {
            Self::Yes => EXIT_OK,
            Self::No => EXIT_NEGATIVE,
            Self::Escalate => EXIT_ESCALATE,
        }
    }
}

#[must_use]
pub fn decide_if(prob: f64, low: f64, high: f64) -> IfDecision {
    if prob >= high {
        IfDecision::Yes
    } else if prob <= low {
        IfDecision::No
    } else {
        IfDecision::Escalate
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum GuardDecision {
    Allow,
    Block,
    Escalate,
}

impl GuardDecision {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Allow => "allow",
            Self::Block => "block",
            Self::Escalate => "escalate",
        }
    }

    #[must_use]
    pub const fn exit_code(self) -> i32 {
        match self {
            Self::Allow => EXIT_OK,
            Self::Block => EXIT_NEGATIVE,
            Self::Escalate => EXIT_ESCALATE,
        }
    }
}

#[must_use]
pub fn decide_guard(prob: f64, low: f64, high: f64) -> GuardDecision {
    if prob >= high {
        GuardDecision::Block
    } else if prob <= low {
        GuardDecision::Allow
    } else {
        GuardDecision::Escalate
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum SwitchDecision {
    Match,
    Escalate,
}

impl SwitchDecision {
    #[must_use]
    pub const fn exit_code(self) -> i32 {
        match self {
            Self::Match => EXIT_OK,
            Self::Escalate => EXIT_ESCALATE,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct SwitchVerdict {
    pub decision: SwitchDecision,
    pub top_prob: f64,
    pub margin: f64,
}

pub fn decide_switch(
    choice: &str,
    probabilities: &BTreeMap<String, f64>,
    threshold: f64,
) -> Result<SwitchVerdict, DecisionError> {
    validate_unit("--threshold", threshold)?;
    let top_prob = *probabilities.get(choice).ok_or_else(|| {
        DecisionError::InvalidOptions(format!("choice '{choice}' missing from probabilities"))
    })?;
    let mut vals: Vec<f64> = probabilities.values().copied().collect();
    vals.sort_by(|a, b| b.total_cmp(a));
    let margin = match vals.as_slice() {
        [] => 0.0,
        [only] => *only,
        [first, second, ..] => first - second,
    };
    let decision = if top_prob >= threshold {
        SwitchDecision::Match
    } else {
        SwitchDecision::Escalate
    };
    Ok(SwitchVerdict {
        decision,
        top_prob,
        margin,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum EvalDecision {
    Pass,
    Fail,
    Escalate,
}

impl EvalDecision {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pass => "pass",
            Self::Fail => "fail",
            Self::Escalate => "escalate",
        }
    }

    #[must_use]
    pub const fn exit_code(self) -> i32 {
        match self {
            Self::Pass => EXIT_OK,
            Self::Fail => EXIT_NEGATIVE,
            Self::Escalate => EXIT_ESCALATE,
        }
    }
}

#[must_use]
pub fn decide_eval_noul(prob: f64, low: f64, high: f64) -> EvalDecision {
    if prob >= high {
        EvalDecision::Pass
    } else if prob <= low {
        EvalDecision::Fail
    } else {
        EvalDecision::Escalate
    }
}

pub fn decide_eval_score(
    score: f64,
    level_count: usize,
    min_score: Option<f64>,
    low: f64,
    high: f64,
) -> Result<(EvalDecision, f64, f64), DecisionError> {
    if level_count < 2 {
        return Err(DecisionError::InvalidOptions(
            "score evaluation requires at least 2 --level labels".to_string(),
        ));
    }
    #[allow(clippy::cast_precision_loss)]
    let max_score = (level_count - 1) as f64;
    let normalized = (score / max_score).clamp(0.0, 1.0);

    if let Some(min) = min_score {
        if !min.is_finite() || min < 0.0 || min > max_score {
            return Err(DecisionError::InvalidMinScore {
                value: min,
                max_score,
            });
        }
        let decision = if score >= min {
            EvalDecision::Pass
        } else {
            EvalDecision::Fail
        };
        Ok((decision, max_score, normalized))
    } else {
        validate_band(low, high)?;
        let decision = decide_eval_noul(normalized, low, high);
        Ok((decision, max_score, normalized))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn if_thresholds_route_yes_no_escalate() {
        assert_eq!(decide_if(0.95, 0.10, 0.90), IfDecision::Yes);
        assert_eq!(decide_if(0.90, 0.10, 0.90), IfDecision::Yes);
        assert_eq!(decide_if(0.10, 0.10, 0.90), IfDecision::No);
        assert_eq!(decide_if(0.02, 0.10, 0.90), IfDecision::No);
        assert_eq!(decide_if(0.50, 0.10, 0.90), IfDecision::Escalate);
        // Collapsed band (low == high): boundary resolves to Yes, no middle.
        assert_eq!(decide_if(0.50, 0.50, 0.50), IfDecision::Yes);
        assert_eq!(decide_if(0.49, 0.50, 0.50), IfDecision::No);
    }

    #[test]
    fn guard_thresholds_fail_safe_on_boundary() {
        assert_eq!(decide_guard(0.02, 0.15, 0.75), GuardDecision::Allow);
        assert_eq!(decide_guard(0.15, 0.15, 0.75), GuardDecision::Allow);
        assert_eq!(decide_guard(0.45, 0.15, 0.75), GuardDecision::Escalate);
        assert_eq!(decide_guard(0.75, 0.15, 0.75), GuardDecision::Block);
        assert_eq!(decide_guard(0.92, 0.15, 0.75), GuardDecision::Block);
        assert_eq!(decide_guard(0.50, 0.50, 0.50), GuardDecision::Block);
    }

    #[test]
    fn switch_option_parsing_and_gating() {
        let raw = vec![
            "groceries=Food and condiments".to_string(),
            "shopping".to_string(),
        ];
        let opts = parse_options(&raw).expect("valid options");
        assert_eq!(opts["groceries"], "Food and condiments");
        assert_eq!(opts["shopping"], "shopping");

        assert!(parse_options(&["only_one".to_string()]).is_err());
        assert!(parse_options(&["a=1".to_string(), "a=2".to_string()]).is_err());
        assert!(parse_options(&["a=".to_string(), "b=ok".to_string()]).is_err());

        let probs = BTreeMap::from([
            ("groceries".to_string(), 0.88),
            ("shopping".to_string(), 0.12),
        ]);
        let matched = decide_switch("groceries", &probs, 0.85).expect("matched");
        assert_eq!(matched.decision, SwitchDecision::Match);
        assert!((matched.margin - 0.76).abs() < 1e-9);

        let escalated = decide_switch("groceries", &probs, 0.90).expect("escalated");
        assert_eq!(escalated.decision, SwitchDecision::Escalate);
    }

    #[test]
    fn eval_score_supports_normalized_band_and_min_score() {
        let (dec, max, norm) = decide_eval_score(2.7, 4, None, 0.20, 0.80).expect("ok");
        assert_eq!(dec, EvalDecision::Pass);
        assert!((max - 3.0).abs() < 1e-9);
        assert!((norm - 0.9).abs() < 1e-9);

        let (escalated, _, _) = decide_eval_score(1.5, 4, None, 0.20, 0.80).expect("ok");
        assert_eq!(escalated, EvalDecision::Escalate);

        let (below_min, _, _) = decide_eval_score(1.8, 4, Some(2.0), 0.20, 0.80).expect("ok");
        assert_eq!(below_min, EvalDecision::Fail);

        assert!(decide_eval_score(1.0, 4, Some(4.0), 0.20, 0.80).is_err());
    }
}
