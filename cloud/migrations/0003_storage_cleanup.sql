ALTER TABLE items ADD COLUMN thumb_requested INTEGER NOT NULL DEFAULT 0;

CREATE TABLE storage_cleanup (
  object_key TEXT PRIMARY KEY,
  due_at INTEGER NOT NULL
);
CREATE INDEX storage_cleanup_due ON storage_cleanup (due_at, object_key);
