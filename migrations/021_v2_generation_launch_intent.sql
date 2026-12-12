-- Additive navigation intent only; never an authority or scoring mode.
-- Legacy NULL remains unknown and requires an explicit UI choice.
ALTER TABLE generation_jobs ADD COLUMN IF NOT EXISTS launch_intent TEXT CHECK (launch_intent IS NULL OR launch_intent IN ('assessment','authoring'));
CREATE INDEX IF NOT EXISTS generation_jobs_by_owner_study ON generation_jobs(owner_id,study_id,queued_at DESC,id DESC);
