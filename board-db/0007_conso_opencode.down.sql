-- Retour arrière de 0007 : supprime board.conso_opencode_day. Rejouable (IF EXISTS), ne touche à rien d'autre.
BEGIN;

DROP TABLE IF EXISTS board.conso_opencode_day;

COMMIT;
