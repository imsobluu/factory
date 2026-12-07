use crate::{ApiError, AppState, ConfigSnapshot};
use axum::{
    Json,
    extract::{State, rejection::JsonRejection},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use factory_core::{ConfigError, FactoryConfig, MAX_CATALOG_BYTES, SandboxMode, sha256};
use serde::{Deserialize, Serialize};
use std::{
    io,
    path::PathBuf,
    sync::{Arc, Mutex},
};
use toml::Value;

mod disk;
#[cfg(all(test, unix))]
mod tests;

pub(crate) struct Source {
    root: PathBuf,
    allow_writes: bool,
    transaction: Mutex<()>,
}

impl Source {
    pub(crate) fn new(root: PathBuf, allow_writes: bool) -> Self {
        Self {
            root,
            allow_writes,
            transaction: Mutex::new(()),
        }
    }

    pub(crate) fn reload(&self, state: &AppState) -> Result<(), ConfigError> {
        let _guard = self
            .transaction
            .lock()
            .map_err(|_| ConfigError::Invalid("config lock failed".into()))?;
        let raw = disk::Directory::open(&self.root)
            .and_then(|dir| dir.read())
            .map_err(|error| ConfigError::Io(self.root.join("factory.toml"), error))?;
        let (_, shared) = parse(&raw.text).map_err(|e| ConfigError::Invalid(e.message.into()))?;
        let snapshot = ConfigSnapshot::from_base(&self.root, &raw.text, &shared)?;
        state.config.send_replace(Arc::new(snapshot));
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Draft {
    toml: String,
}

#[derive(Serialize)]
struct Diagnostic {
    message: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    field: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    line: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    column: Option<usize>,
}

impl Diagnostic {
    fn new(message: &'static str) -> Self {
        Self {
            message,
            field: None,
            line: None,
            column: None,
        }
    }

    fn field(field: impl Into<String>, message: &'static str) -> Self {
        Self {
            field: Some(field.into()),
            ..Self::new(message)
        }
    }

    fn toml(raw: &str, error: &toml::de::Error) -> Self {
        let mut result = Self::new(if error.message().starts_with("unknown field") {
            "Unknown configuration field."
        } else if error.message().starts_with("missing field") {
            "Missing required configuration field."
        } else {
            "Invalid TOML or configuration value."
        });
        if let Some(before) = error.span().and_then(|span| raw.get(..span.start)) {
            result.line = Some(before.bytes().filter(|&byte| byte == b'\n').count() + 1);
            result.column = Some(
                before
                    .rsplit('\n')
                    .next()
                    .map_or(1, |line| line.chars().count() + 1),
            );
        }
        result
    }
}

fn credential_like(text: &str) -> bool {
    const PREFIXES: &[&str] = &[
        "sk-",
        "ghp_",
        "gho_",
        "ghu_",
        "ghs_",
        "ghr_",
        "github_pat_",
        "glpat-",
        "ya29.",
        "xoxb-",
        "xoxp-",
        "AIza",
        "AKIA",
        "ASIA",
    ];
    let words = text.split(|c: char| !(c.is_ascii_alphanumeric() || "_-.".contains(c)));
    if words.clone().any(|word| {
        PREFIXES.iter().any(|prefix| {
            word.match_indices(prefix).any(|(index, _)| {
                (index == 0 || word.as_bytes()[index - 1] == b'.')
                    && word.len() > index + prefix.len()
            })
        }) || (word.starts_with("eyJ") && word.split('.').count() == 3 && word.len() >= 24)
    }) {
        return true;
    }
    if text.match_indices(['=', ':']).any(|(index, _)| {
        let label = text[..index].trim_end_matches([' ', '\t', '"', '\'']);
        let key = label
            .rsplit(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .next()
            .unwrap_or_default()
            .to_ascii_lowercase();
        let value = text[index + 1..].trim_start_matches([' ', '\t', '"', '\'']);
        (key == "api_key"
            || key.ends_with("_api_key")
            || matches!(
                key.as_str(),
                "factory_server_token"
                    | "bearer_token"
                    | "webhook_secret"
                    | "webhook_token"
                    | "client_secret"
            ))
            && value
                .starts_with(|c: char| !c.is_whitespace() && !matches!(c, '#' | ',' | '}' | ']'))
    }) {
        return true;
    }
    let mut words = words.filter(|word| !word.is_empty());
    while let Some(word) = words.next() {
        if word.eq_ignore_ascii_case("bearer") && words.clone().next().is_some() {
            return true;
        }
    }
    text.match_indices("://").any(|(index, _)| {
        let authority = text[index + 3..]
            .split(|c: char| c.is_whitespace() || "/?#'\"<>".contains(c))
            .next()
            .unwrap_or_default();
        authority
            .rsplit_once('@')
            .is_some_and(|(userinfo, _)| !(userinfo == "git" && text[..index].ends_with("ssh")))
    })
}

fn contains_credential(value: &Value) -> bool {
    match value {
        Value::String(value) => credential_like(value),
        Value::Array(values) => values.iter().any(contains_credential),
        Value::Table(table) => table
            .iter()
            .any(|(key, value)| credential_like(key) || contains_credential(value)),
        _ => false,
    }
}

fn parse(raw: &str) -> Result<(Value, FactoryConfig), Diagnostic> {
    if raw.len() > MAX_CATALOG_BYTES {
        return Err(Diagnostic::new("Configuration exceeds 1 MiB."));
    }
    let secret = || Diagnostic::new("Remove credential material from factory.toml.");
    if credential_like(raw) {
        return Err(secret());
    }
    let document = toml::from_str(raw).map_err(|e| Diagnostic::toml(raw, &e))?;
    if contains_credential(&document) {
        return Err(secret());
    }
    let shared = FactoryConfig::parse(raw, None).map_err(|error| match error {
        ConfigError::Toml(error) => {
            let located = toml::from_str::<FactoryConfig>(raw).err();
            Diagnostic::toml(raw, located.as_ref().unwrap_or(&error))
        }
        ConfigError::Field { field, message } => Diagnostic::field(field, message),
        _ => Diagnostic::new("Invalid configuration."),
    })?;
    Ok((document, shared))
}

fn checked_update(
    source: &Source,
    current: &str,
    draft: &str,
) -> Result<ConfigSnapshot, Diagnostic> {
    let (candidate, shared) = parse(draft)?;
    let (previous, saved) = parse(current)?;
    if shared.factory.sandbox_mode != SandboxMode::Strict {
        return Err(Diagnostic::field(
            "factory.sandbox_mode",
            "Coordinator configuration requires strict sandboxing.",
        ));
    }
    for field in ["accounts", "proxy", "server"] {
        if candidate.get(field) != previous.get(field) {
            return Err(Diagnostic::field(
                field,
                "This setting is managed on the host.",
            ));
        }
    }
    if shared.factory.holdouts_dir != saved.factory.holdouts_dir {
        return Err(Diagnostic::field(
            "factory.holdouts_dir",
            "This path is managed on the host.",
        ));
    }
    let paths = |config: &FactoryConfig| {
        config
            .repos
            .iter()
            .map(|(name, repo)| (name.clone(), repo.path.clone()))
            .collect::<Vec<_>>()
    };
    if paths(&saved) != paths(&shared) {
        return Err(Diagnostic::field(
            "repos.*.path",
            "Repository entries and paths are managed on the host.",
        ));
    }
    for route in &shared.builder.routes {
        if route
            .repo
            .as_ref()
            .is_some_and(|repo| !shared.repos.contains_key(repo))
        {
            return Err(Diagnostic::field(
                "builder.routes.*.repo",
                "Select a repository from the shared config.",
            ));
        }
    }
    let snapshot = ConfigSnapshot::from_base(&source.root, draft, &shared).map_err(|_| {
        Diagnostic::new(
            "Configuration conflicts with host overrides or exceeds the fleet catalog limit.",
        )
    })?;
    if snapshot.effective.factory.sandbox_mode != SandboxMode::Strict {
        return Err(Diagnostic::field(
            "factory.sandbox_mode",
            "Host overrides must also use strict sandboxing.",
        ));
    }
    Ok(snapshot)
}

fn etag(text: &str) -> String {
    format!("\"{}\"", sha256(text.as_bytes()))
}

fn raw_response(text: String, writable: bool) -> Response {
    (
        [
            (header::ETAG, etag(&text)),
            (header::CACHE_CONTROL, "no-store".into()),
        ],
        Json(serde_json::json!({ "toml": text, "writable": writable })),
    )
        .into_response()
}

fn invalid(status: StatusCode, error: Diagnostic) -> Response {
    (
        status,
        [(header::CACHE_CONTROL, "no-store")],
        Json(serde_json::json!({ "valid": false, "error": error.message, "errors": [error] })),
    )
        .into_response()
}

fn unavailable(error: io::Error) -> ApiError {
    tracing::warn!(kind = ?error.kind(), "coordinator config file unavailable");
    ApiError::new(
        StatusCode::SERVICE_UNAVAILABLE,
        "Coordinator config file is unavailable.",
    )
}

async fn transaction(
    state: AppState,
    action: impl FnOnce(&Source, &AppState, disk::Directory, disk::Master) -> Result<Response, ApiError>
    + Send
    + 'static,
) -> Result<Response, ApiError> {
    let source = state
        .config_source
        .clone()
        .ok_or_else(|| ApiError::not_found("Coordinator config source is unavailable."))?;
    // The blocking task owns the lock through publication even if HTTP drops the response.
    tokio::task::spawn_blocking(move || {
        let _guard = source
            .transaction
            .lock()
            .map_err(|_| ApiError::internal())?;
        let dir = disk::Directory::open(&source.root).map_err(unavailable)?;
        let master = dir.read().map_err(unavailable)?;
        action(&source, &state, dir, master)
    })
    .await
    .map_err(|_| ApiError::internal())?
}

pub(crate) async fn raw(State(state): State<AppState>) -> Result<Response, ApiError> {
    transaction(state, |source, _, dir, master| {
        if let Err(error) = parse(&master.text) {
            return Ok(invalid(StatusCode::UNPROCESSABLE_ENTITY, error));
        }
        let writable = source.allow_writes && dir.writable(&master);
        Ok(raw_response(master.text, writable))
    })
    .await
}

pub(crate) async fn validate(
    State(state): State<AppState>,
    draft: Result<Json<Draft>, JsonRejection>,
) -> Result<Response, ApiError> {
    let Json(draft) = draft.map_err(invalid_body)?;
    transaction(state, move |source, _, _, master| {
        Ok(match checked_update(source, &master.text, &draft.toml) {
            Ok(_) => Json(serde_json::json!({ "valid": true, "errors": [] })).into_response(),
            Err(error) => invalid(StatusCode::OK, error),
        })
    })
    .await
}

pub(crate) async fn save(
    State(state): State<AppState>,
    headers: HeaderMap,
    draft: Result<Json<Draft>, JsonRejection>,
) -> Result<Response, ApiError> {
    let Json(draft) = draft.map_err(invalid_body)?;
    let mut matches = headers.get_all(header::IF_MATCH).iter();
    let version = matches
        .next()
        .ok_or_else(|| ApiError::new(StatusCode::PRECONDITION_REQUIRED, "If-Match is required."))?
        .clone();
    let single = matches.next().is_none();
    let conflict = || {
        ApiError::new(
            StatusCode::PRECONDITION_FAILED,
            "The saved configuration changed. Reload the latest version before saving.",
        )
    };
    transaction(state, move |source, state, dir, master| {
        if !single || version != etag(&master.text) {
            return Err(conflict());
        }
        if !source.allow_writes || !dir.writable(&master) {
            return Err(ApiError::new(StatusCode::FORBIDDEN, "Coordinator config file is read-only."));
        }
        let snapshot = match checked_update(source, &master.text, &draft.toml) {
            Ok(snapshot) => snapshot,
            Err(error) => return Ok(invalid(StatusCode::UNPROCESSABLE_ENTITY, error)),
        };
        let changed = draft.toml != master.text;
        if changed && !dir.replace(&master, &draft.toml).map_err(unavailable)? {
            return Err(conflict());
        }
        state.config.send_replace(Arc::new(snapshot));
        if changed {
            dir.sync().map_err(|_| ApiError::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "Configuration was applied, but the directory could not be synced. Reload before retrying.",
            ))?;
        }
        Ok(raw_response(draft.toml, true))
    })
    .await
}

fn invalid_body(error: JsonRejection) -> ApiError {
    ApiError::new(
        error.status(),
        "Send a JSON object containing a TOML string.",
    )
}
