-- Structured troubleshooting fields (JSON array of {key, value}) and the local
-- path an event concerns. Existing rows keep NULL and read as empty.
ALTER TABLE events ADD COLUMN fields TEXT;
ALTER TABLE events ADD COLUMN path TEXT;
