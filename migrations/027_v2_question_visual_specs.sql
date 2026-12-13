-- Deterministic, model-selected reports_view visual specifications bound to immutable question versions.
-- Existing PNG visuals remain readable for historical quizzes.
CREATE TABLE IF NOT EXISTS question_version_visual_specs (
    question_version_id TEXT PRIMARY KEY REFERENCES question_versions(id) ON DELETE CASCADE,
    visual_spec_json TEXT NOT NULL,
    source_id TEXT,
    created_at BIGINT NOT NULL
);
CREATE INDEX IF NOT EXISTS question_version_visual_specs_by_source ON question_version_visual_specs(source_id) WHERE source_id IS NOT NULL;
