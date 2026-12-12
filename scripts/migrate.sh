#!/usr/bin/env bash
set -euo pipefail

# Structural provisioning is explicit. No database connection occurs in dry-run.
DIR=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
mode=${1:---dry-run}
expected_database=${2:-}
if [[ "$mode" != --dry-run && "$mode" != --yes ]] || (( $# > 2 )); then
  printf 'Usage: %s [--dry-run|--yes DATABASE_NAME]\n' "${0##*/}" >&2
  exit 2
fi
if [[ "$mode" == --yes && -z "$expected_database" ]]; then
  printf 'Explicit DATABASE_NAME is required for --yes.\n' >&2
  exit 2
fi
files=("$DIR"/migrations/*.sql)
for file in "${files[@]}"; do
  [[ -f "$file" && "${file##*/}" =~ ^[0-9]+_[A-Za-z0-9_]+\.sql$ ]] || {
    printf 'Invalid numbered migration file.\n' >&2; exit 1;
  }
done
if [[ "$mode" == --dry-run ]]; then
  printf 'Structural migration plan (no database connection):\n'
  for file in "${files[@]}"; do printf '%s\n' "${file##*/}"; done
  printf 'Apply only to a verified empty v2 database, or a database managed by this migration ledger.\n'
  printf 'Legacy data reset and backup restoration are separate owner actions.\n'
  exit 0
fi
[[ -n "${DATABASE_URL:-}" ]] || { printf 'DATABASE_URL must be set.\n' >&2; exit 1; }
# libpq does not expand a connection URI from PGDATABASE. Translate it into
# environment variables so passwords never appear in psql process arguments.
run_psql() {
  python3 -c '
import os, sys
from urllib.parse import urlsplit, parse_qsl, unquote
try:
    url = urlsplit(os.environ["DATABASE_URL"])
    if url.scheme not in ("postgres", "postgresql") or not url.hostname or not url.path.strip("/") or url.fragment:
        raise ValueError()
    values = {"PGHOST": url.hostname, "PGPORT": str(url.port or 5432),
              "PGDATABASE": unquote(url.path[1:])}
    if url.username is not None: values["PGUSER"] = unquote(url.username)
    if url.password is not None: values["PGPASSWORD"] = unquote(url.password)
    options = {"sslmode": "PGSSLMODE", "sslcert": "PGSSLCERT", "sslkey": "PGSSLKEY",
               "sslrootcert": "PGSSLROOTCERT", "connect_timeout": "PGCONNECT_TIMEOUT",
               "application_name": "PGAPPNAME", "options": "PGOPTIONS"}
    for key, value in parse_qsl(url.query, keep_blank_values=True):
        if key not in options: raise ValueError()
        values[options[key]] = value
except (ValueError, KeyError):
    sys.exit("DATABASE_URL must be a PostgreSQL URI with supported connection options.")
os.environ.update(values)
os.execvp("psql", ["psql", *sys.argv[1:]])
' "$@"
}
actual_database=$(run_psql -X -qAt -v ON_ERROR_STOP=1 -c 'SELECT current_database()')
[[ "$actual_database" == "$expected_database" ]] || {
  printf 'Database identity does not match the explicit DATABASE_NAME. No migration applied.\n' >&2
  exit 1
}
{
  cat <<'SQL'
\set ON_ERROR_STOP on
BEGIN;
SELECT current_database() = :'expected_database' AS correct_database \gset
\if :correct_database
\else
\echo 'Database identity changed. No migration applied.'
DO $$ BEGIN RAISE EXCEPTION 'migration_refused'; END $$;
\endif
SELECT pg_advisory_xact_lock(1634955109, 46);
-- Refuse an untracked database with existing v2 tables. Never infer a baseline.
SELECT to_regclass('certifications_schema_migrations') IS NOT NULL AS ledger_exists,
       EXISTS (SELECT 1 FROM pg_tables WHERE schemaname = current_schema()
               AND tablename <> 'certifications_schema_migrations') AS existing_tables \gset
\if :ledger_exists
\else
\if :existing_tables
\echo 'Existing untracked schema: explicit operator review is required.'
DO $$ BEGIN RAISE EXCEPTION 'migration_refused'; END $$;
\endif
\endif
CREATE TABLE IF NOT EXISTS certifications_schema_migrations (
  version TEXT PRIMARY KEY,
  sha256 TEXT NOT NULL CHECK(length(sha256) = 64),
  applied_at TIMESTAMPTZ NOT NULL DEFAULT CURRENT_TIMESTAMP
);
SQL
  for file in "${files[@]}"; do
    name=${file##*/}
    checksum=$(sha256sum "$file" | cut -d ' ' -f1)
    cat <<SQL
SELECT EXISTS (SELECT 1 FROM certifications_schema_migrations WHERE version = '$name' AND sha256 <> '$checksum') AS changed \gset
\if :changed
\echo 'Migration checksum changed: $name'
DO \$\$ BEGIN RAISE EXCEPTION 'migration_refused'; END \$\$;
\endif
SELECT NOT EXISTS (SELECT 1 FROM certifications_schema_migrations WHERE version = '$name') AS pending \gset
\if :pending
\echo 'Applying $name'
SQL
    cat "$file"
    printf "\nINSERT INTO certifications_schema_migrations(version, sha256) VALUES ('%s', '%s');\n" "$name" "$checksum"
    printf '%s\n' '\endif'
  done
  printf 'COMMIT;\n'
} | run_psql -X -q -v ON_ERROR_STOP=1 -v expected_database="$expected_database"
printf 'Structural migrations complete.\n'
