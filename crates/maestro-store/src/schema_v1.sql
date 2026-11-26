CREATE TABLE IF NOT EXISTS meta (
  key   TEXT PRIMARY KEY,
  value TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS events (
  seq        INTEGER PRIMARY KEY AUTOINCREMENT,
  ts_ms      INTEGER NOT NULL,
  profile    TEXT NOT NULL CHECK (profile IN ('work', 'personal')),
  project_id TEXT NOT NULL,
  job_id     TEXT,
  step_id    TEXT,
  kind       TEXT NOT NULL,
  payload    TEXT NOT NULL CHECK (json_valid(payload))
);

CREATE INDEX IF NOT EXISTS events_project_seq ON events(project_id, seq);

CREATE TRIGGER IF NOT EXISTS events_no_update
BEFORE UPDATE ON events
BEGIN
  SELECT RAISE(ABORT, 'events are append-only');
END;

CREATE TRIGGER IF NOT EXISTS events_no_delete
BEFORE DELETE ON events
BEGIN
  SELECT RAISE(ABORT, 'events are append-only');
END;

CREATE TABLE IF NOT EXISTS jobs (
  job_id     TEXT PRIMARY KEY,
  project_id TEXT NOT NULL,
  workflow   TEXT NOT NULL,
  status     TEXT NOT NULL CHECK (status IN ('queued', 'running', 'waiting_approval', 'verifying', 'done', 'blocked', 'cancelled')),
  created_ms INTEGER NOT NULL,
  updated_ms INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS agent_sessions (
  agent       TEXT NOT NULL CHECK (agent IN ('claude', 'agy')),
  external_id TEXT NOT NULL,
  project_id  TEXT NOT NULL,
  job_id      TEXT NOT NULL,
  step_id     TEXT NOT NULL,
  model       TEXT NOT NULL,
  created_ms  INTEGER NOT NULL,
  PRIMARY KEY (agent, external_id)
);
