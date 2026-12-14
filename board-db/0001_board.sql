-- Schéma `board` (vue par epic de job-dashboard). ADDITIF : aucun objet existant touché, rejouable, réversible (0001_board.down.sql).
-- Cible : base `chef`, appliqué par un rôle propriétaire (admin), jamais par board_app. Métadonnées seulement :
-- ni corps de MR, ni commentaire Jira, ni question/réponse de décision, ni e-mail, ni nom de personne.
BEGIN;
CREATE SCHEMA IF NOT EXISTS board;

-- Fraîcheur : une ligne par source, mise à jour à chaque passage d'un collecteur (réussi ou non).
CREATE TABLE IF NOT EXISTS board.source_state (
    source        text PRIMARY KEY CHECK (source ~ '^[a-z][a-z0-9_-]{0,31}$'),
    status        text NOT NULL CHECK (status IN ('ok','error','not_synced')),
    last_ok_at    timestamptz,
    last_attempt_at timestamptz NOT NULL,
    data_as_of    timestamptz,
    error_class   text CHECK (error_class ~ '^[a-z_]{1,24}$'),
    every_seconds integer NOT NULL CHECK (every_seconds BETWEEN 30 AND 604800),
    rows_written  integer CHECK (rows_written >= 0)
);

CREATE TABLE IF NOT EXISTS board.collector_run (
    id          bigserial PRIMARY KEY,
    source      text NOT NULL CHECK (source ~ '^[a-z][a-z0-9_-]{0,31}$'),
    started_at  timestamptz NOT NULL,
    ended_at    timestamptz NOT NULL,
    status      text NOT NULL CHECK (status IN ('ok','error','not_synced')),
    rows_written integer CHECK (rows_written >= 0),
    error_class text CHECK (error_class ~ '^[a-z_]{1,24}$')
);
CREATE INDEX IF NOT EXISTS collector_run_source_idx ON board.collector_run (source, started_at DESC);

CREATE TABLE IF NOT EXISTS board.holiday (
    day   date PRIMARY KEY,
    label text CHECK (length(label) <= 60)
);

CREATE TABLE IF NOT EXISTS board.epic (
    epic_key   text PRIMARY KEY CHECK (epic_key ~ '^[A-Z]{2,10}-[0-9]{1,6}$'),
    title      text CHECK (length(title) <= 120),
    updated_at timestamptz NOT NULL DEFAULT now()
);

-- Pas de titre de ticket (désactivé par défaut). history_since : début de la fenêtre où les transitions ont été lues (NULL = historique non lu).
CREATE TABLE IF NOT EXISTS board.ticket (
    ticket_key        text PRIMARY KEY CHECK (ticket_key ~ '^[A-Z]{2,10}-[0-9]{1,6}$'),
    epic_key          text REFERENCES board.epic (epic_key),
    status            text NOT NULL CHECK (length(status) BETWEEN 1 AND 40),
    created_on        date,
    status_changed_at timestamptz,
    history_since     date,
    observed_at       timestamptz NOT NULL,
    origin            text NOT NULL CHECK (origin IN ('jira','jira_cache'))
);
CREATE INDEX IF NOT EXISTS ticket_epic_idx ON board.ticket (epic_key);

CREATE TABLE IF NOT EXISTS board.ticket_status_event (
    ticket_key  text NOT NULL CHECK (ticket_key ~ '^[A-Z]{2,10}-[0-9]{1,6}$'),
    at          timestamptz NOT NULL,
    from_status text NOT NULL CHECK (length(from_status) BETWEEN 1 AND 40),
    to_status   text NOT NULL CHECK (length(to_status) BETWEEN 1 AND 40),
    PRIMARY KEY (ticket_key, at, to_status)
);

CREATE TABLE IF NOT EXISTS board.epic_day (
    day      date NOT NULL,
    epic_key text NOT NULL REFERENCES board.epic (epic_key),
    source   text NOT NULL CHECK (source IN ('mesure','reconstruit','import')),
    counts   jsonb NOT NULL CHECK (jsonb_typeof(counts) = 'object'),
    PRIMARY KEY (day, epic_key)
);

