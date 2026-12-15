-- Retour arrière de 0004 : supprime board.conso_day. Rejouable (IF EXISTS), ne touche à rien d'autre.
BEGIN;

DROP TABLE IF EXISTS board.conso_day;

COMMIT;
