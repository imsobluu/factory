use crate::Provider;
use axum::http::HeaderMap;
use chrono::{DateTime, Utc};
use factory_core::{RateLimit, RateLimitSnapshot};

pub(crate) fn snapshot(provider: Provider, headers: &HeaderMap) -> Option<RateLimitSnapshot> {
    let observed_at = Utc::now().timestamp();
    let read = |dimension| {
        let header = |name| headers.get(name).and_then(|v| v.to_str().ok());
        let (remaining, limit, reset) = match provider {
            Provider::OpenAi => (
                format!("x-ratelimit-remaining-{dimension}"),
                format!("x-ratelimit-limit-{dimension}"),
                format!("x-ratelimit-reset-{dimension}"),
            ),
            Provider::Anthropic => (
                format!("anthropic-ratelimit-{dimension}-remaining"),
                format!("anthropic-ratelimit-{dimension}-limit"),
                format!("anthropic-ratelimit-{dimension}-reset"),
            ),
        };
        let remaining = header(remaining)?.parse().ok()?;
        let limit = header(limit)
            .and_then(|v| v.parse().ok())
            .filter(|&n| n >= remaining);
        let reset_at = header(reset).and_then(|v| match provider {
            Provider::OpenAi => observed_at.checked_add(duration_seconds(v)?),
            Provider::Anthropic => Some(DateTime::parse_from_rfc3339(v).ok()?.timestamp()),
        });
        Some(RateLimit {
            remaining,
            limit,
            reset_at,
        })
    };
    let (requests, tokens) = (read("requests"), read("tokens"));
    (requests.is_some() || tokens.is_some()).then_some(RateLimitSnapshot {
        observed_at,
        requests,
        tokens,
    })
}

fn duration_seconds(mut text: &str) -> Option<i64> {
    if text.is_empty() || text.len() > 40 {
        return None;
    }
    let mut millis = 0.0;
    while !text.is_empty() {
        let end = text.find(|c: char| !c.is_ascii_digit() && c != '.')?;
        let (number, unit) = text.split_at(end);
        let (length, factor) = match unit.as_bytes() {
            [b'm', b's', ..] => (2, 1.0),
            [b's', ..] => (1, 1_000.0),
            [b'm', ..] => (1, 60_000.0),
            [b'h', ..] => (1, 3_600_000.0),
            [b'd', ..] => (1, 86_400_000.0),
            _ => return None,
        };
        millis += number.parse::<f64>().ok()? * factor;
        text = &unit[length..];
    }
    // Keep reset times representable as dates in clients.
    (millis <= 365.0 * 86_400_000.0).then_some((millis / 1000.0).ceil() as i64)
}

#[test]
fn rate_limits_only_read_known_numeric_headers() {
    let mut headers = HeaderMap::new();
    headers.insert("x-ratelimit-remaining-requests", "6".parse().unwrap());
    headers.insert("x-ratelimit-limit-requests", "10".parse().unwrap());
    headers.insert("x-ratelimit-reset-requests", "1m2.5s".parse().unwrap());
    headers.insert("x-ratelimit-remaining-tokens", "invalid".parse().unwrap());
    headers.insert(
        "anthropic-ratelimit-tokens-remaining",
        "20".parse().unwrap(),
    );
    headers.insert(
        "anthropic-ratelimit-tokens-reset",
        "2030-01-01T00:00:00Z".parse().unwrap(),
    );
    let openai = snapshot(Provider::OpenAi, &headers).unwrap();
    assert_eq!(
        openai.requests.unwrap(),
        RateLimit {
            remaining: 6,
            limit: Some(10),
            reset_at: Some(openai.observed_at + 63)
        }
    );
    assert!(openai.tokens.is_none());
    let anthropic = snapshot(Provider::Anthropic, &headers).unwrap();
    assert_eq!(anthropic.tokens.unwrap().reset_at, Some(1_893_456_000));
    assert!(anthropic.requests.is_none());
}
