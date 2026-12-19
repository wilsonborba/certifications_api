-- Widen app_releases.platform CHECK constraint to allow unified macos and ios downloads (SQLite).
CREATE TABLE app_releases_new (
    id TEXT PRIMARY KEY CHECK(id <> ''),
    platform TEXT NOT NULL CHECK(platform IN ('android', 'linux-x64', 'macos', 'ios')),
    version TEXT NOT NULL CHECK(version <> ''),
    build_number BIGINT NOT NULL CHECK(build_number > 0),
    fsm_ref TEXT NOT NULL CHECK(fsm_ref <> ''),
    sha256 TEXT NOT NULL CHECK(length(sha256) = 64),
    size_bytes BIGINT NOT NULL CHECK(size_bytes > 0 AND size_bytes <= 536870912),
    is_active INTEGER NOT NULL DEFAULT 0 CHECK(is_active IN (0, 1)),
    created_at BIGINT NOT NULL,
    UNIQUE(platform, version, build_number)
);
INSERT INTO app_releases_new(id, platform, version, build_number, fsm_ref, sha256, size_bytes, is_active, created_at)
    SELECT id, platform, version, build_number, fsm_ref, sha256, size_bytes, is_active, created_at FROM app_releases;
DROP TABLE app_releases;
ALTER TABLE app_releases_new RENAME TO app_releases;
CREATE UNIQUE INDEX IF NOT EXISTS app_releases_active_platform ON app_releases(platform) WHERE is_active = 1;
