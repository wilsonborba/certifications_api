-- Explicit provisioning of the shipped document contracts. Never run at startup.
-- Existing published definitions are immutable; description text is not a type rule.
DO $$
BEGIN
  IF EXISTS (
    SELECT 1 FROM schema_versions
    WHERE (schema_name,version) IN (('question-v2',2),('estimation-stats-v1',1),('attempt-stats-v1',1))
      AND status <> 'published'
  ) THEN RAISE EXCEPTION 'builtin_schema_mismatch: existing contract is not published'; END IF;
  IF EXISTS (
WITH expected(schema_name, version, field_path, field_type, is_required) AS (VALUES
    ('question-v2', 2, 'prompt', 'string', 1),
    ('question-v2', 2, 'alternatives', 'array', 1),
    ('question-v2', 2, 'correct_id', 'string', 1),
    ('question-v2', 2, 'explanation', 'string', 1),
    ('question-v2', 2, 'citation_ref', 'string', 1),
    ('question-v2', 2, 'visual_ids', 'array', 1),
    ('estimation-stats-v1', 1, 'operation_kind', 'string', 1),
    ('estimation-stats-v1', 1, 'language', 'string', 1),
    ('estimation-stats-v1', 1, 'source_count', 'integer', 1),
    ('estimation-stats-v1', 1, 'total_bytes', 'integer', 1),
    ('estimation-stats-v1', 1, 'question_count', 'integer', 1),
    ('estimation-stats-v1', 1, 'wait_ms', 'integer', 1),
    ('estimation-stats-v1', 1, 'process_ms', 'integer', 1),
    ('estimation-stats-v1', 1, 'estimated_ms', 'integer', 0),
    ('estimation-stats-v1', 1, 'error_ms', 'integer', 0),
    ('attempt-stats-v1', 1, 'score_correct', 'integer', 1),
    ('attempt-stats-v1', 1, 'score_total', 'integer', 1),
    ('attempt-stats-v1', 1, 'completeness', 'string', 1)
), existing AS (
    SELECT f.schema_name,f.version,f.field_path,f.field_type,f.is_required
    FROM schema_fields f
    WHERE (f.schema_name,f.version) IN (('question-v2',2),('estimation-stats-v1',1),('attempt-stats-v1',1))
  ), required_existing AS (
    SELECT e.* FROM expected e JOIN schema_versions v ON v.schema_name=e.schema_name AND v.version=e.version
  )
  SELECT 1 FROM (
    (SELECT * FROM existing EXCEPT SELECT * FROM required_existing)
    UNION ALL
    (SELECT * FROM required_existing EXCEPT SELECT * FROM existing)
  ) difference
  ) THEN RAISE EXCEPTION 'builtin_schema_mismatch: existing fields differ from the shipped contract'; END IF;
END $$;
INSERT INTO schema_versions(schema_name,version,status,description,created_at,published_at)
SELECT name,version,'published','Shipped document contract',CAST(EXTRACT(EPOCH FROM CURRENT_TIMESTAMP) AS BIGINT),CAST(EXTRACT(EPOCH FROM CURRENT_TIMESTAMP) AS BIGINT)
FROM (VALUES ('question-v2',2),('estimation-stats-v1',1),('attempt-stats-v1',1)) versions(name,version)
ON CONFLICT(schema_name,version) DO NOTHING;
WITH expected(schema_name, version, field_path, field_type, is_required) AS (VALUES
    ('question-v2', 2, 'prompt', 'string', 1),
    ('question-v2', 2, 'alternatives', 'array', 1),
    ('question-v2', 2, 'correct_id', 'string', 1),
    ('question-v2', 2, 'explanation', 'string', 1),
    ('question-v2', 2, 'citation_ref', 'string', 1),
    ('question-v2', 2, 'visual_ids', 'array', 1),
    ('estimation-stats-v1', 1, 'operation_kind', 'string', 1),
    ('estimation-stats-v1', 1, 'language', 'string', 1),
    ('estimation-stats-v1', 1, 'source_count', 'integer', 1),
    ('estimation-stats-v1', 1, 'total_bytes', 'integer', 1),
    ('estimation-stats-v1', 1, 'question_count', 'integer', 1),
    ('estimation-stats-v1', 1, 'wait_ms', 'integer', 1),
    ('estimation-stats-v1', 1, 'process_ms', 'integer', 1),
    ('estimation-stats-v1', 1, 'estimated_ms', 'integer', 0),
    ('estimation-stats-v1', 1, 'error_ms', 'integer', 0),
    ('attempt-stats-v1', 1, 'score_correct', 'integer', 1),
    ('attempt-stats-v1', 1, 'score_total', 'integer', 1),
    ('attempt-stats-v1', 1, 'completeness', 'string', 1)
)
INSERT INTO schema_fields(schema_name,version,field_path,field_type,is_required,description)
SELECT schema_name,version,field_path,field_type,is_required,'' FROM expected
ON CONFLICT(schema_name,version,field_path) DO NOTHING;
