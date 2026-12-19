-- Widen app_releases.platform CHECK constraint to allow unified macos and ios downloads.
ALTER TABLE app_releases DROP CONSTRAINT IF EXISTS app_releases_platform_check;
ALTER TABLE app_releases ADD CONSTRAINT app_releases_platform_check CHECK (platform IN ('android', 'linux-x64', 'macos', 'ios'));
