-- Qualité (job-dashboard, page Semaine, section Qualité). ADDITIF, rejouable, réversible
-- (0005_qualite.down.sql). `author_account_id` = accountId Jira de l'auteur de la transition
-- (historique `ticket_status_event`). NULL = inconnu : toutes les lignes antérieures à cette
-- migration, plus les renvois sans auteur pendant la fenêtre de déploiement du collecteur.
-- Le backfill (renvoi des transitions du cache Semaine avec leur auteur) remplit la colonne
-- par UPDATE ciblé côté API (SQL_EVENTS_AUTHOR), jamais par écrasement avec NULL.
-- À jouer par un rôle propriétaire (admin), jamais par board_app, puis rejouer 0000_role.sql
-- (accorde UPDATE à board_app sur ticket_status_event, requis par le remplissage d'auteur).
BEGIN;

ALTER TABLE board.ticket_status_event ADD COLUMN IF NOT EXISTS author_account_id text
    CHECK (author_account_id IS NULL OR (length(author_account_id) BETWEEN 1 AND 64 AND author_account_id ~ '^[A-Za-z0-9._:-]+$'));

CREATE INDEX IF NOT EXISTS ticket_status_event_author_idx ON board.ticket_status_event (author_account_id, to_status, at);

COMMIT;
