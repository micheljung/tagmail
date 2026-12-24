-- The owner's display order; ties fall back to the id.
ALTER TABLE account ADD COLUMN position INTEGER NOT NULL DEFAULT 0;
UPDATE account SET position = id;
