-- Verrou d'ownership cloud (revue du 30/12, note §11.1 du mégaplan).
-- Évite le double producteur : une réservation atomique par référence (DAI-xxxx ou !iid)
-- avant tout POST /fire vers une routine Claude Cloud. TTL court + libération explicite.
-- Schéma board, rôle dédié board_app (BOARD_DATABASE_URL). Réversible (0012_cloud_ownership.down.sql).
BEGIN;

CREATE TABLE IF NOT EXISTS board.cloud_ownership (
    ref_key     text PRIMARY KEY,
    owner       text NOT NULL,              -- persona pilote : 'revue-mr', 'correctif-feedback'
    branch      text NOT NULL DEFAULT '',   -- branche courte, jamais de secret
    sha         text NOT NULL DEFAULT '',   -- SHA court ou vide
    claim_id    text NOT NULL,              -- idempotence du fire
    claimed_at  timestamptz NOT NULL DEFAULT now(),
    expires_at  timestamptz NOT NULL,
    released_at timestamptz
);

CREATE INDEX IF NOT EXISTS idx_cloud_ownership_active
    ON board.cloud_ownership (expires_at)
    WHERE released_at IS NULL;

GRANT SELECT, INSERT, UPDATE, DELETE ON board.cloud_ownership TO board_app;

COMMIT;
