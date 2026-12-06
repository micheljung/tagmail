-- posted: a flush sent the op, so the server may hold it even if its
-- answer was lost; a discard must then delete it there. Rows from before
-- this column may have been sent.
ALTER TABLE intent ADD COLUMN posted INTEGER NOT NULL DEFAULT 0;
UPDATE intent SET posted = 1;
