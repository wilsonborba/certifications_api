# Public question retrieval

The catalog combines literal prompt/title/tag matches with semantic candidates. Literal matches retain priority. The response schema, language/origin filters, distinct question-version pagination and public provenance remain unchanged.

## Data and eligibility

Only the displayed prompt and displayed alternative text from a current **public Active** quiz enter the embedding projection. Answer flags/keys, explanations, citations, source documents, author identity and private or Draft content are excluded. A shared immutable question version has one embedding per retrieval profile regardless of its public quiz memberships.

The worker checks current public membership and source hash before dispatch and after inference. Catalog retrieval checks eligibility while ranking, while assembling candidates, and in a final bounded exact-origin query after asynchronous document/tag reads. Stale vectors never confer visibility. Removing the last indexed public membership removes its derived vector. A delayed or replaced claim cannot resurrect a withdrawn version.

Publication and current membership changes reuse the existing transactional projection refresh. Existing content is populated with the bounded, resumable public-search rebuild command. Repeating an unchanged rebuild preserves ready vectors and does not repeat inference.

## Deployment contract

1. The database administrator enables the installed `vector` extension in this application's database. Migration 025 deliberately does not create extensions or change application privileges.
2. Run the normal migration helper, inspecting its plan/ledger first. Migration 025 adds the derived projection fields and pgvector table/index. It does not call an inference provider or alter canonical question content.
3. Optional service environment: `PUBLIC_SEARCH_EMBEDDING_URL` is a trusted bare HTTP(S) Ollama origin. Leave blank to disable inference and retain literal search. User requests cannot select an endpoint, model or profile. Do not expose the provider publicly.
4. Restart the API normally. One background worker claims at most one source at a time using a compare-and-set lease. The worker and catalog query adapter share a single inference slot in each process; busy query inference immediately falls back to literal search. The current deployment uses one API process.
5. Inspect a dry run: `certifications-api --rebuild-public-question-search --batch-size 25`. For an authorized backfill, add `--write`; continue with `--after-quiz-id` set to the returned cursor until `has_more` is false. Stop on a failed quiz rather than skipping it. This command rebuilds approved public display projections only; it never replays generation jobs.
6. Observe derived pending/processing/ready/failed counts without dumping stored text or vectors. Failed embeddings retry after 60 seconds; provider failures cause a 30-second local cooldown. Withdrawals are enforced by fresh relational visibility even during an outage or backfill.

The pinned contract is EmbeddingGemma2 retrieval v2, public model `embeddinggemma-2:270m-q8_0-text`, digest `c21dd30c1e38444d3b4faa091407b6fa97221447b4965d74931d43d7f09bbbfd`, 768 dimensions. Tags/digest are checked before and after each batch. Queries use `task: search result | query: `; documents use `title: <title> | text: <body>`. Chunks cover all UTF-8 text with at most 1792 total request bytes, `truncate:false`, and payload-byte-weighted normalized vectors with final L2 normalization. The profile hash includes the immutable model and these policies, preventing mixed-vector ranking.

Requests have bounded response sizes, timeouts, concurrency and query rate/cache limits. No vectors, provider bodies or query/source text are logged. Query inference has a five-second total deadline, documents 30 seconds; any adapter/index error falls back to the existing literal catalog query. Source text exceeding 64 KiB remains literal-searchable without semantic inference.

The cosine floor of 0.68 is **provisional**, calibrated on three synthetic public facts and the approved public geometry/astronomy demo, English paraphrases, independent Portuguese paraphrases and an unrelated query. It is a conservative retrieval floor, not a universal relevance guarantee. Exact literal matches remain available below it. Ranking must be reviewed against a broader public-only evaluation set before changing this value.

For an inference rollback, clear the optional provider origin and restart normally; literal search remains available. Preserve the additive migration and existing canonical data. Old derived profiles can remain unused until an explicitly reviewed cleanup; do not drop canonical content or replay generation.

## Isolated verification

Default tests use independent SQLite fixtures and a loopback Ollama HTTP double. No production credentials or database are read. `semantic_public_search` covers pending/Draft/private sources, outage fallback, idempotence, shared versions, filtering and withdrawal during inference.

The ignored PostgreSQL test requires an explicit `CERTIFICATIONS_SEMANTIC_TEST_DATABASE_URL` for a localhost-only disposable database named `certifications_semantic_test`, role `certifications_semantic_fixture`, without a password. It provisions that fixture's extension/schema, checks migration prerequisites/idempotence, concurrent claims, pgvector ranking and withdrawal. Use a pgvector PostgreSQL image, not the application's database.

The separate ignored real-provider test requires `CERTIFICATIONS_SEMANTIC_TEST_EMBEDDING_URL` and an approved inference capacity window. It sends only the test's synthetic public facts and queries, verifies the pinned adapter, multilingual paraphrase ranking, unrelated-query rejection and withdrawal. Provider outage and model drift must leave literal search usable.
