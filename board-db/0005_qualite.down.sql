-- Retour arrière de 0005 : retire l'index puis la colonne author_account_id de
-- board.ticket_status_event (les événements eux-mêmes sont conservés).
-- Rejouable (IF EXISTS), ne touche à rien d'autre.
BEGIN;

DROP INDEX IF EXISTS board.ticket_status_event_author_idx;
ALTER TABLE board.ticket_status_event DROP COLUMN IF EXISTS author_account_id;

COMMIT;