-- Historique par empreinte : une ligne n'est ajoutée que si l'état observé change.
CREATE TABLE IF NOT EXISTS board.mr_state (
    id                bigserial PRIMARY KEY,
    mr_iid            integer NOT NULL CHECK (mr_iid > 0),
    observed_at       timestamptz NOT NULL,
    state             text NOT NULL CHECK (state IN ('opened','merged','closed')),
    head_sha          text CHECK (head_sha ~ '^[0-9a-f]{7,40}$'),
    pipeline          text CHECK (pipeline ~ '^[a-z_]{1,24}$'),
    draft             boolean NOT NULL DEFAULT false,
    approved          boolean NOT NULL DEFAULT false,
    threads_open      integer NOT NULL DEFAULT 0 CHECK (threads_open >= 0),
    threads_to_handle integer NOT NULL DEFAULT 0 CHECK (threads_to_handle >= 0),
    versions          integer CHECK (versions >= 0),
    ticket_key        text CHECK (ticket_key ~ '^[A-Z]{2,10}-[0-9]{1,6}$'),
    waiting_role      text CHECK (waiting_role IN ('relecteur')),
    waiting_since     timestamptz,
    merged_at         timestamptz,
    fingerprint       text NOT NULL
);
CREATE INDEX IF NOT EXISTS mr_state_iid_idx ON board.mr_state (mr_iid, id DESC);

CREATE TABLE IF NOT EXISTS board.item (
    item_no          integer PRIMARY KEY CHECK (item_no > 0),
    status           text NOT NULL CHECK (length(status) BETWEEN 1 AND 24),
    title            text CHECK (length(title) <= 120),
    owner_role       text CHECK (length(owner_role) <= 24),
    created_at       timestamptz,
    closed_at        timestamptz,
    last_activity_at timestamptz,
    epic_key         text REFERENCES board.epic (epic_key)
);
CREATE INDEX IF NOT EXISTS item_epic_idx ON board.item (epic_key);

-- Sans question ni réponse : seulement un sujet court, daté et rattaché.
CREATE TABLE IF NOT EXISTS board.decision (
    line_hash  text PRIMARY KEY CHECK (line_hash ~ '^[0-9a-f]{40}$'),
    decided_on date NOT NULL,
    item_no    integer,
    sujet      text CHECK (length(sujet) <= 120),
    statut     text CHECK (length(statut) <= 24),
    epic_key   text REFERENCES board.epic (epic_key),
    mr_iid     integer
);
CREATE INDEX IF NOT EXISTS decision_epic_idx ON board.decision (epic_key, decided_on DESC);

-- ── Fonctions de calendrier (jours ouvrés, fériés saisis dans board.holiday) ──
CREATE OR REPLACE FUNCTION board.workdays_between(a date, b date) RETURNS integer
LANGUAGE sql STABLE AS $$
    SELECT count(*)::int FROM generate_series(a + 1, b, interval '1 day') g(d)
    WHERE extract(isodow FROM d) < 6 AND d::date NOT IN (SELECT day FROM board.holiday)
$$;

-- n-ième jour ouvré strictement avant d.
CREATE OR REPLACE FUNCTION board.workday_back(d date, n integer) RETURNS date
LANGUAGE sql STABLE AS $$
    SELECT x FROM (
        SELECT g::date AS x, row_number() OVER (ORDER BY g DESC) AS rn
        FROM generate_series(d - 120, d - 1, interval '1 day') g
        WHERE extract(isodow FROM g) < 6 AND g::date NOT IN (SELECT day FROM board.holiday)
    ) t WHERE rn = n
$$;

-- Statut Jira → colonne d'avancement (mêmes règles que build-semaine.py : NORM + BNORM).
CREATE OR REPLACE FUNCTION board.bucket(s text) RETURNS text
LANGUAGE sql IMMUTABLE AS $$
    SELECT CASE s
        WHEN 'In Progress' THEN 'En cours' WHEN 'Blocked' THEN 'En cours' WHEN 'Tech review' THEN 'En cours'
        WHEN 'Done' THEN 'Terminé' WHEN 'Terminé(e)' THEN 'Terminé'
        WHEN 'To Do' THEN 'À faire' WHEN 'Backlog' THEN 'À faire'
        ELSE s END
$$;

-- Total sans Cancel ; fait = Livré (Dev) + Terminé ; Blocked et Tech review comptent En cours.
CREATE OR REPLACE FUNCTION board.counts_total(c jsonb) RETURNS integer
LANGUAGE sql IMMUTABLE AS $$
    SELECT coalesce(sum(value::int), 0)::int FROM jsonb_each_text(c) WHERE key <> 'Cancel'
$$;
CREATE OR REPLACE FUNCTION board.counts_done(c jsonb) RETURNS integer
LANGUAGE sql IMMUTABLE AS $$
    SELECT coalesce(sum(value::int), 0)::int FROM jsonb_each_text(c) WHERE key IN ('Livré (Dev)','Terminé')
