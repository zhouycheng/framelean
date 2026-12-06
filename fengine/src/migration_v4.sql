ALTER TABLE execution_attempt ADD COLUMN promoted_order INTEGER NOT NULL DEFAULT 0;
CREATE INDEX queued_attempt_priority ON execution_attempt(promoted_order DESC, queue_order) WHERE status='queued';
PRAGMA user_version=4;
