-- Retour arrière de 0010 : SUPPRIME les lignes de détail Sonnet (recalculables depuis les journaux locaux) puis
-- restaure la contrainte de 0004. Rejouable. Inutile pour revenir à l'ancien binaire.
BEGIN;

DELETE FROM board.conso_day WHERE family IN ('sonnet-5-5', 'sonnet-5-6');
ALTER TABLE board.conso_day DROP CONSTRAINT IF EXISTS conso_day_family_check;
ALTER TABLE board.conso_day ADD CONSTRAINT conso_day_family_check
    CHECK (family IN ('sonnet', 'haiku', 'autre', 'opencode', 'total'));

COMMIT;
