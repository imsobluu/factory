CREATE TABLE IF NOT EXISTS workers (
    worker_id TEXT PRIMARY KEY, label TEXT NOT NULL, t3_environment_id TEXT,
    os TEXT NOT NULL, arch TEXT NOT NULL, tags_json TEXT NOT NULL,
    max_concurrency INTEGER NOT NULL CHECK(max_concurrency > 0),
    active_run_id TEXT REFERENCES runs(run_id), last_heartbeat_at INTEGER NOT NULL,
    build_id TEXT, resources_json TEXT,
    model_catalog_json TEXT, model_catalog_sampled_at INTEGER, claim_tags_json TEXT,
    accepts_pull INTEGER NOT NULL DEFAULT 1 CHECK(accepts_pull IN (0, 1))
) STRICT;
CREATE TABLE IF NOT EXISTS runs (
    run_id TEXT PRIMARY KEY, repo TEXT NOT NULL, task TEXT NOT NULL,
    blueprint TEXT NOT NULL, risk_tier TEXT NOT NULL, builder TEXT NOT NULL,
    required_tags_json TEXT NOT NULL, worktree_key TEXT NOT NULL,
    max_attempts INTEGER NOT NULL CHECK(max_attempts > 0), options_json TEXT NOT NULL, issue_json TEXT,
    status TEXT NOT NULL DEFAULT 'queued', phase TEXT NOT NULL DEFAULT 'queued',
    attempts INTEGER NOT NULL DEFAULT 0, repairs INTEGER NOT NULL DEFAULT 0,
    assigned_worker_id TEXT REFERENCES workers(worker_id),
    created_at INTEGER NOT NULL DEFAULT(unixepoch()), updated_at INTEGER NOT NULL DEFAULT(unixepoch()),
    verified_tree_sha TEXT, proof_packet_json TEXT,
    total_cost_usd REAL NOT NULL DEFAULT 0, input_tokens INTEGER NOT NULL DEFAULT 0, output_tokens INTEGER NOT NULL DEFAULT 0,
    cached_input_tokens INTEGER NOT NULL DEFAULT 0, retry_after INTEGER
) STRICT;
CREATE INDEX IF NOT EXISTS runs_queue ON runs(status, created_at);
CREATE INDEX IF NOT EXISTS runs_repo ON runs(repo, created_at DESC);
CREATE TABLE IF NOT EXISTS run_events (
    sequence INTEGER PRIMARY KEY, run_id TEXT NOT NULL REFERENCES runs, phase TEXT NOT NULL,
    message TEXT NOT NULL, created_at INTEGER NOT NULL DEFAULT(unixepoch())
) STRICT;
CREATE INDEX IF NOT EXISTS run_events_run ON run_events(run_id);
CREATE TABLE IF NOT EXISTS turns (
    turn_id TEXT PRIMARY KEY, run_id TEXT NOT NULL REFERENCES runs, role TEXT NOT NULL,
    cli TEXT NOT NULL, model TEXT NOT NULL, effort TEXT, verdict TEXT,
    cost_usd REAL NOT NULL CHECK(cost_usd>=0), input_tokens INTEGER NOT NULL CHECK(input_tokens>=0),
    output_tokens INTEGER NOT NULL CHECK(output_tokens>=0), created_at INTEGER NOT NULL DEFAULT(unixepoch()),
    cached_input_tokens INTEGER NOT NULL DEFAULT 0 CHECK(cached_input_tokens BETWEEN 0 AND input_tokens),
    worker_id TEXT, account_id TEXT
) STRICT;
CREATE INDEX IF NOT EXISTS turns_run ON turns(run_id);
CREATE TABLE IF NOT EXISTS findings (
    id INTEGER PRIMARY KEY, repo TEXT NOT NULL, run_id TEXT NOT NULL REFERENCES runs,
    turn_id TEXT NOT NULL REFERENCES turns, severity TEXT NOT NULL CHECK(severity IN ('BLOCK','NIT')),
    file TEXT NOT NULL, line INTEGER NOT NULL CHECK(line>=0), title TEXT NOT NULL, detail TEXT NOT NULL,
    created_at INTEGER NOT NULL DEFAULT(unixepoch())
) STRICT;
CREATE INDEX IF NOT EXISTS findings_repo_severity ON findings(repo,severity);
CREATE INDEX IF NOT EXISTS findings_turn ON findings(turn_id);
CREATE TABLE IF NOT EXISTS artifacts (
    sha256 TEXT PRIMARY KEY, media_type TEXT NOT NULL, bytes BLOB NOT NULL,
    created_at INTEGER NOT NULL DEFAULT(unixepoch())
) STRICT;
CREATE TABLE IF NOT EXISTS check_cache (key TEXT PRIMARY KEY, checked_at INTEGER NOT NULL DEFAULT(unixepoch())) STRICT;
CREATE TABLE IF NOT EXISTS leases (
    worktree_key TEXT PRIMARY KEY, run_id TEXT UNIQUE NOT NULL REFERENCES runs,
    worker_id TEXT NOT NULL REFERENCES workers, token TEXT UNIQUE NOT NULL,
    acquired_at INTEGER NOT NULL, expires_at INTEGER NOT NULL CHECK(expires_at>acquired_at)
) STRICT;
CREATE INDEX IF NOT EXISTS leases_expires ON leases(expires_at);
CREATE INDEX IF NOT EXISTS leases_worker ON leases(worker_id);
CREATE TABLE IF NOT EXISTS intake_dedupe (
    fingerprint TEXT PRIMARY KEY, source TEXT NOT NULL, repo TEXT NOT NULL,
    first_seen_at INTEGER NOT NULL DEFAULT(unixepoch()), last_seen_at INTEGER NOT NULL DEFAULT(unixepoch()),
    occurrences INTEGER NOT NULL DEFAULT 1, last_run_id TEXT REFERENCES runs,
    actionability_score INTEGER NOT NULL CHECK(actionability_score BETWEEN 0 AND 100)
) STRICT;
CREATE TABLE IF NOT EXISTS transcript_usage (
    turn_id TEXT PRIMARY KEY,
    run_id TEXT NOT NULL REFERENCES runs,
    repo TEXT NOT NULL,
    worker_id TEXT NOT NULL,
    cli TEXT NOT NULL,
    model TEXT NOT NULL,
    effort TEXT,
    cost_usd REAL NOT NULL DEFAULT 0 CHECK(cost_usd>=0),
    reported_cost_usd REAL CHECK(reported_cost_usd>=0),
    cache_creation_1h_tokens INTEGER NOT NULL DEFAULT 0 CHECK(cache_creation_1h_tokens>=0),
    speed TEXT,
    cache_savings_usd REAL NOT NULL DEFAULT 0 CHECK(cache_savings_usd>=0),
    fast_usd REAL NOT NULL DEFAULT 0 CHECK(fast_usd>=0),
    ultrafast_usd REAL NOT NULL DEFAULT 0 CHECK(ultrafast_usd>=0),
    input_tokens INTEGER NOT NULL DEFAULT 0 CHECK(input_tokens>=0),
    cached_input_tokens INTEGER NOT NULL DEFAULT 0 CHECK(cached_input_tokens BETWEEN 0 AND input_tokens),
    cache_write_tokens INTEGER NOT NULL DEFAULT 0 CHECK(cache_write_tokens>=0),
    output_tokens INTEGER NOT NULL DEFAULT 0 CHECK(output_tokens>=0),
    transcript_sha256 TEXT NOT NULL,
    created_at INTEGER NOT NULL DEFAULT(unixepoch())
) STRICT;
CREATE INDEX IF NOT EXISTS transcript_usage_created ON transcript_usage(created_at);
CREATE INDEX IF NOT EXISTS transcript_usage_run ON transcript_usage(run_id);
CREATE TABLE IF NOT EXISTS provider_instances (
    id TEXT PRIMARY KEY,
    provider TEXT NOT NULL,
    label TEXT NOT NULL,
    display_name TEXT,
    accent_color TEXT,
    auth_kind TEXT NOT NULL,
    account_fingerprint TEXT,
    display_identity TEXT,
    priority INTEGER NOT NULL DEFAULT 100,
    enabled INTEGER NOT NULL DEFAULT 1 CHECK(enabled IN (0, 1)),
    expires_at INTEGER,
    cooldown_until INTEGER,
    last_error TEXT,
    last_refreshed_at INTEGER,
    created_at INTEGER NOT NULL DEFAULT(unixepoch()),
    updated_at INTEGER NOT NULL DEFAULT(unixepoch())
) STRICT;
CREATE INDEX IF NOT EXISTS provider_instances_lookup ON provider_instances(provider, enabled, priority);
