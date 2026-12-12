# Quiz lifecycle and advance answer knowledge (2.2.0)

Study status describes retention. `quiz_lifecycle` describes whether its quiz can
change. Saving questions retains a study without finishing the quiz. Drafts allow
AI, manual and blind reuse composition; an explicit finish freezes the current
immutable membership. Visibility remains a separate owner choice.

## Owned contracts

Study detail/history retain their existing envelope and add these fields to each
StudySummary: `quiz_lifecycle` (`draft`, `active`, `legacy_unclassified`), nullable
`quiz_version_id`, `can_edit`, `can_finalize`, `can_adopt_draft`, `can_publish`, and
`answer_knowledge_known`. Capabilities are owner-scoped; publication still checks
current source permissions and visual provenance when requested. The history
page obtains capabilities in one batched owner-filtered query.

An owned unexpired study without a quiz is draft/editable, with no version and no
finish/adoption/publication capability. `Study.status` is never an editing proxy.

- POST `/studies/{study_id}/draft-adoption`: required
  `expected_quiz_version_id` (string, or explicit null for an empty legacy quiz).
  The owner explicitly continues an ambiguous legacy draft.
- POST `/studies/{study_id}/finalization`: required
  `expected_quiz_version_id` matching the current nonempty version. This freezes
  content while retaining its existing visibility. No attempt is created.
- Both return QuizLifecycle: `quiz_id`, nullable `quiz_version_id`,
  `quiz_lifecycle`, `visibility`, `can_edit`, `can_finalize`, `can_adopt_draft`,
  `can_publish`, `answer_knowledge_known`.
- POST `/studies/{study_id}/questions/{question_id}/answer-reveal`: required
  `expected_version_id` and `acknowledge_practice_only: true`. Returns the plain
  selected AuthorQuestion only after committing durable disclosure evidence.
- Existing POST `/studies/{study_id}/publication` accepts optional
  `expected_quiz_version_id`. A draft may explicitly finish and publish together.
  An active private quiz may publish the same frozen content by omitting title
  and tags; supplying either on an active quiz is rejected.
- Existing GET composition `?view=preview` remains answer-neutral. Legacy full
  answer GETs require already established advance knowledge, otherwise 428
  `answer_reveal_confirmation_required`; they do not silently impose consent.
  Actual returned immutable versions are recorded before key bytes are returned.

The shared gateway already authorizes ordinary authenticated GET/POST
`/studies/*`; these endpoints need no expanded service credential or permissions.

## Errors and intent

409 `quiz_not_editable`, `quiz_version_changed`, `question_version_changed`,
`generation_in_progress`, or `immutable_quiz_metadata` rejects a conflicting
operation. 422 `empty_quiz` or `practice_acknowledgement_required` identifies an
invalid confirmation. Unauthorized/missing/expired resources retain existing
401/403/404/410 behavior. New attempt start on a draft is 409
`quiz_not_finalized`. No GET opens an attempt, finishes a draft, or creates a quiz.

Assessment generation completion offers explicit Finish-and-take, followed by
existing Start consent. Authoring completion opens neutral draft composition.
A legacy null intent offers a neutral choice. Finishing privately does not
promise a certificate; public publication and all other accepted conditions
remain explicit. Area 20 (`59dd7801b0a84882af9aa2ae512ec710`) checks current public
visibility and a completed factual result, without a score/pass threshold. This
release adds no visibility-at-start rule.

## Proven knowledge and transactions

`quiz_answer_knowledge` is sticky for actor plus quiz. Manual supplied answers,
confirmed imports and explicit draft key disclosure establish practice-only
knowledge. `question_answer_knowledge` records the exact immutable versions
proven disclosed in advance or manually supplied. Copying a proven version into
a different quiz cannot reset that actor's knowledge. Other actors, related
versions, similar text and merely owning a quiz are not evidence. Normal
post-submission results review never populates either ledger and approved
retakes keep their existing behavior.

Study content writers/finalization lock study then quiz. Key projection/reveal
and attempt start/completion lock their quiz then the relevant immutable question
versions in ascending ID order. This also serializes disclosure in another draft
against completion of an attempt using the same pinned version. Manual SQL
membership/version/knowledge commit together; failed new documents are
compensated. Active content changes are rejected across manual, reuse, CSV,
generation and visual writes. Successful existing visual receipt replay remains
idempotent without changing content.

New attempts record `answer_knowledge_at_start`; completion records a durable
snapshot including proven exposure to its pinned membership. Known-answer
attempts cannot issue a new certificate (403 `answer_knowledge_practice_only`),
including administrator callers. Existing certificate records, including revoked
ones, are returned after owner authorization before evaluating new eligibility.
Completed normal results remain readable. Historical completed attempts keep
`legacy_unknown`; only knowable earlier policy and positive authorship evidence
apply, never an invented historical exposure timestamp.

## Migration and recovery

Explicitly apply `024_v2_quiz_lifecycle_answer_knowledge.sql` through the numbered
migration runner before activation, with generation workers quiesced. No startup
migration is introduced. Public quizzes, quizzes with saved attempts, and
withdrawn source quizzes positively evidenced by immutable
`reused_public_question_version` origin membership become active. Unused private
legacy quizzes remain `legacy_unclassified` until owner Continue draft or Finish.
No historical finalization timestamp is invented. Historical administrator-mutable origin labels create no exposure evidence.
A separate legacy_creator_policy flag preserves the previously applicable creator
practice restriction without claiming an advance disclosure or transferring it
to another quiz. All new manual/reveal writes persist exact immutable-version
proof; historical uncertainty is not a fabricated timestamp. Versions, attempts, retention and previously issued certificates survive.

Take the normal private database/ledger backup before applying. Preserve 024 and
both knowledge tables after activation. There is no destructive down migration.
A binary rollback to an older writer cannot enforce these new invariants: use a
forward fix, or keep writes unavailable while restoring an approved compatible
service. Do not drop ledgers, reset production data, or restore a pre-migration
backup over subsequent owner activity without an explicit recovery decision.

The isolated PostgreSQL test uses only `certifications_api_test`, the dedicated
`certifications_api_app` fixture role, and private Unix socket
`/run/user/1000/cert-life-pg`; it refuses a different target. It verifies legacy
classification, null historical timestamps, real row-lock blocking, exact-version
and actor isolation, and cross-quiz reveal versus attempt completion. It contains
only synthetic local fixture records, never production account data.
