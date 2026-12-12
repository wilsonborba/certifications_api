-- Study.status is retention state. Quiz lifecycle is a separate owner decision.
ALTER TABLE quizzes ADD COLUMN lifecycle_status TEXT NOT NULL DEFAULT 'draft' CHECK(lifecycle_status IN ('draft','active','legacy_unclassified'));
ALTER TABLE quizzes ADD COLUMN finalized_version_id TEXT NOT NULL DEFAULT '';
ALTER TABLE quizzes ADD COLUMN finalized_at BIGINT;
-- Preserve old creator policy separately; a mutable origin label is not proof of disclosure.
ALTER TABLE quizzes ADD COLUMN legacy_creator_policy INTEGER NOT NULL DEFAULT 0 CHECK(legacy_creator_policy IN (0,1));
UPDATE quizzes SET legacy_creator_policy=1 WHERE origin='supplied_by_creator';
-- Publication and saved attempts are durable evidence of an already-used quiz.
-- An unpublished, unused legacy quiz is not silently treated as a fresh draft.
UPDATE quizzes SET lifecycle_status = CASE
    WHEN visibility='public' OR EXISTS(SELECT 1 FROM attempts a WHERE a.quiz_id=quizzes.id)
      OR EXISTS(SELECT 1 FROM quiz_version_questions membership WHERE membership.origin_quiz_id=quizzes.id AND membership.source_scope='reused_public_question_version')
    THEN 'active' ELSE 'legacy_unclassified' END;
UPDATE quizzes SET finalized_version_id=active_version_id WHERE lifecycle_status='active';
-- No historical finalization/answer-exposure timestamp is fabricated.
CREATE TABLE IF NOT EXISTS quiz_answer_knowledge (
    actor_id TEXT NOT NULL CHECK(actor_id<>''),
    quiz_id TEXT NOT NULL REFERENCES quizzes(id) ON DELETE CASCADE,
    recorded_at BIGINT NOT NULL CHECK(recorded_at>=0),
    reason TEXT NOT NULL CHECK(reason IN ('manual_answer','confirmed_import','explicit_reveal','exact_version_exposure')),
    question_version_id TEXT REFERENCES question_versions(id) ON DELETE SET NULL,
    PRIMARY KEY(actor_id,quiz_id)
);
CREATE INDEX IF NOT EXISTS quiz_answer_knowledge_by_quiz ON quiz_answer_knowledge(quiz_id,actor_id);
-- Exact immutable versions disclosed in advance. Normal submitted results are
-- intentionally excluded, so approved review and retakes do not create exposure.
CREATE TABLE IF NOT EXISTS question_answer_knowledge (
 actor_id TEXT NOT NULL CHECK(actor_id<>''),
 question_version_id TEXT NOT NULL REFERENCES question_versions(id) ON DELETE CASCADE,
 recorded_at BIGINT NOT NULL CHECK(recorded_at>=0),
 reason TEXT NOT NULL CHECK(reason IN ('manual_answer','confirmed_import','explicit_reveal')),
 PRIMARY KEY(actor_id,question_version_id)
);
CREATE INDEX IF NOT EXISTS question_answer_knowledge_by_version ON question_answer_knowledge(question_version_id,actor_id);
-- Historical origin labels were administrator-mutable. They do not backfill
-- advance disclosure or immutable-version manual-authorship evidence.
-- Old attempts keep an explicit unknown snapshot; new code records observed
-- knowledge under the same quiz lock used by reveal, start and submission.
ALTER TABLE attempts ADD COLUMN answer_knowledge_at_start TEXT NOT NULL DEFAULT 'legacy_unknown' CHECK(answer_knowledge_at_start IN ('legacy_unknown','no_recorded_exposure','known_answers'));
ALTER TABLE attempts ADD COLUMN answer_knowledge_at_completion TEXT CHECK(answer_knowledge_at_completion IN ('legacy_unknown','no_recorded_exposure','known_answers'));

CREATE INDEX IF NOT EXISTS generation_jobs_by_study_status ON generation_jobs(study_id,status);
