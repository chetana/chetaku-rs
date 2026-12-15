-- Consommation quotidienne Claude (job-dashboard, page Semaine, section Conso). ADDITIF, rejouable, réversible
-- (0004_conso.down.sql). Une ligne par (jour de Paris, famille) : written_tokens = tokens d'entrée hors
-- cache_read (input_tokens + cache_creation_input_tokens) + output_tokens ; output_tokens = sortie seule ;
-- calls = appels comptés dans les journaux ; sessions = fichiers jsonl distincts avec usage ce jour-là.
-- Familles : sonnet / haiku / autre (par message.model), total (somme des trois familles ; sessions = fichiers
-- distincts tous modèles confondus — la somme des sessions par famille double-compterait un fichier multi-modèles),
-- opencode (sessions workers OpenCode, si un jour mesurées proprement — aucune ligne émise par le collecteur actuel).
-- Valeurs absolues du jour écrasées par l'ingest, jamais additionnées.
-- À jouer par un rôle propriétaire (admin), jamais par board_app, puis rejouer 0000_role.sql pour les droits du rôle.
BEGIN;

CREATE TABLE IF NOT EXISTS board.conso_day (
    day            date NOT NULL,
    family         text NOT NULL CHECK (family IN ('sonnet', 'haiku', 'autre', 'opencode', 'total')),
    written_tokens bigint NOT NULL CHECK (written_tokens >= 0),
    output_tokens  bigint NOT NULL CHECK (output_tokens >= 0),
    calls          integer NOT NULL CHECK (calls >= 0),
    sessions       integer NOT NULL CHECK (sessions >= 0),
    updated_at     timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (day, family)
);

CREATE INDEX IF NOT EXISTS conso_day_day_idx ON board.conso_day (day DESC);

COMMIT;
