#!/usr/bin/env bash
# Vérifie vues, rôle et migration descendante sur une base LOCALE déjà chargée par les vrais collecteurs.
# Usage : PGHOST=127.0.0.1 PGPORT=55442 PGUSER=postgres PGPASSWORD=t ./test-views.sh [base=chef]   (jamais la prod)
set -u
DB="${1:-chef}"; HERE="$(cd "$(dirname "$0")" && pwd)"; FAIL=0
q() { psql -d "$DB" -tA -c "$1" 2>&1; }
ok() { if [ "$2" = "$3" ]; then echo "OK   $1"; else echo "FAIL $1 (attendu '$3', reçu '$2')"; FAIL=1; fi; }
case "${PGHOST:-}" in 127.0.0.1|localhost) ;; *) echo "refus : PGHOST doit être local"; exit 2;; esac
# 1. formule du %, Cancel exclu du total : (Livré + Terminé) / (somme sans Cancel)
ok "pct = (Livré+Terminé)/total hors Cancel" "$(q "select count(*) from board.v_epic_progress where total <> (select sum(v::int) from jsonb_each_text(counts) e(k,v) where k<>'Cancel') or done <> coalesce((counts->>'Livré (Dev)')::int,0)+coalesce((counts->>'Terminé')::int,0) or abs(pct - round(100.0*done/nullif(total,0),1)) > 0.05")" "0"
ok "flèche cohérente avec le delta" "$(q "select count(*) from board.v_epic_progress where (arrow='up') <> (delta>0) or (arrow='down') <> (delta<0)")" "0"
# 2. alertes : aucune ligne sans epic connu ; types attendus seulement
ok "types d'alertes connus" "$(q "select count(*) from board.v_alerts where kind not in ('aller_retour','attend_relecteur','fige','mr_versions')")" "0"
# recalcul indépendant de la règle (0002), sur les colonnes brutes : constantes écrites ici en dur exprès (id de Matthieu, 10 min, seuil 2, 5 jours ouvrés Paris)
ok "retours répétés = règle, liste ticket:n identique dans les deux sens (≥2 retours de Matthieu vers Retour recette depuis Livré (Dev)/To Do/Done, doublons < 10 min fusionnés, 5 j ouvrés)" "$(q "with d as (select g::date d from generate_series((now() at time zone 'Europe/Paris')::date - 10, (now() at time zone 'Europe/Paris')::date, interval '1 day') g where extract(isodow from g) < 6 and g::date not in (select day from board.holiday) order by 1 desc limit 5), w as (select timezone('Europe/Paris', min(d)::timestamp) s from d), c as (select e.* from board.ticket_status_event e where e.author='622f32ff6a682400696f866a' and e.to_status='Retour recette' and e.from_status in ('Livré (Dev)','To Do','Done')), r as (select c.ticket_key, count(*)::int n from c, w where c.at >= w.s and c.at <= now() and not exists (select 1 from c c2 where c2.ticket_key=c.ticket_key and c2.at < c.at and c.at - c2.at < interval '10 minutes') group by 1 having count(*) >= 2) select count(*) from ((select ticket_key, n from r join board.ticket t using (ticket_key) except select ref, n from board.v_alerts where kind='aller_retour') union all (select ref, n from board.v_alerts where kind='aller_retour' except select ticket_key, n from r join board.ticket t using (ticket_key))) x")" "0"
# 3. fraîcheur : Jira jamais « green »
ok "Jira non synchronisée" "$(q "select level from board.v_source_freshness where source='jira'")" "not_synced"
# 4. rôle : lecture board seule, rien ailleurs, pas de DDL ni DELETE
BA="psql -d $DB -tA"
export PGPASSWORD_SAVE="$PGPASSWORD"
role() { PGUSER=board_app PGPASSWORD="${BOARD_APP_PW:-bt}" psql -d "$DB" -tA -c "$1" 2>&1 | head -1; }
case "$(role 'select count(*) from public.journal')" in *"permission denied"*) echo "OK   board_app ne lit pas public.journal";; *) echo "FAIL board_app lit public"; FAIL=1;; esac
case "$(role 'delete from board.holiday')" in *"permission denied"*) echo "OK   board_app ne supprime pas";; *) echo "FAIL DELETE permis"; FAIL=1;; esac
case "$(role 'create table board.x(a int)')" in *"permission denied"*) echo "OK   board_app sans DDL";; *) echo "FAIL DDL permis"; FAIL=1;; esac
ok "board_app non superuser" "$(q "select rolsuper::text from pg_roles where rolname='board_app'")" "false"
# 5. migration descendante sur une base jetable : supprime board, laisse public intact
psql -d postgres -qc "drop database if exists board_down_test" -c "create database board_down_test" >/dev/null
psql -d board_down_test -qc "create table public.sentinelle(a int)" >/dev/null
psql -d board_down_test -q -v ON_ERROR_STOP=1 -f "$HERE/0001_board.sql" >/dev/null 2>&1
ok "up appliqué (schéma board présent)" "$(psql -d board_down_test -tAc "select count(*) from pg_namespace where nspname='board'")" "1"
psql -d board_down_test -q -v ON_ERROR_STOP=1 -f "$HERE/0002_alerte_retours.sql" >/dev/null 2>&1
ok "0002 appliqué (colonne author présente)" "$(psql -d board_down_test -tAc "select count(*) from information_schema.columns where table_schema='board' and table_name='ticket_status_event' and column_name='author'")" "1"
psql -d board_down_test -q -v ON_ERROR_STOP=1 -f "$HERE/0002_alerte_retours.sql" >/dev/null 2>&1
ok "0002 rejouable sans erreur" "$?" "0"
psql -d board_down_test -q -v ON_ERROR_STOP=1 -f "$HERE/0002_alerte_retours.down.sql" >/dev/null 2>&1
ok "down 0002 retire author, la règle et rend la vue de 0001" "$(psql -d board_down_test -tAc "select (select count(*) from information_schema.columns where table_schema='board' and table_name='ticket_status_event' and column_name='author') || '/' || (select count(*) from pg_proc p join pg_namespace n on n.oid=p.pronamespace where n.nspname='board' and p.proname like 'retour%') || '/' || (select count(*) from pg_views where schemaname='board' and viewname='v_alerts')")" "0/0/1"
psql -d board_down_test -q -v ON_ERROR_STOP=1 -f "$HERE/0001_board.down.sql" >/dev/null 2>&1
ok "down retire board" "$(psql -d board_down_test -tAc "select count(*) from pg_namespace where nspname='board'")" "0"
ok "down laisse public intact" "$(psql -d board_down_test -tAc "select count(*) from public.sentinelle")" "0"
psql -d postgres -qc "drop database board_down_test" >/dev/null
"$HERE/test-alerte-retours.sh" || FAIL=1
"$HERE/test-ingest-events.sh" || FAIL=1
[ $FAIL = 0 ] && echo "TOUT OK" || { echo "ÉCHEC"; exit 1; }
