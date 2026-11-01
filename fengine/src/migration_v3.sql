ALTER TABLE execution_attempt ADD COLUMN workspace_path TEXT;
ALTER TABLE execution_attempt ADD COLUMN workspace_identity_json TEXT;
ALTER TABLE analysis ADD COLUMN analysis_profile TEXT NOT NULL DEFAULT 'basic';
PRAGMA user_version=3;