$$;

-- ── Vues ──
CREATE OR REPLACE VIEW board.v_epic_latest AS
SELECT DISTINCT ON (epic_key) epic_key, day, source, counts,
       board.counts_total(counts) AS total, board.counts_done(counts) AS done
FROM board.epic_day ORDER BY epic_key, day DESC;

CREATE OR REPLACE VIEW board.v_epic_progress AS
SELECT e.epic_key, e.title, l.day AS as_of, l.source AS as_of_source, l.counts, l.total, l.done,
       CASE WHEN l.total > 0 THEN round(100.0 * l.done / l.total, 1) END AS pct,
       r.day AS ref_day,
       CASE WHEN r.total > 0 THEN round(100.0 * r.done / r.total, 1) END AS ref_pct,
       CASE WHEN l.total > 0 AND r.total > 0
            THEN round(100.0 * l.done / l.total, 1) - round(100.0 * r.done / r.total, 1) END AS delta,
       CASE WHEN r.day IS NULL OR l.total = 0 OR r.total = 0 THEN NULL
            WHEN 1.0 * l.done / l.total > 1.0 * r.done / r.total THEN 'up'
            WHEN 1.0 * l.done / l.total < 1.0 * r.done / r.total THEN 'down'
            ELSE 'flat' END AS arrow
FROM board.epic e
JOIN board.v_epic_latest l USING (epic_key)
LEFT JOIN LATERAL (
    SELECT d.day, board.counts_total(d.counts) AS total, board.counts_done(d.counts) AS done
    FROM board.epic_day d
    WHERE d.epic_key = e.epic_key AND d.day <= board.workday_back((now() AT TIME ZONE 'Europe/Paris')::date, 5)
    ORDER BY d.day DESC LIMIT 1
) r ON true;

CREATE OR REPLACE VIEW board.v_mr_current AS
SELECT DISTINCT ON (m.mr_iid) m.*, t.epic_key
FROM board.mr_state m LEFT JOIN board.ticket t USING (ticket_key)
ORDER BY m.mr_iid, m.id DESC;

CREATE OR REPLACE VIEW board.v_alerts AS
SELECT 'aller_retour'::text AS kind, ticket_key AS ref, epic_key, count(*)::int AS n, NULL::text AS detail
FROM (
    SELECT e.ticket_key, t.epic_key,
           board.bucket(e.from_status) AS f, board.bucket(e.to_status) AS to_
    FROM board.ticket_status_event e JOIN board.ticket t USING (ticket_key)
    WHERE e.at >= (board.workday_back((now() AT TIME ZONE 'Europe/Paris')::date, 5))::timestamptz
) x
WHERE (f = 'Retour recette' AND to_ = 'En cours') OR (f = 'Livré (Dev)' AND to_ = 'Retour recette')
GROUP BY ticket_key, epic_key
HAVING count(*) FILTER (WHERE f = 'Retour recette' AND to_ = 'En cours') >= 1
    OR count(*) FILTER (WHERE f = 'Livré (Dev)' AND to_ = 'Retour recette') >= 2
UNION ALL
SELECT 'attend_relecteur', 'MR ' || mr_iid, epic_key,
       board.workdays_between((waiting_since AT TIME ZONE 'Europe/Paris')::date, (now() AT TIME ZONE 'Europe/Paris')::date),
       'ouvrée depuis ' || to_char(waiting_since AT TIME ZONE 'Europe/Paris', 'YYYY-MM-DD')
FROM board.v_mr_current
WHERE state = 'opened' AND NOT draft AND waiting_role = 'relecteur' AND waiting_since IS NOT NULL
  AND board.workdays_between((waiting_since AT TIME ZONE 'Europe/Paris')::date, (now() AT TIME ZONE 'Europe/Paris')::date) > 2
UNION ALL
SELECT 'fige', ticket_key, epic_key,
       board.workdays_between((coalesce(status_changed_at, history_since::timestamptz) AT TIME ZONE 'Europe/Paris')::date,
                              (now() AT TIME ZONE 'Europe/Paris')::date),
       CASE WHEN status_changed_at IS NULL THEN 'aucun changement sur la fenêtre lue' END
FROM board.ticket
WHERE board.bucket(status) NOT IN ('Terminé','Cancel','À faire') AND history_since IS NOT NULL
  AND board.workdays_between((coalesce(status_changed_at, history_since::timestamptz) AT TIME ZONE 'Europe/Paris')::date,
                             (now() AT TIME ZONE 'Europe/Paris')::date) >= 3
