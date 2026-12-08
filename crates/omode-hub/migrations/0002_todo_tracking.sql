ALTER TABLE todos ADD COLUMN phase TEXT;
ALTER TABLE todos ADD COLUMN progress_note TEXT;
ALTER TABLE todos ADD COLUMN steps_json TEXT;
ALTER TABLE todos ADD COLUMN summary TEXT;
ALTER TABLE todos ADD COLUMN evidence_json TEXT;
ALTER TABLE todos ADD COLUMN last_heartbeat TEXT;
ALTER TABLE todos ADD COLUMN liveness TEXT;

CREATE INDEX IF NOT EXISTS idx_todos_liveness ON todos(liveness);
