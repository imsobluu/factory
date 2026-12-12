//! Read banked resets with the same managed OAuth credentials as the quota windows.
use super::{
    AgentCli, AppState, CLAUDE_CREDITS, CODEX_CREDITS, ProviderResetCredits, UNAVAILABLE,
    UsageResult, now_epoch, request,
};
use factory_core::ProviderResetCreditOption;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

/// Redemption also checks this live balance. The displayed cache is never authorization.
pub(crate) async fn read_reset_credits(
    s: &AppState,
    provider: AgentCli,
    token: &str,
    account: Option<&str>,
) -> UsageResult<Option<ProviderResetCredits>> {
    match provider {
        AgentCli::Codex => {
            let data = request(s, CODEX_CREDITS, token, account).await?;
            codex(&data, now_epoch(), token).map(Some)
        }
        AgentCli::Claude => {
            let data = request(s, CLAUDE_CREDITS, token, None).await?;
            claude(&data, now_epoch(), token)
        }
        AgentCli::Antigravity => Ok(None),
    }
}

fn future(value: &Value, now: i64) -> Option<i64> {
    let at = chrono::DateTime::parse_from_rfc3339(value.as_str()?)
        .ok()?
        .timestamp();
    (at > now).then_some(at)
}

fn credit_id<'a>(entry: &'a Value, token: &str, max_len: usize) -> Option<&'a str> {
    entry["id"].as_str().filter(|id| {
        !id.is_empty()
            && id.len() <= max_len
            && !id.contains(token)
            && id
                .bytes()
                .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, b'_' | b'-'))
    })
}

fn codex(data: &Value, now: i64, token: &str) -> UsageResult<ProviderResetCredits> {
    let mut credits = ProviderResetCredits::default();
    let mut seen = BTreeSet::new();
    for entry in data["credits"].as_array().ok_or(UNAVAILABLE)? {
        if entry["reset_type"] != "codex_rate_limits" || entry["status"] != "available" {
            continue;
        }
        let (Some(id), Some(at)) = (
            credit_id(entry, token, 128),
            future(&entry["expires_at"], now),
        ) else {
            continue;
        };
        if seen.insert(id) {
            credits.available_count += 1;
            if credits.next_expires_at.is_none_or(|next| at < next) {
                credits.next_expires_at = Some(at);
                credits.next_credit_id = Some(id.to_owned());
            }
        }
    }
    Ok(credits)
}

// Declaration order is the order offered in the reset picker.
#[derive(Clone, Copy, PartialEq, Eq, Ord, PartialOrd)]
enum GrantKind {
    Session,
    Weekly,
    Fable,
    Full,
}

impl GrantKind {
    fn from_grant(grant: &Value) -> Self {
        if grant["gives_back_weekly"] == true {
            return Self::Fable;
        }
        match grant["type"].as_str() {
            Some("session") => Self::Session,
            Some("weekly") => Self::Weekly,
            Some("full") => Self::Full,
            _ => {
                let clears = grant["clears"].as_array().map_or(&[][..], Vec::as_slice);
                match (
                    clears.iter().any(|v| v == "five_hour"),
                    clears.iter().any(|v| v != "five_hour"),
                ) {
                    (true, false) => Self::Session,
                    (false, true) => Self::Weekly,
                    _ => Self::Full,
                }
            }
        }
    }

    fn copy(self) -> (&'static str, &'static str) {
        match self {
            Self::Session => ("5-hour reset", "Refills your 5-hour limit."),
            Self::Weekly => ("Weekly reset", "Refills your weekly limit."),
            Self::Fable => (
                "Fable reset",
                "Refills your Fable allowance and gives back what Fable used on your weekly limit. It doesn't reset your whole week.",
            ),
            Self::Full => ("Full reset", "Refills your 5-hour and weekly limits."),
        }
    }
}

