-- Alerte « retours de recette répétés » (item 261, décision du 14/12/2026). Réversible (0002_alerte_retours.down.sql).
-- ADDITIF (colonne `author`, fonctions retour_*) SAUF la vue board.v_alerts, redéfinie ici (la ligne aller_retour lit désormais alertes_retours(now())).
-- À jouer par le propriétaire (admin) APRÈS 0001_board.sql. Rejouable.
-- REJOUER 0002 si le rôle board_app a été créé ou recréé après elle : le GRANT UPDATE (author) n'est posé que si le rôle existe (sinon l'ingestion échoue en « permission denied »).
-- Règle (la même que build-semaine.py : MATTHIEU_ACCOUNT_ID, DEPARTS_RETOUR, ARRIVEE_RETOUR, DELAI_DOUBLON, SEUIL_RETOURS ; ici une fonction par constante, jamais de valeur en dur dans la vue) :
--   un RETOUR DE FOND = transition vers « Retour recette » faite par le relecteur de recette (retour_auteur()) depuis « Livré (Dev) », « To Do » ou un statut terminé (« Done », « Terminé », « Terminé(e) » : noms Jira bruts, tous comptés ; décision du 14/12) ;
--   ne comptent pas : les autres auteurs, les transitions vides, un retour du même auteur à moins de 10 min du PRÉCÉDENT retour qualifiant (gardé ou non) :
--   la chaîne 09:00, 09:06, 09:12 ne fait donc qu'UN retour (09:12 est à 6 min de 09:06, même s'il est à 12 min de 09:00) ; build-semaine.py fait pareil ;
--   alerte = au moins 2 retours de fond du même ticket sur les 5 derniers jours ouvrés (jour de Paris ; le jour de référence compte s'il est ouvré, sinon on remonte aux 5 derniers jours ouvrés ; fériés de board.holiday sautés).
--   un retour fait un week-end ou un jour férié DANS la fenêtre compte (seuls les jours de début de fenêtre sautent les non ouvrés).
-- Fonctions créées : retour_auteur, retour_departs, retour_arrivee, retour_doublon, retour_seuil, retour_fenetre_jours, retour_debut, retours_de_fond, alertes_retours (exactement ces noms ; le down.sql les retire).
-- À FAIRE avant le 25/12/2027 : compléter board.holiday pour 2028 (0001_board.sql ~l.250), sinon les fériés 2028 ne sont pas sautés.
-- DOWN : le down.sql supprime la colonne author : les auteurs sont PERDUS ; après un re-up, relancer le collecteur (home-automations/board) pour les reposer.
-- from_status : à l'ingestion, pour un même (ticket, instant, arrivée) le premier arrivé gagne ; l'auteur connu n'est jamais écrasé par un autre (voir SQL_EVENTS, board.rs).
-- Seuls les tickets présents dans board.ticket (donc du tableau) peuvent alerter : un ticket sans ligne board.ticket n'alerte jamais (JOIN voulu, testé).
BEGIN;

-- Auteur du changement Jira : on stocke l'accountId Jira. Le CHECK refuse les espaces, points, accents et e-mails ; il ne garantit PAS que la valeur est un accountId
-- (un prénom ou « prenom-nom » passeraient). La colonne n'est jamais renvoyée par l'API.
-- 0001 ne stockait aucun nom ni e-mail ; on ajoute ici un identifiant pseudonyme (accountId), jamais exposé par l'API : la règle ne se calcule pas sans savoir qui a fait la transition.
-- NULL = non relu : ne compte pour aucune alerte tant que le rattrapage n'est pas passé.
-- Le droit UPDATE (author) donné à board_app (voir plus bas) permet de réécrire un auteur déjà posé hors de l'API ; la garantie « un auteur connu n'est jamais écrasé » ne vit que dans le WHERE de l'ingestion (SQL_EVENTS), sans trigger.
ALTER TABLE board.ticket_status_event ADD COLUMN IF NOT EXISTS author text
    CHECK (author IS NULL OR author ~ '^[A-Za-z0-9:_-]{1,80}$');

DO $$ BEGIN
    IF EXISTS (SELECT 1 FROM pg_roles WHERE rolname = 'board_app') THEN
        -- l'ingestion complète l'auteur d'une ligne déjà là (rattrapage) ; aucun autre champ n'est modifiable
        GRANT UPDATE (author) ON board.ticket_status_event TO board_app;
    ELSE
        RAISE WARNING 'rôle board_app absent : GRANT UPDATE (author) NON posé ; rejouer 0002 après avoir créé le rôle (0000_role.sql), sinon l''ingestion échouera';
    END IF;
END $$;

-- ── Constantes de la règle ──
-- accountId Jira du relecteur de recette (relu dans le changelog de DAI-1463, 14/12/2026 : le seul ticket dont l'accountId a été relu à la main). Seul auteur dont le retour est un « retour de fond ».
CREATE OR REPLACE FUNCTION board.retour_auteur() RETURNS text LANGUAGE sql IMMUTABLE AS $$ SELECT '622f32ff6a682400696f866a'::text $$;
-- Statuts de départ d'un retour de fond (noms Jira bruts, tels qu'enregistrés).
CREATE OR REPLACE FUNCTION board.retour_departs() RETURNS text[] LANGUAGE sql IMMUTABLE AS $$ SELECT ARRAY['Livré (Dev)', 'To Do', 'Done', 'Terminé', 'Terminé(e)']::text[] $$;
-- Statut d'arrivée.
CREATE OR REPLACE FUNCTION board.retour_arrivee() RETURNS text LANGUAGE sql IMMUTABLE AS $$ SELECT 'Retour recette'::text $$;
-- Deux retours du même auteur sur le même ticket à moins de cet écart = un seul retour.
CREATE OR REPLACE FUNCTION board.retour_doublon() RETURNS interval LANGUAGE sql IMMUTABLE AS $$ SELECT interval '10 minutes' $$;
-- SEUIL_RETOURS : nombre de retours de fond du même ticket à partir duquel on alerte.
CREATE OR REPLACE FUNCTION board.retour_seuil() RETURNS integer LANGUAGE sql IMMUTABLE AS $$ SELECT 2 $$;
-- Fenêtre en jours ouvrés, aujourd'hui compris (celle de l'artifact Semaine).
CREATE OR REPLACE FUNCTION board.retour_fenetre_jours() RETURNS integer LANGUAGE sql IMMUTABLE AS $$ SELECT 5 $$;

