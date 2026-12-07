//! Webhook intake: normalize Sentry/Coolify/GitHub/GitLab/generic payloads into an `IntakeEvent`,
//! dedupe by fingerprint and optionally enqueue a `bugfix` run (never a draft PR, never a merge).
use crate::{
    ApiError, AppState,
    routes::{DEFAULT_MAX_ATTEMPTS, clip, find_repo, name_of, parse_name},
};
use axum::{
    Json,
    extract::{Path, Query, State},
    http::StatusCode,
};
use factory_core::*;
use serde::Deserialize;
use serde_json::{Value, json};

/// Minimum `IntakeEvent::actionability_score` (title 30 + detail 30 + path 25 + id 15).
pub(crate) const ACTIONABLE_MIN: u8 = 60;

/// ponytail: substring heuristic for infra/transient noise; replace with per-source classifiers
/// if it misfires on real code bugs.
const TRANSIENT: &[&str] = &[
    "timed out",
    "timeout",
    "econnreset",
    "econnrefused",
    "connection refused",
    "connection reset",
    "502 bad gateway",
    "503 service unavailable",
    "504 gateway",
    "too many requests",
    "rate limit",
    "temporarily unavailable",
    "could not resolve host",
    "name resolution",
    "no space left on device",
    "server unreachable",
    "server_unreachable",
    "runner_system_failure",
    "stuck_or_timeout_failure",
    "api_failure",
];

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub(crate) struct IntakeQuery {
    repo: Option<String>,
    auto_enqueue: Option<bool>,
}

#[derive(Debug, Default)]
struct Parsed {
    repo_hints: Vec<String>,
    external_id: Option<String>,
    title: String,
    detail: String,
    affected_path: Option<String>,
    auto_enqueue: bool,
    /// Payload is not a failure (resolved issue, green check, ping...).
    ignore: Option<String>,
}

