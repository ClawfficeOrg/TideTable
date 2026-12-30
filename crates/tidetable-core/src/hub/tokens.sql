CREATE TABLE IF NOT EXISTS machine_tokens (
    id TEXT PRIMARY KEY,
    prefix TEXT UNIQUE NOT NULL,
    hash TEXT NOT NULL,
    slugs TEXT NOT NULL DEFAULT '[]',
    scopes TEXT NOT NULL DEFAULT '[]',
    expires_at TEXT,
    revoked INTEGER NOT NULL DEFAULT 0,
    created_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_machine_tokens_prefix ON machine_tokens (prefix);
