-- The server's personal NAMESPACE prefix as last seen by sync; NULL when
-- it is unknown or the server reports none.
ALTER TABLE account ADD COLUMN personal_namespace TEXT;
