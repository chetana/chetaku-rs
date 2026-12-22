-- `ticket.title` : titre Jira du ticket (colonne gauche de la page Semaine). NULL = inconnu.
-- Rejouable (IF NOT EXISTS).
BEGIN;

ALTER TABLE board.ticket ADD COLUMN IF NOT EXISTS title text
    CHECK (length(title) <= 120);

COMMIT;
