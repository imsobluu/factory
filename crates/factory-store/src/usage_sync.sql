-- Usage-only snapshots. No imported sessions enter the work queue, budget or run tables.
CREATE TABLE IF NOT EXISTS usage_imports (
    source TEXT NOT NULL,
    day INTEGER NOT NULL,
    digest TEXT NOT NULL,
    events BLOB NOT NULL,
    updated_at INTEGER NOT NULL DEFAULT(unixepoch()),
    PRIMARY KEY (source, day)
) STRICT;
CREATE TABLE IF NOT EXISTS usage_pricing (
    key TEXT PRIMARY KEY CHECK(key IN ('catalog', 'settings')),
    data BLOB NOT NULL,
    updated_at INTEGER NOT NULL DEFAULT(unixepoch())
) STRICT;

-- A scanner can refresh metadata but never replace an operator's override.
CREATE TABLE IF NOT EXISTS usage_profiles (
    source TEXT NOT NULL,
    profile_id TEXT NOT NULL,
    details TEXT NOT NULL,
    last_identity TEXT,
    last_seen_at INTEGER NOT NULL DEFAULT(unixepoch()),
    active INTEGER NOT NULL DEFAULT 1 CHECK(active IN (0, 1)),
    mode TEXT NOT NULL DEFAULT 'auto' CHECK(mode IN ('auto','manual','unmapped')),
    manual_id TEXT REFERENCES provider_instances(id) ON DELETE SET NULL,
    PRIMARY KEY(source, profile_id),
    UNIQUE(source, manual_id)
) STRICT;

-- Keep the original event blob readable by an older coordinator during a
-- rollback. A different snapshot digest invalidates the parallel attribution.
CREATE TABLE IF NOT EXISTS usage_attribution (
    source TEXT NOT NULL,
    day INTEGER NOT NULL,
    digest TEXT NOT NULL,
    assignments BLOB NOT NULL,
    PRIMARY KEY(source, day),
    FOREIGN KEY(source, day) REFERENCES usage_imports(source, day) ON DELETE CASCADE
) STRICT;
