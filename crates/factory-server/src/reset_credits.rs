//! A reset spends a real provider grant. Only an explicit operator POST reaches this code.
use crate::{ApiError, AppState, limits, oauth, providers};
use axum::{
    Json,
    extract::{Path, State},
};
use factory_core::{
    AccountKind, AgentCli, ProviderInstanceRecord, ProviderResetCredits, ProviderSecretPayload,
    Uuid, sha256,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::time::Duration;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ConsumeRequest {
    account_fingerprint: String,
    credit_id: String,
    request_id: Uuid,
}

#[derive(Serialize, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Code {
    Reset,
    NothingToReset,
    NoCredit,
    AlreadyRedeemed,
    Cooldown,
    Unavailable,
}

pub(super) async fn consume(
    State(s): State<AppState>,
    Path(id): Path<String>,
    Json(req): Json<ConsumeRequest>,
) -> Result<Json<Value>, ApiError> {
    providers::validate_instance_id(&id)?;
    if req.account_fingerprint.trim().is_empty()
        || req.request_id.is_nil()
        || req.credit_id.is_empty()
        || req.credit_id.len() > 128
        || !req
            .credit_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    {
        return Err(ApiError::bad_request(
            "invalid account, credit or request ID",
        ));
    }

    // Keep the same enabled session for the fresh balance check and the debit.
    // A second confirmation must not queue up behind the first one.
    let Ok(_session) = s.oauth_refresh_locks.lock_for(&id).try_lock_owned() else {
        return Ok(Json(json!({"code": Code::Cooldown})));
    };
    let lookup = id.clone();
    let Some(rec) = s.db(move |st| st.get_provider_instance(&lookup)).await? else {
        s.oauth_refresh_locks.remove(&id);
        return Err(ApiError::not_found("provider instance not found"));
    };
    // Reconnecting a different account preserves the instance ID. A grant ID
    // may also be shared across accounts, so bind the confirmation to both.
    if rec.account_fingerprint.as_deref() != Some(req.account_fingerprint.as_str()) {
        return Ok(Json(json!({"code": Code::Unavailable})));
    }
    let code = redeem(&s, &rec, &req).await.unwrap_or(Code::Unavailable);
    if matches!(code, Code::Reset | Code::AlreadyRedeemed | Code::NoCredit) {
        // Discard stale balances, including any poll that started before the confirmation.
        // The operator refreshes the limits report after the attempt.
        s.limits.invalidate(&id);
    }
    if code == Code::Reset {
        // A failed local update cannot undo the provider debit. Never report it as retryable.
        if rec.cooldown_until.is_some()
            && s.db(move |st| st.clear_provider_cooldown(&rec))
                .await
                .is_err()
        {
            tracing::warn!(instance_id = %id, "could not clear provider cooldown after reset");
        }
        s.emit(
            "providers_updated",
            json!({"type": "provider_quota_reset", "id": id}),
        );
    }
    Ok(Json(json!({"code": code})))
}

fn available(credits: &ProviderResetCredits, requested: &str, now: i64) -> bool {
    if credits.available_count == 0 {
        return false;
    }
    if credits.options.is_empty() {
        return credits.next_credit_id.as_deref() == Some(requested)
            && credits.next_expires_at.is_none_or(|t| t > now);
    }
    credits.options.iter().any(|option| {
        option.credit_id == requested
            && option.available_count > 0
            && option.expires_at.is_none_or(|t| t > now)
    })
}

