-- Retour arrière de 0009 : retire board.ticket.title. Rejouable.
BEGIN;

ALTER TABLE board.ticket DROP COLUMN IF EXISTS title;

COMMIT;