-- Début de la fenêtre : 00:00 (Paris) du premier des 5 jours ouvrés. Jour ouvré = aujourd'hui + 4 précédents ;
-- hors jour ouvré (week-end, férié) = les 5 derniers jours ouvrés avant.
CREATE OR REPLACE FUNCTION board.retour_debut(ref timestamptz) RETURNS timestamptz LANGUAGE sql STABLE AS $$
    SELECT timezone('Europe/Paris',
        board.workday_back(d, board.retour_fenetre_jours() - (CASE WHEN extract(isodow FROM d) < 6 AND d NOT IN (SELECT day FROM board.holiday) THEN 1 ELSE 0 END))::timestamp)
    FROM (SELECT (ref AT TIME ZONE 'Europe/Paris')::date AS d) x
$$;

-- Retours de fond (après dédoublonnage) dans la fenêtre, un par ligne.
CREATE OR REPLACE FUNCTION board.retours_de_fond(ref timestamptz) RETURNS TABLE (ticket_key text, at timestamptz) LANGUAGE sql STABLE AS $$
    SELECT r.ticket_key, r.at FROM (
        SELECT e.ticket_key, e.at,
               lag(e.at) OVER (PARTITION BY e.ticket_key ORDER BY e.at) AS prev
        FROM board.ticket_status_event e
        WHERE e.author = board.retour_auteur()
          AND e.to_status = board.retour_arrivee()
          AND e.from_status = ANY (board.retour_departs())
          AND e.from_status <> e.to_status
    ) r
    WHERE (r.prev IS NULL OR r.at - r.prev >= board.retour_doublon())
      AND r.at >= board.retour_debut(ref) AND r.at <= ref
$$;

-- Alertes : un ticket par ligne, n = nombre de retours de fond.
CREATE OR REPLACE FUNCTION board.alertes_retours(ref timestamptz) RETURNS TABLE (ticket_key text, epic_key text, n integer) LANGUAGE sql STABLE AS $$
    SELECT f.ticket_key, t.epic_key, count(*)::int
    FROM board.retours_de_fond(ref) f JOIN board.ticket t USING (ticket_key)
    GROUP BY f.ticket_key, t.epic_key
    HAVING count(*) >= board.retour_seuil()
$$;

CREATE OR REPLACE VIEW board.v_alerts AS
SELECT 'aller_retour'::text AS kind, ticket_key AS ref, epic_key, n, NULL::text AS detail
FROM board.alertes_retours(now())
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

COMMIT;
