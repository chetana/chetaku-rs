-- Requêtes SQL locales capturées par le wrapper devsql (section « Requêtes en local »). ADDITIF, rejouable,
-- réversible (0008_sql_sessions.down.sql). Une ligne par session (session_id UUID = clé d'idempotence : un
-- renvoi du même spool ne duplique ni n'écrase rien, ON CONFLICT DO NOTHING) et une ligne par requête ordonnée
-- (seq croissant). raw conserve le JSON nettoyé envoyé par le wrapper (aucun secret : masquage côté wrapper).
-- À jouer par un rôle propriétaire (admin), jamais par board_app, puis rejouer 0000_role.sql pour les droits du rôle.
BEGIN;

CREATE TABLE IF NOT EXISTS board.sql_session (
    session_id     uuid PRIMARY KEY,
    started_at     timestamptz NOT NULL,
    ended_at       timestamptz NOT NULL CHECK (ended_at >= started_at),
    intent         text NOT NULL CHECK (char_length(intent) BETWEEN 1 AND 500),
    host           text NOT NULL CHECK (char_length(host) BETWEEN 1 AND 255),
    port           integer NOT NULL CHECK (port BETWEEN 1 AND 65535),
    database       text NOT NULL CHECK (char_length(database) BETWEEN 1 AND 128),
    db_user        text NOT NULL CHECK (char_length(db_user) BETWEEN 1 AND 128),
    exit_code      integer NOT NULL,
    psql_version   text CHECK (psql_version IS NULL OR char_length(psql_version) <= 64),
    queries_count  integer NOT NULL DEFAULT 0 CHECK (queries_count BETWEEN 0 AND 5000),
    raw            jsonb NOT NULL,
    received_at    timestamptz NOT NULL DEFAULT now()
);

CREATE INDEX IF NOT EXISTS sql_session_started_idx ON board.sql_session (started_at DESC);
CREATE INDEX IF NOT EXISTS sql_session_intent_idx ON board.sql_session (intent);
CREATE INDEX IF NOT EXISTS sql_session_connection_idx ON board.sql_session (host, port, database);
CREATE INDEX IF NOT EXISTS sql_session_user_idx ON board.sql_session (db_user);

CREATE TABLE IF NOT EXISTS board.sql_query (
    session_id uuid NOT NULL REFERENCES board.sql_session(session_id) ON DELETE CASCADE,
    seq        integer NOT NULL CHECK (seq >= 0),
    query      text NOT NULL CHECK (char_length(query) >= 1),
    PRIMARY KEY (session_id, seq)
);

COMMIT;
