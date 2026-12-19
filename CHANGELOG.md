# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [2.7.0] - 2026-12-20

### Added

- Add Rule 29 `GET /version` endpoint (no database query) returning `message.code = "version_retrieved"`, `data.app_id = "certifications"`, `data.version`, and ICT `data.deployed_at` (`+07:00`).
- Add `build.rs` reading `CERTIFICATIONS_DEPLOYED_AT` with a pure `std::time::SystemTime` UTC+7 ISO-8601 fallback.

## [2.6.0] - 2026-12-20

### Added

- Unify app downloads across `android`, `linux-x64`, `macos`, and `ios` with migration `028_v2_apple_app_releases.sql` widening `app_releases.platform` to `('android', 'linux-x64', 'macos', 'ios')`.
- Add `GET/HEAD /downloads/macos/development.zip` and `GET/HEAD /downloads/ios/manual.ipa` served by the same unified download handler as `android` and `linux-x64`.
- Add dynamic GitHub Releases fallback (`CERTIFICATIONS_GITHUB_RELEASES_URL`, 5-minute TTL cache, zero hardcoded versions/sizes/hashes) with SHA-256 extraction from asset `digest` or `SHA256SUMS`, `HEAD`/`GET`/`Range` streaming, and strict trusted-redirect validation.

### Changed

- Return unified metadata fields (`available`, `platform`, `version`, `build_number`, `sha256`, `size_bytes`, `download_url`, `filename`, `source`) on `GET /downloads/{platform}` for all 4 platforms while keeping existing `android` and `linux-x64` fields intact and preserving `macos-arm64`/`macos-x64` notarized routes.

## [2.5.0] - 2026-12-20

### Changed

- Remove `/me/` from Certifications operational routes (`GET /certificates`, `GET /quizzes/{quiz_id}/summary`) and unify quiz statistics into `GET /quizzes/{quiz_id}/statistics` with optional session verification (`200` public for anyone, `404` private for anonymous callers, `403` private for non-owner/non-admin callers, `200` restricted for owner/admin callers). Keep `GET,PUT /me/identity` strictly for holder profile and identity.
- Update upstream Reports client calls to `GET /projects/{project}/reports?readable=true`, `POST /render_jobs`, `GET /render_jobs/{job_id}`, and `DELETE /render_jobs/{job_id}`.
- Update upstream Annotations client calls to remove the `/me/` prefix (`/{kind}/{id}` and `/{kind}/{id}/content`).

## [2.4.0] - 2026-12-15

### Added

- Read approved Mac and iPhone/iPad installation-channel metadata from a bounded private release manifest, with explicit unconfigured and invalid states.
- Stream Mac ZIP bytes through fixed gateway paths using existing scoped FSM transport and terminal size/SHA-256/EOF verification. Preserve Android/Linux registration and activation unchanged.
- Accept only notarized Developer ID release attestations and approved official App Store or TestFlight iOS links; unsigned device and simulator artifacts remain QA-only.

## [2.3.3] - 2026-12-13

### Repository structure and asset layout

- Remove the tracked scratch dump `CONTEXT_CLAUDE_08_30.txt` from the repository.
- Move certificate logo and font files from root `assets/` into `lib/presentation/assets/`, and update embedded `include_bytes!` paths in `lib/domain/certificates.rs` and `lib/domain/generation_visuals/raster.rs`.
- Update `scripts/install_service.sh` source fingerprinting to rely on `lib` (which covers `lib/presentation/assets/`) and update `tests/install_service_dry_run.sh` asset fixture paths accordingly.

## [2.3.2] - 2026-12-13

### Studies filtering and summary card counts

- Fix `GET /studies` `status` filtering so `?status=draft` matches pre-generation study drafts (`studies.status = 'draft'`) and studies with a draft quiz (`quizzes.lifecycle_status = 'draft'`), and `?status=active` matches only studies whose quiz is finalized (`quizzes.lifecycle_status = 'active'`).
- Add additive batched card count fields to `StudySummary` (`source_count`, `question_count`, `ai_question_count`, `creator_question_count`, `attempt_count`) populated via grouped queries on `GET /studies` and `GET /studies/{id}` without N+1 queries.

## [2.3.1] - 2026-12-13

### Cortex `visual_spec` grounding and fallback reliability

- Remove legacy `cert-visual-v1:<hex>` candidate hash dumps from `generation_prompt`, add one concrete compact `visual_spec` JSON example, require human-readable `citation_ref` values, and instruct the model to include `visual_spec` for numeric comparisons, tables, trends, distributions, shares, and directed relationships.
- Add deterministic `GroundedSource -> visual_spec` synthesis (`synthesize_visual_spec_from_grounded_source` and multi-table `synthesize_visual_spec_for_question`) covering `layeredDag`/`flowchart`, `line` (temporal dimensions), `hbar` (categorical single-measure or prompt-targeted measure), `groupedBar` (compatible-scale multi-measure), and `table` (mixed-unit or multi-column), validated through `validate_and_normalize_visual_spec`.
- Extend Markdown table parsing (`GroundedSource::all_from_table_text`) to extract multiple bounded tables per document with section headings and stripped Markdown bold/code wrappers.
- Sanitize any leaked `cert-visual-` internal hash in `citation_ref` back to the human-readable source filename before persistence.

## [2.3.0] - 2026-12-13

### Model-selected deterministic question visuals

- Add numbered migration `027_v2_question_visual_specs.sql` (`question_version_visual_specs`) to store immutable, deterministic `reports_view` `visual_spec` JSON alongside question versions while keeping existing PNG `visuals` readable for older quizzes.
- Offer Cortex the curated `reports_view` visual allowlist (`bar`, `hbar`, `groupedBar`, `stackedBar`, `line`, `area`, `donut`, `table`, `layeredDag`, `flowchart`) with strict source-grounding and answer-neutrality rules, and enforce `visual_spec` invariance across language correction.
- Validate and normalize model-supplied `visual_spec` payloads deterministically (bounds, finiteness, URL rejection, answer-key leak rejection, 16 KiB size cap, and numeric grounding against local text, CSV, Markdown, and report sources), degrading invalid specs to text-only questions without failing the generation job.
- Harden structured table parsing for Markdown tables preceded by prose lines and formatted numbers (`$120,000`, `R$ 5,400.50`, `98.5%`, `1,234`).
- Expose optional `visual_spec` on `AuthorQuestionPreview`, `AuthorQuestion`, `TakingQuestion`, and `ReviewedQuestion`, and carry `visual_spec` across edited question versions.

### Authoring, catalog, and attempts

- Reject `POST /studies/{id}/questions/{qid}/answer-reveal` on reused public question versions (`reused_public_question_version`) with `409 Conflict` (`reused_question_immutable`) before recording any answer knowledge.
- Add `total` to `PublicQuestionPage` (`GET /catalog/questions`) for matching eligible public question versions across active search, language, and origin filters.
- Localize `AttemptView.monitoring_notice` for `en`, `pt`, and `th` from `?lang=` or `Accept-Language` with fallback to `en`.

## [2.2.1] - 2026-12-13

### Source-grounded question visuals

- Prepare bounded, neutral chart/table/relation PNG candidates from verified visible source rows, retaining labels, units, provenance and exact snapshot identity. Preserve text-only questions when no safe useful visual is available.
- Accept only exact server-offered visual references in the existing Thalis generation turn; model-provided values, styles and external URLs cannot enter question visuals.

- Persist immutable generated PNGs with numbered migration `026_v2_generated_visual_provenance.sql`; retain unknown historical provenance as NULL and preserve existing learner/archive routes.
- Capture Reports field/visual semantics with new snapshots and recheck permission, rows and meaning before artifact persistence. Legacy rows-only sources remain text-only.

### Authoring

- Retain the chosen manual study title in new quiz versions and saved history, preserving prior custom titles and immutable old snapshots.

## [2.2.0] - 2026-12-12

### Quiz lifecycle and eligibility

- Keep saved AI, manual and hybrid quizzes editable drafts until an explicit owner finish or publication decision. Finalized content is immutable; finishing privately and publishing remain separate choices.
- Add owner-scoped draft adoption, finalization, answer-reveal consent and affirmative study capabilities. Ambiguous unused legacy private quizzes require an explicit owner decision; known publication/reuse and attempt history remain finalized.
- Record permanent account-and-quiz answer knowledge before returning draft keys or saving supplied answers. Blind composition remains answer-neutral. Legacy full-answer clients must obtain explicit reveal consent when no prior answer knowledge is established.
- Snapshot answer knowledge under transaction locks for new attempts, preserving normal completed results review and previously issued certificates. Existing certificate public-visibility rules are unchanged.
- Apply numbered migration `024_v2_quiz_lifecycle_answer_knowledge.sql` explicitly before service activation. Preserve historical versions, attempts and certificates; do not drop the exposure ledger on rollback.

### Public question search

- Add pinned semantic retrieval for paraphrased public Active questions while preserving literal prompt, title and tag search during inference outages.
- Index only public display text with serial bounded inference, immutable model validation and privacy checks at dispatch, completion and serving. Withdrawn, private and Draft questions remain excluded even with stale vectors.
- Apply migration `025_v2_public_question_embeddings.sql` after the database administrator enables `vector`. Populate existing public content with the bounded, resumable search projection rebuild; no generation replay is involved.

## [2.1.3] - 2026-12-12

### Security

- Project only canonical choice IDs and text in public, learner, author and completed-review option arrays, removing legacy answer flags and arbitrary nested metadata without rewriting stored versions.
- Keep correct choices and explanations absent from pre-submission projections while preserving authorized author editing and completed attempt review.

### Authoring

- Add an answer-neutral owner composition list with `GET /studies/{id}/questions?view=preview` and an owner-scoped single-question read for explicit editing.
- Accept `expected_version_id` on question updates and reject a stale preview with 409 before writing another immutable version. Existing author list and update clients remain compatible.

## [2.1.2] - 2026-12-12

### 🐛 Bug Fixes

