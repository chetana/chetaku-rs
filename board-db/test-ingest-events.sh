#!/usr/bin/env bash
# Joue le VRAI SQL_EVENTS de src/routes/board.rs (extrait du source) sur une base jetable : lot avec doublon, auteur posé une fois.
# Usage : PGHOST=127.0.0.1 PGPORT=55443 PGUSER=postgres PGPASSWORD=t ./test-ingest-events.sh        (jamais la prod)
#         RS=/chemin/board.rs ./test-ingest-events.sh                                                  (rejeu d'une mutation)
set -u
HERE="$(cd "$(dirname "$0")" && pwd)"; RS="${RS:-$HERE/../src/routes/board.rs}"; DB=board_ingest_test_$$; TMPSQL="$(mktemp)"; trap 'psql -d postgres -qc "drop database if exists $DB" >/dev/null 2>&1; rm -f "$TMPSQL"' EXIT; FAIL=0
case "${PGHOST:-}" in 127.0.0.1|localhost) ;; *) echo "refus : PGHOST doit être local"; exit 2;; esac
psql -d postgres -qc "drop database if exists $DB" -c "create database $DB" >/dev/null
psql -d $DB -q -v ON_ERROR_STOP=1 -f "$HERE/0001_board.sql" -f "$HERE/0002_alerte_retours.sql" >/dev/null || { echo "FAIL migrations"; exit 1; }
python3 - "$RS" > "$TMPSQL" <<'PY' || { echo "FAIL SQL_EVENTS introuvable dans $RS"; exit 1; }
import re, sys
s = open(sys.argv[1]).read()
m = re.search(r'const SQL_EVENTS: &str = "(.*?)";', s, re.S)
print(m.group(1).replace("$1::jsonb", ":'p'::jsonb") + ";")
PY
ing() { psql -d $DB -q -v ON_ERROR_STOP=1 -v p="$1" -f "$TMPSQL" 2>&1 | tail -1; }
au() { psql -d $DB -tA -c "select count(*)||'/'||coalesce(max(author),'NULL') from board.ticket_status_event where ticket_key='$1'"; }
chk() { if [ "$2" = "$3" ]; then echo "OK   $1"; else echo "FAIL $1 (attendu '$3', reçu '$2')"; FAIL=1; fi; }
A=AAA111; B=BBB222; AT='2026-12-14T09:00:00+01:00'
ev() { printf '{"ticket_key":"%s","at":"%s","from_status":"Livré (Dev)","to_status":"Retour recette"%s}' "$1" "$AT" "${2:+,\"author\":\"$2\"}"; }
r=$(ing "[$(ev DAI-1),$(ev DAI-1)]");           chk "lot avec doublon sans auteur : accepté ($r)" "$(au DAI-1)" "1/NULL"
r=$(ing "[$(ev DAI-2),$(ev DAI-2 $A)]");        chk "lot avec doublon, sans auteur puis avec : l'auteur est gardé" "$(au DAI-2)" "1/$A"
r=$(ing "[$(ev DAI-3 $A),$(ev DAI-3)]");        chk "lot avec doublon, avec auteur puis sans : l'auteur est gardé" "$(au DAI-3)" "1/$A"
r=$(ing "[$(ev DAI-4 $A),$(ev DAI-4 $B)]");     chk "lot avec doublon, deux auteurs : accepté, une ligne" "$(au DAI-4 | cut -d/ -f1)" "1"
ing "[$(ev DAI-5)]" >/dev/null; ing "[$(ev DAI-5 $A)]" >/dev/null; chk "ligne sans auteur, relue avec auteur : posé" "$(au DAI-5)" "1/$A"
ing "[$(ev DAI-5 $B)]" >/dev/null;              chk "auteur connu jamais écrasé" "$(au DAI-5)" "1/$A"
ing "[$(ev DAI-5)]" >/dev/null;                 chk "renvoi sans auteur : l'auteur reste" "$(au DAI-5)" "1/$A"
# départage déterministe : même lot, deux ordres, deux auteurs -> même gagnant
fx() { printf '{"ticket_key":"%s","at":"%s","from_status":"%s","to_status":"Retour recette","author":"%s"}' "$1" "$AT" "$2" "$3"; }
ing "[$(fx DAI-6 X $B),$(fx DAI-6 Y $A)]" >/dev/null; w1=$(au DAI-6)
ing "[$(fx DAI-7 Y $A),$(fx DAI-7 X $B)]" >/dev/null; w2=$(au DAI-7)
chk "lot avec deux auteurs : le gagnant ne dépend pas de l'ordre du lot" "$w1" "$w2"
chk "lot avec deux auteurs : le plus petit auteur gagne (départage croissant)" "$w1" "1/$A"
chk "lot avec deux auteurs, autre ordre : le plus petit auteur gagne aussi" "$w2" "1/$A"
# égalité d'instant : même auteur, deux from_status différents -> le plus petit gagne, quel que soit l'ordre du lot ; une relecture ne change jamais from_status
fs() { psql -d $DB -tA -c "select from_status from board.ticket_status_event where ticket_key='$1'"; }
ing "[$(fx DAI-8 Y $A),$(fx DAI-8 X $A)]" >/dev/null; ing "[$(fx DAI-9 X $A),$(fx DAI-9 Y $A)]" >/dev/null
chk "même instant, même auteur : from_status = le plus petit (lot Y,X)" "$(fs DAI-8)" "X"
chk "même instant, même auteur : from_status = le plus petit (lot X,Y)" "$(fs DAI-9)" "X"
ing "[$(fx DAI-8 Z $A)]" >/dev/null; chk "relecture avec un autre from_status : la ligne n'est pas modifiée" "$(fs DAI-8)" "X"
ing "[$(fx DAI-11 X $A | sed 's/,"author":"[^"]*"//')]" >/dev/null; ing "[$(fx DAI-11 W $A)]" >/dev/null
chk "ligne sans auteur relue avec auteur ET un autre from_status : l'auteur est posé, from_status inchangé" "$(au DAI-11)/$(fs DAI-11)" "1/$A/X"
# même instant, arrivées différentes = deux lignes (la clé contient to_status)
ing "[$(fx DAI-10 X $A),{\"ticket_key\":\"DAI-10\",\"at\":\"$AT\",\"from_status\":\"X\",\"to_status\":\"Done\",\"author\":\"$A\"}]" >/dev/null
chk "même instant, deux arrivées différentes : deux lignes" "$(au DAI-10 | cut -d/ -f1)" "2"
[ $FAIL = 0 ] && echo "TOUT OK (ingestion des événements)" || exit 1
