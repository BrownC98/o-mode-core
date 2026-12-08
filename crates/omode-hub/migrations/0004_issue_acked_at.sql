ALTER TABLE issues ADD COLUMN acked_at TEXT;

-- Backfill existing closed issues so historical completed issues do not flood the new-done section.
UPDATE issues
SET acked_at = COALESCE(closed_at, updated_at)
WHERE status = 'closed' AND acked_at IS NULL;
