-- Once claimed for cleanup, an upload can never become ready.
ALTER TABLE items ADD COLUMN cleanup_requested INTEGER NOT NULL DEFAULT 0;
