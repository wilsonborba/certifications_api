# certifications_api

Backend API and Ingestion Engine for Asodya Certifications.

## Overview

`certifications_api` powers the core exam simulation, question governance, multimodal document/media ingestion, and quiz evaluation workflows for the Asodya Certifications platform.

## Key Features

- **Multi-Modal Document & Media Ingestion**: End-to-end ingestion pipeline supporting PDFs, documents, and media streams with intelligent text extraction and slicing.
- **Dynamic Quiz & Exam Generation**: AI-driven quiz evaluation, question governance, scoring, and performance analytics.
- **Request Tracing & Telemetry**: Built-in `RequestIdMiddleware` generating and propagating UUID `X-Request-ID` across all response headers and exception payloads.
- **Public Waitlist & Access Control**: Seamless waitlist registration contracts and anonymous/quota tier governance.

## Architecture & Tech Stack

- **Runtime**: Python 3.12+ / FastAPI / Pydantic
- **Databases & Cache**:
  - PostgreSQL (Alembic migrations for studies, questions, attempts, and waitlists)
  - Redis (caching and rate limits)
- **Deployment**: Managed as a systemd service (`certifications-api.service`).

## Getting Started

### Prerequisites

- Python 3.12+
- `uv` or `pip`
- PostgreSQL & Redis

### Installation

```bash
git clone git@github.com:wilsonborba/certifications_api.git
cd certifications_api

uv venv
source .venv/bin/activate
uv pip install -e .
```

### Running Locally

```bash
uvicorn src.main:app --host 0.0.0.0 --port 8001 --reload
```

## Changelog & Releases

Changelogs are maintained and generated using [git-cliff](https://git-cliff.org).

```bash
git cliff -o CHANGELOG.md --tag <tag>
```

## License

Proprietary © Asodya. All rights reserved.

### Apple installation channels

`CERTIFICATIONS_APPLE_RELEASE_MANIFEST_PATH` selects a private, operator-owned JSON release manifest at service startup. Omit it until a real channel is approved. Missing configuration returns `available: false` from `GET /downloads/macos-arm64`, `/downloads/macos-x64` and `/downloads/ios`. An unreadable or invalid configured manifest returns 503. This reader does not register, sign, notarize, publish or activate releases.

The schema is `{"schema_version":1,"releases":[...]}`. Mac entries use `platform` (`macos-arm64` or `macos-x64`), `version`, positive `build_number`, safe `.zip` `filename`, `size_bytes` (at most 512 MiB), `sha256`, app-scoped `fsm_key`, `architectures`, `minimum_os_version`, `signing_team_id`, `signing_identity_sha256`, nonzero UUID `notarization_id` and `readiness_receipt_sha256`. Operators must first verify the exact signed and notarized package, including every nested binary and a real install/launch, and preserve the referenced readiness receipt. These attestations are not a substitute for signing verification. Mac metadata exposes only the fixed gateway byte path; GET and HEAD `/downloads/{macos-arm64|macos-x64}/zip` use existing scoped FSM transport. GET withholds the terminal chunk until exact length, digest and EOF match. Neither FSM keys nor signing/operator records appear in public metadata.

iOS entries use `platform: "ios"`, `version`, positive `build_number`, `channel` (`app_store` or `testflight`), strict official `install_url`, `readiness_receipt_sha256` and past RFC3339 `verified_at`. One approved app supports iPhone and iPad. Unsigned device applications, simulator applications, arbitrary URLs and IPA downloads are not installation channels. Verify bundle identity, real device installation and study-link association before configuring availability. Replace the manifest and restart only through reviewed release operations; the reader snapshots configuration at startup and writes nothing.
