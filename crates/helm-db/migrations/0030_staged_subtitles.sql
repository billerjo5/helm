-- Keep SRT text out of routine file listings, queue queries and media exports.
CREATE TABLE staged_subtitles (
    file_id TEXT PRIMARY KEY REFERENCES media_files(id) ON DELETE CASCADE,
    payload TEXT NOT NULL
);

-- An event is assigned on stage/restage and cleared on every terminal verdict.
-- A restage writes its optional new batch in the same transaction as the event.
CREATE TRIGGER clear_staged_subtitles AFTER UPDATE OF staged_event_id ON media_files
BEGIN
    DELETE FROM staged_subtitles WHERE file_id = NEW.id;
END;
