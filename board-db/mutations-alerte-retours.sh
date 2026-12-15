#!/usr/bin/env bash
# Éprouve chaque test de test-alerte-retours.sh : une mutation sur la ligne de la règle de 0002, le test doit rougir.
# Usage : PGHOST=127.0.0.1 PGPORT=55442 PGUSER=postgres PGPASSWORD=t ./mutations-alerte-retours.sh   (jamais la prod)
set -u
HERE="$(cd "$(dirname "$0")" && pwd)"; TMP="$(mktemp -d)"; KILLED=0; SURV=0; EQUIV=0; ERRS=0
mut() { # nom ; ancien ; nouveau ; (optionnel) 2e ancien ; 2e nouveau
  rm -rf "$TMP"/*; cp -a "$HERE"/. "$TMP"/
  python3 - "$TMP/${F:-0002_alerte_retours.sql}" "$2" "$3" "${4:-}" "${5:-}" "${6:-}" "${7:-}" <<'PY' || { echo "ERREUR    $1 : texte introuvable ou non unique (mutation non jouée)"; ERRS=$((ERRS+1)); return; }
import sys
f, *pairs = sys.argv[1:]
s = open(f).read()
for a, b in zip(pairs[0::2], pairs[1::2]):
    if a == "":
        continue
    if s.count(a) != 1:
        sys.exit(1)
    s = s.replace(a, b)
open(f, "w").write(s)
PY
  out="$(SQL_DIR="$TMP" "$HERE"/test-alerte-retours.sh 2>&1)"; rc=$?
  nfail=$(echo "$out" | grep -c "^FAIL")
  if [ $rc -ne 0 ] && [ "$nfail" -ge 1 ]; then
    KILLED=$((KILLED+1)); echo "TUÉE      $1  ← $nfail FAIL : $(echo "$out" | grep '^FAIL' | sed -E 's/^FAIL ([^ ]+ [^ ]+).*/\1/' | head -4 | tr '\n' ';')"
  elif [ $rc -ne 0 ]; then
    ERRS=$((ERRS+1)); echo "ERREUR    $1  ← rc=$rc sans aucune ligne FAIL (le harnais a planté, la mutation n'est PAS comptée comme tuée) : $(echo "$out" | tail -n 2 | tr '\n' ' ' | cut -c1-200)"
  else
    case "$1" in "(équivalente)"*) EQUIV=$((EQUIV+1)); echo "ÉQUIVALENTE $1 (survie attendue : le filtre de départ exclut déjà tout ce que la garde exclurait)";; *) SURV=$((SURV+1)); echo "SURVIVANTE $1";; esac
  fi
}
# Contrôle de départ : le SQL non muté doit tout passer, sinon les « kills » seraient du bruit (fichiers manquants, base absente...).
cp -a "$HERE"/. "$TMP"/
base="$(SQL_DIR="$TMP" "$HERE"/test-alerte-retours.sh 2>&1)"; brc=$?
if [ $brc -ne 0 ] || [ "$(echo "$base" | grep -c '^FAIL')" != 0 ]; then echo "ABANDON : le SQL non muté n'est pas tout vert ($(echo "$base" | grep -c '^FAIL') FAIL, rc=$brc)"; echo "$base" | grep '^FAIL' | head -5; rm -rf "$TMP"; exit 2; fi
echo "SQL non muté : tout vert ($(echo "$base" | grep -c '^OK') OK, 0 FAIL)"
mut "auteur : = retour_auteur() → IS NOT NULL" "WHERE e.author = board.retour_auteur()" "WHERE e.author IS NOT NULL"
mut "départ : from_status = ANY(departs) → true" "AND e.from_status = ANY (board.retour_departs())" "AND true"
mut "(équivalente) vide seul : from<>to → true" "AND e.from_status <> e.to_status" "AND true"
mut "vide + départ : les deux gardes retirées" "AND e.from_status <> e.to_status" "AND true" "AND e.from_status = ANY (board.retour_departs())" "AND true"
mut "doublon : garde retirée" "WHERE (r.prev IS NULL OR r.at - r.prev >= board.retour_doublon())" "WHERE (true)"
mut "doublon : >= 10 min → > 10 min" "r.at - r.prev >= board.retour_doublon()" "r.at - r.prev > board.retour_doublon()"
mut "doublon : 10 min → 1 min" "SELECT interval '10 minutes'" "SELECT interval '1 minute'"
mut "doublon : chaîne A-B-C comparée au retour précédent de rang 2 (glouton) au lieu du précédent brut" "lag(e.at) OVER (PARTITION BY e.ticket_key ORDER BY e.at) AS prev" "lag(e.at) OVER (PARTITION BY e.ticket_key ORDER BY e.at) AS prev, lag(e.at, 2) OVER (PARTITION BY e.ticket_key ORDER BY e.at) AS prev2" "(r.prev IS NULL OR r.at - r.prev >= board.retour_doublon())" "(r.prev IS NULL OR r.at - r.prev >= board.retour_doublon() OR r.at - r.prev2 >= board.retour_doublon())"
mut "seuil : 2 → 1" "RETURNS integer LANGUAGE sql IMMUTABLE AS \$\$ SELECT 2 \$\$" "RETURNS integer LANGUAGE sql IMMUTABLE AS \$\$ SELECT 1 \$\$"
mut "seuil : 2 → 3" "RETURNS integer LANGUAGE sql IMMUTABLE AS \$\$ SELECT 2 \$\$" "RETURNS integer LANGUAGE sql IMMUTABLE AS \$\$ SELECT 3 \$\$"
mut "seuil : >= → >" "HAVING count(*) >= board.retour_seuil()" "HAVING count(*) > board.retour_seuil()"
mut "fenêtre : 5 jours → 6 jours (ancienne vue SQL)" "board.retour_fenetre_jours() RETURNS integer LANGUAGE sql IMMUTABLE AS \$\$ SELECT 5 \$\$" "board.retour_fenetre_jours() RETURNS integer LANGUAGE sql IMMUTABLE AS \$\$ SELECT 6 \$\$"
mut "fenêtre : début >= → >" "r.at >= board.retour_debut(ref)" "r.at > board.retour_debut(ref)"
mut "fenêtre : borne haute retirée (futur compté)" "AND r.at <= ref" ""
mut "fenêtre : fuseau Paris → UTC" "timezone('Europe/Paris',
        board.workday_back" "timezone('UTC',
        board.workday_back"
mut "fenêtre : jour non ouvré traité comme ouvré" "THEN 1 ELSE 0 END" "THEN 1 ELSE 1 END"
mut "arrivée : filtre to_status = Retour recette retiré (M13)" "AND e.to_status = board.retour_arrivee()" "AND true"
mut "fenêtre : retours de week-end ignorés" "AND r.at <= ref" "AND r.at <= ref AND extract(isodow FROM r.at AT TIME ZONE 'Europe/Paris') < 6"
mut "CHECK author : {1,80} → {0,80}" "{1,80}" "{0,80}"
mut "CHECK author : point accepté" "[A-Za-z0-9:_-]" "[A-Za-z0-9:_.-]"
mut "CHECK author : @ accepté" "[A-Za-z0-9:_-]" "[A-Za-z0-9:_@-]"
mut "départ : Done retiré des départs (M06 inversée, décision du 14/12)" "SELECT ARRAY['Livré (Dev)', 'To Do', 'Done', 'Terminé', 'Terminé(e)']::text[]" "SELECT ARRAY['Livré (Dev)', 'To Do', 'Terminé', 'Terminé(e)']::text[]"
mut "départ : Terminé retiré des départs" "SELECT ARRAY['Livré (Dev)', 'To Do', 'Done', 'Terminé', 'Terminé(e)']::text[]" "SELECT ARRAY['Livré (Dev)', 'To Do', 'Done', 'Terminé(e)']::text[]"
mut "départ : Terminé(e) retiré des départs" "SELECT ARRAY['Livré (Dev)', 'To Do', 'Done', 'Terminé', 'Terminé(e)']::text[]" "SELECT ARRAY['Livré (Dev)', 'To Do', 'Done', 'Terminé']::text[]"
mut "départ : In Progress ajouté aux départs" "SELECT ARRAY['Livré (Dev)', 'To Do', 'Done', 'Terminé', 'Terminé(e)']::text[]" "SELECT ARRAY['Livré (Dev)', 'To Do', 'Done', 'Terminé', 'Terminé(e)', 'In Progress']::text[]"
mut "doublon : comparé aux retours de TOUS les auteurs (filtre auteur après le lag) (M16)" "WHERE e.author = board.retour_auteur()
          AND e.to_status" "WHERE e.to_status" "SELECT e.ticket_key, e.at,
               lag" "SELECT e.ticket_key, e.at, e.author,
               lag" "WHERE (r.prev IS NULL" "WHERE r.author = board.retour_auteur() AND (r.prev IS NULL"
mut "alerte : JOIN board.ticket → LEFT JOIN (M14)" "FROM board.retours_de_fond(ref) f JOIN board.ticket t USING (ticket_key)" "FROM board.retours_de_fond(ref) f LEFT JOIN board.ticket t USING (ticket_key)"
mut "fenêtre : férié non exclu dans le CASE de retour_debut (M17)" "AND d NOT IN (SELECT day FROM board.holiday)" ""
F=0001_board.sql mut "fenêtre : fériés non exclus dans workday_back (M18)" "WHERE extract(isodow FROM g) < 6 AND g::date NOT IN (SELECT day FROM board.holiday)" "WHERE extract(isodow FROM g) < 6"
# ── suite 5 : jour de Paris, fériés 2027, dédoublonnage avant fenêtre, 3+ retours, vue, droits ──
mut "jour de la référence : jour de Paris → jour UTC" "(ref AT TIME ZONE 'Europe/Paris')::date AS d" "(ref AT TIME ZONE 'UTC')::date AS d"
mut "fenêtre : jour non ouvré = samedi traité comme ouvré (isodow < 6 → < 7)" "CASE WHEN extract(isodow FROM d) < 6" "CASE WHEN extract(isodow FROM d) < 7"
mut "fenêtre : borne haute < au lieu de <=" "AND r.at <= ref" "AND r.at < ref"
F=0001_board.sql mut "fériés 2027 : lundi de Pâques retiré" "('2027-03-29', 'Lundi de Pâques')," ""
F=0001_board.sql mut "fériés 2027 : Ascension retirée" "('2027-05-06', 'Ascension')," ""
F=0001_board.sql mut "fériés 2027 : lundi de Pentecôte retiré" "('2027-05-17', 'Lundi de Pentecôte')," ""
mut "doublon : lag calculé APRÈS la fenêtre (filtre de date dans le sous-select)" "WHERE e.author = board.retour_auteur()" "WHERE e.at >= board.retour_debut(ref) AND e.author = board.retour_auteur()"
mut "doublon : lag ordonné à l'envers" "OVER (PARTITION BY e.ticket_key ORDER BY e.at) AS prev" "OVER (PARTITION BY e.ticket_key ORDER BY e.at DESC) AS prev"
mut "alerte : n plafonné à 2 (3 et 4 retours comptés 2)" "count(*)::int" "least(count(*), 2)::int"
mut "alerte : seuil = au lieu de >= (3 retours sans alerte)" "HAVING count(*) >= board.retour_seuil()" "HAVING count(*) = board.retour_seuil()"
mut "auteur : dernier caractère de l'accountId changé" "SELECT '622f32ff6a682400696f866a'::text" "SELECT '622f32ff6a682400696f866b'::text"
mut "arrivée : casse changée (Retour Recette)" "SELECT 'Retour recette'::text" "SELECT 'Retour Recette'::text"
mut "CHECK author : ancres ^ \$ retirées" "'^[A-Za-z0-9:_-]{1,80}\$'" "'[A-Za-z0-9:_-]{1,80}'"
mut "vue : référence now() - 30 min" "FROM board.alertes_retours(now())" "FROM board.alertes_retours(now() - interval '30 minutes')"
mut "droits : retour_auteur() SECURITY DEFINER" "board.retour_auteur() RETURNS text LANGUAGE sql IMMUTABLE AS" "board.retour_auteur() RETURNS text LANGUAGE sql IMMUTABLE SECURITY DEFINER AS"
mut "droits : alertes_retours() SECURITY DEFINER" "n integer) LANGUAGE sql STABLE AS" "n integer) LANGUAGE sql STABLE SECURITY DEFINER AS"
mut "droits : lecture donnée à PUBLIC" "COMMIT;" "GRANT USAGE ON SCHEMA board TO PUBLIC; GRANT SELECT ON ALL TABLES IN SCHEMA board TO PUBLIC; COMMIT;"
mut "droits : UPDATE (from_status) donné au rôle applicatif" "GRANT UPDATE (author) ON board.ticket_status_event TO board_app;" "GRANT UPDATE (author, from_status) ON board.ticket_status_event TO board_app;"
mut "droits : UPDATE de toute la table donné au rôle applicatif" "GRANT UPDATE (author) ON board.ticket_status_event TO board_app;" "GRANT UPDATE ON board.ticket_status_event TO board_app;"
F=0000_role.sql mut "droits : DELETE donné au rôle applicatif" "GRANT USAGE ON ALL SEQUENCES IN SCHEMA board TO board_app;" "GRANT USAGE ON ALL SEQUENCES IN SCHEMA board TO board_app; GRANT DELETE ON board.ticket_status_event TO board_app;"
F=0000_role.sql mut "droits : SELECT retiré au rôle applicatif" "GRANT SELECT ON ALL TABLES IN SCHEMA board TO board_app;" ""
F=0000_role.sql mut "droits : USAGE du schéma retiré au rôle applicatif" "GRANT USAGE ON SCHEMA board TO board_app;" ""
rm -rf "$TMP"
echo "BILAN : $KILLED tuée(s), $SURV survivante(s), $EQUIV équivalente(s) (survie attendue), $ERRS erreur(s) de harnais"
if [ "$SURV" = 0 ] && [ "$ERRS" = 0 ]; then
  if [ "$EQUIV" = 0 ]; then echo "TOUTES LES MUTATIONS TUÉES"; else echo "AUCUNE SURVIVANTE RÉELLE : $KILLED tuées + $EQUIV équivalente(s) justifiée(s) ci-dessus"; fi
  exit 0
fi
echo "MUTATION(S) SURVIVANTE(S) OU ERREUR(S) : à traiter"; exit 1
