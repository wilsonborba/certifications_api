-- Existing jobs/assets remain readable. Unproven prior assets cannot be newly published.
ALTER TABLE question_visual_jobs ADD COLUMN IF NOT EXISTS source_id TEXT REFERENCES sources(id) ON DELETE SET NULL;
CREATE TABLE IF NOT EXISTS question_visual_report_sources (
    visual_id TEXT PRIMARY KEY REFERENCES question_visuals(id) ON DELETE CASCADE,
    source_id TEXT REFERENCES sources(id) ON DELETE SET NULL,
    source_external_ref TEXT NOT NULL CHECK(source_external_ref <> '')
);
