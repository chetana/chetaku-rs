#!/usr/bin/env bash
# Cas de test de la règle « retours de recette répétés » (0002), sur une base jetable. Une exclusion = un cas.
# Usage : PGHOST=127.0.0.1 PGPORT=55442 PGUSER=postgres PGPASSWORD=t ./test-alerte-retours.sh        (jamais la prod)
#         SQL_DIR=/chemin/copie-mutee ./test-alerte-retours.sh                                       (rejeu d'une mutation)
set -u
HERE="$(cd "$(dirname "$0")" && pwd)"; SRC="${SQL_DIR:-$HERE}"; DB=board_alerte_test_$$; DB2=board_alerte_down_$$; APP=board_app_$$; NOGRANT=board_nogrant_$$; FAIL=0
case "${PGHOST:-}" in 127.0.0.1|localhost) ;; *) echo "refus : PGHOST doit être local"; exit 2;; esac
# Hermétique : bases et rôles à noms uniques (PID), SQL copié dans un dossier temporaire avec le rôle renommé ; tout est supprimé à la sortie, même sur échec.
SQL="$(mktemp -d)"
for f in "$SRC"/*.sql; do sed "s/board_app/$APP/g" "$f" > "$SQL/$(basename "$f")"; done
cleanup() { psql -d postgres -qc "drop database if exists $DB" -c "drop database if exists $DB2" -c "drop role if exists $APP" -c "drop role if exists $NOGRANT" >/dev/null 2>&1; rm -rf "$SQL"; }
trap cleanup EXIT
M=622f32ff6a682400696f866a; C=615d6168a707100069a57c89; K=712020:5bc3cd2a-59bd-4fda-80e2-977d408b9f58; T=712020:586c3f0a-5d0c-4a06-be0b-a1323efc0fea
psql -d postgres -qc "drop database if exists $DB" -c "create database $DB" >/dev/null
P() { psql -d $DB -q -v ON_ERROR_STOP=1 "$@" >/dev/null; }
P -f "$SQL/0001_board.sql"; P -f "$SQL/0002_alerte_retours.sql" || { echo "FAIL 0002 ne s'applique pas"; exit 1; }
# ticket(t) ; ev(t, at Paris, from, to, auteur)
tk() { P -c "insert into board.ticket(ticket_key,status,observed_at,origin) values ('$1','En cours',now(),'jira_cache')"; }
ev() { P -c "insert into board.ticket_status_event(ticket_key,at,from_status,to_status,author) values ('$1','$2','$3','$4',$5)"; }
q() { psql -d $DB -tA -c "$1" 2>&1; }
# attendu : liste « ticket:n » triée des alertes pour la référence donnée
exp() { got="$(q "select string_agg(ticket_key||':'||n, ',' order by ticket_key) from board.alertes_retours('$2')")"; if [ "$got" = "$3" ]; then echo "OK   $1"; else echo "FAIL $1 (attendu '$3', reçu '$got')"; FAIL=1; fi; }
REF='2026-12-14 12:00+01'   # lundi 14/12 : fenêtre = mardi 08/12 00:00 Paris → maintenant
for k in 110 120 130 140 150 160 170 180 190 210 220 230 240 241 250 260 270 280 291 300 310 311 312 313 320 330 331 340 341 390 391 392; do tk DAI-$k; done   # DAI-350 n'a volontairement PAS de ligne board.ticket
LD='Livré (Dev)'; RR='Retour recette'
# 1. seuil : 1 retour = pas d'alerte ; 2 retours = alerte
ev DAI-110 '2026-12-09 10:00+01' "$LD" "$RR" "'$M'"
ev DAI-120 '2026-12-09 10:00+01' "$LD" "$RR" "'$M'"; ev DAI-120 '2026-12-11 10:00+01' 'To Do' "$RR" "'$M'"
# 2. auteur autre : Chetana ×3, Kevin ×2, DjustTech ×2, sans auteur ×2 ; et 1 Matthieu + 1 Chetana (= 1 retour de fond)
for i in 1 2 3; do ev DAI-130 "2026-12-0$((7+i)) 10:00+01" "$LD" "$RR" "'$C'"; done
for i in 1 2; do ev DAI-140 "2026-12-0$((7+i)) 10:00+01" "$LD" "$RR" "'$K'"; ev DAI-150 "2026-12-0$((7+i)) 10:00+01" "$LD" "$RR" "'$T'"; ev DAI-160 "2026-12-0$((7+i)) 10:00+01" "$LD" "$RR" "NULL"; done
ev DAI-170 '2026-12-09 10:00+01' "$LD" "$RR" "'$M'"; ev DAI-170 '2026-12-11 10:00+01' "$LD" "$RR" "'$C'"
# 3. transition vide : RR→RR et LD→LD par Matthieu (×2 chacun)
ev DAI-180 '2026-12-09 10:00+01' "$RR" "$RR" "'$M'"; ev DAI-180 '2026-12-11 10:00+01' "$RR" "$RR" "'$M'"
ev DAI-190 '2026-12-09 10:00+01' "$LD" "$LD" "'$M'"; ev DAI-190 '2026-12-11 10:00+01' "$LD" "$LD" "'$M'"
# 4. départ hors liste : En cours → Retour recette par Matthieu ×2
ev DAI-210 '2026-12-09 10:00+01' 'In Progress' "$RR" "'$M'"; ev DAI-210 '2026-12-11 10:00+01' 'In Progress' "$RR" "'$M'"
# 5. doublon : 5 min d'écart = 1 retour ; 10 min pile = 2 retours ; chaîne 6+6 min (A 09:00, B 09:06, C 09:12) = 1 seul retour : chaque retour est comparé au PRÉCÉDENT brut, pas au dernier retenu
ev DAI-220 '2026-12-14 09:27:03+01' "$LD" "$RR" "'$M'"; ev DAI-220 '2026-12-14 09:32:03+01' 'To Do' "$RR" "'$M'"
ev DAI-230 '2026-12-14 09:00:00+01' "$LD" "$RR" "'$M'"; ev DAI-230 '2026-12-14 09:10:00+01' 'To Do' "$RR" "'$M'"
ev DAI-240 '2026-12-14 09:00:00+01' "$LD" "$RR" "'$M'"; ev DAI-240 '2026-12-14 09:09:59+01' 'To Do' "$RR" "'$M'"
ev DAI-241 '2026-12-14 09:00:00+01' "$LD" "$RR" "'$M'"; ev DAI-241 '2026-12-14 09:06:00+01' 'To Do' "$RR" "'$M'"; ev DAI-241 '2026-12-14 09:12:00+01' 'To Do' "$RR" "'$M'"
# 6. fenêtre : bornes (Paris). début = 2026-12-08 00:00 Paris = 2026-12-07 23:00 UTC
ev DAI-250 '2026-12-07 23:59:59+01' "$LD" "$RR" "'$M'"; ev DAI-250 '2026-12-14 10:00+01' "$LD" "$RR" "'$M'"      # 1 hors fenêtre + 1 dedans = 1
ev DAI-260 '2026-12-08 00:00:00+01' "$LD" "$RR" "'$M'"; ev DAI-260 '2026-12-14 10:00+01' "$LD" "$RR" "'$M'"      # pile au début + 1 = 2
ev DAI-270 '2026-12-07 22:30:00+00' "$LD" "$RR" "'$M'"; ev DAI-270 '2026-12-14 10:00+01' "$LD" "$RR" "'$M'"      # 23:30 Paris le 07 : hors = 1
ev DAI-280 '2026-12-07 23:30:00+00' "$LD" "$RR" "'$M'"; ev DAI-280 '2026-12-14 10:00+01' "$LD" "$RR" "'$M'"      # 00:30 Paris le 08 : dedans = 2
# 6b. arrivée : Matthieu Livré (Dev) → Terminé ×2 (pas une arrivée en Retour recette) = 0
ev DAI-300 '2026-12-09 10:00+01' "$LD" 'Terminé' "'$M'"; ev DAI-300 '2026-12-11 10:00+01' "$LD" 'Terminé' "'$M'"
# 6c. départ Done (décision du 14/12) : Done→RR de Matthieu est un retour de fond ; d'un autre auteur non ; Done→Livré (Dev) non ; fusion des doublons < 10 min
ev DAI-310 '2026-12-09 10:00+01' "$LD" "$RR" "'$M'"; ev DAI-310 '2026-12-11 10:00+01' 'Done' "$RR" "'$M'"
ev DAI-311 '2026-12-09 10:00+01' 'Done' "$RR" "'$C'"; ev DAI-311 '2026-12-11 10:00+01' 'Done' "$RR" "'$K'"
ev DAI-312 '2026-12-09 10:00+01' 'Done' "$LD" "'$M'"; ev DAI-312 '2026-12-11 10:00+01' 'Done' "$LD" "'$M'"
ev DAI-313 '2026-12-14 09:00+01' 'Done' "$RR" "'$M'"; ev DAI-313 '2026-12-14 09:05+01' 'To Do' "$RR" "'$M'"
# 6c'. départs « Terminé » et « Terminé(e) » (noms Jira bruts, comme enregistrés par le collecteur) = retour de fond
ev DAI-390 '2026-12-09 10:00+01' "$LD" "$RR" "'$M'"; ev DAI-390 '2026-12-11 10:00+01' 'Terminé' "$RR" "'$M'"
ev DAI-391 '2026-12-09 10:00+01' "$LD" "$RR" "'$M'"; ev DAI-391 '2026-12-11 10:00+01' 'Terminé(e)' "$RR" "'$M'"
# 6c''. retours faits un samedi et un dimanche DANS la fenêtre (réf lun 14/12) : comptés
ev DAI-392 '2026-12-12 10:00+01' "$LD" "$RR" "'$M'"; ev DAI-392 '2026-12-13 10:00+01' "$LD" "$RR" "'$M'"
# 6d. dédoublonnage par auteur : Chetana 09:00 puis Matthieu 09:05 et 09:20 = 2 (le passage de Chetana ne fusionne pas le 09:05)
ev DAI-320 '2026-12-14 09:00+01' "$LD" "$RR" "'$C'"; ev DAI-320 '2026-12-14 09:05+01' "$LD" "$RR" "'$M'"; ev DAI-320 '2026-12-14 09:20+01' 'To Do' "$RR" "'$M'"
# 6e. fériés (Noël 25/12/2026 dans board.holiday) : réf lun 28/12 → début 21/12 00:00 ; réf ven 25/12 (férié) → début 18/12 00:00
ev DAI-330 '2026-12-21 00:10+01' "$LD" "$RR" "'$M'"; ev DAI-330 '2026-12-28 10:00+01' "$LD" "$RR" "'$M'"      # 00:10 le jour du début : dedans = 2
ev DAI-331 '2026-12-20 23:50+01' "$LD" "$RR" "'$M'"; ev DAI-331 '2026-12-28 10:00+01' "$LD" "$RR" "'$M'"      # 23:50 la veille : dehors = 1
ev DAI-340 '2026-12-18 00:10+01' "$LD" "$RR" "'$M'"; ev DAI-340 '2026-12-25 10:00+01' "$LD" "$RR" "'$M'"      # = 2
ev DAI-341 '2026-12-17 23:50+01' "$LD" "$RR" "'$M'"; ev DAI-341 '2026-12-25 10:00+01' "$LD" "$RR" "'$M'"      # = 1
# 6f. ticket sans ligne board.ticket (hors tableau) : 2 retours vus par retours_de_fond, mais pas d'alerte (décision : l'alerte ne concerne que les tickets du tableau)
ev DAI-350 '2026-12-09 10:00+01' "$LD" "$RR" "'$M'"; ev DAI-350 '2026-12-11 10:00+01' "$LD" "$RR" "'$M'"
# 7. chaque cas ci-dessus est attendu seul ; le futur n'est pas compté
ev DAI-110 '2026-12-14 13:00+01' "$LD" "$RR" "'$M'"
exp "liste complète des alertes à la référence (seuls les cas qui doivent alerter y sont)" "$REF" "DAI-120:2,DAI-230:2,DAI-260:2,DAI-280:2,DAI-310:2,DAI-320:2,DAI-390:2,DAI-391:2,DAI-392:2"
# 8. cas isolés, plus précis que la liste globale
n() { q "select coalesce(max(n),0) from board.alertes_retours('$REF') where ticket_key='$1'"; }
chk() { if [ "$2" = "$3" ]; then echo "OK   $1"; else echo "FAIL $1 (attendu '$3', reçu '$2')"; FAIL=1; fi; }
chk "DAI-120 : seuil 2, deux retours (LD→RR puis To Do→RR) alertent" "$(n DAI-120)" "2"
chk "DAI-110 : 1 retour, le 2e est dans le futur, pas d'alerte" "$(n DAI-110)" "0"
chk "DAI-130 : 3 transitions de Chetana = 0" "$(n DAI-130)" "0"
chk "DAI-140 : 2 transitions de Kevin = 0" "$(n DAI-140)" "0"
chk "DAI-150 : 2 transitions de DjustTech = 0" "$(n DAI-150)" "0"
chk "DAI-160 : 2 transitions sans auteur (non relues) = 0" "$(n DAI-160)" "0"
chk "DAI-170 : 1 Matthieu + 1 Chetana = 0 (pas d'alerte à 1)" "$(n DAI-170)" "0"
chk "DAI-180 : RR→RR par Matthieu ×2 = transitions vides, 0" "$(n DAI-180)" "0"
chk "DAI-190 : LD→LD par Matthieu ×2 = transitions vides, 0" "$(n DAI-190)" "0"
chk "DAI-210 : In Progress→RR par Matthieu ×2 = départ non retenu, 0" "$(n DAI-210)" "0"
chk "DAI-230 : 10 min pile entre deux retours = 2 retours, alerte" "$(n DAI-230)" "2"
chk "DAI-220 : 09:27 + 5 min = 1 retour, pas d'alerte" "$(n DAI-220)" "0"
chk "DAI-240 : 9 min 59 s = 1 retour, pas d'alerte" "$(n DAI-240)" "0"
chk "DAI-241 : chaîne 09:00, 09:06, 09:12 = 1 seul retour (comparaison au précédent brut), pas d'alerte" "$(n DAI-241)" "0"
chk "DAI-250 : 23:59:59 la veille du début ne compte pas" "$(n DAI-250)" "0"
chk "DAI-270 : 23:30 Paris la veille du début (22:30 UTC) ne compte pas" "$(n DAI-270)" "0"
chk "DAI-280 : 00:30 Paris au début (23:30 UTC) compte" "$(n DAI-280)" "2"
chk "DAI-260 : 00:00:00 pile compte" "$(n DAI-260)" "2"
# 9. fenêtre selon le jour de la référence : dimanche = 5 derniers jours ouvrés (lundi 07 → vendredi 11), lundi = mardi 08 → lundi 14
ev DAI-291 '2026-12-07 10:00+01' "$LD" "$RR" "'$M'"; ev DAI-291 '2026-12-11 10:00+01' "$LD" "$RR" "'$M'"
chk "ref lundi 14 : DAI-291 (lundi 07 + vendredi 11) = 1 retour dans la fenêtre, pas d'alerte" "$(n DAI-291)" "0"
chk "ref dimanche 13 : même ticket = 2 retours (le lundi 07 est dans la fenêtre), alerte" "$(q "select coalesce(max(n),0) from board.alertes_retours('2026-12-13 12:00+01') where ticket_key='DAI-291'")" "2"
# 9b. cas des points 15 (a)-(f)
chk "DAI-300 : Livré (Dev) → Terminé par Matthieu ×2 = pas une arrivée en Retour recette, 0" "$(n DAI-300)" "0"
chk "DAI-310 : LD→RR + Done→RR de Matthieu = 2 retours de fond (Done est un départ), alerte" "$(n DAI-310)" "2"
chk "DAI-311 : Done→RR de Chetana et de Kevin = 0 (autres auteurs)" "$(n DAI-311)" "0"
chk "DAI-312 : Done→Livré (Dev) par Matthieu ×2 = 0 (arrivée autre que Retour recette)" "$(n DAI-312)" "0"
chk "DAI-313 : Done→RR 09:00 puis To Do→RR 09:05 du même auteur = 1 retour fusionné, 0 alerte" "$(n DAI-313)" "0"
chk "DAI-390 : LD→RR + Terminé→RR de Matthieu = 2, alerte" "$(n DAI-390)" "2"
chk "DAI-391 : LD→RR + Terminé(e)→RR de Matthieu = 2, alerte" "$(n DAI-391)" "2"
chk "DAI-320 : Chetana 09:00, Matthieu 09:05 et 09:20 = 2 (le passage de Chetana ne fusionne pas)" "$(n DAI-320)" "2"
chk "DAI-392 : retour un samedi + un dimanche de la fenêtre = 2, alerte (le week-end dans la fenêtre compte)" "$(n DAI-392)" "2"
nr() { q "select coalesce(max(n),0) from board.alertes_retours('$1') where ticket_key='$2'"; }
chk "férié : réf lun 28/12, retour à 00:10 le 21/12 (début) + 28/12 = 2" "$(nr '2026-12-28 12:00+01' DAI-330)" "2"
chk "férié : réf lun 28/12, retour à 23:50 le 20/12 (veille du début) = dehors, 0" "$(nr '2026-12-28 12:00+01' DAI-331)" "0"
chk "férié : réf ven 25/12 (férié), retour à 00:10 le 18/12 (début) + 25/12 = 2" "$(nr '2026-12-25 12:00+01' DAI-340)" "2"
chk "férié : réf ven 25/12, retour à 23:50 le 17/12 = dehors, 0" "$(nr '2026-12-25 12:00+01' DAI-341)" "0"
chk "début de fenêtre réf lun 28/12 = 21/12 00:00 Paris" "$(q "select to_char(board.retour_debut('2026-12-28 12:00+01') at time zone 'Europe/Paris','YYYY-MM-DD HH24:MI')")" "2026-12-21 00:00"
chk "début de fenêtre réf ven 25/12 (férié) = 18/12 00:00 Paris" "$(q "select to_char(board.retour_debut('2026-12-25 12:00+01') at time zone 'Europe/Paris','YYYY-MM-DD HH24:MI')")" "2026-12-18 00:00"
chk "DAI-350 sans ligne board.ticket : 2 retours de fond vus par retours_de_fond" "$(q "select count(*) from board.retours_de_fond('2026-12-14 12:00+01') where ticket_key='DAI-350'")" "2"
chk "DAI-350 sans ligne board.ticket : pas d'alerte (l'alerte ne concerne que les tickets du tableau)" "$(n DAI-350)" "0"
# 10. la vue lit la règle (rien d'autre) : sa ligne aller_retour = la fonction à now()
chk "v_alerts aller_retour = alertes_retours(now())" "$(q "select (select count(*) from board.v_alerts where kind='aller_retour') - (select count(*) from board.alertes_retours(now()))")" "0"
# 11. limites et calendrier (cas ajoutés en suite 3)
epk() { q "select coalesce(max(n),0) from board.alertes_retours('$1') where ticket_key='$2'"; }
bound() { # clé, réf, at1, at2, attendu, libellé
  ev "$1" "$3" "$LD" "$RR" "'$M'"; ev "$1" "$4" "$LD" "$RR" "'$M'"; chk "$6" "$(epk "$2" "$1")" "$5"; }
for k in 360 361 362 363 364 365 366 367 368 369 370 380; do tk DAI-$k; done
bound DAI-360 '2026-12-14 12:00+01' '2026-12-09 10:00+01' '2026-12-14 12:00+01' 2 "retour pile à la référence (12:00) : compté"
bound DAI-361 '2026-12-14 12:00+01' '2026-12-09 10:00+01' '2026-12-14 12:01+01' 0 "retour à référence + 1 min : pas compté"
bound DAI-362 '2026-12-12 12:00+01' '2026-12-07 10:00+01' '2026-12-11 10:00+01' 2 "référence un samedi : fenêtre = 5 derniers jours ouvrés (lun 07 dedans)"
bound DAI-363 '2026-12-12 12:00+01' '2026-12-04 10:00+01' '2026-12-11 10:00+01' 0 "référence un samedi : vendredi 04 est dehors"
bound DAI-364 '2026-12-14 00:30+01' '2026-12-08 00:10+01' '2026-12-14 00:20+01' 2 "référence à 00:30 Paris : jour de Paris du lundi, début mardi 08 00:00"
bound DAI-365 '2027-07-08 12:00+02' '2027-07-02 00:10+02' '2027-07-08 10:00+02' 2 "été (CEST) : début 02/07 00:00 Paris, 00:10 dedans"
bound DAI-366 '2027-07-08 12:00+02' '2027-07-01 23:50+02' '2027-07-08 10:00+02' 0 "été (CEST) : 23:50 la veille du début = dehors"
bound DAI-367 '2027-01-05 12:00+01' '2026-12-29 00:10+01' '2027-01-05 10:00+01' 2 "réf 05/01/2027 : le 01/01 férié sauté, début 29/12 00:00"
bound DAI-368 '2027-01-05 12:00+01' '2026-12-28 23:50+01' '2027-01-05 10:00+01' 0 "réf 05/01/2027 : 28/12 23:50 = dehors"
bound DAI-369 '2027-01-01 12:00+01' '2026-12-24 00:10+01' '2026-12-31 10:00+01' 2 "réf 01/01/2027 (férié) : début 24/12 00:00 (25/12 férié sauté)"
bound DAI-370 '2027-01-01 12:00+01' '2026-12-23 23:50+01' '2026-12-31 10:00+01' 0 "réf 01/01/2027 (férié) : 23/12 23:50 = dehors"
# 11b. epic_key de l'alerte
P -c "insert into board.epic(epic_key,title) values ('DAI-1346','E') on conflict do nothing" -c "update board.ticket set epic_key='DAI-1346' where ticket_key='DAI-330'"
chk "alertes_retours renvoie epic_key du ticket (DAI-330 → DAI-1346)" "$(q "select epic_key from board.alertes_retours('2026-12-28 12:00+01') where ticket_key='DAI-330'")" "DAI-1346"
# 11c. CHECK author
auth() { q "insert into board.ticket_status_event(ticket_key,at,from_status,to_status,author) values ('DAI-380','2026-12-1$2 10:00+01','x','y',$1)" | grep -c "check_violation\|violates check"; }
chk "CHECK author : 'a b' refusé" "$(auth "'a b'" 1)" "1"
chk "CHECK author : 'é' refusé" "$(auth "'é'" 2)" "1"
chk "CHECK author : 81 caractères refusé" "$(auth "'$(printf 'a%.0s' $(seq 81))'" 3)" "1"
chk "CHECK author : retour à la ligne refusé" "$(auth "E'abc\\n'" 4)" "1"
chk "CHECK author : chaîne vide refusée" "$(auth "''" 6)" "1"
chk "CHECK author : 'a.b' refusé" "$(auth "'a.b'" 7)" "1"
chk "CHECK author : 'a@b' refusé" "$(auth "'a@b'" 8)" "1"
chk "CHECK author : 80 caractères accepté" "$(auth "'$(printf 'a%.0s' $(seq 80))'" 5)" "0"
chk "CHECK author : accountId accepté" "$(auth "'712020:5bc3cd2a-59bd-4fda-80e2-977d408b9f58'" 6)" "0"
# 11d. v_alerts = alertes_retours(now()) avec des événements relatifs à now()
ev DAI-380 "$(q "select (now() - interval '2 hours')::text")" "$LD" "$RR" "'$M'"; ev DAI-380 "$(q "select (now() - interval '1 hour')::text")" "$LD" "$RR" "'$M'"
chk "v_alerts aller_retour liste DAI-380 (événements à now()-2 h et now()-1 h)" "$(q "select count(*) from board.v_alerts where kind='aller_retour' and ref='DAI-380'")" "1"
chk "v_alerts = alertes_retours(now()) avec données récentes" "$(q "select (select count(*) from board.v_alerts where kind='aller_retour') - (select count(*) from board.alertes_retours(now()))")" "0"
# 11e. droits du rôle : UPDATE(author) seulement
P -f "$SQL/0000_role.sql"; P -f "$SQL/0002_alerte_retours.sql"
chk "rôle applicatif : UPDATE (author) accordé" "$(q "select has_column_privilege('$APP','board.ticket_status_event','author','UPDATE')")" "t"
chk "rôle applicatif : UPDATE (to_status) refusé" "$(q "select has_column_privilege('$APP','board.ticket_status_event','to_status','UPDATE')")" "f"
chk "SET ROLE $APP : UPDATE author passe" "$(q "set role $APP; update board.ticket_status_event set author=author where ticket_key='DAI-110'; select 'ok'" | tail -1)" "ok"
chk "SET ROLE $APP : UPDATE to_status refusé" "$(q "set role $APP; update board.ticket_status_event set to_status=to_status where ticket_key='DAI-110'" | grep -c 'permission denied')" "1"
# 11f. suite 5 : jour de Paris, fériés 2027, dédoublonnage avant fenêtre, 3+ retours, retard de la vue, droits
pdeb() { q "select to_char(board.retour_debut('$1') at time zone 'Europe/Paris','YYYY-MM-DD HH24:MI')"; }
chk "jour de Paris : réf 23:30 UTC le 13/12 (= 00:30 Paris le 14/12), début = mar 08/12 00:00 Paris (pas le jour UTC)" "$(pdeb '2026-12-13 23:30+00')" "2026-12-08 00:00"
chk "jour de Paris, été : réf 22:30 UTC le 08/07/2027 (= 00:30 Paris le 09/07), début = lun 05/07 00:00 Paris" "$(pdeb '2027-07-08 22:30+00')" "2027-07-05 00:00"
chk "férié 2027 : réf ven 02/04 (lundi de Pâques 29/03 sauté), début = ven 26/03 00:00" "$(pdeb '2027-04-02 12:00+02')" "2027-03-26 00:00"
chk "férié 2027 : réf mar 30/03 (lundi de Pâques 29/03 sauté), début = mar 23/03 00:00" "$(pdeb '2027-03-30 12:00+02')" "2027-03-23 00:00"
chk "férié 2027 : réf ven 07/05 (Ascension jeu 06/05 sauté), début = ven 30/04 00:00" "$(pdeb '2027-05-07 12:00+02')" "2027-04-30 00:00"
chk "férié 2027 : réf mar 18/05 (lundi de Pentecôte 17/05 sauté), début = mar 11/05 00:00" "$(pdeb '2027-05-18 12:00+02')" "2027-05-11 00:00"
for k in 400 401 402 403 404 405 406 407 408; do tk DAI-$k; done
bound DAI-400 '2027-05-07 12:00+02' '2027-04-30 00:10+02' '2027-05-07 10:00+02' 2 "réf 07/05/2027 : retour 30/04 00:10 (début) compté, Ascension sautée"
bound DAI-401 '2027-05-07 12:00+02' '2027-04-29 23:50+02' '2027-05-07 10:00+02' 0 "réf 07/05/2027 : retour 29/04 23:50 = dehors"
# dédoublonnage calculé AVANT la fenêtre : 23:58 la veille du début + 00:03 (5 min plus tard, dans la fenêtre) = même retour, donc 1 seul dans la fenêtre avec celui du 10/12
ev DAI-402 '2026-12-07 23:58+01' "$LD" "$RR" "'$M'"; ev DAI-402 '2026-12-08 00:03+01' "$LD" "$RR" "'$M'"; ev DAI-402 '2026-12-10 10:00+01' "$LD" "$RR" "'$M'"
chk "dédoublonnage avant fenêtre : 23:58 (dehors) + 00:03 (doublon) + 10/12 = 1 seul retour dans la fenêtre, 0 alerte" "$(n DAI-402)" "0"
# 3 et 4 retours : le nombre est celui des retours, le seuil est « au moins »
for d in 08 09 10; do ev DAI-403 "2026-12-$d 10:00+01" "$LD" "$RR" "'$M'"; done
for d in 08 09 10 11; do ev DAI-404 "2026-12-$d 10:00+01" "$LD" "$RR" "'$M'"; done
chk "3 retours = n 3 (alerte au-dessus du seuil)" "$(n DAI-403)" "3"
chk "4 retours = n 4" "$(n DAI-404)" "4"
# la vue lit la référence now() exactement : un retour il y a 10 min compte (now() - 30 min l'exclurait)
ev DAI-405 "$(q "select (now() - interval '3 hours')::text")" "$LD" "$RR" "'$M'"; ev DAI-405 "$(q "select (now() - interval '10 minutes')::text")" "$LD" "$RR" "'$M'"
chk "v_alerts : retour d'il y a 10 min compté (référence = now(), pas now() - 30 min)" "$(q "select count(*) from board.v_alerts where kind='aller_retour' and ref='DAI-405'")" "1"
# droits : colonnes immuables, rôle sans droit, fonctions non SECURITY DEFINER
for c in from_status at ticket_key; do chk "rôle applicatif : UPDATE ($c) refusé" "$(q "select has_column_privilege('$APP','board.ticket_status_event','$c','UPDATE')")" "f"; done
chk "rôle applicatif : DELETE sur ticket_status_event refusé" "$(q "select has_table_privilege('$APP','board.ticket_status_event','DELETE')")" "f"
chk "rôle applicatif : lit v_alerts (la vue passe avec ses seuls droits de lecture)" "$(q "set role $APP; select count(*) >= 0 from board.v_alerts" | tail -1)" "t"
chk "rôle applicatif : exécute alertes_retours" "$(q "set role $APP; select count(*) >= 0 from board.alertes_retours(now())" | tail -1)" "t"
P -c "create role $NOGRANT nologin"
chk "rôle sans droit : ne lit pas v_alerts (rien n'est donné à PUBLIC)" "$(q "set role $NOGRANT; select count(*) from board.v_alerts" | grep -c 'permission denied')" "1"
chk "rôle sans droit : ne lit pas ticket_status_event" "$(q "set role $NOGRANT; select count(*) from board.ticket_status_event" | grep -c 'permission denied')" "1"
chk "aucune fonction de la règle n'est SECURITY DEFINER (pas d'élévation de droits)" "$(q "select count(*) from pg_proc p join pg_namespace n on n.oid=p.pronamespace where n.nspname='board' and p.prosecdef")" "0"
# 11g. suite 6 : trous relevés par les mutations indépendantes (A5)
for k in 410 411 412 413 414; do tk DAI-$k; done
ev DAI-411 '2026-12-09 10:00+01' 'En cours' "$RR" "'$M'"; ev DAI-411 '2026-12-11 10:00+01' 'En cours' "$RR" "'$M'"
chk "DAI-411 : « En cours » (statut Jira brut) → RR par Matthieu ×2 = départ non retenu, 0" "$(n DAI-411)" "0"
ev DAI-412 '2026-12-09 10:00+01' "$LD" 'retour recette' "'$M'"; ev DAI-412 '2026-12-11 10:00+01' "$LD" 'retour recette' "'$M'"
chk "DAI-412 : arrivée en casse différente (« retour recette ») ×2 = pas une arrivée, 0" "$(n DAI-412)" "0"
ev DAI-413 "$(q "select (now() - interval '3 hours')::text")" "$LD" "$RR" "'$M'"; ev DAI-413 "$(q "select (now() - interval '20 seconds')::text")" "$LD" "$RR" "'$M'"
chk "v_alerts : retour d'il y a 20 s compté (référence = now(), pas now() - 1 min)" "$(q "select count(*) from board.v_alerts where kind='aller_retour' and ref='DAI-413'")" "1"
chk "CHECK author : 1 caractère accepté" "$(auth "'a'" 9)" "0"
chk "rôle applicatif : n'est pas superuser" "$(q "select rolsuper from pg_roles where rolname='$APP'")" "f"
for t in collector_run ticket_status_event mr_state decision holiday source_state epic ticket epic_day item; do chk "rôle applicatif : INSERT sur board.$t accordé" "$(q "select has_table_privilege('$APP','board.$t','INSERT')")" "t"; done
for t in source_state epic ticket epic_day item; do chk "rôle applicatif : UPDATE sur board.$t accordé" "$(q "select has_table_privilege('$APP','board.$t','UPDATE')")" "t"; done
for t in collector_run mr_state decision holiday; do chk "rôle applicatif : UPDATE sur board.$t refusé" "$(q "select has_table_privilege('$APP','board.$t','UPDATE')")" "f"; done
chk "SET ROLE $APP : INSERT d'un événement passe" "$(q "set role $APP; insert into board.ticket_status_event(ticket_key,at,from_status,to_status,author) values ('DAI-414','2026-12-14 10:00+01','x','y','a'); select 'ok'" | tail -1)" "ok"
# fériés : liste exacte saisie (à compléter chaque année) et effet sur la fenêtre
chk "board.holiday : liste exacte des jours fériés saisis" "$(q "select string_agg(day::text, ',' order by day) from board.holiday")" "2026-12-25,2027-01-01,2027-03-29,2027-05-01,2027-05-06,2027-05-08,2027-05-17,2027-07-14,2027-08-15,2027-11-01,2027-11-11,2027-12-25"
chk "férié 2027 : réf ven 16/07 (14 juillet sauté), début = ven 09/07 00:00" "$(pdeb '2027-07-16 12:00+02')" "2027-07-09 00:00"
chk "férié 2027 : réf ven 05/11 (Toussaint lun 01/11 sautée), début = ven 29/10 00:00" "$(pdeb '2027-11-05 12:00+01')" "2027-10-29 00:00"
chk "férié 2027 : réf ven 12/11 (Armistice jeu 11/11 sautée), début = ven 05/11 00:00" "$(pdeb '2027-11-12 12:00+01')" "2027-11-05 00:00"
# calendrier : workdays_between exclut le jour de départ a, inclut b, saute week-ends et fériés
wb() { q "select board.workdays_between('$1','$2')"; }
chk "workdays_between(lun 14/12, ven 18/12) = 4 (a exclu, b inclus)" "$(wb 2026-12-14 2026-12-18)" "4"
chk "workdays_between(jeu 24/12, lun 28/12) = 1 (25/12 férié, week-end sauté)" "$(wb 2026-12-24 2026-12-28)" "1"
chk "workdays_between(a, a) = 0" "$(wb 2026-12-14 2026-12-14)" "0"
# le seuil de l'alerte vient de board.retour_seuil() (plus de 2 écrit en dur dans la requête) : à 3, DAI-120 (n=2) n'alerte plus, DAI-403 (n=3) oui
P -c "create or replace function board.retour_seuil() returns integer language sql immutable as 'select 3'"
chk "seuil lu dans board.retour_seuil() : seuil 3 → DAI-120 (2 retours) n'alerte plus" "$(n DAI-120)" "0"
chk "seuil lu dans board.retour_seuil() : seuil 3 → DAI-403 (3 retours) alerte" "$(n DAI-403)" "3"
P -c "create or replace function board.retour_seuil() returns integer language sql immutable as 'select 2'"
# 12. down.sql : la vue d'avant (0001) est restaurée à l'identique et les fonctions de la règle disparaissent
psql -d postgres -qc "drop database if exists $DB2" -c "create database $DB2" >/dev/null
P2() { psql -d $DB2 -q -v ON_ERROR_STOP=1 "$@" >/dev/null; }
P2 -f "$SQL/0001_board.sql"; AVANT="$(psql -d $DB2 -tAc "select md5(pg_get_viewdef('board.v_alerts'::regclass))")"
P2 -f "$SQL/0002_alerte_retours.sql"
chk "0002 change la vue v_alerts" "$([ "$(psql -d $DB2 -tAc "select md5(pg_get_viewdef('board.v_alerts'::regclass))")" != "$AVANT" ] && echo oui || echo non)" "oui"
P2 -f "$SQL/0002_alerte_retours.down.sql"
chk "down.sql : v_alerts identique à celle d'avant la 0002 (md5 de pg_get_viewdef)" "$([ "$(psql -d $DB2 -tAc "select md5(pg_get_viewdef('board.v_alerts'::regclass))")" = "$AVANT" ] && echo oui || echo non)" "oui"
chk "down.sql : plus aucune fonction retour_* / retours_de_fond / alertes_retours" "$(psql -d $DB2 -tAc "select count(*) from pg_proc p join pg_namespace n on n.oid=p.pronamespace where n.nspname='board' and (p.proname like 'retour%' or p.proname='alertes_retours')")" "0"
chk "down.sql : colonne author retirée" "$(psql -d $DB2 -tAc "select count(*) from information_schema.columns where table_schema='board' and table_name='ticket_status_event' and column_name='author'")" "0"
psql -d postgres -qc "drop database $DB2" >/dev/null
psql -d postgres -qc "drop database $DB" >/dev/null
[ $FAIL = 0 ] && echo "TOUT OK (alerte retours)" || { echo "ÉCHEC (alerte retours)"; exit 1; }
