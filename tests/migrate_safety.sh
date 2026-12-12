#!/usr/bin/env bash
set -euo pipefail
repo=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
scratch=$(mktemp -d)
trap 'rm -rf "$scratch"' EXIT
mkdir "$scratch/bin"
cat > "$scratch/bin/psql" <<'MOCK'
#!/usr/bin/env bash
set -euo pipefail
printf '%s\n' "$*" >> "$MIGRATION_CALLS"
[[ "$*" != *"private-test-connection"* ]]
[[ "${PGDATABASE:-}" == certifications_test ]]
[[ "${PGPASSWORD:-}" == private-test-connection ]]
if [[ "$*" == *"SELECT current_database()"* ]]; then
  printf '%s\n' "${MOCK_DATABASE:-certifications_test}"
else
  cat > "$MIGRATION_SQL"
  exit "${MOCK_APPLY_STATUS:-0}"
fi
MOCK
chmod +x "$scratch/bin/psql"
export PATH="$scratch/bin:$PATH"
export MIGRATION_CALLS="$scratch/calls" MIGRATION_SQL="$scratch/sql"
export DATABASE_URL=postgresql://fixture:private-test-connection@localhost/certifications_test
"$repo/scripts/migrate.sh" --dry-run > "$scratch/plan"
[[ ! -e "$MIGRATION_CALLS" ]]
"$repo/scripts/migrate.sh" > /dev/null
[[ ! -e "$MIGRATION_CALLS" ]]
if "$repo/scripts/migrate.sh" --yes > /dev/null 2>&1; then exit 1; fi
[[ ! -e "$MIGRATION_CALLS" ]]
if MOCK_DATABASE=wrong_database "$repo/scripts/migrate.sh" --yes certifications_test > /dev/null 2>&1; then exit 1; fi
[[ ! -e "$MIGRATION_SQL" ]]
"$repo/scripts/migrate.sh" --yes certifications_test > /dev/null
grep -Fq "current_database() = :'expected_database'" "$MIGRATION_SQL"
grep -Fq 'pg_advisory_xact_lock' "$MIGRATION_SQL"
grep -Fq 'Existing untracked schema' "$MIGRATION_SQL"
grep -Fq 'Migration checksum changed' "$MIGRATION_SQL"
if LC_ALL=C grep -q $'\033' "$MIGRATION_SQL"; then exit 1; fi
grep -Fxq 'BEGIN;' "$MIGRATION_SQL"
grep -Fxq 'COMMIT;' "$MIGRATION_SQL"
[[ "$(grep -c '^INSERT INTO certifications_schema_migrations' "$MIGRATION_SQL")" == "$(find "$repo/migrations" -name '*.sql' | wc -l)" ]]
if MOCK_APPLY_STATUS=17 "$repo/scripts/migrate.sh" --yes certifications_test > /dev/null 2>&1; then exit 1; fi
printf 'Migration safety fixture passed. No database connection was made.\n'