fn claude(data: &Value, now: i64, token: &str) -> UsageResult<Option<ProviderResetCredits>> {
    let program = &data["cedar_ember"];
    if program.is_null() || program["eligible"] == false {
        return Ok(None);
    }
    if program["eligible"] != true {
        return Err(UNAVAILABLE);
    }
    let mut credits = ProviderResetCredits::default();
    let mut groups = BTreeMap::new();
    let mut seen = BTreeSet::new();
    let Some(next) = program["next_grant_id"].as_str() else {
        return Ok(Some(credits));
    };
    for grant in program["grants"].as_array().ok_or(UNAVAILABLE)? {
        if grant["usable_now"] != true || grant.get("paused").is_some_and(|v| v != false) {
            continue;
        }
        let Some(id) =
            credit_id(grant, token, 40).filter(|id| !id.bytes().any(|b| b.is_ascii_uppercase()))
        else {
            continue;
        };
        let Some(count) = grant["resets_left"]
            .as_u64()
            .and_then(|n| u32::try_from(n).ok())
        else {
            continue;
        };
        if count == 0 {
            continue;
        }
        let expires_at = future(&grant["ends_at"], now);
        if (!grant["ends_at"].is_null() && expires_at.is_none()) || !seen.insert(id) {
            continue;
        }
        if id == next {
            credits.next_credit_id = Some(id.to_owned());
            credits.next_expires_at = expires_at;
        }
        let kind = GrantKind::from_grant(grant);
        let group = groups.entry(kind).or_insert_with(|| {
            let (label, description) = kind.copy();
            ProviderResetCreditOption {
                credit_id: id.to_owned(),
                label: label.into(),
                description: description.into(),
                available_count: 0,
                expires_at,
            }
        });
        // Spend the first expiring grant of each kind. Prefer the provider's
        // default when several grants have the same expiration.
        if expires_at.unwrap_or(i64::MAX) < group.expires_at.unwrap_or(i64::MAX)
            || (expires_at == group.expires_at && id == next)
        {
            group.credit_id = id.to_owned();
            group.expires_at = expires_at;
        }
        credits.available_count = credits
            .available_count
            .checked_add(count)
            .ok_or(UNAVAILABLE)?;
        group.available_count += count;
    }
    // Claude gates all choices on its current default grant being usable.
    if credits.next_credit_id.is_none() {
        return Ok(Some(ProviderResetCredits::default()));
    }
    credits.options = groups.into_values().collect();
    Ok(Some(credits))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn codex_only_counts_available_unexpired_resets_and_uses_earliest_expiry() {
        let credit = |id, date| json!({"id":id, "expires_at":date, "reset_type":"codex_rate_limits", "status":"available"});
        let soon = "2030-01-01T00:00:00Z";
        let later = "2031-01-01T00:00:00Z";
        let mut spent = credit("spent", soon);
        spent["status"] = json!("consumed");
        let mut other = credit("other", soon);
        other["reset_type"] = json!("another_service");
        let data = json!({"credits":[
            spent, other, credit("late", later), credit("early", soon), credit("early", soon),
            credit("expired", "2020-01-01T00:00:00Z"), credit("bad", "invalid"),
            credit("fixture-token", soon), credit("../invalid", soon)
        ]});
        let credits = codex(&data, 1_800_000_000, "fixture-token").unwrap();
        assert_eq!(credits.available_count, 2);
        assert_eq!(credits.next_credit_id.as_deref(), Some("early"));
        assert_eq!(credits.next_expires_at, Some(1_893_456_000));
        assert!(credits.options.is_empty());
        assert!(codex(&json!({}), 0, "fixture-token").is_err());
        assert_eq!(
            codex(&data, 2_000_000_000, "fixture-token").unwrap(),
            ProviderResetCredits::default()
        );
    }

    #[test]
    fn claude_orders_and_groups_usable_grants_without_copying_external_text() {
        let data = json!({"cedar_ember":{"eligible":true,"next_grant_id":"weekly_2","grants":[
            {"id":"full","usable_now":true,"resets_left":3,"clears":["five_hour","seven_day"]},
            {"id":"fable","usable_now":true,"resets_left":1,"type":"weekly","gives_back_weekly":true},
            {"id":"weekly_1","usable_now":true,"resets_left":1,"type":"weekly","label":"external"},
            {"id":"weekly_2","usable_now":true,"resets_left":3,"clears":["seven_day"],
             "ends_at":"2030-01-01T00:00:00Z"},
            {"id":"session","usable_now":true,"resets_left":1,"clears":["five_hour"]},
            {"id":"invalid","usable_now":true,"resets_left":8,"ends_at":"not a date"},
            {"id":"expired","usable_now":true,"resets_left":8,"ends_at":"2020-01-01T00:00:00Z"},
            {"id":"paused","usable_now":true,"paused":true,"resets_left":8},
            {"id":"unavailable","resets_left":8},
            {"id":"fixture-token","usable_now":true,"resets_left":8},
            {"id":"invalid/id","usable_now":true,"resets_left":8}
        ]}});
        let credits = claude(&data, 1_800_000_000, "fixture-token")
            .unwrap()
            .unwrap();
        assert_eq!(credits.available_count, 9);
        assert_eq!(credits.next_credit_id.as_deref(), Some("weekly_2"));
        assert_eq!(credits.next_expires_at, Some(1_893_456_000));
        let choices: Vec<_> = credits
            .options
            .iter()
            .map(|o| (o.credit_id.as_str(), o.label.as_str(), o.available_count))
            .collect();
        assert_eq!(
            choices,
            [
                ("session", "5-hour reset", 1),
                ("weekly_2", "Weekly reset", 4),
                ("fable", "Fable reset", 1),
                ("full", "Full reset", 3),
            ]
        );
        assert_eq!(credits.options[1].expires_at, Some(1_893_456_000));
    }

    #[test]
    fn claude_requires_eligibility_and_a_current_grant() {
        assert_eq!(claude(&json!({}), 0, "fixture").unwrap(), None);
        let mut data = json!({"cedar_ember":{"eligible":false,"next_grant_id":"missing","grants":[
            {"id":"other","usable_now":true,"resets_left":2}
        ]}});
        assert_eq!(claude(&data, 0, "fixture").unwrap(), None);
        data["cedar_ember"]["eligible"] = json!(true);
        assert_eq!(
            claude(&data, 0, "fixture").unwrap(),
            Some(ProviderResetCredits::default())
        );
        data["cedar_ember"]["grants"]
            .as_array_mut()
            .unwrap()
            .push(json!({"id":"missing","usable_now":true,"resets_left":0}));
        assert_eq!(
            claude(&data, 0, "fixture").unwrap(),
            Some(ProviderResetCredits::default())
        );
        data["cedar_ember"]["next_grant_id"] = json!("other");
        data["cedar_ember"]["grants"]
            .as_array_mut()
            .unwrap()
            .push(json!({"id":"overflow","usable_now":true,"resets_left":u32::MAX}));
        assert!(claude(&data, 0, "fixture").is_err());
    }
}
