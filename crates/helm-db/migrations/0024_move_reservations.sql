-- A scan can see the published name before recovery updates the original row.
CREATE UNIQUE INDEX pending_library_destination ON media_files(quarantined_path)
    WHERE pending_move_json IS NOT NULL AND json_extract(pending_move_json,'$.index_move') IS NOT NULL;

CREATE TRIGGER protect_pending_library_destination BEFORE INSERT ON media_files
WHEN EXISTS (SELECT 1 FROM media_files WHERE pending_move_json IS NOT NULL
    AND json_extract(pending_move_json,'$.index_move') IS NOT NULL
    AND quarantined_path=NEW.abs_path)
BEGIN
    SELECT RAISE(ABORT, 'Destination reserved by library move');
END;
