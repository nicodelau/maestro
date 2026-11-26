ALTER TABLE jobs ADD COLUMN runner_pid INTEGER;
ALTER TABLE jobs ADD COLUMN heartbeat_ms INTEGER;

CREATE TABLE job_steps (
  job_id TEXT NOT NULL REFERENCES jobs(job_id),
  step_id TEXT NOT NULL,
  status TEXT NOT NULL CHECK (status IN ('queued','running','waiting_approval','verifying','done','blocked','cancelled')),
  skipped INTEGER NOT NULL DEFAULT 0,
  attempt INTEGER NOT NULL DEFAULT 0,
  agent TEXT,
  model TEXT,
  tokens_total INTEGER NOT NULL DEFAULT 0,
  updated_ms INTEGER NOT NULL,
  PRIMARY KEY (job_id, step_id)
);

CREATE TABLE approvals (
  approval_id TEXT PRIMARY KEY,
  job_id TEXT NOT NULL REFERENCES jobs(job_id),
  step_id TEXT NOT NULL,
  summary TEXT NOT NULL CHECK (length(summary) <= 200),
  status TEXT NOT NULL CHECK (status IN ('pending','approved','rejected')),
  created_ms INTEGER NOT NULL,
  resolved_ms INTEGER
);

CREATE TABLE job_controls (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  job_id TEXT NOT NULL REFERENCES jobs(job_id),
  kind TEXT NOT NULL CHECK (kind IN ('cancel','approve','reject')),
  approval_id TEXT,
  origin TEXT NOT NULL CHECK (origin IN ('tui','cli','signal')),
  requested_ms INTEGER NOT NULL,
  consumed_ms INTEGER
);

CREATE TABLE idempotency (
  project_id TEXT NOT NULL,
  key_sha256 TEXT NOT NULL,
  job_id TEXT NOT NULL,
  step_id TEXT NOT NULL,
  status TEXT NOT NULL CHECK (status IN ('started','done')),
  created_ms INTEGER NOT NULL,
  done_ms INTEGER,
  PRIMARY KEY (project_id, key_sha256)
);

UPDATE meta SET value = '2' WHERE key = 'schema_version';
