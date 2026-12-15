-- Compteur quotidien de fils de review fermés (job-dashboard, page Epics). ADDITIF : aucune table existante touchée,
-- rejouable (IF NOT EXISTS), réversible (0002_thread_closure_day.down.sql). Une ligne par jour de Paris :
-- nombre de discussions entièrement résolues, datées au jour de leur dernière mise à jour (updated_at côté GitLab,
-- le collecteur documente l'approximation : pas de resolved_at exposé). Valeur absolue écrase par l'ingest.
-- À jouer par un rôle propriétaire (admin), jamais par board_app, puis rejouer 0000_role.sql pour les droits du rôle.
BEGIN;

CREATE TABLE IF NOT EXISTS board.thread_closure_day (
    day        date PRIMARY KEY,
    closures   integer NOT NULL CHECK (closures >= 0),
    updated_at timestamptz NOT NULL DEFAULT now()
);

COMMIT;
