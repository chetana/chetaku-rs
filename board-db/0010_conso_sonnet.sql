-- Détail Sonnet par version dans la conso (page Semaine) : familles 'sonnet-5-5' et 'sonnet-5-6' de board.conso_day.
-- Elles sont déjà comprises dans 'sonnet' (qui reste le total Sonnet) : ne jamais les additionner aux totaux.
-- ADDITIF (élargit la contrainte CHECK, aucune ligne modifiée), rejouable, réversible (0010_conso_sonnet.down.sql).
-- Compatible avec le binaire précédent, qui ignore ces lignes à la lecture. Aucun droit à rejouer (même table).
BEGIN;

ALTER TABLE board.conso_day DROP CONSTRAINT IF EXISTS conso_day_family_check;
ALTER TABLE board.conso_day ADD CONSTRAINT conso_day_family_check
    CHECK (family IN ('sonnet', 'haiku', 'autre', 'opencode', 'total', 'sonnet-5-5', 'sonnet-5-6'));

COMMIT;