UNION ALL
SELECT 'mr_versions', 'MR ' || mr_iid, epic_key, versions, NULL
FROM board.v_mr_current WHERE state = 'opened' AND versions > 4;

-- Fraîcheur calculée côté base (horloge du serveur) : vert ≤ 2 × cadence, orange ≤ 5 ×, rouge au-delà ou en erreur.
CREATE OR REPLACE VIEW board.v_source_freshness AS
SELECT source, status, last_ok_at, last_attempt_at, data_as_of, error_class, every_seconds, rows_written,
       extract(epoch FROM now() - last_ok_at)::bigint AS age_seconds,
       extract(epoch FROM now() - data_as_of)::bigint AS data_age_seconds,
       CASE WHEN status = 'not_synced' THEN 'not_synced'
            WHEN status = 'error' OR last_ok_at IS NULL THEN 'red'
            WHEN now() - last_ok_at <= 2 * every_seconds * interval '1 second' THEN 'green'
            WHEN now() - last_ok_at <= 5 * every_seconds * interval '1 second' THEN 'orange'
            ELSE 'red' END AS level
FROM board.source_state;

-- Carte par epic, prête à servir : une ligne jsonb par epic.
CREATE OR REPLACE VIEW board.v_epic_card AS
SELECT p.epic_key, p.pct,
 jsonb_build_object(
  'epic_key', p.epic_key, 'title', p.title, 'as_of', p.as_of, 'as_of_source', p.as_of_source,
  'counts', p.counts, 'total', p.total, 'done', p.done, 'pct', p.pct,
  'ref_day', p.ref_day, 'ref_pct', p.ref_pct, 'delta', p.delta, 'arrow', p.arrow,
  'tickets_tracked', (SELECT count(*) FROM board.ticket t WHERE t.epic_key = p.epic_key),
  'mrs', coalesce((SELECT jsonb_agg(jsonb_build_object(
        'iid', m.mr_iid, 'ticket', m.ticket_key, 'pipeline', m.pipeline, 'draft', m.draft, 'approved', m.approved,
        'threads_open', m.threads_open, 'threads_to_handle', m.threads_to_handle, 'versions', m.versions,
        'waiting_since', m.waiting_since, 'observed_at', m.observed_at) ORDER BY m.mr_iid DESC)
        FROM board.v_mr_current m WHERE m.epic_key = p.epic_key AND m.state = 'opened'), '[]'::jsonb),
  'decisions', jsonb_build_object(
        'count', (SELECT count(DISTINCT (d.decided_on, d.sujet)) FROM board.decision d WHERE d.epic_key = p.epic_key),
        'last', coalesce((SELECT jsonb_agg(jsonb_build_object('on', x.decided_on, 'item', x.item_no, 'sujet', x.sujet, 'statut', x.statut)
                ORDER BY x.decided_on DESC, x.line_hash)
                FROM (SELECT DISTINCT ON (decided_on, sujet) * FROM board.decision d WHERE d.epic_key = p.epic_key ORDER BY decided_on DESC, sujet, line_hash LIMIT 5) x), '[]'::jsonb)),
  'alerts', coalesce((SELECT jsonb_agg(jsonb_build_object('kind', a.kind, 'ref', a.ref, 'n', a.n, 'detail', a.detail) ORDER BY a.kind, a.ref)
        FROM board.v_alerts a WHERE a.epic_key = p.epic_key), '[]'::jsonb)
 ) AS card
FROM board.v_epic_progress p;

-- Jours fériés (alerte « attend le relecteur ») : reste de 2026 et 2027 ; à compléter chaque année.
INSERT INTO board.holiday (day, label) VALUES
  ('2026-12-25', 'Noël'),
  ('2027-01-01', 'Jour de l''an'),
  ('2027-03-29', 'Lundi de Pâques'),
  ('2027-05-01', 'Fête du travail'),
  ('2027-05-08', 'Victoire 1945'),
  ('2027-05-06', 'Ascension'),
  ('2027-05-17', 'Lundi de Pentecôte'),
  ('2027-07-14', 'Fête nationale'),
  ('2027-08-15', 'Assomption'),
  ('2027-11-01', 'Toussaint'),
  ('2027-11-11', 'Armistice'),
  ('2027-12-25', 'Noël')
ON CONFLICT (day) DO NOTHING;
COMMIT;
