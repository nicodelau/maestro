ALTER TABLE jobs ADD COLUMN ticket_key TEXT;
ALTER TABLE jobs ADD COLUMN repos TEXT;
ALTER TABLE jobs ADD COLUMN cwd_repo TEXT;
ALTER TABLE jobs ADD COLUMN repo_paths TEXT;

CREATE INDEX IF NOT EXISTS jobs_ticket_key ON jobs(ticket_key);

CREATE TABLE IF NOT EXISTS repo_locks (
  repo_path TEXT PRIMARY KEY,
  repo_name TEXT NOT NULL,
  job_id TEXT NOT NULL REFERENCES jobs(job_id),
  project_id TEXT NOT NULL,
  ticket_key TEXT,
  acquired_ms INTEGER NOT NULL
);

UPDATE meta SET value = '3' WHERE key = 'schema_version';
