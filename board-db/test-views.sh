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
# recalcul indépendant, sur les statuts bruts (sans passer par board.bucket), mêmes 5 jours ouvrés
ok "aller-retour = règle (≥1 Retour recette→En cours ou ≥2 Livré→Retour recette sur 5 j ouvrés)" "$(q "with w as (select board.workday_back((now() at time zone 'Europe/Paris')::date,5)::timestamptz s), r as (select ticket_key, count(*) filter (where from_status='Retour recette' and to_status in ('In Progress','En cours','Blocked','Tech review')) a, count(*) filter (where from_status='Livré (Dev)' and to_status='Retour recette') b from board.ticket_status_event, w where at >= w.s group by 1) select (select count(*) from r where a>=1 or b>=2) - (select count(*) from board.v_alerts where kind='aller_retour')")" "0"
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
# 0002 additif : table créée, upsert par jour écrase (jamais additionne), down propre sans toucher au schéma.
psql -d board_down_test -q -v ON_ERROR_STOP=1 -f "$HERE/0002_thread_closure_day.sql" >/dev/null 2>&1
ok "0002 up : thread_closure_day présent" "$(psql -d board_down_test -tAc "select count(*) from information_schema.tables where table_schema='board' and table_name='thread_closure_day'")" "1"
psql -d board_down_test -q -c "insert into board.thread_closure_day(day,closures) values ('2026-12-15',7) on conflict (day) do update set closures=excluded.closures" -c "insert into board.thread_closure_day(day,closures) values ('2026-12-15',3) on conflict (day) do update set closures=excluded.closures" >/dev/null
ok "0002 upsert écrase le jour" "$(psql -d board_down_test -tAc "select closures from board.thread_closure_day where day='2026-12-15'")" "3"
# 0003 scope perso : colonnes ajoutées, historique copié sous author='', ventilation (day, author), rejeu sans effet, down qui somme.
psql -d board_down_test -q -v ON_ERROR_STOP=1 -f "$HERE/0003_scope_perso.sql" >/dev/null 2>&1
ok "0003 up : mr_state.author + ticket.assignee + thread_closure_day.author présents" "$(psql -d board_down_test -tAc "select count(*) from information_schema.columns where table_schema='board' and ((table_name='mr_state' and column_name='author') or (table_name='ticket' and column_name='assignee') or (table_name='thread_closure_day' and column_name='author'))")" "3"
ok "0003 copie : l'historique reste le total équipe (author='')" "$(psql -d board_down_test -tAc "select author || ':' || closures from board.thread_closure_day where day='2026-12-15'")" ":3"
psql -d board_down_test -q -c "insert into board.thread_closure_day(day,closures,opens,author) values ('2026-12-15',2,5,'yin_c') on conflict (day,author) do update set closures=excluded.closures, opens=excluded.opens" >/dev/null
ok "0003 ventilation : la ligne yin_c coexiste avec le total ''" "$(psql -d board_down_test -tAc "select count(*)||':'||sum(closures)||':'||sum(opens) from board.thread_closure_day where day='2026-12-15'")" "2:5:5"
psql -d board_down_test -q -v ON_ERROR_STOP=1 -f "$HERE/0003_scope_perso.sql" >/dev/null 2>&1
ok "0003 rejeu : idempotent, ventilation intacte" "$(psql -d board_down_test -tAc "select count(*)||':'||sum(closures) from board.thread_closure_day where day='2026-12-15'")" "2:5"
psql -d board_down_test -q -v ON_ERROR_STOP=1 -f "$HERE/0003_scope_perso.down.sql" >/dev/null 2>&1
ok "0003 down : colonnes retirées, jour sommé (3 + 2)" "$(psql -d board_down_test -tAc "select (select count(*) from information_schema.columns where table_schema='board' and column_name in ('author','assignee'))||':'||closures||':'||opens from board.thread_closure_day where day='2026-12-15'")" "0:5:5"
psql -d board_down_test -q -v ON_ERROR_STOP=1 -f "$HERE/0002_thread_closure_day.down.sql" >/dev/null 2>&1
ok "0002 down : table retirée" "$(psql -d board_down_test -tAc "select count(*) from information_schema.tables where table_schema='board' and table_name='thread_closure_day'")" "0"
ok "0002 down laisse le schéma board" "$(psql -d board_down_test -tAc "select count(*) from pg_namespace where nspname='board'")" "1"
psql -d board_down_test -q -v ON_ERROR_STOP=1 -f "$HERE/0001_board.down.sql" >/dev/null 2>&1
ok "down retire board" "$(psql -d board_down_test -tAc "select count(*) from pg_namespace where nspname='board'")" "0"
ok "down laisse public intact" "$(psql -d board_down_test -tAc "select count(*) from public.sentinelle")" "0"
psql -d postgres -qc "drop database board_down_test" >/dev/null
[ $FAIL = 0 ] && echo "TOUT OK" || { echo "ÉCHEC"; exit 1; }
