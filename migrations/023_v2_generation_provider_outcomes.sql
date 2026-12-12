-- Keep each bounded provider phase distinct; no question or source content.
ALTER TABLE generation_jobs ADD COLUMN IF NOT EXISTS cortex_status TEXT NOT NULL DEFAULT '' CHECK (length(cortex_status) <= 32);
ALTER TABLE generation_jobs ADD COLUMN IF NOT EXISTS cortex_correction_session_id TEXT NOT NULL DEFAULT '' CHECK (length(cortex_correction_session_id) <= 256);
ALTER TABLE generation_jobs ADD COLUMN IF NOT EXISTS cortex_correction_output_id TEXT NOT NULL DEFAULT '' CHECK (length(cortex_correction_output_id) <= 256);
ALTER TABLE generation_jobs ADD COLUMN IF NOT EXISTS cortex_correction_status TEXT NOT NULL DEFAULT '' CHECK (length(cortex_correction_status) <= 32);
