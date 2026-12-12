-- Finite generated PNGs keep their original immutable source/template identity.
-- Existing assets remain readable; unknown historical provenance stays NULL.
ALTER TABLE question_visuals ADD COLUMN IF NOT EXISTS generated_source_id TEXT;
ALTER TABLE question_visuals ADD COLUMN IF NOT EXISTS source_material_sha256 TEXT CHECK(source_material_sha256 IS NULL OR LENGTH(source_material_sha256)=64);
ALTER TABLE question_visuals ADD COLUMN IF NOT EXISTS source_visual_ref TEXT;
ALTER TABLE question_visuals ADD COLUMN IF NOT EXISTS renderer_template TEXT;
ALTER TABLE question_visuals ADD COLUMN IF NOT EXISTS renderer_version BIGINT CHECK(renderer_version IS NULL OR renderer_version>0);
CREATE INDEX IF NOT EXISTS question_visuals_by_generated_source ON question_visuals(generated_source_id) WHERE generated_source_id IS NOT NULL;
