-- Historical jobs lack reliable launch evidence. Zero means unrecorded.
ALTER TABLE jobs ADD COLUMN script_launched INTEGER NOT NULL DEFAULT 0
    CHECK (script_launched IN (0, 1));
