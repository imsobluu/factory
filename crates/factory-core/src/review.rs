use crate::{FindingSeverity, ReviewVerdict};
use serde::{Deserialize, Serialize};

pub const REVIEW_OUTPUT_SCHEMA_JSON: &str = include_str!("review.schema.json");

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StructuredReview {
    pub verdict: ReviewVerdict,
    pub summary: String,
    pub findings: Vec<StructuredFinding>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StructuredFinding {
    pub severity: FindingSeverity,
    pub file: String,
    pub line: u64,
    pub title: String,
    pub detail: String,
}

#[derive(Debug, thiserror::Error)]
pub enum ReviewError {
    #[error("invalid structured review: {0}")]
    Json(#[from] serde_json::Error),
    #[error("review CLI reported an error")]
    CliError,
    #[error("review CLI did not return structured_output")]
    MissingOutput,
    #[error("ambiguous mixture of CLI envelope and review fields")]
    MixedEnvelope,
}

pub fn parse_structured_review(raw: &str) -> Result<StructuredReview, ReviewError> {
    #[derive(Deserialize)]
    struct Envelope<'a> {
        is_error: Option<bool>,
        verdict: Option<serde::de::IgnoredAny>,
        summary: Option<serde::de::IgnoredAny>,
        findings: Option<serde::de::IgnoredAny>,
        #[serde(borrow)]
        structured_output: Option<&'a serde_json::value::RawValue>,
        result: Option<String>,
    }
    let envelope: Envelope = serde_json::from_str(raw)?;
    if envelope.is_error == Some(true) {
        return Err(ReviewError::CliError);
    }
    if (envelope.structured_output.is_some() || envelope.result.is_some())
        && (envelope.verdict.is_some() || envelope.summary.is_some() || envelope.findings.is_some())
    {
        return Err(ReviewError::MixedEnvelope);
    }
    let payload = envelope
        .structured_output
        .map(|v| v.get())
        .or(envelope.result.as_deref())
        .unwrap_or(raw);
    parse_review_payload(payload)
}

impl crate::AntigravityEnvelope {
    pub fn review(&self) -> Result<StructuredReview, ReviewError> {
        if !self.is_success() || !self.has_valid_usage() {
            return Err(ReviewError::CliError);
        }
        let payload = self
            .structured_output
            .as_ref()
            .ok_or(ReviewError::MissingOutput)?;
        parse_review_payload(payload.get())
    }
}

fn parse_review_payload(payload: &str) -> Result<StructuredReview, ReviewError> {
    let mut review: StructuredReview = serde_json::from_str(payload)?;
    if review
        .findings
        .iter()
        .any(|f| f.severity == FindingSeverity::Block)
    {
        review.verdict = ReviewVerdict::Block;
    }
    Ok(review)
}

#[test]
fn antigravity_review_requires_a_successful_envelope_and_schema_object() {
    use crate::AntigravityEnvelope;
    let pass = r#"{"verdict":"PASS","summary":"ok","findings":[]}"#;
    let parse = |raw: &str| {
        serde_json::from_str::<AntigravityEnvelope>(raw)
            .unwrap()
            .review()
    };
    let raw = format!(r#"{{"status":"SUCCESS","response":"ignored","structured_output":{pass}}}"#);
    assert_eq!(parse(&raw).unwrap().verdict, ReviewVerdict::Pass);
    assert!(parse(&raw.replace("SUCCESS", "ERROR")).is_err());
    assert!(parse(&raw.replace("\"ok\"", "7")).is_err());
    assert!(parse(&raw.replace("\"summary\"", "\"extra\"")).is_err());
    assert!(parse(&raw.replace(pass, &serde_json::to_string(pass).unwrap())).is_err());
    let response = serde_json::to_string(pass).unwrap();
    assert!(parse(&format!(r#"{{"status":"SUCCESS","response":{response}}}"#)).is_err());
}
