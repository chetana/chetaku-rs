-- Retour arrière de 0002 : remet la vue v_alerts de 0001, retire la règle et la colonne author. Ne touche à rien d'autre.
-- Fonctions retirées : retour_auteur, retour_departs, retour_arrivee, retour_doublon, retour_seuil, retour_fenetre_jours, retour_debut, retours_de_fond, alertes_retours.
-- ATTENTION : la colonne author est supprimée, donc les auteurs déjà relus sont PERDUS ; après un re-up de 0002, relancer le collecteur pour les reposer.
BEGIN;
CREATE OR REPLACE VIEW board.v_alerts AS
SELECT 'aller_retour'::text AS kind, ticket_key AS ref, epic_key, count(*)::int AS n, NULL::text AS detail
FROM (
    SELECT e.ticket_key, t.epic_key,
           board.bucket(e.from_status) AS f, board.bucket(e.to_status) AS to_
    FROM board.ticket_status_event e JOIN board.ticket t USING (ticket_key)
    WHERE e.at >= (board.workday_back((now() AT TIME ZONE 'Europe/Paris')::date, 5))::timestamptz
) x
WHERE (f = 'Retour recette' AND to_ = 'En cours') OR (f = 'Livré (Dev)' AND to_ = 'Retour recette')
GROUP BY ticket_key, epic_key
HAVING count(*) FILTER (WHERE f = 'Retour recette' AND to_ = 'En cours') >= 1
    OR count(*) FILTER (WHERE f = 'Livré (Dev)' AND to_ = 'Retour recette') >= 2
UNION ALL
SELECT 'attend_relecteur', 'MR ' || mr_iid, epic_key,
       board.workdays_between((waiting_since AT TIME ZONE 'Europe/Paris')::date, (now() AT TIME ZONE 'Europe/Paris')::date),
       'ouvrée depuis ' || to_char(waiting_since AT TIME ZONE 'Europe/Paris', 'YYYY-MM-DD')
FROM board.v_mr_current
WHERE state = 'opened' AND NOT draft AND waiting_role = 'relecteur' AND waiting_since IS NOT NULL
  AND board.workdays_between((waiting_since AT TIME ZONE 'Europe/Paris')::date, (now() AT TIME ZONE 'Europe/Paris')::date) > 2
UNION ALL
SELECT 'fige', ticket_key, epic_key,
       board.workdays_between((coalesce(status_changed_at, history_since::timestamptz) AT TIME ZONE 'Europe/Paris')::date,
                              (now() AT TIME ZONE 'Europe/Paris')::date),
       CASE WHEN status_changed_at IS NULL THEN 'aucun changement sur la fenêtre lue' END
FROM board.ticket
WHERE board.bucket(status) NOT IN ('Terminé','Cancel','À faire') AND history_since IS NOT NULL
  AND board.workdays_between((coalesce(status_changed_at, history_since::timestamptz) AT TIME ZONE 'Europe/Paris')::date,
                             (now() AT TIME ZONE 'Europe/Paris')::date) >= 3
UNION ALL
SELECT 'mr_versions', 'MR ' || mr_iid, epic_key, versions, NULL
FROM board.v_mr_current WHERE state = 'opened' AND versions > 4;
DROP FUNCTION IF EXISTS board.alertes_retours(timestamptz);
DROP FUNCTION IF EXISTS board.retours_de_fond(timestamptz);
DROP FUNCTION IF EXISTS board.retour_debut(timestamptz);
DROP FUNCTION IF EXISTS board.retour_fenetre_jours();
DROP FUNCTION IF EXISTS board.retour_seuil();
DROP FUNCTION IF EXISTS board.retour_doublon();
DROP FUNCTION IF EXISTS board.retour_arrivee();
DROP FUNCTION IF EXISTS board.retour_departs();
DROP FUNCTION IF EXISTS board.retour_auteur();
ALTER TABLE board.ticket_status_event DROP COLUMN IF EXISTS author;
COMMIT;
