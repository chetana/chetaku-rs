#!/usr/bin/env bash
# Éprouve chaque test de test-alerte-retours.sh : une mutation sur la ligne de la règle de 0002, le test doit rougir.
# Usage : PGHOST=127.0.0.1 PGPORT=55442 PGUSER=postgres PGPASSWORD=t ./mutations-alerte-retours.sh   (jamais la prod)
set -u
HERE="$(cd "$(dirname "$0")" && pwd)"; TMP="$(mktemp -d)"; BAD=0
mut() { # nom ; ancien ; nouveau ; (optionnel) 2e ancien ; 2e nouveau
  rm -rf "$TMP"/*; cp -a "$HERE"/. "$TMP"/
  python3 - "$TMP/${F:-0002_alerte_retours.sql}" "$2" "$3" "${4:-}" "${5:-}" "${6:-}" "${7:-}" <<'PY' || { echo "ERREUR mutation « $1 » : texte introuvable ou non unique"; BAD=1; return; }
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
  if [ $rc -ne 0 ]; then echo "TUÉE      $1  ← $(echo "$out" | grep -c "^FAIL") FAIL : $(echo "$out" | grep '^FAIL' | sed -E 's/^FAIL ([^ ]+ [^ ]+).*/\1/' | head -4 | tr '\n' ';')"; else case "$1" in "(équivalente)"*) echo "ÉQUIVALENTE $1 (survie attendue : le filtre de départ exclut déjà tout ce que la garde exclurait)";; *) echo "SURVIVANTE $1"; BAD=1;; esac; fi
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
rm -rf "$TMP"; [ $BAD = 0 ] && echo "TOUTES LES MUTATIONS TUÉES" || { echo "MUTATION(S) SURVIVANTE(S) OU ERREUR"; exit 1; }
