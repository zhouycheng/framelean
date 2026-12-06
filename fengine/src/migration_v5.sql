ALTER TABLE execution_attempt ADD COLUMN dispatch_order INTEGER;
ALTER TABLE worker_state ADD COLUMN queue_revision INTEGER NOT NULL DEFAULT 0;
DROP INDEX queued_attempt_priority;
CREATE INDEX queued_attempt_priority ON execution_attempt(promoted_order DESC, COALESCE(dispatch_order,queue_order)) WHERE status='queued';

CREATE TRIGGER queue_revision_insert AFTER INSERT ON execution_attempt WHEN NEW.status='queued'
BEGIN UPDATE worker_state SET queue_revision=queue_revision+1 WHERE id=1; END;
CREATE TRIGGER queue_revision_update AFTER UPDATE OF status,promoted_order,dispatch_order ON execution_attempt
WHEN (OLD.status='queued') != (NEW.status='queued') OR
     (NEW.status='queued' AND (NEW.promoted_order!=OLD.promoted_order OR NEW.dispatch_order IS NOT OLD.dispatch_order))
BEGIN UPDATE worker_state SET queue_revision=queue_revision+1 WHERE id=1; END;
PRAGMA user_version=5;
