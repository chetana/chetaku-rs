-- Retour arrière de 0008 : supprime les requêtes puis les sessions. Rejouable (IF EXISTS), ne touche à rien d'autre.
BEGIN;

DROP TABLE IF EXISTS board.sql_query;
DROP TABLE IF EXISTS board.sql_session;

COMMIT;
