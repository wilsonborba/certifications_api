# Source-grounded generation visuals (2.2.1 candidate)

Status: planner, finite PNG renderer, existing Cortex-turn integration, transactional
question/version/visual persistence and pinned learner/results byte routes are
implemented. The test-generated quiz is an isolated real application pipeline
with a deterministic Cortex fixture; it is not a production Thalis acceptance claim.

The backend offers finite candidate references in the existing Thalis turn. Each
candidate uses familiar `visual`, `fields`, `rows`, `mapping`, and `config` keys,
plus `visual_ref`, `source_id`, `source_sha256`, and the explicitly owned
`renderer_template`/`renderer_version` (source-bar/table/relations v1). These are
finite Certifications rendering templates, not fabricated Reports catalog IDs. The additive provider-output
question field is optional `visual_refs: [reference]`, defaulting to empty for old
providers/text-only questions. At most one exact offered reference may be selected
for the question's cited source. Unknown IDs, another source's ID and URLs fail
validation. Values, labels, units, styling and geometry are never model inputs to
the renderer. No duplicate model turn is needed.

The current module supports a nonnegative single-measure category bar chart,
a faithful small table, and a finite directed relationship diagram from explicit
source/target/relationship columns. It does not guess numeric facts from prose,
PDF/image/audio bytes, missing values or ambiguous CSV. Unsupported/large/unsafe
sources stay text-only. All displayed rows and metadata are source-owned; no
aggregation, ranking, cropping, silent row truncation or invented zero is applied.
Multiple measures or mixed units use their original labelled table. Explicit
answer-key/solution columns are not offered as learner visuals.

Caps:256KiB visible source context,12 complete rows,5 fields,2 candidates per
source; diagram6 nodes/edges with a deterministic readable adjacent-level DAG
layout. Labels must fit without truncation. PNG1024x640,4MiB maximum. Uniform
neutral styling has no correct-choice highlights. The PNG contains only IHDR,
IDAT and IEND chunks, with no hidden answer/URL/alt-text payload. It uses the
existing image0.25.10 and bundled IBM Plex Sans Thai; rustybuzz0.20.1 was already
locked through the certificate renderer and is now a direct shaping dependency.
No HTML/SVG interpreter, browser, remote renderer or infrastructure is introduced.

Source policy: Reports must carry authoritative fields/units/filter/aggregation
and visual meaning with the selected row snapshot. The existing rows-only source
bytes are not sufficient proof of historical metadata. New source context must be
fingerprinted; old row-only snapshots remain readable/text-only instead of being
silently relabelled. Restricted Reports data remains restricted even when drawn;
existing publication provenance/permission checks must apply to generated PNGs.
Source permissions and captured material are rechecked before first durable
persistence. File/note visuals may use only selected, structurally supported data,
not an unrelated part of the original source or a course dump.

Persistence: reuse `question_visuals`, immutable question
`visual_ids`, `question_version_visual_refs`, FSM and Reports provenance. Generated
artifacts exist before generation completes and survive background/resumed
work without an author browser. Ordinary taking/results DTOs remain answer-neutral
and expose bytes only through the existing owned pinned-version visual endpoint.
Selected references are validated before uploading; newly unreferenced FSM
bytes/documents are compensated on failure. The final Draft/Active lifecycle lock remains the
write gate. Explicit additive migration026 records generated source/hash/reference and owned renderer template/version on the existing visual row. Historical metadata remains NULL; no provenance is invented. No external endpoint is added.

Authoritative approvals: Hippo19d7a299b5314c66af9a82c7ef03c008,
db9b7c223cd7416caf3ae0dc54368c34,2e4ec0fe2a9d4847a807fee0dc668bf9,
4d53d93fb8814efcbc74d7daa2fa5444. Keep ordinary submitted feedback/retakes separate
from advance editor disclosure. Other applications' source remains untouched.


## Supported source and deployment boundaries

- New Reports snapshots retain authoritative fields, labels, units, missing-value
  policy, denominator metadata, filters, equation, language and native visual
  meaning alongside canonical rows. The snapshot lineage fingerprints that
  context. A rows-only legacy snapshot stays text-only; it never acquires new
  metadata retroactively. Current access and both rows and meaning are checked
  again after generation, before the first PNG upload.
- Selected UTF-8 CSV files with a complete header and full-source selection, and
  explicit complete Markdown tables from selected file/note text, can produce
  finite visuals. The ordinary text-selection and source integrity checks still
  run first. Prose, PDFs, images, audio, unsupported documents, malformed tables,
  oversized data and labels that cannot be rendered faithfully stay text-only.
  No OCR/LLM fact extraction is added for optional visuals.
- At most four structured source contexts and eight offered visual candidates
  consume at most 8KiB of extra private prompt context. This bounds optional
  visualization work without reducing existing upload or generation quotas.
- A generated question may choose zero or one same-source offered reference.
  Unknown/invented references are known unusable provider output, retain provider
  correlation and use the existing no-replay guard. Language correction must
  preserve the selected reference identity. There is no additional AI call.
- The original PNG, immutable question version, scalar source/template identity
  and existing Reports provenance commit before completion. Report permissions
  and publication restrictions apply equally to derived pixels. The existing
  attempt/question-version/visual route serves owned archived bytes; the public
  learner DTO remains unchanged and receives no source rows, keys or arbitrary URL.

Apply `026_v2_generated_visual_provenance.sql` explicitly after025 and before
activation. It adds five nullable scalar columns and one partial index; existing
visuals/references remain intact and unknown provenance remains NULL. The SQL is
idempotent on PostgreSQL. Runtime never migrates. Rollback means restoring the
previous binary while retaining additive026 and all existing assets; do not drop
provenance or delete shared FSM bytes. Failed writes compensate only newly staged
unreferenced assets/documents, using the existing durable cleanup queue if needed.
Completed job reopening reuses the same persisted result without another model
turn/upload. No new runtime credentials, renderer service or public route is needed.