async fn redeem(s: &AppState, rec: &ProviderInstanceRecord, req: &ConsumeRequest) -> Option<Code> {
    if !rec.enabled || rec.auth_kind != AccountKind::OAuth || rec.provider == AgentCli::Antigravity
    {
        return None;
    }
    let ProviderSecretPayload::OAuth {
        access_token,
        account_id,
        id_token,
        expires_at,
        extra,
        ..
    } = oauth::read_oauth_secret(s, rec).await.ok()?
    else {
        return None;
    };
    if oauth::renewal_rejected(&extra)
        || access_token.trim().is_empty()
        || expires_at.is_some_and(|t| t <= providers::now_epoch())
    {
        return None;
    }

    // Only a managed org UUID can enter the Claude URL. Codex accepts a workspace
    // header when one is present. Neither value comes from the operator request.
    let (workspace, origin, path, body) = match rec.provider {
        AgentCli::Codex if !oauth::codex_token_sharing(&extra) => (
            limits::codex_account(&access_token, id_token.as_deref(), account_id),
            "https://chatgpt.com",
            "/backend-api/wham/rate-limit-reset-credits/consume".to_owned(),
            json!({"credit_id": req.credit_id, "redeem_request_id": req.request_id}),
        ),
        AgentCli::Claude => {
            let org = limits::claude_organization(account_id.as_deref())?;
            (
                None,
                "https://api.anthropic.com",
                format!("/api/organizations/{org}/reset_rate_limits"),
                json!({"program": "cedar_ember", "grant_id": req.credit_id, "request_id": req.request_id}),
            )
        }
        _ => return None,
    };

    // A workspace may be connected more than once. Refuse overlapping spends across aliases.
    let account = if rec.provider == AgentCli::Codex {
        workspace
            .as_deref()
            .or(rec.account_fingerprint.as_deref())
            .unwrap_or(&rec.id)
    } else {
        "" // The Claude organization is already part of the path.
    };
    let key = sha256(format!("{origin}{path}:{account}").as_bytes());
    let Ok(_account) = s.reset_locks.lock_for(&key).try_lock_owned() else {
        return Some(Code::Cooldown);
    };
    let credits = limits::read_reset_credits(s, rec.provider, &access_token, workspace.as_deref())
        .await
        .ok()?;
    if !credits.is_some_and(|c| available(&c, &req.credit_id, providers::now_epoch())) {
        return Some(Code::NoCredit);
    }

    // Forward the same operator-generated UUID on an uncertain retry. Never
    // generate a replacement or replay the debit after a transport error.
    #[cfg(test)]
    let origin = s.limits.origin.get()?;
    let post = s.relay_client().ok()?.post(format!("{origin}{path}"));
    let response = limits::credit_headers(post, rec.provider, workspace.as_deref())
        .bearer_auth(access_token)
        .header("Accept", "application/json")
        .header("User-Agent", concat!("factory/", env!("CARGO_PKG_VERSION")))
        .json(&body)
        .timeout(Duration::from_secs(25))
        .send()
        .await
        .ok()?;
    if response.status().as_u16() == 429 {
        return Some(Code::Cooldown);
    }
    if !response.status().is_success() {
        return None;
    }
    let data = limits::read_json_response(response).await.ok()?;
    Some(outcome(rec.provider, &data))
}

fn outcome(provider: AgentCli, data: &Value) -> Code {
    let key = if provider == AgentCli::Codex {
        "code"
    } else {
        "result"
    };
    match (provider, data[key].as_str()) {
        (AgentCli::Codex | AgentCli::Claude, Some("reset")) => Code::Reset,
        (AgentCli::Codex, Some("nothing_to_reset")) | (AgentCli::Claude, Some("not_limited")) => {
            Code::NothingToReset
        }
        (AgentCli::Codex, Some("no_credit")) | (AgentCli::Claude, Some("ineligible")) => {
            Code::NoCredit
        }
        (AgentCli::Codex, Some("already_redeemed")) | (AgentCli::Claude, Some("already_used")) => {
            Code::AlreadyRedeemed
        }
        (AgentCli::Claude, Some("cooldown")) => Code::Cooldown,
        _ => Code::Unavailable,
    }
}

#[test]
fn reset_credits_translate_only_known_provider_results() {
    for (codex, claude, expected) in [
        ("reset", "reset", Code::Reset),
        ("nothing_to_reset", "not_limited", Code::NothingToReset),
        ("no_credit", "ineligible", Code::NoCredit),
        ("already_redeemed", "already_used", Code::AlreadyRedeemed),
        ("unknown", "unavailable", Code::Unavailable),
    ] {
        assert_eq!(outcome(AgentCli::Codex, &json!({"code":codex})), expected);
        assert_eq!(
            outcome(AgentCli::Claude, &json!({"result":claude})),
            expected
        );
    }
    assert_eq!(
        outcome(AgentCli::Claude, &json!({"result":"cooldown"})),
        Code::Cooldown
    );
    assert_eq!(
        outcome(AgentCli::Claude, &json!({"code":"reset"})),
        Code::Unavailable
    );
}