fn text(v: &Value, ptr: &str) -> Option<String> {
    match v.pointer(ptr)? {
        Value::String(s) if !s.trim().is_empty() => Some(s.trim().to_owned()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

fn first(v: &Value, ptrs: &[&str]) -> Option<String> {
    ptrs.iter().find_map(|p| text(v, p))
}

fn join(parts: impl IntoIterator<Item = Option<String>>) -> String {
    parts.into_iter().flatten().collect::<Vec<_>>().join("\n")
}

fn hints(v: &Value, ptrs: &[&str]) -> Vec<String> {
    ptrs.iter().filter_map(|p| text(v, p)).collect()
}

fn sentry(b: &Value) -> Parsed {
    let event = b
        .pointer("/data/event")
        .or_else(|| b.get("event"))
        .unwrap_or(b);
    let issue = b.pointer("/data/issue").unwrap_or(&Value::Null);
    let exceptions = event
        .pointer("/exception/values")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    let exception = exceptions
        .last()
        .map(|e| join([text(e, "/type"), text(e, "/value")]).replace('\n', ": "));
    // Innermost in-app frame is the most likely code location.
    let path = exceptions
        .iter()
        .rev()
        .filter_map(|e| e.pointer("/stacktrace/frames").and_then(Value::as_array))
        .flat_map(|frames| frames.iter().rev())
        .filter(|f| f.get("in_app").and_then(Value::as_bool) != Some(false))
        .find_map(|f| first(f, &["/filename", "/abs_path", "/module"]));
    let culprit = text(event, "/culprit").or_else(|| text(issue, "/culprit"));
    let action = text(b, "/action").unwrap_or_default();
    Parsed {
        repo_hints: hints(
            b,
            &[
                "/project_slug",
                "/project",
                "/project_name",
                "/data/issue/project/slug",
                "/data/issue/project/name",
                "/data/event/project_slug",
            ],
        ),
        // The issue/group id is stable across occurrences; event ids are not.
        external_id: first(issue, &["/id"])
            .or_else(|| first(event, &["/issue_id", "/groupID", "/group_id"]))
            .or_else(|| (b.get("event").is_some()).then(|| text(b, "/id")).flatten())
            .map(|id| format!("sentry:{id}")),
        title: first(event, &["/title", "/message"])
            .or_else(|| text(issue, "/title"))
            .or_else(|| text(b, "/message"))
            .unwrap_or_default(),
        detail: join([culprit.clone(), exception, text(issue, "/metadata/value")]),
        affected_path: path.or(culprit),
        auto_enqueue: false,
        ignore: matches!(
            action.as_str(),
            "resolved" | "ignored" | "archived" | "assigned"
        )
        .then(|| format!("sentry issue {action}")),
    }
}

fn coolify(b: &Value) -> Parsed {
    let event = first(b, &["/event", "/type"]).unwrap_or_default();
    let lower = event.to_ascii_lowercase();
    Parsed {
        repo_hints: hints(
            b,
            &[
                "/repo",
                "/application_name",
                "/application/name",
                "/project",
                "/project_name",
                "/name",
            ],
        ),
        external_id: None,
        title: first(b, &["/title"])
            .or_else(|| (!event.is_empty()).then(|| event.clone()))
            .unwrap_or_default(),
        detail: join([
            first(b, &["/message", "/description", "/error"]),
            text(b, "/deployment_url"),
        ]),
        affected_path: None,
        auto_enqueue: false,
        ignore: (lower.contains("success") || lower.contains("succeeded"))
            .then(|| format!("coolify {event}")),
    }
}

fn github(b: &Value) -> Parsed {
    let repo_hints = hints(b, &["/repository/full_name", "/repository/name"]);
    let action = text(b, "/action").unwrap_or_default();
    if b.get("issue").is_some() && b.get("comment").is_none() {
        return Parsed {
            repo_hints,
            external_id: text(b, "/issue/number").map(|n| format!("github-issue:{n}")),
            title: text(b, "/issue/title").unwrap_or_default(),
            detail: text(b, "/issue/body").unwrap_or_default(),
            ignore: (!matches!(action.as_str(), "opened" | "reopened" | "labeled"))
                .then(|| format!("issue {action}")),
            ..Parsed::default()
        };
    }
    for (key, label) in [("check_run", "Check"), ("workflow_run", "Workflow")] {
        if let Some(run) = b.get(key) {
            let conclusion = text(run, "/conclusion").unwrap_or_default();
            let name = text(run, "/name").unwrap_or_default();
            let branch =
                text(run, "/head_branch").or_else(|| text(run, "/check_suite/head_branch"));
            let sha = text(run, "/head_sha");
            let failure = [
                text(run, "/output/title"),
                text(run, "/output/summary"),
                text(run, "/display_title"),
            ];
            // Same check name on another branch, commit or with another failure is a new event.
            let identity = json!([key, name, conclusion, branch, sha, failure]);
            return Parsed {
                repo_hints,
                external_id: Some(format!(
                    "github-{key}:{}",
                    sha256(identity.to_string().as_bytes())
                )),
                title: format!("{label} `{name}` {conclusion}"),
                detail: join(failure.into_iter().chain([
                    branch.map(|b| format!("branch {b}")),
                    sha.map(|s| format!("head {s}")),
                ])),
                ignore: (!matches!(conclusion.as_str(), "failure" | "timed_out"))
                    .then(|| format!("{key} {conclusion}")),
                ..Parsed::default()
            };
        }
    }
    Parsed {
        repo_hints,
        ignore: Some("unsupported github event".into()),
        ..Parsed::default()
    }
}

fn gitlab(b: &Value) -> Parsed {
    let repo_hints = hints(b, &["/project/path_with_namespace", "/project/name"]);
    let kind = first(b, &["/object_kind", "/event_type"]).unwrap_or_default();
    let attrs = b.get("object_attributes").unwrap_or(&Value::Null);
    match kind.as_str() {
        "issue" => {
            let action = text(attrs, "/action").unwrap_or_else(|| "open".into());
            Parsed {
                repo_hints,
                external_id: text(attrs, "/iid").map(|n| format!("gitlab-issue:{n}")),
                title: text(attrs, "/title").unwrap_or_default(),
                detail: text(attrs, "/description").unwrap_or_default(),
                ignore: (!matches!(action.as_str(), "open" | "reopen"))
                    .then(|| format!("issue {action}")),
                ..Parsed::default()
            }
        }
        "pipeline" => {
            let status = text(attrs, "/status").unwrap_or_default();
            let failed_jobs = b
                .get("builds")
                .and_then(Value::as_array)
                .map(|jobs| {
                    jobs.iter()
                        .filter(|j| text(j, "/status").as_deref() == Some("failed"))
                        .filter_map(|j| {
                            let name = text(j, "/name")?;
                            Some(match text(j, "/failure_reason") {
                                Some(reason) => format!("job {name}: {reason}"),
                                None => format!("job {name}"),
                            })
                        })
                        .collect::<Vec<_>>()
                        .join("\n")
                })
                .filter(|s| !s.is_empty());
            Parsed {
                repo_hints,
                title: format!(
                    "Pipeline {status} on {}",
                    text(attrs, "/ref").unwrap_or_default()
                ),
                detail: join([failed_jobs, text(b, "/commit/title")]),
                ignore: (status != "failed").then(|| format!("pipeline {status}")),
                ..Parsed::default()
            }
        }
        "build" => {
            let status = text(b, "/build_status").unwrap_or_default();
            Parsed {
                repo_hints: hints(b, &["/project/path_with_namespace", "/project_name"]),
                title: format!(
                    "Job {} {status}",
                    text(b, "/build_name").unwrap_or_default()
                ),
                detail: join([text(b, "/build_failure_reason"), text(b, "/build_stage")]),
                ignore: (status != "failed").then(|| format!("job {status}")),
                ..Parsed::default()
            }
        }
        other => Parsed {
            repo_hints,
            ignore: Some(format!("unsupported gitlab event {other}")),
            ..Parsed::default()
        },
    }
}

fn generic(b: &Value) -> Parsed {
    Parsed {
        repo_hints: hints(b, &["/repo"]),
        external_id: text(b, "/fingerprint"),
        title: text(b, "/title").unwrap_or_default(),
        detail: text(b, "/detail").unwrap_or_default(),
        affected_path: first(b, &["/affected_path", "/path"]),
        auto_enqueue: b.get("auto_enqueue").and_then(Value::as_bool) == Some(true),
        ignore: None,
    }
}

/// First hint naming a configured repo (by name, or by `remote_pattern` for the matching host).
fn resolve_repo<'a>(
    config: &'a FactoryConfig,
    source: IntakeSourceKind,
    hints: &[String],
) -> Option<(&'a String, &'a RepoConfig)> {
    let host = match source {
        IntakeSourceKind::Github => Some(GitHost::Github),
        IntakeSourceKind::Gitlab => Some(GitHost::Gitlab),
        _ => None,
    };
    hints.iter().find_map(|hint| {
        config.repos.iter().find(|(name, r)| {
            host.is_none_or(|h| h == r.host)
                && (name.eq_ignore_ascii_case(hint)
                    || r.remote_pattern
                        .as_deref()
                        .is_some_and(|p| p.trim_end_matches(".git").eq_ignore_ascii_case(hint)))
        })
    })
}

fn is_transient(e: &IntakeEvent) -> bool {
    let haystack = format!("{}\n{}", e.title, e.detail).to_ascii_lowercase();
    TRANSIENT.iter().any(|p| haystack.contains(p))
}

pub(crate) async fn intake(
    State(s): State<AppState>,
    Path(source): Path<String>,
    Query(q): Query<IntakeQuery>,
    Json(body): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    let kind: IntakeSourceKind = parse_name(&source)
        .ok_or_else(|| ApiError::not_found(format!("unknown intake source {source}")))?;
    let parsed = match kind {
        IntakeSourceKind::Sentry => sentry(&body),
        IntakeSourceKind::Coolify => coolify(&body),
        IntakeSourceKind::Github => github(&body),
        IntakeSourceKind::Gitlab => gitlab(&body),
        IntakeSourceKind::Generic => generic(&body),
    };
    if let Some(reason) = parsed.ignore {
        return Ok(Json(
            json!({ "source": kind, "ignored": true, "reason": reason, "queued": false }),
        ));
    }
    let config = s.config();
    let (repo, repo_cfg) = match q.repo.as_deref().filter(|r| !r.trim().is_empty()) {
        // An explicit ?repo= must match exactly; never fall back to payload guesses.
        Some(explicit) => find_repo(&config, explicit),
        None => resolve_repo(&config, kind, &parsed.repo_hints),
    }
    .ok_or_else(|| {
        ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "cannot map payload to a configured repository (pass ?repo=<name>)",
        )
    })?;
    let event = IntakeEvent {
        source: kind,
        repo: repo.clone(),
        external_id: parsed.external_id.map(|v| clip(&v, 256)),
        title: clip(&parsed.title, 512),
        detail: clip(&parsed.detail, 8 * 1024),
        affected_path: parsed.affected_path.map(|v| clip(&v, 1024)),
    };
    let transient = is_transient(&event);
    let actionable = !transient && event.actionability_score() >= ACTIONABLE_MIN;
    let wants_run = q.auto_enqueue.unwrap_or(parsed.auto_enqueue);
    let candidate = (actionable && wants_run).then(|| {
        let mut run = NewRun::new(
            repo.clone(),
            clip(
                &format!(
                    "Fix production error reported by {}: {}\n\n{}",
                    name_of(kind),
                    event.title,
                    event.detail
                ),
                16 * 1024,
            ),
            BlueprintKind::Bugfix,
            repo_cfg.risk_tier,
            config.factory.default_builder,
        );
        run.required_tags = repo_cfg.required_tags.clone();
        run.max_attempts = DEFAULT_MAX_ATTEMPTS;
        run.issue = Some(json!({
            "source": kind,
            "external_id": event.external_id,
            "fingerprint": event.fingerprint(),
            "title": event.title,
        }));
        config.route_builder(&mut run, None);
        // RunOptions::default(): draft_pr=false, sandbox on, no config edits.
        run
    });
    let ev = event.clone();
    let decision = s
        .db(move |st| st.record_intake(&ev, candidate.as_ref()))
        .await?;
    let reason = if transient {
        Some("transient/infrastructure signal")
    } else if !actionable {
        Some("below actionability threshold")
    } else if !wants_run {
        Some("auto_enqueue not requested")
    } else if !decision.queued {
        Some("duplicate of an already queued run")
    } else {
        None
    };
    let resp = json!({
        "source": kind,
        "repo": repo,
        "fingerprint": decision.fingerprint,
        "occurrences": decision.occurrences,
        "deduplicated": decision.occurrences > 1,
        "actionability_score": decision.actionability_score,
        "actionable": actionable,
        "transient": transient,
        "queued": decision.queued,
        "run_id": decision.last_run_id,
        "reason": reason,
        "ignored": false,
    });
    s.emit(
        "intake",
        json!({
            "type": "intake_received",
            "source": kind,
            "repo": repo,
            "fingerprint": decision.fingerprint,
            "occurrences": decision.occurrences,
            "queued": decision.queued,
            "run_id": decision.last_run_id,
        }),
    );
    Ok(Json(resp))
}
