ALTER TABLE analysis ADD COLUMN submission_json TEXT;
ALTER TABLE execution_attempt ADD COLUMN slot_offset INTEGER NOT NULL DEFAULT 0;
DROP INDEX queued_attempt_priority;
CREATE INDEX queued_attempt_priority ON execution_attempt(promoted_order DESC, COALESCE(dispatch_order,queue_order),slot_offset) WHERE status='queued';
DROP TRIGGER queue_revision_update;
CREATE TRIGGER queue_revision_update AFTER UPDATE OF status,promoted_order,dispatch_order,slot_offset ON execution_attempt
WHEN (OLD.status='queued') != (NEW.status='queued') OR
     (NEW.status='queued' AND (NEW.promoted_order!=OLD.promoted_order OR NEW.dispatch_order IS NOT OLD.dispatch_order OR NEW.slot_offset!=OLD.slot_offset))
BEGIN UPDATE worker_state SET queue_revision=queue_revision+1 WHERE id=1; END;
PRAGMA user_version=6;
