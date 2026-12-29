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
# recalcul indépendant de la règle (0011), sur les colonnes brutes : constantes écrites ici en dur exprès (id de Matthieu, 10 min, seuil 2, 5 jours ouvrés Paris)
ok "retours répétés = règle, liste ticket:n identique dans les deux sens (≥2 retours de Matthieu vers Retour recette depuis Livré (Dev)/To Do/Done, doublons < 10 min fusionnés, 5 j ouvrés)" "$(q "with d as (select g::date d from generate_series((now() at time zone 'Europe/Paris')::date - 10, (now() at time zone 'Europe/Paris')::date, interval '1 day') g where extract(isodow from g) < 6 and g::date not in (select day from board.holiday) order by 1 desc limit 5), w as (select timezone('Europe/Paris', min(d)::timestamp) s from d), c as (select e.* from board.ticket_status_event e where e.author_account_id='622f32ff6a682400696f866a' and e.to_status='Retour recette' and e.from_status in ('Livré (Dev)','To Do','Done','Terminé','Terminé(e)')), r as (select c.ticket_key, count(*)::int n from c, w where c.at >= w.s and c.at <= now() and not exists (select 1 from c c2 where c2.ticket_key=c.ticket_key and c2.at < c.at and c.at - c2.at < interval '10 minutes') group by 1 having count(*) >= 2) select count(*) from ((select ticket_key, n from r join board.ticket t using (ticket_key) except select ref, n from board.v_alerts where kind='aller_retour') union all (select ref, n from board.v_alerts where kind='aller_retour' except select ticket_key, n from r join board.ticket t using (ticket_key))) x")" "0"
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
# 0004 conso : table créée, upsert (jour, famille) écrase les valeurs absolues, rejeu sans effet, down propre.
psql -d board_down_test -q -v ON_ERROR_STOP=1 -f "$HERE/0004_conso.sql" >/dev/null 2>&1
ok "0004 up : conso_day présent" "$(psql -d board_down_test -tAc "select count(*) from information_schema.tables where table_schema='board' and table_name='conso_day'")" "1"
psql -d board_down_test -q -c "insert into board.conso_day(day,family,written_tokens,output_tokens,calls,sessions) values ('2026-12-15','sonnet',72700000,9400000,11805,223),('2026-12-15','haiku',49400000,5700000,4065,134),('2026-12-15','total',122100000,15100000,15870,356) on conflict (day,family) do update set written_tokens=excluded.written_tokens, output_tokens=excluded.output_tokens, calls=excluded.calls, sessions=excluded.sessions" -c "insert into board.conso_day(day,family,written_tokens,output_tokens,calls,sessions) values ('2026-12-15','sonnet',100,10,2,1) on conflict (day,family) do update set written_tokens=excluded.written_tokens, output_tokens=excluded.output_tokens, calls=excluded.calls, sessions=excluded.sessions" >/dev/null
ok "0004 upsert écrase la famille (jamais additionne)" "$(psql -d board_down_test -tAc "select written_tokens||':'||sessions from board.conso_day where day='2026-12-15' and family='sonnet'")" "100:1"
ok "0004 ventilation : 3 familles coexistent, total distinct conservé" "$(psql -d board_down_test -tAc "select count(*)||':'||sum(written_tokens) from board.conso_day where day='2026-12-15'")" "3:171500100"
psql -d board_down_test -q -v ON_ERROR_STOP=1 -f "$HERE/0004_conso.sql" >/dev/null 2>&1
ok "0004 rejeu : idempotent, lignes intactes" "$(psql -d board_down_test -tAc "select count(*)||':'||sum(written_tokens) from board.conso_day where day='2026-12-15'")" "3:171500100"
ok "0004 CHECK famille" "$(psql -d board_down_test -tAc "insert into board.conso_day(day,family,written_tokens,output_tokens,calls,sessions) values ('2026-12-15','gpt',1,1,1,1)" 2>&1 | head -1 | grep -qi check && echo rejete || echo accepte)" "rejete"
psql -d board_down_test -q -v ON_ERROR_STOP=1 -f "$HERE/0004_conso.down.sql" >/dev/null 2>&1
ok "0004 down : table retirée" "$(psql -d board_down_test -tAc "select count(*) from information_schema.tables where table_schema='board' and table_name='conso_day'")" "0"
psql -d board_down_test -q -v ON_ERROR_STOP=1 -f "$HERE/0004_conso.down.sql" >/dev/null 2>&1
ok "0004 down rejeu : sans effet" "$(psql -d board_down_test -tAc "select count(*) from information_schema.tables where table_schema='board' and table_name='conso_day'")" "0"
# 0005 qualité : colonne auteur additive + index, backfill par UPDATE (un renvoi null n'écrase jamais), rejeu, down propre (événements conservés).
psql -d board_down_test -q -v ON_ERROR_STOP=1 -f "$HERE/0005_qualite.sql" >/dev/null 2>&1
ok "0005 up : author_account_id présent" "$(psql -d board_down_test -tAc "select count(*) from information_schema.columns where table_schema='board' and table_name='ticket_status_event' and column_name='author_account_id'")" "1"
ok "0005 up : index auteur présent" "$(psql -d board_down_test -tAc "select count(*) from pg_indexes where schemaname='board' and indexname='ticket_status_event_author_idx'")" "1"
psql -d board_down_test -q -c "insert into board.ticket_status_event(ticket_key,at,from_status,to_status,author_account_id) values ('DAI-1401','2026-12-14T09:00:00Z','Livré (Dev)','Retour recette',null),('DAI-1402','2026-12-14T10:00:00Z','En cours','Done','622f32ff6a682400696f866a')" -c "update board.ticket_status_event e set author_account_id = x.author_account_id from jsonb_to_recordset('[{\"ticket_key\":\"DAI-1401\",\"at\":\"2026-12-14T09:00:00Z\",\"to_status\":\"Retour recette\",\"author_account_id\":\"622f32ff6a682400696f866a\"},{\"ticket_key\":\"DAI-1402\",\"at\":\"2026-12-14T10:00:00Z\",\"to_status\":\"Done\",\"author_account_id\":null}]'::jsonb) as x(ticket_key text, at timestamptz, to_status text, author_account_id text) where e.ticket_key = x.ticket_key and e.at = x.at and e.to_status = x.to_status and x.author_account_id is not null and e.author_account_id is distinct from x.author_account_id" >/dev/null
ok "0005 backfill : l'auteur remplit la ligne historique" "$(psql -d board_down_test -tAc "select author_account_id from board.ticket_status_event where ticket_key='DAI-1401'")" "622f32ff6a682400696f866a"
ok "0005 backfill : un renvoi null n'écrase jamais l'auteur connu" "$(psql -d board_down_test -tAc "select author_account_id from board.ticket_status_event where ticket_key='DAI-1402'")" "622f32ff6a682400696f866a"
psql -d board_down_test -q -v ON_ERROR_STOP=1 -f "$HERE/0005_qualite.sql" >/dev/null 2>&1
ok "0005 rejeu : idempotent, auteurs intacts" "$(psql -d board_down_test -tAc "select count(*) from board.ticket_status_event where author_account_id='622f32ff6a682400696f866a'")" "2"
ok "0005 CHECK auteur illisible" "$(psql -d board_down_test -tAc "insert into board.ticket_status_event(ticket_key,at,from_status,to_status,author_account_id) values ('DAI-1403','2026-12-14T11:00:00Z','En cours','Done','a b')" 2>&1 | head -1 | grep -qi check && echo rejete || echo accepte)" "rejete"
# Dédup retours (règle build-semaine.py) : 10:00 gardé, 10:09 écarté (9 min), 10:19 gardé (10 min depuis le précédent), 10:28 écarté (9 min) → 2 retours comptés sur 4 passages.
psql -d board_down_test -q -c "insert into board.ticket_status_event(ticket_key,at,from_status,to_status,author_account_id) values ('DAI-1404','2026-12-14T10:00:00Z','Livré (Dev)','Retour recette','622f32ff6a682400696f866a'),('DAI-1404','2026-12-14T10:09:00Z','Livré (Dev)','Retour recette','622f32ff6a682400696f866a'),('DAI-1404','2026-12-14T10:19:00Z','Livré (Dev)','Retour recette','622f32ff6a682400696f866a'),('DAI-1404','2026-12-14T10:28:00Z','Livré (Dev)','Retour recette','622f32ff6a682400696f866a')" >/dev/null
ok "0005 dédup retours <10 min : 4 passages → 2 retours" "$(psql -d board_down_test -tAc "select count(*) from (select case when lag(at) over w is null or at - lag(at) over w >= interval '10 minutes' then 1 else 0 end garde from board.ticket_status_event where ticket_key='DAI-1404' and board.bucket(to_status)='Retour recette' and author_account_id='622f32ff6a682400696f866a' window w as (partition by ticket_key order by at)) x where garde=1")" "2"
psql -d board_down_test -q -c "delete from board.ticket_status_event where ticket_key='DAI-1404'" >/dev/null
psql -d board_down_test -q -v ON_ERROR_STOP=1 -f "$HERE/0011_alerte_retours.sql" >/dev/null 2>&1
ok "0011 up : règle présente" "$(psql -d board_down_test -tAc "select count(*) from pg_proc p join pg_namespace n on n.oid=p.pronamespace where n.nspname='board' and p.proname like '%retour%'")" "9"
psql -d board_down_test -q -v ON_ERROR_STOP=1 -f "$HERE/0011_alerte_retours.sql" >/dev/null 2>&1
ok "0011 rejouable sans erreur" "$?" "0"
psql -d board_down_test -q -v ON_ERROR_STOP=1 -f "$HERE/0011_alerte_retours.down.sql" >/dev/null 2>&1
ok "0011 down : règle retirée, vue et author_account_id conservées" "$(psql -d board_down_test -tAc "select (select count(*) from pg_proc p join pg_namespace n on n.oid=p.pronamespace where n.nspname='board' and p.proname like '%retour%') || '/' || (select count(*) from pg_views where schemaname='board' and viewname='v_alerts') || '/' || (select count(*) from information_schema.columns where table_schema='board' and table_name='ticket_status_event' and column_name='author_account_id')")" "0/1/1"
psql -d board_down_test -q -v ON_ERROR_STOP=1 -f "$HERE/0005_qualite.down.sql" >/dev/null 2>&1
ok "0005 down : colonne retirée, événements conservés" "$(psql -d board_down_test -tAc "select (select count(*) from information_schema.columns where table_schema='board' and table_name='ticket_status_event' and column_name='author_account_id')||':'||count(*) from board.ticket_status_event")" "0:2"
psql -d board_down_test -q -v ON_ERROR_STOP=1 -f "$HERE/0005_qualite.down.sql" >/dev/null 2>&1
ok "0005 down rejeu : sans effet" "$(psql -d board_down_test -tAc "select (select count(*) from information_schema.columns where table_schema='board' and table_name='ticket_status_event' and column_name='author_account_id')||':'||count(*) from board.ticket_status_event")" "0:2"
# 0006 corrections IA : table (jour, feature, metric), upsert par valeur absolue, rejeu idempotent, CHECK fermés, down propre.
psql -d board_down_test -q -v ON_ERROR_STOP=1 -f "$HERE/0006_corrections_ia.sql" >/dev/null 2>&1
ok "0006 up : correction_day présent" "$(psql -d board_down_test -tAc "select count(*) from information_schema.tables where table_schema='board' and table_name='correction_day'")" "1"
psql -d board_down_test -q -c "insert into board.correction_day(day,feature,metric,value) values ('2026-12-15','product_matching','ai_validated',40),('2026-12-15','product_matching','corrected_any',3),('2026-12-15','ai_event','pipeline_run_success',9) on conflict (day,feature,metric) do update set value=excluded.value" -c "insert into board.correction_day(day,feature,metric,value) values ('2026-12-15','product_matching','ai_validated',41) on conflict (day,feature,metric) do update set value=excluded.value" >/dev/null
ok "0006 upsert écrase la valeur (jamais additionne)" "$(psql -d board_down_test -tAc "select value from board.correction_day where day='2026-12-15' and feature='product_matching' and metric='ai_validated'")" "41"
ok "0006 ventilation : les trois lignes coexistent" "$(psql -d board_down_test -tAc "select count(*)||':'||sum(value) from board.correction_day where day='2026-12-15'")" "3:53"
psql -d board_down_test -q -v ON_ERROR_STOP=1 -f "$HERE/0006_corrections_ia.sql" >/dev/null 2>&1
ok "0006 rejeu : idempotent, lignes intactes" "$(psql -d board_down_test -tAc "select count(*)||':'||sum(value) from board.correction_day where day='2026-12-15'")" "3:53"
ok "0006 CHECK metric fermé" "$(psql -d board_down_test -tAc "insert into board.correction_day(day,feature,metric,value) values ('2026-12-15','ai_event','texte_libre',1)" 2>&1 | head -1 | grep -qi check && echo rejete || echo accepte)" "rejete"
ok "0006 CHECK feature fermé" "$(psql -d board_down_test -tAc "insert into board.correction_day(day,feature,metric,value) values ('2026-12-15','metier','ai_validated',1)" 2>&1 | head -1 | grep -qi check && echo rejete || echo accepte)" "rejete"
ok "0006 CHECK value négative" "$(psql -d board_down_test -tAc "insert into board.correction_day(day,feature,metric,value) values ('2026-12-15','ai_event','pipeline_run_success',-1)" 2>&1 | head -1 | grep -qi check && echo rejete || echo accepte)" "rejete"
psql -d board_down_test -q -v ON_ERROR_STOP=1 -f "$HERE/0006_corrections_ia.down.sql" >/dev/null 2>&1
ok "0006 down : table retirée" "$(psql -d board_down_test -tAc "select count(*) from information_schema.tables where table_schema='board' and table_name='correction_day'")" "0"
psql -d board_down_test -q -v ON_ERROR_STOP=1 -f "$HERE/0006_corrections_ia.down.sql" >/dev/null 2>&1
ok "0006 down rejeu : sans effet" "$(psql -d board_down_test -tAc "select count(*) from information_schema.tables where table_schema='board' and table_name='correction_day'")" "0"
# 0007 conso OpenCode : table (jour, projet, modèle), upsert par valeur absolue, rejeu idempotent, CHECK fermés, down propre.
psql -d board_down_test -q -v ON_ERROR_STOP=1 -f "$HERE/0007_conso_opencode.sql" >/dev/null 2>&1
ok "0007 up : conso_opencode_day présent" "$(psql -d board_down_test -tAc "select count(*) from information_schema.tables where table_schema='board' and table_name='conso_opencode_day'")" "1"
psql -d board_down_test -q -c "insert into board.conso_opencode_day(day,project,model,written_tokens,output_tokens,reasoning_tokens,cache_read_tokens,calls,sessions) values ('2026-12-15','chef','deepseek-v4.1-flash',500,50,5,900,3,2),('2026-12-15','moogle','glm-5.2',70,7,0,0,1,1) on conflict (day,project,model) do update set written_tokens=excluded.written_tokens, output_tokens=excluded.output_tokens, reasoning_tokens=excluded.reasoning_tokens, cache_read_tokens=excluded.cache_read_tokens, calls=excluded.calls, sessions=excluded.sessions" -c "insert into board.conso_opencode_day(day,project,model,written_tokens,output_tokens,calls,sessions) values ('2026-12-15','chef','deepseek-v4.1-flash',400,40,2,1) on conflict (day,project,model) do update set written_tokens=excluded.written_tokens, output_tokens=excluded.output_tokens, calls=excluded.calls, sessions=excluded.sessions" >/dev/null
ok "0007 upsert écrase la cellule (jamais additionne)" "$(psql -d board_down_test -tAc "select written_tokens||':'||sessions from board.conso_opencode_day where day='2026-12-15' and project='chef' and model='deepseek-v4.1-flash'")" "400:1"
ok "0007 ventilation : deux cellules coexistent" "$(psql -d board_down_test -tAc "select count(*)||':'||sum(written_tokens) from board.conso_opencode_day where day='2026-12-15'")" "2:470"
psql -d board_down_test -q -v ON_ERROR_STOP=1 -f "$HERE/0007_conso_opencode.sql" >/dev/null 2>&1
ok "0007 rejeu : idempotent, lignes intactes" "$(psql -d board_down_test -tAc "select count(*)||':'||sum(written_tokens) from board.conso_opencode_day where day='2026-12-15'")" "2:470"
ok "0007 CHECK projet fermé" "$(psql -d board_down_test -tAc "insert into board.conso_opencode_day(day,project,model,written_tokens,output_tokens,calls,sessions) values ('2026-12-15','gpt','glm-5.2',1,1,1,1)" 2>&1 | head -1 | grep -qi check && echo rejete || echo accepte)" "rejete"
ok "0007 CHECK modèle illisible" "$(psql -d board_down_test -tAc "insert into board.conso_opencode_day(day,project,model,written_tokens,output_tokens,calls,sessions) values ('2026-12-15','chef','a b',1,1,1,1)" 2>&1 | head -1 | grep -qi check && echo rejete || echo accepte)" "rejete"
ok "0007 CHECK token négatif" "$(psql -d board_down_test -tAc "insert into board.conso_opencode_day(day,project,model,written_tokens,output_tokens,calls,sessions) values ('2026-12-15','chef','glm-5.2',-1,1,1,1)" 2>&1 | head -1 | grep -qi check && echo rejete || echo accepte)" "rejete"
ok "0007 CHECK token borné" "$(psql -d board_down_test -tAc "insert into board.conso_opencode_day(day,project,model,written_tokens,output_tokens,calls,sessions) values ('2026-12-15','chef','glm-5.2',1000000000001,1,1,1)" 2>&1 | head -1 | grep -qi check && echo rejete || echo accepte)" "rejete"
psql -d board_down_test -q -v ON_ERROR_STOP=1 -f "$HERE/0007_conso_opencode.down.sql" >/dev/null 2>&1
ok "0007 down : table retirée" "$(psql -d board_down_test -tAc "select count(*) from information_schema.tables where table_schema='board' and table_name='conso_opencode_day'")" "0"
psql -d board_down_test -q -v ON_ERROR_STOP=1 -f "$HERE/0007_conso_opencode.down.sql" >/dev/null 2>&1
ok "0007 down rejeu : sans effet" "$(psql -d board_down_test -tAc "select count(*) from information_schema.tables where table_schema='board' and table_name='conso_opencode_day'")" "0"
# 0008 sessions SQL locales : tables, idempotence session_id sans écrasement, requêtes ordonnées, CHECK, down propre.
psql -d board_down_test -q -v ON_ERROR_STOP=1 -f "$HERE/0008_sql_sessions.sql" >/dev/null 2>&1
ok "0008 up : sql_session et sql_query présents" "$(psql -d board_down_test -tAc "select count(*) from information_schema.tables where table_schema='board' and table_name in ('sql_session','sql_query')")" "2"
ok "0008 index date/intention/connexion/user présents" "$(psql -d board_down_test -tAc "select count(*) from pg_indexes where schemaname='board' and indexname in ('sql_session_started_idx','sql_session_intent_idx','sql_session_connection_idx','sql_session_user_idx')")" "4"
psql -d board_down_test -q -c "insert into board.sql_session(session_id,started_at,ended_at,intent,host,port,database,db_user,exit_code,psql_version,queries_count,raw) values ('11111111-1111-4111-8111-111111111111','2026-12-16T09:00:00Z','2026-12-16T09:01:00Z','DAI-1578 verifier','127.0.0.1',5432,'chef','sales',0,'psql 19',2,'{\"ok\":true}') on conflict (session_id) do nothing" -c "insert into board.sql_query(session_id,seq,query) values ('11111111-1111-4111-8111-111111111111',0,'SELECT 1;'),('11111111-1111-4111-8111-111111111111',1,'SELECT 2;')" -c "insert into board.sql_session(session_id,started_at,ended_at,intent,host,port,database,db_user,exit_code,queries_count,raw) values ('11111111-1111-4111-8111-111111111111','2026-12-16T09:00:00Z','2026-12-16T09:01:00Z','ECRASEE','127.0.0.1',5432,'chef','sales',0,0,'{}') on conflict (session_id) do nothing" >/dev/null 2>&1
ok "0008 idempotence : renvoi du même session_id sans doublon ni écrasement" "$(psql -d board_down_test -tAc "select (select count(*) from board.sql_session)||':'||intent||':'||queries_count from board.sql_session where session_id='11111111-1111-4111-8111-111111111111'")" "1:DAI-1578 verifier:2"
ok "0008 requêtes ordonnées : 2 lignes par seq" "$(psql -d board_down_test -tAc "select string_agg(seq||':'||query, '|' order by seq) from board.sql_query where session_id='11111111-1111-4111-8111-111111111111'")" "0:SELECT 1;|1:SELECT 2;"
ok "0008 CHECK intent vide" "$(psql -d board_down_test -tAc "insert into board.sql_session(session_id,started_at,ended_at,intent,host,port,database,db_user,exit_code,raw) values ('22222222-2222-4222-8222-222222222222','2026-12-16T09:00:00Z','2026-12-16T09:01:00Z','','127.0.0.1',5432,'chef','sales',0,'{}')" 2>&1 | head -1 | grep -qi check && echo rejete || echo accepte)" "rejete"
ok "0008 CHECK port hors bornes" "$(psql -d board_down_test -tAc "insert into board.sql_session(session_id,started_at,ended_at,intent,host,port,database,db_user,exit_code,raw) values ('22222222-2222-4222-8222-222222222222','2026-12-16T09:00:00Z','2026-12-16T09:01:00Z','ok','127.0.0.1',70000,'chef','sales',0,'{}')" 2>&1 | head -1 | grep -qi check && echo rejete || echo accepte)" "rejete"
ok "0008 CHECK ended_at avant started_at" "$(psql -d board_down_test -tAc "insert into board.sql_session(session_id,started_at,ended_at,intent,host,port,database,db_user,exit_code,raw) values ('22222222-2222-4222-8222-222222222222','2026-12-16T10:00:00Z','2026-12-16T09:00:00Z','ok','127.0.0.1',5432,'chef','sales',0,'{}')" 2>&1 | head -1 | grep -qi check && echo rejete || echo accepte)" "rejete"
psql -d board_down_test -q -v ON_ERROR_STOP=1 -f "$HERE/0008_sql_sessions.sql" >/dev/null 2>&1
ok "0008 rejeu : idempotent, lignes intactes" "$(psql -d board_down_test -tAc "select count(*)||':'||(select count(*) from board.sql_query) from board.sql_session")" "1:2"
psql -d board_down_test -q -v ON_ERROR_STOP=1 -f "$HERE/0008_sql_sessions.down.sql" >/dev/null 2>&1
ok "0008 down : tables retirées" "$(psql -d board_down_test -tAc "select count(*) from information_schema.tables where table_schema='board' and table_name in ('sql_session','sql_query')")" "0"
psql -d board_down_test -q -v ON_ERROR_STOP=1 -f "$HERE/0008_sql_sessions.down.sql" >/dev/null 2>&1
ok "0008 down rejeu : sans effet" "$(psql -d board_down_test -tAc "select count(*) from information_schema.tables where table_schema='board' and table_name in ('sql_session','sql_query')")" "0"
psql -d board_down_test -q -v ON_ERROR_STOP=1 -f "$HERE/0001_board.down.sql" >/dev/null 2>&1
ok "down retire board" "$(psql -d board_down_test -tAc "select count(*) from pg_namespace where nspname='board'")" "0"
ok "down laisse public intact" "$(psql -d board_down_test -tAc "select count(*) from public.sentinelle")" "0"
psql -d postgres -qc "drop database board_down_test" >/dev/null
"$HERE/test-alerte-retours.sh" || FAIL=1
[ $FAIL = 0 ] && echo "TOUT OK" || { echo "ÉCHEC"; exit 1; }
