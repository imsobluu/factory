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
