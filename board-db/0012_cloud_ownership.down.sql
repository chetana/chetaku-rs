-- Retour de la migration 0012_cloud_ownership.sql.
BEGIN;
DROP INDEX IF EXISTS board.idx_cloud_ownership_active;
DROP TABLE IF EXISTS board.cloud_ownership;
COMMIT;
