-- Retour arrière de 0006 : retire la table correction_day (les agrégats du jour sont perdus, la source
-- djust-sales ai_event/correction_event n'est pas touchée). Rejouable (IF EXISTS).
BEGIN;

DROP TABLE IF EXISTS board.correction_day;

COMMIT;
