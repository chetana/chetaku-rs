-- Consommation quotidienne OpenCode (page Semaine, carte Conso OpenCode). ADDITIF, rejouable, réversible
-- (0007_conso_opencode.down.sql). Une ligne par (jour de Paris, projet, modèle) : written_tokens = input +
-- cache.write + output (cache.read exclu, même règle que Claude) ; output_tokens = sortie seule ;
-- reasoning_tokens et cache_read_tokens sont conservés à part (stats, jamais dans « écrit ») ;
-- calls = messages assistant portant des tokens ; sessions = session_id distincts dans la cellule.
-- Projet fermé : chef (djust), moogle (perso), autre — jamais deviné ni mélangé. Valeurs absolues du jour
-- écrasées par l'ingest, jamais additionnées. La ligne conso_day family='opencode' porte les totaux du jour
-- (sessions distinctes tous projets/modèles), hors totaux Claude.
-- À jouer par un rôle propriétaire (admin), jamais par board_app, puis rejouer 0000_role.sql pour les droits du rôle.
BEGIN;

CREATE TABLE IF NOT EXISTS board.conso_opencode_day (
    day               date NOT NULL,
    project           text NOT NULL CHECK (project IN ('chef', 'moogle', 'autre')),
    model             text NOT NULL CHECK (model ~ '^[A-Za-z0-9._:/-]{1,64}$'),
    written_tokens    bigint NOT NULL CHECK (written_tokens BETWEEN 0 AND 1000000000000),
    output_tokens     bigint NOT NULL CHECK (output_tokens BETWEEN 0 AND 1000000000000),
    reasoning_tokens  bigint NOT NULL DEFAULT 0 CHECK (reasoning_tokens BETWEEN 0 AND 1000000000000),
    cache_read_tokens bigint NOT NULL DEFAULT 0 CHECK (cache_read_tokens BETWEEN 0 AND 1000000000000),
    calls             integer NOT NULL CHECK (calls BETWEEN 0 AND 10000000),
    sessions          integer NOT NULL CHECK (sessions BETWEEN 0 AND 1000000),
    updated_at        timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (day, project, model)
);

CREATE INDEX IF NOT EXISTS conso_opencode_day_day_idx ON board.conso_opencode_day (day DESC);

COMMIT;