- *(generation)* Retain provider correlation for unusable responses (#38) ([`42ce0d2`](https://github.com/wilsonborba/certifications_api/commit/42ce0d2e9fbbe1763581e42c16dd6032911060d5))

### ⚙️ Miscellaneous Tasks

- *(gitflow)* Synchronize development with v2.1.1 ([`d6bf3f7`](https://github.com/wilsonborba/certifications_api/commit/d6bf3f7e35b455acda27aa80d073521737740183))
- *(gitflow)* Synchronize feature line with v2.1.1 ([`95aeb2a`](https://github.com/wilsonborba/certifications_api/commit/95aeb2af971a90154bd915d196a6add9cea965f3))
## [2.1.1] - 2026-12-12

### 🐛 Bug Fixes

- Reload owner certificate without issuing on attempt revisit ([`1f82aa1`](https://github.com/wilsonborba/certifications_api/commit/1f82aa1d10d16fabae8c48c7cd030c903f6c599e))
- Remove unused certificate route import ([`7ff1fdf`](https://github.com/wilsonborba/certifications_api/commit/7ff1fdfd3a857a6e57a41460658fa59de5f857bd))

### ⚙️ Miscellaneous Tasks

- *(gitflow)* Synchronize API v2.1.0 into development ([`f653d85`](https://github.com/wilsonborba/certifications_api/commit/f653d852aa50608732f414b99c962e9f614f22ca))
- *(gitflow)* Synchronize API v2.1.0 into feature/main ([`0b53aa8`](https://github.com/wilsonborba/certifications_api/commit/0b53aa8c414c39fb728fc423d59e1f6d82aac399))
- *(gitflow)* Integrate persisted attempt certificate lookup ([`e1cadba`](https://github.com/wilsonborba/certifications_api/commit/e1cadba510c578f2a20aa5bca5255d99005d113b))
- *(gitflow)* Promote certificate lookup and issuance retry ([`bdf8038`](https://github.com/wilsonborba/certifications_api/commit/bdf80380499f80e32af427cf4185eb304c807774))
- *(release)* Prepare Certifications API v2.1.1 ([`b7b647e`](https://github.com/wilsonborba/certifications_api/commit/b7b647e28b80a24d024de59203729587122e8ee3))
- *(gitflow)* Finalize clean certificate lookup build ([`d33cfd8`](https://github.com/wilsonborba/certifications_api/commit/d33cfd8c651cd8ce8bf2dc6ccde119ab5a134040))
- *(gitflow)* Promote final certificate API checks ([`ef39483`](https://github.com/wilsonborba/certifications_api/commit/ef39483d52fe8fec941b82fb16221e748b54bb99))
- *(release)* Finalize clean certificate lookup build ([`4e72621`](https://github.com/wilsonborba/certifications_api/commit/4e726215c9f067e0db504cce95cb5ab116375d44))
## [2.1.0] - 2026-12-12

### 🚀 Features

- *(lifecycle)* Preserve launch intent, manual work and earned certificates (#38) ([`a677563`](https://github.com/wilsonborba/certifications_api/commit/a677563c0987148068e930bef237c4c03a928b7c))

### 🧪 Testing

- *(lifecycle)* Verify PostgreSQL repair and queue compatibility (#38) ([`4535832`](https://github.com/wilsonborba/certifications_api/commit/45358322bd49e0031c42bec034cd40f44d58c4b4))

### ⚙️ Miscellaneous Tasks

- *(gitflow)* Synchronize Certifications API v2.0.0 into development ([`56f4d48`](https://github.com/wilsonborba/certifications_api/commit/56f4d48042a0e27cd85ce5d6f3842b803940cd5f))
- *(gitflow)* Synchronize Certifications API v2.0.0 into feature/main ([`d708b6e`](https://github.com/wilsonborba/certifications_api/commit/d708b6e104552d3fb5fbc4a4d4133a03a0c7ba32))
- *(gitflow)* Integrate reviewed lifecycle and certificate corrections ([`573eccd`](https://github.com/wilsonborba/certifications_api/commit/573eccd1ae8898a1186afc9ba3033690a23565f1))
- *(gitflow)* Promote Certifications API corrections to development ([`03d7fbc`](https://github.com/wilsonborba/certifications_api/commit/03d7fbc8c2cea8743902535d3097afa2672f22f8))
- *(release)* Promote Certifications API v2.1.0 to main ([`747002f`](https://github.com/wilsonborba/certifications_api/commit/747002fca4178866a99d58d8610da300c1796310))
## [2.0.0] - 2026-12-12

### 🚀 Features

- *(core)* Start Rust service foundation with settings, logs, health and SSE stream (#31) ([`5397fbe`](https://github.com/wilsonborba/certifications_api/commit/5397fbe426148ab9284394c96ea58eb9bbc311fc))
- *(storage)* Add normalized v2 PostgreSQL schema and CouchDB document guardrail (#32) ([`d46b251`](https://github.com/wilsonborba/certifications_api/commit/d46b2514dc18a8a69d47fdea5a1281d93b42bad1))
- *(auth)* Add gateway identity extractors and per-object ownership checks (#33) ([`59843df`](https://github.com/wilsonborba/certifications_api/commit/59843df91b9c001f62834ebfb7b8293bcc61b1a6))
- *(security)* Scan uploads with bounded clamscan and validate office containers (#36) ([`7c6b27b`](https://github.com/wilsonborba/certifications_api/commit/7c6b27bffb625100ce5ce0a0507d25a153d56eaa))
- *(studies)* Add studies, multi-source FSM uploads, prepared study reuse, and quota meter (#35) ([`b7674d0`](https://github.com/wilsonborba/certifications_api/commit/b7674d0b90baa158d3576feed5132b9e11cfaf7b))
- *(deletion)* Remove deleted content immediately with deferred FSM cleanup (#37) ([`a37fea8`](https://github.com/wilsonborba/certifications_api/commit/a37fea8940980ab73c0e8238985ebc4d173a1421))
- *(generation)* Add durable per-user generation queue on Cortex T0 Easy (#38) ([`67b82a0`](https://github.com/wilsonborba/certifications_api/commit/67b82a01c123f384008ca3e20ca7d55b5be3b1e8))
- *(estimates)* Add generation step timing, estimation statistics, and estimate endpoint (#39) ([`7b443c0`](https://github.com/wilsonborba/certifications_api/commit/7b443c0efb2e16e6e4a55b05f95a7aa3aa53c2c4))
- *(authoring)* Add question review, manual creation, CSV import, visual rendering, and origin guards (#40) ([`6100b83`](https://github.com/wilsonborba/certifications_api/commit/6100b835652f6470e75fb34d8e9a5ad6fb8dc764))
- *(catalog)* Add public discovery, quiz detail, tags, and restricted-report publication guard (#41) ([`0d1e8d5`](https://github.com/wilsonborba/certifications_api/commit/0d1e8d5c669f22853dc628172b555eb70b302f61))
- *(attempts)* Add version-locked attempts, grading, three-group stats, and deduplicated activity events (#42) ([`63d19fc`](https://github.com/wilsonborba/certifications_api/commit/63d19fc0ac81c0601cd7dafad4da6990248afb5d))
- *(certificates)* Add holder identity, idempotent issuance, FSM files, verification, and revocation (#44) ([`8f867a2`](https://github.com/wilsonborba/certifications_api/commit/8f867a2ca52816b66a383ac19a484ddf9500933b))
- *(admin)* Add admin settings, schema versions CRUD/publish/retire, and statistics routes (#45) ([`07b0fa8`](https://github.com/wilsonborba/certifications_api/commit/07b0fa8d27d8f938e0e2da024bdf2dd6472822e3))
- *(certifications)* Add statistics history routes ([`35684a7`](https://github.com/wilsonborba/certifications_api/commit/35684a709d7af29442e8beb83e20c7e9b6ab67f1))
- *(certifications_api#35)* Add multipart binary/audio uploads, Range content stream, and cheap preview metadata ([`475a637`](https://github.com/wilsonborba/certifications_api/commit/475a637d83809cf59ecc7a9376c3dbdd7a1fbcca))
- Add public question version reuse flow ([`2803170`](https://github.com/wilsonborba/certifications_api/commit/2803170737704a5324171276599e3c6e681e6f36))
- *(certifications)* Dispatch generation through temporary Cortex chats ([`7dda14c`](https://github.com/wilsonborba/certifications_api/commit/7dda14ca830710d742a14d4e44b7d44a7d8986e2))
- *(#35)* Add migration 010 for server-only source_provenance ([`511e7b7`](https://github.com/wilsonborba/certifications_api/commit/511e7b79a2d1d42ac4028029ac4b1fe51445e4e1))
- *(generation)* Bridge selected reports and media sources (#38) ([`bb92ad5`](https://github.com/wilsonborba/certifications_api/commit/bb92ad5d8c464275a0177cfb26a7684096f4f454))
- *(#35)* Add migration 010 for server-only source_provenance ([`a841e6a`](https://github.com/wilsonborba/certifications_api/commit/a841e6a2f88fca4957d6c27f97a4678e58038c75))
- *(#35)* Enforce canonical selection grammar and persist legacy provenance regression ([`b14fa20`](https://github.com/wilsonborba/certifications_api/commit/b14fa201700453c0330938bc330c5baf49c6e0eb))
- *(#35)* Align MAX_SELECTION_RANGES to 100 with Cortex #136 ([`d5962fb`](https://github.com/wilsonborba/certifications_api/commit/d5962fba03b4351a2968b8929d54748d7b2de660))
- *(certifications)* Integrate history and statistics (#43) ([`69c4196`](https://github.com/wilsonborba/certifications_api/commit/69c41966dace392e25b017e011e618a8ac4c24aa))
- *(catalog)* Add bounded search projection rebuild (#49) ([`32e5037`](https://github.com/wilsonborba/certifications_api/commit/32e5037db366d3989c14a92306ef479db01d4ba4))
- *(certifications)* Integrate explicit public question reuse (#49) ([`93e8a11`](https://github.com/wilsonborba/certifications_api/commit/93e8a1141ee5591937a97975005b7ec3b8c5d2ca))
- *(studies)* Persist normalized prepared study config in study_configs table (#35) ([`87c79de`](https://github.com/wilsonborba/certifications_api/commit/87c79deb77d0b306cb8ede11cad950411f86ab9c))
- *(studies)* Integrate durable prepared study configuration ([`19c442c`](https://github.com/wilsonborba/certifications_api/commit/19c442cc99ffcc5b95fb60969d0f8340e51c5849))
- Authorize private quiz statistics ([`60b90c1`](https://github.com/wilsonborba/certifications_api/commit/60b90c11eb1f3347e554ff929201c3a64a81c19f))
- Paginate and filter study history ([`4fc2ddc`](https://github.com/wilsonborba/certifications_api/commit/4fc2ddcd57ccfb2063e8d30780e1ea0a9cb70ff6))
- *(generation)* Integrate reviewed durable queue and source bridge (#38) ([`fa3090d`](https://github.com/wilsonborba/certifications_api/commit/fa3090dc3f80ed245eebe715031703cbad4e70b9))
- *(studies)* Add bounded source inspection stream ([`b9b80b6`](https://github.com/wilsonborba/certifications_api/commit/b9b80b64c05930ff560a0794375507aeac2dfbd3))
- *(studies)* Integrate reviewed optional source inspection stream (#48) ([`05344e6`](https://github.com/wilsonborba/certifications_api/commit/05344e650b79d8681ba2798855e1defa42fe923f))
- *(certificates)* Combine reviewed API analysis with certificate artifacts (#44) ([`371ab6d`](https://github.com/wilsonborba/certifications_api/commit/371ab6d162dae5a0d328e3ce26a0cbf141f05e6d))
- *(attempts)* Add optional validated status filter to GET /attempts (#43) ([`0f98480`](https://github.com/wilsonborba/certifications_api/commit/0f98480ec3436e786e23aea9be3f34861e881d31))
- *(quizzes)* Add authenticated owner summary endpoint GET /me/quizzes/:id/summary (#52) ([`eb64a1b`](https://github.com/wilsonborba/certifications_api/commit/eb64a1b0737f787bdb9ff0623ccdebaa10287376))
- Combine reviewed attempt filters and owner summaries (#43) ([`8795386`](https://github.com/wilsonborba/certifications_api/commit/8795386234ad3eb1320ad07ba68b2c96ff351866))
- Integrate reviewed history filters and owner summaries (#43) ([`8aca524`](https://github.com/wilsonborba/certifications_api/commit/8aca52456028e4fb9661ffea8790c89e15618d32))
- *(authoring)* Align question visuals with Reports render job workflow (#40) ([`ac1e5d3`](https://github.com/wilsonborba/certifications_api/commit/ac1e5d3ba257508b8005304d8f1dd3dc6c1715a9))
- Add canonical immutable question visuals ([`5aa1efd`](https://github.com/wilsonborba/certifications_api/commit/5aa1efdb35ea7b5c2c8179133ee1fc08495c1e65))
- *(authoring)* Integrate immutable question visual versions (#50) ([`dadc2ff`](https://github.com/wilsonborba/certifications_api/commit/dadc2ffb822ca0709b8c10b99a84e6f4fba55a6e))
- *(delivery)* Stage verified releases and stream native downloads (#52) ([`4bf47f0`](https://github.com/wilsonborba/certifications_api/commit/4bf47f037a5b9a7e88d8c4ba6c0523758c957bdd))
- *(visuals)* Use owner-scoped Reports datasets and render jobs (#54) ([`da58045`](https://github.com/wilsonborba/certifications_api/commit/da580454fa96720951c43020a63ea4f6713c3bfe))

### 🐛 Bug Fixes

- Remove daily generation quota system entirely ([`39bc644`](https://github.com/wilsonborba/certifications_api/commit/39bc644501b82fe854dfa2680153c2bfdcc0670b))
- Stop chunk loop at the real question cap, not just a fixed target ([`f3bec8c`](https://github.com/wilsonborba/certifications_api/commit/f3bec8ca1bef71e42390ca586d5e1e993f973db7))
- Remove unlimited (Max) question count, always a plain 1-20 ([`8e08a8e`](https://github.com/wilsonborba/certifications_api/commit/8e08a8ef9d21c49f480ca55daac1c29742d70a38))
- *(v2)* Adapt generation to the Cortex v2 contract (#30) ([`b5e8004`](https://github.com/wilsonborba/certifications_api/commit/b5e8004abc0b76fccd2f8a68add482771a88c468))
- *(cortex)* Merge the v2 client update (#30) ([`6b4108e`](https://github.com/wilsonborba/certifications_api/commit/6b4108eb864a54a7ac330f00732e6b336d5ecd19))
- *(core)* Track lib/ Rust sources and remove lib/ from .gitignore (#31) ([`ca7d805`](https://github.com/wilsonborba/certifications_api/commit/ca7d80549c119e9e21eaf8f26ea1e07c4ff62233))
- *(security)* Supervise freshclam, expose signature health in /ready, and add ignored real clamscan test (#36) ([`669ebad`](https://github.com/wilsonborba/certifications_api/commit/669ebad42b4d55f0d2404740001c0b66df2d8264))
- *(studies)* Wire Reports picker and source access check to real Reports routes (#35) ([`7db68fb`](https://github.com/wilsonborba/certifications_api/commit/7db68fb129ca0cd4e7f43bcae84263851b8b6daa))
- *(catalog)* Use source_kind/external_ref columns and default published title to study title (#41) ([`ae7b76e`](https://github.com/wilsonborba/certifications_api/commit/ae7b76ee515fa2fe8b4398d17a24563a114a4d56))
- *(certifications)* Add provenance to attempt statistics ([`8a568fc`](https://github.com/wilsonborba/certifications_api/commit/8a568fc0a1f0a8f8671678771cff2770668cffff))
- *(certifications)* Validate reuse lifecycle and bound public search ([`19a0491`](https://github.com/wilsonborba/certifications_api/commit/19a04913c13e82114e41bec24f645909e39f62b3))
- *(certifications_api#35)* Enforce fsm_ref ownership, bounded uploads, PDF structure count, and bounded FSM reads ([`ca134c4`](https://github.com/wilsonborba/certifications_api/commit/ca134c4bbc555002b53fabc7ad50eea3c1af3ad0))
- *(#35)* Fail closed on unproven legacy fsm_ref rows and test ObjStm null page_count ([`89bb145`](https://github.com/wilsonborba/certifications_api/commit/89bb1455741c10aa62f9d373d2472d956d0789f6))
- *(generation)* Enforce target and worker safety ([`4f166fc`](https://github.com/wilsonborba/certifications_api/commit/4f166fcb1c566b64a55d97c18748c857bcd03ff2))
- *(certifications_api#35)* Enforce fsm_ref ownership, bounded uploads, PDF structure count, and bounded FSM reads ([`216efa2`](https://github.com/wilsonborba/certifications_api/commit/216efa2f66a9d36eb5634df8e2502e8d2242c03d))
- *(#35)* Fail closed on unproven legacy fsm_ref rows and test ObjStm null page_count ([`e4a90c0`](https://github.com/wilsonborba/certifications_api/commit/e4a90c0662f44ba13a85ce93d80cd0c010a736de))
- *(studies)* Enforce 100-page PDF total cap and text-only passages selection ([`b993c3d`](https://github.com/wilsonborba/certifications_api/commit/b993c3d000e972db1c6ac19f1686e316ec91b76a))
- *(certifications)* Include score chart template definition ([`81fd5a1`](https://github.com/wilsonborba/certifications_api/commit/81fd5a105a754def1886692de58d870340bcffe1))
- *(certifications)* Hide private citation in reused quiz results ([`b596ba7`](https://github.com/wilsonborba/certifications_api/commit/b596ba7be2b1cc0301a89cda050b0597afa3be4a))
- *(catalog)* Retain rebuild cursor on batch failure (#49) ([`33890b0`](https://github.com/wilsonborba/certifications_api/commit/33890b094951e7821aa054ce2d8b9dea0d1bb443))
- Pin unicode normalization version ([`89c4286`](https://github.com/wilsonborba/certifications_api/commit/89c428602514f76cd3cd0f99f3cd9472fbf8ad67))
- *(certifications)* Use PostgreSQL compatible any binds ([`7607d49`](https://github.com/wilsonborba/certifications_api/commit/7607d49e792463efb97727e60340c36ac20d1e23))
- *(database)* Integrate portable Any queries and study history ([`def0a96`](https://github.com/wilsonborba/certifications_api/commit/def0a965b30cfe1ed4dbf4128fd8b4a37ada4e0d))
- Validate Rust package from checkout root ([`3efcd3e`](https://github.com/wilsonborba/certifications_api/commit/3efcd3e31e0039eca6bb6ad8f620ec9e3d7c3727))
- Require complete Rust artifact manifest ([`6068fb2`](https://github.com/wilsonborba/certifications_api/commit/6068fb2254d11d8222220da5ab5bf94e824c448e))
- *(installer)* Include assets/fonts in source fingerprinting ([`3015308`](https://github.com/wilsonborba/certifications_api/commit/30153089f46a6136dec80180dfe70e5d13016300))
- *(installer)* Fingerprint tracked assets ([`e23075c`](https://github.com/wilsonborba/certifications_api/commit/e23075cf8a7a2b7b0547b95c9033937fafcad456))
- Emit real data tier for quiz statistics reports ([`9a7b7f6`](https://github.com/wilsonborba/certifications_api/commit/9a7b7f6bd9ee47be08b7fa1a6a2b40a0276aa9d8))
- *(statistics)* Integrate canonical Reports data tier ([`3c0934e`](https://github.com/wilsonborba/certifications_api/commit/3c0934ed58e2fd0fecd31a00129f372cd97f9642))
- Localize statistics measure axis label ([`aa4d12a`](https://github.com/wilsonborba/certifications_api/commit/aa4d12a5c6fa0ed2df50f30f310e1c90550a9b5c))
- *(statistics)* Integrate dimensionless localized attempt counts ([`61972f9`](https://github.com/wilsonborba/certifications_api/commit/61972f96a6a62d751eeb92a52c07570ec7c66d60))
- *(generation)* Pin T0 and preserve report snapshots on resume ([`1c763f8`](https://github.com/wilsonborba/certifications_api/commit/1c763f855c3c0f7d3d5bb4af3495c5019b55feed))
- *(generation)* Enforce single active job per owner ([`4129ee0`](https://github.com/wilsonborba/certifications_api/commit/4129ee016be8250b2b27f40794ac149e78cd7149))
- *(generation)* Retain terminal idempotency keys ([`94e4224`](https://github.com/wilsonborba/certifications_api/commit/94e4224983c2b0f57b070b9c22fb1f5c7f7d832d))
- *(runtime)* Recover interrupted generation workers safely ([`701d2aa`](https://github.com/wilsonborba/certifications_api/commit/701d2aa644c5c545343da453b3c9a2183d1a1b90))
- *(studies)* Count successful stream inspections ([`55734e3`](https://github.com/wilsonborba/certifications_api/commit/55734e305699d7f6ad1f309857a1bf83f12324d2))
- *(studies)* Revalidate stream source snapshots ([`b2291d2`](https://github.com/wilsonborba/certifications_api/commit/b2291d2bebc972152a749304867bf79426b5deaf))
- *(studies)* Recheck draft expiry during source inspection ([`7c1ca01`](https://github.com/wilsonborba/certifications_api/commit/7c1ca01092e380ad6e247e1367361168762faa97))
- *(certificates)* Render canonical verification qr inside pdf and svg artifacts ([`0acb1ec`](https://github.com/wilsonborba/certifications_api/commit/0acb1ec28b241cbfd6705eb35a02b1ff9d158c06))
- *(certificates)* Render unicode fonts and non-overlapping qr in pdf and svg artifacts ([`66eb83e`](https://github.com/wilsonborba/certifications_api/commit/66eb83e037fc59178fff43b8d19457d0a93fb901))
- *(certificates)* Exact dependency pins and deterministic language rendering ([`dc21970`](https://github.com/wilsonborba/certifications_api/commit/dc219708a10f7c6dd1fa16419313c4fcfd74bdaa))
- *(certificates)* Measured font layout, emergency unbroken wrap and vertical page budget ([`1131ba9`](https://github.com/wilsonborba/certifications_api/commit/1131ba9d40658f0cc09778dffe865836ef06297b))
- *(certificates)* Apply purple branding, embed asodya logo, and localize activity disclaimer ([`7024201`](https://github.com/wilsonborba/certifications_api/commit/70242013c46b065e379a8f013d12795dcf1b61ff))
- *(authoring)* Enforce prepared job bounds, idempotence, and visual spec guards (#40) ([`10cea66`](https://github.com/wilsonborba/certifications_api/commit/10cea665d610816c82baacb491a8c7310b9252a0))
- *(authoring)* Restore migration 004, add migration 016, publication locks, and trusted auth (#40) ([`19d03d5`](https://github.com/wilsonborba/certifications_api/commit/19d03d54e5255306d145682dea95b2c196f0144d))
- *(authoring)* Enforce durable replay authorization, draft expiry, and negative regressions (#40) ([`2ae816c`](https://github.com/wilsonborba/certifications_api/commit/2ae816cd550ba1339f18aebb9b665e8a6376714a))
- *(studies)* Preserve source external_ref on prepared studies and enforce 255 character limit ([`4dc8497`](https://github.com/wilsonborba/certifications_api/commit/4dc8497df98d6253903b4052a7d53486c0355c93))
- Serialize immutable visual retries and cleanup ([`9e018b7`](https://github.com/wilsonborba/certifications_api/commit/9e018b72e5059d61cd954f74d26a699cf34a75aa))
- Retain reserved couch docs until retry expires ([`4c15c7c`](https://github.com/wilsonborba/certifications_api/commit/4c15c7c9a500a43d321488d57f311b621681f856))
- Treat missing Couch documents as deleted ([`0ee36d1`](https://github.com/wilsonborba/certifications_api/commit/0ee36d1bb01a6519bf696551b1f28b157dd38858))
- *(cleanup)* Retain recorded legacy visual assets (#50) ([`3d51194`](https://github.com/wilsonborba/certifications_api/commit/3d5119437b4bc2d36733b6ff2357fa93b72a94be))
- *(identity)* Name the caller UUID user_uuid_id and refuse it in payloads (#51) ([`4936403`](https://github.com/wilsonborba/certifications_api/commit/493640350be26bc93238549fa0f566b3022529e6))
- *(release)* Make structural migrations explicit and retry safe (#46) ([`0f1595a`](https://github.com/wilsonborba/certifications_api/commit/0f1595a3f2cb427a385191d180642e4e92b3d2f2))
- *(storage)* Use scoped Media and import authorized Annotations sources (#53) ([`ed6d8f9`](https://github.com/wilsonborba/certifications_api/commit/ed6d8f95d818b3d28be1860f67340b2b9d3cdf66))
- *(delivery)* Verify terminal release bytes before emission (#52) ([`2ed73cf`](https://github.com/wilsonborba/certifications_api/commit/2ed73cf5c229501eeb80f76d39783721e2853e82))
- *(release)* Provision shipped document contracts and identify v2 candidate (#46) ([`09f96db`](https://github.com/wilsonborba/certifications_api/commit/09f96db23adc0948d16e3d1c2f4f1bec7be60145))
- *(release)* Run prepared service as the unprivileged project owner (#46) ([`13ceac0`](https://github.com/wilsonborba/certifications_api/commit/13ceac07216d798014cf57af401f01a5e5e8960d))
- *(generation)* Use bounded long deadlines for Cortex chats (#55) ([`eb9aae2`](https://github.com/wilsonborba/certifications_api/commit/eb9aae2603635077fa5dadeb7a2e4bfe71750ac1))
- *(release)* Run prepared service as the unprivileged project owner (#46) ([`25e3c4f`](https://github.com/wilsonborba/certifications_api/commit/25e3c4f1f45a2f9308615d785053f638e375ffbd))
- *(visuals)* Bind authorized sources through persistence and publication (#54) ([`46a7577`](https://github.com/wilsonborba/certifications_api/commit/46a757731ffa53aaa6ffe5d47aad3e3778ab3afb))

### 💼 Other Changes

- Merge branch 'fix/23-remove-generation-quota' into feature/main ([`0ccfb46`](https://github.com/wilsonborba/certifications_api/commit/0ccfb46b30abf69cd15e0173ca02b39eab17096a))
- Merge branch 'fix/25-question-cap-off-by-one' into feature/main ([`e95bf12`](https://github.com/wilsonborba/certifications_api/commit/e95bf1253bd1c271b331556ed776c1ebcdc1afa4))
- Merge branch 'fix/26-remove-max-question-count' into feature/main ([`2b14d2d`](https://github.com/wilsonborba/certifications_api/commit/2b14d2d0047ffe6a76cd79ac798d7456d05dcd21))
- Start Rust service foundation (#31) ([`c1aea29`](https://github.com/wilsonborba/certifications_api/commit/c1aea299fd468437038a00ba98a60d57f4e5e99a))
- Track lib/ Rust foundation sources (#31) ([`38c9dc4`](https://github.com/wilsonborba/certifications_api/commit/38c9dc4df344cf58a763488dd0f9d3fd541a09c7))
- Add normalized v2 PostgreSQL schema and CouchDB guardrail (#32) ([`5522692`](https://github.com/wilsonborba/certifications_api/commit/5522692d0ad3befc90889ebcf217ce2f7cd8224b))
- Add gateway identity and ownership checks (#33) ([`ca93951`](https://github.com/wilsonborba/certifications_api/commit/ca939518be11233c48aacc5ece7e12059f691a0f))
- Add upload security scanner and validation (#36) ([`b2aaf5b`](https://github.com/wilsonborba/certifications_api/commit/b2aaf5bf6c27f0328a71372998b7a0832b186c0b))
- Add studies, sources, prepared reuse, and quota meter (#35) ([`df3e4a9`](https://github.com/wilsonborba/certifications_api/commit/df3e4a9833593712eb8aed3eb4af09766a991299))
- Add immediate deletion and deferred FSM cleanup (#37) ([`77c04a8`](https://github.com/wilsonborba/certifications_api/commit/77c04a8102721aeaa46487fe4cf7875f548a118b))
- Fix freshclam supervision, /ready signature health, and real clamscan test (#36) ([`0df8f0c`](https://github.com/wilsonborba/certifications_api/commit/0df8f0c12d26cdf8cf6c42731b17f84d2120c075))
- Add durable per-user generation queue and SSE events (#38) ([`2f4ec3f`](https://github.com/wilsonborba/certifications_api/commit/2f4ec3f7ed1cb644800070af57c4b6c56d84fb25))
- Wire Reports picker and permission checks (#35) ([`ba19b86`](https://github.com/wilsonborba/certifications_api/commit/ba19b868ad948ad2e5be44337dd0b35ea60af5be))
- Merge feature/39-timing-and-estimates into feature/main (#39) ([`d85dcdf`](https://github.com/wilsonborba/certifications_api/commit/d85dcdfb9ce97f40d897553fd5fe6a0e6abbc267))
- Merge feature/40-question-authoring into feature/main (#40) ([`e1526d7`](https://github.com/wilsonborba/certifications_api/commit/e1526d74aa8eddd10838036b50bf0b25e9971be6))
- Merge feature/41-catalog-and-publication into feature/main (#41) ([`00087bf`](https://github.com/wilsonborba/certifications_api/commit/00087bf4ba7a8d8dfa646bd8efdb796236b20dc8))
- Merge feature/41-catalog-and-publication fix into feature/main (#41) ([`dd4d822`](https://github.com/wilsonborba/certifications_api/commit/dd4d8220b0e797de2b805a31022b6b8f75184d1b))
- Merge feature/42-attempts-and-activity into feature/main (#42) ([`0935aa0`](https://github.com/wilsonborba/certifications_api/commit/0935aa04f191e07bfed3ebfaecb78fd7b75c8e36))
- Merge feature/44-certificates into feature/main (#44) ([`f5a833c`](https://github.com/wilsonborba/certifications_api/commit/f5a833c652bfabc70abd9d31373beab80c8f3368))
- Merge feature/45-admin-routes into feature/main (#45) ([`505ae4d`](https://github.com/wilsonborba/certifications_api/commit/505ae4d5f85bc6c771df9d40dc27caee4ad1d4d2))
- Merge feature/34-central-plans-waitlist into feature/main (#28, #34) ([`db4ba0e`](https://github.com/wilsonborba/certifications_api/commit/db4ba0ed1bbd156f36c13694637e0abb2027df80))
- Merge chore/47-app-owned-clamav into feature/main (#47) ([`2593dc4`](https://github.com/wilsonborba/certifications_api/commit/2593dc42c5d8e7c860ac3c3da4f1c9f454a95270))
- Merge fix/47-fmt: cargo fmt for certifications_api#47 ([`ac2887f`](https://github.com/wilsonborba/certifications_api/commit/ac2887f15e840cfe4a2dd6238a4ccbb9bf5b6257))
- Merge feature/35-binary-uploads-preview: binary/audio upload, Range content, preview metadata (#35) ([`c50749c`](https://github.com/wilsonborba/certifications_api/commit/c50749c00d66f523c98ae06ec4f78cbf8fc1ee36))
- Merge feature/main into Certifications43 correction branch ([`1219516`](https://github.com/wilsonborba/certifications_api/commit/1219516036ba822ee2f99fcb589f7a64526362ae))
- Merge fix/35-auth-bounds-pdf-range: enforce source ownership and selection bounds ([`94db564`](https://github.com/wilsonborba/certifications_api/commit/94db564dd9bfd20c6912507b1662dff1566ed472))
- Align cert 38 with source contract 35 ([`b0c2684`](https://github.com/wilsonborba/certifications_api/commit/b0c268463ee562cf03ff730731b9ad2c6122858c))
- Merge commit '1f152afb7590e94e377ad5d457c7f168b0d8b4e8' into bonsai-eval/38-generation-bridge

# Conflicts:
#	CHANGELOG.md
#	lib/dal/mod.rs
#	lib/main.rs ([`4f25200`](https://github.com/wilsonborba/certifications_api/commit/4f25200f0702710df38bfa35a7a0a3dbc4940e12))
- Review durable question visual admission and lifecycle ([`aab59af`](https://github.com/wilsonborba/certifications_api/commit/aab59af2dfc454ca6953181a61855ee966a1d14f))
- Review prepared note origin preservation ([`56ab882`](https://github.com/wilsonborba/certifications_api/commit/56ab882364810edf0246beab6b2c2af13e6ad556))

### 🚜 Refactor

- *(shared)* Drop legacy local plans/waitlist/tickets tables in favor of central api_for_apps (#28, #34) ([`a1ba25c`](https://github.com/wilsonborba/certifications_api/commit/a1ba25cc762a293b51fdc2e31480c63897ebb7bb))
- *(studies)* Bundle history filter arguments ([`b0d7626`](https://github.com/wilsonborba/certifications_api/commit/b0d7626f242ee6ccbbc5b9280387b6bb6d88c1c6))
- *(studies)* Integrate shared history filter parameters ([`c6ae716`](https://github.com/wilsonborba/certifications_api/commit/c6ae71696f50154f88147f625ca427ea62d982f0))
- *(visuals)* Bound the prepared outcome stack size (#54) ([`7b7e0c9`](https://github.com/wilsonborba/certifications_api/commit/7b7e0c9bc2de1d72084b8091aac3f7e17fb86205))

### 📚 Documentation

- *(changelog)* Record source authorization and selection fixes ([`233ac47`](https://github.com/wilsonborba/certifications_api/commit/233ac478f41aa362e2479e385599c3b4dc08c1fb))
- *(changelog)* Record history and statistics integration ([`264aba1`](https://github.com/wilsonborba/certifications_api/commit/264aba1148c480e9d5cf27cd3966103d7d1beddb))
- *(changelog)* Record public question reuse integration ([`433e4e1`](https://github.com/wilsonborba/certifications_api/commit/433e4e1b1033682ae8c8549af61643df48d4524e))
- *(changelog)* Record prepared settings and PostgreSQL history fixes ([`b10e505`](https://github.com/wilsonborba/certifications_api/commit/b10e505ac35ac8f2f6b0fb10ef98fc1e5691cadb))
- *(changelog)* Record verified Rust service preparation ([`f7afd15`](https://github.com/wilsonborba/certifications_api/commit/f7afd1516a0a5968d2e947544fca773855bcef25))
- *(changelog)* Record real aggregate Reports metadata ([`a95ef10`](https://github.com/wilsonborba/certifications_api/commit/a95ef10dfe0cce5ed8e8601ca21b36efbedf85d2))
- *(changelog)* Record localized dimensionless attempt counts ([`1f152af`](https://github.com/wilsonborba/certifications_api/commit/1f152afb7590e94e377ad5d457c7f168b0d8b4e8))
- *(changelog)* Record reviewed durable generation delivery ([`378f6e7`](https://github.com/wilsonborba/certifications_api/commit/378f6e7b9d5086d380ed68dce9e6fb1ea9967728))
- *(changelog)* Record optional source inspection stream ([`e591b0e`](https://github.com/wilsonborba/certifications_api/commit/e591b0e05fc3138c3351492ffe822af64baeb018))
- *(changelog)* Record reviewed certificate artifacts (#44) ([`aecfc75`](https://github.com/wilsonborba/certifications_api/commit/aecfc7532fa0b49ccdf0903f2434326fce9c20c3))
- *(changelog)* Record reviewed history filter and quiz summary ([`e83263c`](https://github.com/wilsonborba/certifications_api/commit/e83263cdec8c7b32144ea41292b06430215e50e5))
- *(changelog)* Record reviewed visual jobs and prepared source origins ([`571f811`](https://github.com/wilsonborba/certifications_api/commit/571f811a1f21f4aabbc4ca933ed19fa7b69def81))
- *(changelog)* Preserve the existing introduction ([`bb6b70e`](https://github.com/wilsonborba/certifications_api/commit/bb6b70e509bcd4b5eda088376b4bc1e201768592))
- *(changelog)* Record canonical visual content changes ([`78e6f48`](https://github.com/wilsonborba/certifications_api/commit/78e6f489edeed7508c5be5b0889abf79c9d1a17e))
- *(changelog)* Record migration readiness checks ([`af07ade`](https://github.com/wilsonborba/certifications_api/commit/af07ade8d550a0278a13de18559f34f439d77142))
- *(changelog)* Record scoped Media and prepared source delivery ([`30ab7c6`](https://github.com/wilsonborba/certifications_api/commit/30ab7c6226a265bd35c0e02689215dd0e6ff03af))
- *(changelog)* Record native download delivery ([`668abc0`](https://github.com/wilsonborba/certifications_api/commit/668abc0c4f3b08cd5f3ad8054b35c4fa58e3fff0))
- *(changelog)* Record release stream integrity check ([`58599f2`](https://github.com/wilsonborba/certifications_api/commit/58599f26b334b3a72dbfddf63a93f5a50c2b06c3))
- *(changelog)* Record consolidated v2 readiness candidate ([`fa2b799`](https://github.com/wilsonborba/certifications_api/commit/fa2b799d2c59a366a9db53f932fa96593c1e92bc))
- *(changelog)* Record unprivileged release service identity ([`1accd30`](https://github.com/wilsonborba/certifications_api/commit/1accd30a706498c0c1263c78380ce9faf454a896))
- *(changelog)* Record Cortex synchronous chat deadlines ([`3a6367d`](https://github.com/wilsonborba/certifications_api/commit/3a6367dafe038994b735eb1fd1eb42db8c23a516))
- *(changelog)* Record owner-authorized visual rendering ([`78b0b3c`](https://github.com/wilsonborba/certifications_api/commit/78b0b3c7fa32f8149e7ecb41f157f99d2d6f49dd))
- *(changelog)* Record visual source provenance and live rechecks ([`0ef5d8c`](https://github.com/wilsonborba/certifications_api/commit/0ef5d8ca70b7bb7ab468ef865022a15a55bccc22))
- *(changelog)* Record prepared visual outcome layout ([`6750b6d`](https://github.com/wilsonborba/certifications_api/commit/6750b6d9256878dbaf4b1654d51647796037e218))
- *(changelog)* Record integrated Certifications v2 changes ([`ced95b9`](https://github.com/wilsonborba/certifications_api/commit/ced95b978a05ff631c9c0d005e9787e76fa9df4b))

### 🎨 Styling

- *(certifications_api#47)* Run cargo fmt ([`38189ac`](https://github.com/wilsonborba/certifications_api/commit/38189ac904c9669b91e795d0a0e407113722d126))
- *(authoring)* Apply rustfmt to authoring domain source (#40) ([`7ebb69b`](https://github.com/wilsonborba/certifications_api/commit/7ebb69b383f727828c5416136158db2ab08f289e))
- *(authoring)* Format combined visual and prepared-source changes ([`225189a`](https://github.com/wilsonborba/certifications_api/commit/225189acd39ba89f2e8516a8069819601f039147))

### 🧪 Testing

- Keep PostgreSQL fixture identity portable ([`d161e34`](https://github.com/wilsonborba/certifications_api/commit/d161e3436491519465cb15e01a4cbe1f2c2c3bbf))
- Extend installer negative package coverage ([`7f7e06f`](https://github.com/wilsonborba/certifications_api/commit/7f7e06f8ad876f0946bdf2b0e58d0ca59aff5968))
- *(generation)* Assert queue ranks after enqueue batch ([`72518ae`](https://github.com/wilsonborba/certifications_api/commit/72518aea08acfbd0ddd6f85799ac60eb5d487492))
- Add direct upload regression for timestamp-expired study draft ([`ec33652`](https://github.com/wilsonborba/certifications_api/commit/ec33652ffac90971e8fb26f80c8e06cf502b6954))
- Assert zero attempted FSM puts on direct draft expiry upload ([`03f08d7`](https://github.com/wilsonborba/certifications_api/commit/03f08d72e410f4933403efe0554ccad041b147f2))
- Distinguish couch metadata from wrong document id ([`baaf2f3`](https://github.com/wilsonborba/certifications_api/commit/baaf2f3677ceb4e134f3ce96cbcfb08f170f4420))
- *(storage)* Tighten scoped source metadata and fixture lock scope (#53) ([`4243749`](https://github.com/wilsonborba/certifications_api/commit/4243749a1f10b15e3e9638e1815d22dafc6569fd))

### ⚙️ Miscellaneous Tasks

- *(release)* Merge release/v1.0.0 into main ([`89fce12`](https://github.com/wilsonborba/certifications_api/commit/89fce123e93b642809b1c9033b53e3b9adc9d09f))
- *(release)* Sync release/v1.0.0 back to development ([`da7ef9d`](https://github.com/wilsonborba/certifications_api/commit/da7ef9dc5beaa07429ea3bae5ee9a2ee752bc5fa))
- *(release)* Sync release/v1.0.0 back to feature/main ([`b014731`](https://github.com/wilsonborba/certifications_api/commit/b014731f5f5218f649958c424d281d595b21f826))
- *(security)* Add app-owned ClamAV runtime without system service (#47) ([`17ff9bc`](https://github.com/wilsonborba/certifications_api/commit/17ff9bcf9633f7eecdbf1d723d31d24d9b8d0f66))
- Remove ignored docs artifact from public branch ([`c44b9cb`](https://github.com/wilsonborba/certifications_api/commit/c44b9cb866d2546e93a4fe59c311cb1d3fd679ef))
- Refresh unreleased changelog ([`8454b79`](https://github.com/wilsonborba/certifications_api/commit/8454b791dc43117e806f313f18820f408775973b))
- Refresh unreleased changelog ([`b4b6412`](https://github.com/wilsonborba/certifications_api/commit/b4b64127f97f64fb4d9d867511b6922dc057191d))
- Refresh unreleased changelog ([`71844ee`](https://github.com/wilsonborba/certifications_api/commit/71844ee70b5cfc6bf2ddc4f26b9289b254136fe4))
- Refresh unreleased changelog ([`c0a85dc`](https://github.com/wilsonborba/certifications_api/commit/c0a85dcae7dbde82713bdd501a8cf33a9a68d93a))
- Package Rust service with safe dry-run ([`6ec2834`](https://github.com/wilsonborba/certifications_api/commit/6ec283416a690483e951df62f41c7cc9e5927f60))
- *(installer)* Integrate verified Rust preparation and asset fingerprints ([`23c5118`](https://github.com/wilsonborba/certifications_api/commit/23c51183d1273fe25bd1a95645b5f5aed0fb242a))
- *(merge)* Forward merge accepted feature/main 378f6e7 ([`aac20f2`](https://github.com/wilsonborba/certifications_api/commit/aac20f269bb042e11bdb748ad7ad65cb0018113d))
- *(gitflow)* Integrate verified cutover tooling for #46 ([`16f0339`](https://github.com/wilsonborba/certifications_api/commit/16f03394b414c8719cd29fc2f7b898c1f03e2227))
- *(integration)* Include scoped Media and Annotations imports (#53) ([`e1741ce`](https://github.com/wilsonborba/certifications_api/commit/e1741ce8ca142978867fc0bf9828d86ee1bc78e1))
- *(integration)* Include verified native delivery (#52) ([`2fecfb8`](https://github.com/wilsonborba/certifications_api/commit/2fecfb8c4a5892973022843c4a6d0e68974bc87c))
- *(gitflow)* Integrate reviewed v2 storage, delivery, and provisioning (#46) ([`da57712`](https://github.com/wilsonborba/certifications_api/commit/da57712c60e768456ef6565582343d832def01f3))
- *(gitflow)* Integrate reviewed v2 features into development ([`5ff58c5`](https://github.com/wilsonborba/certifications_api/commit/5ff58c5f70401caa35063cd3ab769adc68250714))
- *(gitflow)* Integrate unprivileged Certifications service configuration (#46) ([`48d26a1`](https://github.com/wilsonborba/certifications_api/commit/48d26a14fb091b43233cc41d95dcd6afcca8a19c))
- *(gitflow)* Integrate verified service identity into development ([`0237d78`](https://github.com/wilsonborba/certifications_api/commit/0237d78b4d5f9a43ad1c1d9a7c0a2afeb03547e3))
- *(gitflow)* Integrate bounded Cortex generation calls (#55) ([`6ef1a3f`](https://github.com/wilsonborba/certifications_api/commit/6ef1a3f56ee40124b7127c51b6e057c59a502fc6))
- *(gitflow)* Promote Cortex generation deadline correction ([`13540d0`](https://github.com/wilsonborba/certifications_api/commit/13540d075a52867c2ae20d1a3df53ce2f5740174))
- *(gitflow)* Integrate user-scoped Reports and visual publication checks (#54) ([`72f8b0c`](https://github.com/wilsonborba/certifications_api/commit/72f8b0c813a32ebac142eede9efd2f08b2ad7199))
- *(gitflow)* Promote reviewed rendering and publication checks ([`fccab8d`](https://github.com/wilsonborba/certifications_api/commit/fccab8dcad6a1a6110604dcd4dda252bc26db1a5))
- *(release)* Prepare Certifications API v2.0.0 ([`624669b`](https://github.com/wilsonborba/certifications_api/commit/624669b8101f40e9bcb0c3050b01cfe55061dca8))
- *(release)* Promote Certifications API v2.0.0 to main ([`3331957`](https://github.com/wilsonborba/certifications_api/commit/3331957df463c2cc74bc8f86968bef5dd271ea33))
## [1.0.0] - 2026-09-08

### 🚀 Features

- *(route)* First route implementation created ([`ec75602`](https://github.com/wilsonborba/certifications_api/commit/ec7560239722360c74342e3cc6253a520fc95273))
- *(route)* Route with source item payload loaded ([`8176015`](https://github.com/wilsonborba/certifications_api/commit/8176015e31883fa50b91c74bc051950aae03d899))
- *(route)* Added a reddit api route trends ([`6ad0456`](https://github.com/wilsonborba/certifications_api/commit/6ad0456401f3cb2637e5e1ae5558cabcd13dd3d6))
- *(adapter)* Improve the agnostic trend model answer ([`dadab27`](https://github.com/wilsonborba/certifications_api/commit/dadab27b4df6d33347d2bc35d7a46ff6a088afe8))
- *(env)* Changed the name of trend to topic ([`d5348a0`](https://github.com/wilsonborba/certifications_api/commit/d5348a092312ce1772a1e9049fb2322817786147))
- *(adapter)* Added chess.com adapter ([`dfe167c`](https://github.com/wilsonborba/certifications_api/commit/dfe167cbbf7b009fdb17b95d446bda2bc5b7a0ec))
- *(adapter)* Added many adapters ([`455f048`](https://github.com/wilsonborba/certifications_api/commit/455f0482724a548b8fcba5e8ec2da405cb48019a))
- *(adapter)* Added aws catalog api adapters ([`77c8b45`](https://github.com/wilsonborba/certifications_api/commit/77c8b45eea6c86df37253dfe42cd007390994760))
- *(adapter)* Added  dev.to adapter ([`c2702e3`](https://github.com/wilsonborba/certifications_api/commit/c2702e3f3cc01be7ef335c9deb1fbe6ac3795dba))
- *(adapter)* Added  product hunt adapter ([`2ddbad0`](https://github.com/wilsonborba/certifications_api/commit/2ddbad0cf4438cbd78dde05e42b7e84b76db8eab))
- *(adapter)* Added  exploit-db adapter ([`da028cc`](https://github.com/wilsonborba/certifications_api/commit/da028cce1fe42296e091d047a8bc531ecc269e8b))
- *(adapter)* Added about public_and_gov adapter ([`9190bc0`](https://github.com/wilsonborba/certifications_api/commit/9190bc0deb800f3986ec72bc503ca31b0fdc2c79))
- *(adapter)* Added about public_and_gov enem adapter ([`0b4a83e`](https://github.com/wilsonborba/certifications_api/commit/0b4a83ed30c6733a44d1683a4ad8c845f7493405))
- *(adapter)* Added about public_and_gov sat adapter ([`b1c92ea`](https://github.com/wilsonborba/certifications_api/commit/b1c92eab50f39c2650f166f87d068ca2172bfaa6))
- *(ai)* Created a client to create a quiz ([`3fd54f5`](https://github.com/wilsonborba/certifications_api/commit/3fd54f5fcbb9f96be11a41bfcb4d2f641f6efc45))
- *(ai)* Blsgov adapter and gemini ai working together ([`85cf72e`](https://github.com/wilsonborba/certifications_api/commit/85cf72ece4e886b824d90e76faf844be3fc5682d))
- *(ai)* Chess.com adapter and gemini ai working together ([`4ebe2ab`](https://github.com/wilsonborba/certifications_api/commit/4ebe2ab23a7c22a59b0198944e6e9c706adc736d))
- *(ai)* Companies_marketcap adapter and gemini ai working together ([`70432fd`](https://github.com/wilsonborba/certifications_api/commit/70432fdc74b27fb9a145f93082b93ddebe146fc1))
- *(ai)* Countriesnow adapter and gemini ai working together ([`0024e33`](https://github.com/wilsonborba/certifications_api/commit/0024e3377261cd0ca2fb0018f7492f2afe0b14a8))
- *(ai)* Devto adapter and gemini ai working together ([`3759058`](https://github.com/wilsonborba/certifications_api/commit/3759058153273ba2c5572fcb583d7f07ba5e4e69))
- *(ai)* Exploitdb adapter and gemini ai working together ([`f08314f`](https://github.com/wilsonborba/certifications_api/commit/f08314fc409ea89d0ae06ab224e0e1856196deed))
- *(ai)* Hackernews adapter and gemini ai working together ([`d3a919c`](https://github.com/wilsonborba/certifications_api/commit/d3a919c34dd039d9f29462c6417c2216e3d2b5bb))
- *(ai)* Killedbygoogle adapter and gemini ai working together ([`e290ef1`](https://github.com/wilsonborba/certifications_api/commit/e290ef1df691ddb9df1cf5de18ffb5f4abea3185))
- *(ai)* Adapters and gemini ai working together ([`f1b2bd8`](https://github.com/wilsonborba/certifications_api/commit/f1b2bd854e5c584e41509fd6960237a636b76484))
- *(ai)* Wikipedia adapter and gemini ai working together ([`6109a6c`](https://github.com/wilsonborba/certifications_api/commit/6109a6c70b871aac3720aa1463b9550d61106714))
- *(ai)* Input save at db or get from adapter working ([`f5f4173`](https://github.com/wilsonborba/certifications_api/commit/f5f41738614d69e49dd78076f5a272d43a3af9e6))
- *(question)* Generating/querying/saving question db/gemini implemented ([`7b364ea`](https://github.com/wilsonborba/certifications_api/commit/7b364eab682885a02a953d1288712823bb4b7b0e))
- *(items)* Load items to front end for test ([`95b44c8`](https://github.com/wilsonborba/certifications_api/commit/95b44c82bccad3062722a64e1072217cd92146c6))
- *(pdf)* Created a route to accept pdf and return the full topic ([`5e6c80b`](https://github.com/wilsonborba/certifications_api/commit/5e6c80ba35875ccfdfb1573901f6cbd39a747225))
- *(pdf)* Improved the return code and messages from errors ([`2b83431`](https://github.com/wilsonborba/certifications_api/commit/2b8343141ab35f2b1936c321ddac5b77410adfef))
- *(pdf)* Added redis adapter to cache the topic book extraction ([`750d8ff`](https://github.com/wilsonborba/certifications_api/commit/750d8ff71ebd90b92c6cb743c35a837f11201ca3))
- *(pdf)* Added route to get specific inputs (pages) based on a temporary memory 30min ([`fae0ecb`](https://github.com/wilsonborba/certifications_api/commit/fae0ecba30a94b27d37750fbc814846d542270d2))
- *(pdf)* Added dataclass to improve the pdf reading ([`59cd676`](https://github.com/wilsonborba/certifications_api/commit/59cd676e9b0e191bd57955349816e433470dbc4d))
- *(pdf)* Organized the env lib for the Adapter for PDF ([`82903bd`](https://github.com/wilsonborba/certifications_api/commit/82903bd08cbba4fabb1c08318390ed589b90f99d))
- *(pdf)* Added a verifier ai injection command hacking ([`7393ec0`](https://github.com/wilsonborba/certifications_api/commit/7393ec0439ccfa49a88931b048e455b8fed9549a))
- *(pdf)* Verifier about ai injection working ([`308e688`](https://github.com/wilsonborba/certifications_api/commit/308e68873d3f732eeeb6c6c277e30e98033e4110))
- *(pdf)* Verifier about ai injection working ([`01402bf`](https://github.com/wilsonborba/certifications_api/commit/01402bfdd7f199272578c4719c8091a00748067a))
- *(pdf)* Generating question from secure pdf created ([`6aaf53c`](https://github.com/wilsonborba/certifications_api/commit/6aaf53c9ef64eb9ccdad4221cb74f2cc9664bc80))
- *(id)* Added a pattern for identification of the cards ([`c0ee9c4`](https://github.com/wilsonborba/certifications_api/commit/c0ee9c49df0e97ce44539b5adb98d652e9fb32f6))
- *(ai)* Improved to clean useless char data for input ([`3d1cac7`](https://github.com/wilsonborba/certifications_api/commit/3d1cac71c6aee86fcc2d60169b58efe10e356b0b))
- *(ai)* Improved to have amount of question and language of route to generate question ([`a27b221`](https://github.com/wilsonborba/certifications_api/commit/a27b2214806f79201251d886372d70c7ab73e3f9))
- *(adapter)* Created a search method ([`2f3c486`](https://github.com/wilsonborba/certifications_api/commit/2f3c4867be2d9b6109de070fd77897d33b9689c4))
- *(adapter)* Created a search method for all adapters ([`02b6823`](https://github.com/wilsonborba/certifications_api/commit/02b6823e75ef574a2964e8ade0c0b578e9668660))
- *(adapter)* Created a questionei adapters for questions ([`f7f1661`](https://github.com/wilsonborba/certifications_api/commit/f7f166153ce5d0f0728b848eb606443362614cab))
- *(adapter)* Created a questionei adapter generation context ([`cd1b3bc`](https://github.com/wilsonborba/certifications_api/commit/cd1b3bc664a758c887bb6fa6cab29c108e7a726d))
- *(analytics)* Created a tracking ai user usage process ([`4c938d5`](https://github.com/wilsonborba/certifications_api/commit/4c938d580aa0fc0647b9608c67c8078ce4138e07))
- *(question)* Removed answers from quiz and saved pdf in redis ([`0eea07b`](https://github.com/wilsonborba/certifications_api/commit/0eea07b210a88f13420d5f9f053e14dadda1db29))
- *(route)* Added a route for user request new sources ([`bc7efb8`](https://github.com/wilsonborba/certifications_api/commit/bc7efb81b041a993dc5acf9cdde1081ef9accf87))
- *(app)* Added error if no enough questions ([`13dc427`](https://github.com/wilsonborba/certifications_api/commit/13dc427afdc975634986cb8f31a1fd2d891ea149))
- *(user)* Patch some info about the user ([`4d2c794`](https://github.com/wilsonborba/certifications_api/commit/4d2c794db763c0485ae93d614b1dbd01216323ed))
- *(proxy)* Improved to return the same code status proxied ([`192cbc8`](https://github.com/wilsonborba/certifications_api/commit/192cbc86cb20a6fca28bc61787324fda1e55c7ba))
- *(unkown)* I forgot but is good to save ([`cafd5b9`](https://github.com/wilsonborba/certifications_api/commit/cafd5b939a293959977402839bd9a0d23f7cbc3e))
- *(topics)* Added a new solicitation adjustment ([`3690762`](https://github.com/wilsonborba/certifications_api/commit/3690762a9a9bae001d7530897ebc2892e8ce5657))
- *(quiz)* Addded some routes for complaining questions ([`bf85df0`](https://github.com/wilsonborba/certifications_api/commit/bf85df0ff164a6728bd4ce4c7dc0e4723d1a2f66))
- *(quiz)* Added a complain for pdf save in redis ([`dccdc2c`](https://github.com/wilsonborba/certifications_api/commit/dccdc2c06ae73ba336069238c8f271b7993d7659))
- *(quiz)* Added initial models for quiz submit ([`b662838`](https://github.com/wilsonborba/certifications_api/commit/b6628381b9e9cf56010e85200858d18e074eb5d3))
- *(quiz)* Added initial change for pdf quiz saving ([`98287fc`](https://github.com/wilsonborba/certifications_api/commit/98287fc6f321764a2574ed75c55d917fbe20fa61))
- *(forgot)* Idk ([`a6ac4bd`](https://github.com/wilsonborba/certifications_api/commit/a6ac4bd194ee35d254953691ce289a82b0d888be))
- *(pdf)* Start implementation to save from redis to postgres ([`eb97b30`](https://github.com/wilsonborba/certifications_api/commit/eb97b309b6af07cdd4cba02be6454c0db385dbe6))
- *(pdf)* Saving question and answer into postgres from redis ok ([`a981302`](https://github.com/wilsonborba/certifications_api/commit/a981302ed06b772b6662bd304e93c53754b49bf5))
- *(questions)* Added a field to help compare right answers in pdf quiz ([`cd84e0a`](https://github.com/wilsonborba/certifications_api/commit/cd84e0a22e0130371a93287a65b2bc07bd6b04a5))
- *(pdf)* Verifying if pdf answer is right implemented ([`fcf0c62`](https://github.com/wilsonborba/certifications_api/commit/fcf0c6271993b5f139e786a332468c2373fb143b))
- *(pdf)* Added a mapper for right id insert on db ([`27bbcfe`](https://github.com/wilsonborba/certifications_api/commit/27bbcfe7affbebf56c241a6b5b206cb148c5f9eb))
- *(pdf)* Adjuster map to ignore missing question ([`fd8eeed`](https://github.com/wilsonborba/certifications_api/commit/fd8eeed8bbdc0c1ff6905bad1789303d92f0db6e))
- *(tokens)* Created some routes and handlers for communication ([`79c7050`](https://github.com/wilsonborba/certifications_api/commit/79c705055530c3f6925c947f7f55edb4ec82bf29))
- *(tokens)* Improved default tokens verification ([`cb1f1a0`](https://github.com/wilsonborba/certifications_api/commit/cb1f1a07802fad13f717d41d647a0805d42093e5))
- *(routes)* Added the route to the main ([`52d5c88`](https://github.com/wilsonborba/certifications_api/commit/52d5c88ee185695f364589c5937d83592de78ac5))
- *(tokens)* Route for set default token ([`18f9ea7`](https://github.com/wilsonborba/certifications_api/commit/18f9ea730d2bcc1972d24c13f6a6285a6fe90969))
- *(tokens)* Added provider name ([`072fafa`](https://github.com/wilsonborba/certifications_api/commit/072fafa63c644c855a53e6e61bceb36002364c95))
- *(token)* Implemented the selection of the token for the user ([`cf2196f`](https://github.com/wilsonborba/certifications_api/commit/cf2196fc051117acb578df30f5555193dd12a866))
- *(token)* Added groq token to be used ([`f911ada`](https://github.com/wilsonborba/certifications_api/commit/f911ada3f203b29151f9780071ed09c9e1735125))
- *(context)* Adjusted the saving last consumption ([`b703595`](https://github.com/wilsonborba/certifications_api/commit/b703595bc3c3f2fd9f10e295fe6ac59fe3a01fc6))
- *(context)* Adjusted the saving without being a list the question id ([`30d86fe`](https://github.com/wilsonborba/certifications_api/commit/30d86fe82365ccc8be2d6938c4d8a33e37957b47))
- *(context)* Adjusted the parsing error for grok ([`870092b`](https://github.com/wilsonborba/certifications_api/commit/870092b3af457b33c5c7519e1f3b4936db738c49))
- *(cert)* Created route to return the user certifications ([`bea367d`](https://github.com/wilsonborba/certifications_api/commit/bea367def5b2b5c99da504407fb076bd2358c273))
- *(cert)* Removed debug ([`ee97783`](https://github.com/wilsonborba/certifications_api/commit/ee97783bc5e9cd36f970ed54ed72b680d311fd72))
- *(ai_usage)* Created route to return the user ai usage ([`192581c`](https://github.com/wilsonborba/certifications_api/commit/192581c865ec275a5614377fb0582c141d0bdb49))
- *(ai_usage)* Fixed query for user ai usage ([`acc599b`](https://github.com/wilsonborba/certifications_api/commit/acc599b34efca11c47190baaa6f032f92fde9525))
- *(ai_usage)* Improved route to return the user ai usage ([`7fe2f96`](https://github.com/wilsonborba/certifications_api/commit/7fe2f962f98c84b4db2f60005e27b1cacb8299bf))
- *(ai_usage)* Added a query condition improvement for query many on db ([`9626fae`](https://github.com/wilsonborba/certifications_api/commit/9626faedccf672492c86d0781bc5f07341f9b1ae))
- Add Cortex generation policy ([`c89670c`](https://github.com/wilsonborba/certifications_api/commit/c89670c0f6e890d0210865c0c9baa19b7be7b511))
- Merge Cortex generation policy (#8) ([`822e29f`](https://github.com/wilsonborba/certifications_api/commit/822e29f894801d198c7987d9349312cd88a11739))
- Add persistent FSM-backed studies ([`a2b0b59`](https://github.com/wilsonborba/certifications_api/commit/a2b0b59707f16ecdd8d536015257245bb53c7a20))
- Merge FSM-backed studies (#9) ([`4ae4e43`](https://github.com/wilsonborba/certifications_api/commit/4ae4e43d31e638d6ada9f5e1fbea5bc700a3bca1))
- Add selected-source ingestion pipeline ([`91564fa`](https://github.com/wilsonborba/certifications_api/commit/91564fa8a4c5c539fc14d68350ed1fe939ceb8d9))
- Merge selected-source ingestion pipeline (#10) ([`e17ed27`](https://github.com/wilsonborba/certifications_api/commit/e17ed27d1f4404ba87eebd1539965a55800cae0e))
- Add validated question visual contract ([`2de94ca`](https://github.com/wilsonborba/certifications_api/commit/2de94cac15d3e3808a9ea6041bc767eea802b28a))
- Merge question visual contract (#11) ([`58cd2b5`](https://github.com/wilsonborba/certifications_api/commit/58cd2b5b505e7d4438190d79d70b5141091dd0dd))
- Add study completion and compaction lifecycle ([`785141f`](https://github.com/wilsonborba/certifications_api/commit/785141f9610f653d3a69a10bdfcce518f0cb35cb))
- Merge study completion lifecycle (#12) ([`94c0a77`](https://github.com/wilsonborba/certifications_api/commit/94c0a770be57c4f97199655805117ec8148d3409))
- *(plans)* Record authenticated waitlist requests ([`2c0d087`](https://github.com/wilsonborba/certifications_api/commit/2c0d087169ce2b585781b353bfe1af3b4e79a8c2))
- *(waitlist)* Add authenticated email enrollment contract ([`585ac28`](https://github.com/wilsonborba/certifications_api/commit/585ac288a52f7bbd879e6823d69a0c4d6b176115))
- *(db)* Implement postgresql schema & alembic migrations for users, waitlist and completed quizzes (#14) ([`23e9a77`](https://github.com/wilsonborba/certifications_api/commit/23e9a779139f629d726ae78690045027255e1641))
- *(api)* Refactor /waitlist route to postgresql with gateway identity sync & redis backfill (#15) ([`5ccdce8`](https://github.com/wilsonborba/certifications_api/commit/5ccdce81d3a3593b646b8ebc5602afe2f261678f))
- *(ingestion)* Expand SourceKind multimodal parsers and granular section processing (#16) ([`05552dc`](https://github.com/wilsonborba/certifications_api/commit/05552dc6e29c4796d66f7867d95fc74c0bbde0c6))
- *(quizzes)* Implement Public/Private Quiz governance, expirable share links, and public leaderboard (#17) ([`becef54`](https://github.com/wilsonborba/certifications_api/commit/becef5471c616d4c4c775d03fbc7af3e6b323f70))
- *(quota)* Enforce 500MB aggregate storage cap per user ([`fcd2c76`](https://github.com/wilsonborba/certifications_api/commit/fcd2c76370ef1c594d3e00ac6dc6bfa860d49dc7))
- *(quizzes)* Add server-side grading endpoints for answer submission ([`5b075db`](https://github.com/wilsonborba/certifications_api/commit/5b075db3276d53b81150e9f1bb09453ffa7eb9c2))
- *(questions)* Add GET endpoint to retrieve generated questions ([`8564994`](https://github.com/wilsonborba/certifications_api/commit/85649944915cf043e19f750c4377af113678f31f))
- *(telemetry)* Propagate correlation request_id in error responses (#22) ([`c5828c2`](https://github.com/wilsonborba/certifications_api/commit/c5828c25c0af895c78361f56393c7e2c93ca2992))

### 🐛 Bug Fixes

- *(pdf)* Fixed some errors to load correctly the quiz ([`fc05ab8`](https://github.com/wilsonborba/certifications_api/commit/fc05ab817be0825e5e023e336def9ee3381e1997))
- *(cards)* Fixed the return from db or ai ([`947e211`](https://github.com/wilsonborba/certifications_api/commit/947e2115a0b89cc5ff856be3b1b7bde8aa2065cd))
- *(quiz)* Catching the right keys dict questions ([`7caaba5`](https://github.com/wilsonborba/certifications_api/commit/7caaba5a8b8f5e208305a6091832a271806e5c35))
- *(quiz)* Fixed query and context for quiz ([`f1c98e2`](https://github.com/wilsonborba/certifications_api/commit/f1c98e2b06700302884404f298a53fa9f720df9b))
- *(routes)* Added some changes that i forgot ([`d69592b`](https://github.com/wilsonborba/certifications_api/commit/d69592b21ab47ec2d95f1a8ab61308d2830dcf9f))
- *(pdf)* Adjusted the import document ([`049c15f`](https://github.com/wilsonborba/certifications_api/commit/049c15f40f6cf74c7680730972efffa0966aa7d9))
- *(db)* Adjusted inserted row field ([`769a3e7`](https://github.com/wilsonborba/certifications_api/commit/769a3e78d5ee8b92e2a7ddf767b09ec3a1ae8129))
- *(tokens)* Adjusted the set default token ([`1372a29`](https://github.com/wilsonborba/certifications_api/commit/1372a290518bea602c4b1af403df6d47949e8e99))
- *(tokens)* Adjusted the raise error about key on .env ([`d86d53d`](https://github.com/wilsonborba/certifications_api/commit/d86d53db95aaf0ea0233dfabee2f53af22d00b58))
- *(tokens)* Adjusted the response mime type ([`97e01d9`](https://github.com/wilsonborba/certifications_api/commit/97e01d973b8157f137461eb6a1d210fe6539a880))
- *(token)* Get usage per user on ai_client ([`272bf43`](https://github.com/wilsonborba/certifications_api/commit/272bf43e93acc9016e628c6c71930f951dbd41ab))
- *(cert)* Wrong table name fixed for certification by user ([`01f8b42`](https://github.com/wilsonborba/certifications_api/commit/01f8b423321ebd60777522aeff26040b6f1bf1fd))
- *(cortex)* Use raw prompts without client timeout ([`e9c2cd7`](https://github.com/wilsonborba/certifications_api/commit/e9c2cd7341abf33a78b69d540b484a1be9df5dd1))
- *(cortex)* Let study requests control web use ([`91f78a3`](https://github.com/wilsonborba/certifications_api/commit/91f78a3a82c5cc86a7055060f43460b23781a685))
- *(redis)* Require isolated certifications database ([`b4ec2a8`](https://github.com/wilsonborba/certifications_api/commit/b4ec2a866ac1387c76a68b17d1bae350b9aeff2c))
- *(waitlist)* Keep metadata in Redis instead of FSM ([`8f8de9e`](https://github.com/wilsonborba/certifications_api/commit/8f8de9ec603007c0ba5da3ef251ed7d07946ad1a))
- *(db)* Add missing server-side defaults for ORM columns ([`f7015fb`](https://github.com/wilsonborba/certifications_api/commit/f7015fb2edf87d09cc7704432de3493e3f554605))
- *(waitlist)* Trust X-User-Email header and repair Redis backfill ([`a82f726`](https://github.com/wilsonborba/certifications_api/commit/a82f72646e86386abadd2908d0cd0b84412ac637))
- *(quizzes)* Enforce share link usage limit on attempt submission ([`5dc9c2d`](https://github.com/wilsonborba/certifications_api/commit/5dc9c2d11ad01f5a3a9622712bceab0b23e9748d))
- *(quizzes)* Allow anonymous read access to public completed quizzes ([`e9ab9a0`](https://github.com/wilsonborba/certifications_api/commit/e9ab9a080e7aa14f7ffc088e293b7b02235b4843))
- *(quizzes)* Compare owner UUIDs by value, not text ([`5905c9a`](https://github.com/wilsonborba/certifications_api/commit/5905c9a3e166829798f6a71532513c34f3e65267))
- *(generation)* Improve error diagnostics on question contract failure and add logs stream route ([`79e79f7`](https://github.com/wilsonborba/certifications_api/commit/79e79f71aed70e4465b0f61be0faedce357a963c))
- *(systemd)* Correct unit description to Certifications API Service ([`afff75e`](https://github.com/wilsonborba/certifications_api/commit/afff75e4fbca198cf7717c4b971f0908f9270424))
- *(question-generation)* Forward skip_security and add robust truncated JSON recovery ([`98d175d`](https://github.com/wilsonborba/certifications_api/commit/98d175d15333c4a313f5dd8c106d93fe2e4b65c4))
- *(generation)* Save questions incrementally and constrain prompt target count ([`34e0b81`](https://github.com/wilsonborba/certifications_api/commit/34e0b8190ada3059959d57918c5ff5aa919ec14a))
- *(ingest)* Handle video and audio sources without explicit selection range ([`287b16e`](https://github.com/wilsonborba/certifications_api/commit/287b16ea88198374459b0b5904a0b60c2b7645a0))

### 💼 Other Changes

- Initial commit ([`b11367b`](https://github.com/wilsonborba/certifications_api/commit/b11367b4a521137e5f0b448dcf31fc1ba3b1e6b7))
- Added get question id in quiz_handler ([`3262ef3`](https://github.com/wilsonborba/certifications_api/commit/3262ef3a7024aa9ac7ee13c7fe77d720b30dbc6d))
- *(questions)* Start fixing the question saving error ([`1ea5497`](https://github.com/wilsonborba/certifications_api/commit/1ea5497a6367ce27f92e5b8cb70316e502cc69be))
- *(questions)* Completed  fixing the question saving error for grok topics ([`35125a9`](https://github.com/wilsonborba/certifications_api/commit/35125a928616966ad26d73affe72de3e9708a300))
- *(questions)* Completed  fixing the question saving error for grok PDF ([`6b603c2`](https://github.com/wilsonborba/certifications_api/commit/6b603c21f4768f249cb99cb5de5678b5b8583186))
- Rename Certifications API identity ([`045f774`](https://github.com/wilsonborba/certifications_api/commit/045f774dfa461757caa36e45fac51b23d643a020))
- Rename Certifications database table references ([`cf88d3e`](https://github.com/wilsonborba/certifications_api/commit/cf88d3ef4770c451aed0c4d27d800261738a38e0))
- Migrate Certifications API dependencies to pyproject ([`94c153b`](https://github.com/wilsonborba/certifications_api/commit/94c153b4f2662345162fbe68b8e96be314ad5fc7))
- Keep certifications api document-only ([`abe4d76`](https://github.com/wilsonborba/certifications_api/commit/abe4d76aeea7e99c9c3a3766be0e5b7139e561af))
- Use FSM media API for studies ([`11fde27`](https://github.com/wilsonborba/certifications_api/commit/11fde2726f29f56eac2072144092b09b3e3c5eac))
- Certifications Cortex request policy ([`b4a27f9`](https://github.com/wilsonborba/certifications_api/commit/b4a27f9519ac8d4629b0eb2ead77e35368780561))
- Certifications PostgreSQL migration bootstrap ([`8916bf7`](https://github.com/wilsonborba/certifications_api/commit/8916bf74689f27d507b2098084f19b0b38796438))
- User-controlled Cortex web research ([`233af0f`](https://github.com/wilsonborba/certifications_api/commit/233af0f4611574d9a22986dee28c40019329fef4))
- Persist plan waitlist requests ([`7cc64dc`](https://github.com/wilsonborba/certifications_api/commit/7cc64dc1362e6fb057df22298ec11d0e541262b8))
- Isolate Certifications Redis database ([`b4a0ace`](https://github.com/wilsonborba/certifications_api/commit/b4a0acebb8878cf79a7753ef4b4b89f9a0039bd8))
- Add authenticated waitlist contract ([`f4173b0`](https://github.com/wilsonborba/certifications_api/commit/f4173b070f02ed32952ca4215471604e36a326c5))
- Keep waitlist metadata in Redis ([`56bb5b0`](https://github.com/wilsonborba/certifications_api/commit/56bb5b00363d2b62422dd956e8bf816e9cd3d7c7))
- Merge feature/quota-and-anonymous-access into feature/main

Refs #18, #19 ([`608d07a`](https://github.com/wilsonborba/certifications_api/commit/608d07a7fc6144b9f34f88b650d09df2f15ff1ce))
- Merge feature/quiz-taking-and-scoring into feature/main ([`f6d29c6`](https://github.com/wilsonborba/certifications_api/commit/f6d29c63174b7c6f640c81f51ba1225cd3e1e1c0))
- Merge fix/uuid-owner-comparison into feature/main ([`cb9b812`](https://github.com/wilsonborba/certifications_api/commit/cb9b812e6e66c208a67e70f3c75273e0336a047a))

### 🚜 Refactor

- Rename Accredit API identity to Certifications ([`d6f09f0`](https://github.com/wilsonborba/certifications_api/commit/d6f09f02e5ade2057c1b15bd9df01f905fb2d5ff))
- Rename Certifications database table references ([`e50bc43`](https://github.com/wilsonborba/certifications_api/commit/e50bc43c5b01557b1611e2247be708a717a1b8c3))
- Remove website source adapters ([`28371bc`](https://github.com/wilsonborba/certifications_api/commit/28371bc42849cc405c9e2a9ef79c2b3baaab532d))
- Remove user token configuration ([`01533a9`](https://github.com/wilsonborba/certifications_api/commit/01533a95e98ff43aef9683e793d3ca107552d32c))
- Merge token configuration removal (#7) ([`d33b2c0`](https://github.com/wilsonborba/certifications_api/commit/d33b2c0ca57f6a803e10cd8f1cedac33be6d9e8a))
- Use FSM media API for studies ([`a09bb87`](https://github.com/wilsonborba/certifications_api/commit/a09bb879291a9379e2eedbdf4bac99611889e12a))
- *(prompt)* Remove d2 diagram generation requirement ([`2296522`](https://github.com/wilsonborba/certifications_api/commit/229652231873ac6ee6a33c046e5808c695821e95))

### ⚙️ Miscellaneous Tasks

- *(env)* Initial structure of app created ([`3a99ec2`](https://github.com/wilsonborba/certifications_api/commit/3a99ec25b7363745f875eed4dfc2da0556fc4f9c))
- *(env)* Created a exploration dir to have files ([`1c8d4b6`](https://github.com/wilsonborba/certifications_api/commit/1c8d4b60effb5e702a1321c60950dbab4ed15a24))
- *(runtime)* Configure accredit api endpoint ([`f8db16a`](https://github.com/wilsonborba/certifications_api/commit/f8db16a03da63b2d1031ee311ef9b873afed3986))
- *(runtime)* Merge accredit api endpoint configuration ([`ba8ac21`](https://github.com/wilsonborba/certifications_api/commit/ba8ac21e8916e8f3a8e0b3370240d823ac592fe4))
- Migrate Certifications API dependencies to pyproject ([`3cc8dec`](https://github.com/wilsonborba/certifications_api/commit/3cc8decc400e4681164b2703ad52764e666b277e))
- *(dal)* Prepare Alembic bootstrap for durable records ([`d822196`](https://github.com/wilsonborba/certifications_api/commit/d8221960f6a3dee07912fc433d987823b61e5099))
- Remove unused openrouter_models.json ([`5588f8e`](https://github.com/wilsonborba/certifications_api/commit/5588f8ecd7b0e3e2f7d13e6f709b257c310d6e4c))
- *(release)* Prepare v1.0.0 release documentation and changelog ([`dc2078e`](https://github.com/wilsonborba/certifications_api/commit/dc2078e38824a36c919801b76fa45fb264658a6b))
<!-- generated by git-cliff -->
