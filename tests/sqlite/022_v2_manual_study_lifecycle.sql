-- Repair only still-draft, owned, durably populated creator quizzes.
-- Explicitly expired/discarded studies stay expired. No question or source content changes.
UPDATE studies SET status='active', expires_at=NULL
WHERE status='draft' AND EXISTS (
 SELECT 1 FROM quizzes q
 WHERE q.id=studies.quiz_id AND q.study_id=studies.id AND q.owner_id=studies.owner_id
   AND q.origin='supplied_by_creator' AND q.active_version_id<>''
   AND EXISTS (SELECT 1 FROM quiz_version_questions membership WHERE membership.quiz_version_id=q.active_version_id)
);
