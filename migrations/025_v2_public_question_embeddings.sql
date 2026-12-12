-- The DB administrator must enable the already available vector extension in
-- this database. The ordinary application role does not gain new privileges.
DO $$ BEGIN
    IF NOT EXISTS (SELECT 1 FROM pg_extension WHERE extname = 'vector') THEN
        RAISE EXCEPTION 'Migration025 requires the database administrator to enable extension vector first';
    END IF;
END $$;

ALTER TABLE public_question_search
    ADD COLUMN IF NOT EXISTS semantic_title TEXT NOT NULL DEFAULT '',
    ADD COLUMN IF NOT EXISTS semantic_body TEXT NOT NULL DEFAULT '',
    ADD COLUMN IF NOT EXISTS semantic_hash TEXT NOT NULL DEFAULT '';

CREATE TABLE IF NOT EXISTS public_question_embeddings (
    question_version_id TEXT NOT NULL,
    model_version TEXT NOT NULL CHECK (length(model_version) BETWEEN 1 AND 128),
    source_hash TEXT NOT NULL CHECK (length(source_hash) = 64),
    embedding vector(768),
    status TEXT NOT NULL DEFAULT 'pending'
        CHECK (status IN ('pending', 'processing', 'ready', 'failed')),
    claim_id TEXT NOT NULL DEFAULT '',
    lease_until BIGINT NOT NULL DEFAULT 0,
    retry_at BIGINT NOT NULL DEFAULT 0,
    updated_at BIGINT NOT NULL DEFAULT 0,
    PRIMARY KEY (question_version_id, model_version),
    FOREIGN KEY (question_version_id)
        REFERENCES question_versions(id) ON DELETE CASCADE,
    CHECK (status <> 'ready' OR embedding IS NOT NULL)
);
CREATE INDEX IF NOT EXISTS public_question_embeddings_cosine
    ON public_question_embeddings USING hnsw (embedding vector_cosine_ops)
    WHERE embedding IS NOT NULL;
CREATE INDEX IF NOT EXISTS public_question_embeddings_pending
    ON public_question_embeddings(model_version, status, retry_at, lease_until);
