-- Rôle dédié de l'API pour le schéma board (base `chef`). À jouer par un admin APRÈS 0001_board.sql.
-- Le mot de passe n'est jamais dans le dépôt : `\password board_app` à la main, puis BOARD_DATABASE_URL dans /opt/chet/env/chetaku-rs.env.
-- Droits minimaux : lecture partout dans board, INSERT/UPDATE sur les tables d'écriture, jamais DELETE/TRUNCATE/DDL, rien hors du schéma board.
DO $$ BEGIN
    IF NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = 'board_app') THEN
        CREATE ROLE board_app LOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE NOINHERIT CONNECTION LIMIT 5;
    END IF;
END $$;
ALTER ROLE board_app SET search_path = board;
ALTER ROLE board_app SET default_transaction_read_only = off;
ALTER ROLE board_app SET statement_timeout = '8s';
DO $$ BEGIN EXECUTE format('GRANT CONNECT ON DATABASE %I TO board_app', current_database()); END $$;
GRANT USAGE ON SCHEMA board TO board_app;
GRANT SELECT ON ALL TABLES IN SCHEMA board TO board_app;
-- ticket_status_event en UPDATE : remplissage de author_account_id au backfill (migration 0005), l'API ne pousse jamais NULL par-dessus un auteur connu.
GRANT INSERT, UPDATE ON board.source_state, board.epic, board.ticket, board.epic_day, board.item, board.thread_closure_day, board.conso_day, board.correction_day, board.conso_opencode_day, board.ticket_status_event TO board_app;
GRANT INSERT ON board.collector_run, board.mr_state, board.decision, board.holiday TO board_app;
GRANT INSERT ON board.sql_session, board.sql_query TO board_app;
GRANT USAGE ON ALL SEQUENCES IN SCHEMA board TO board_app;
GRANT EXECUTE ON ALL FUNCTIONS IN SCHEMA board TO board_app;
