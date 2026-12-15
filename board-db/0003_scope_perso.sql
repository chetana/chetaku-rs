-- Scope perso (job-dashboard) : auteur des MR et assigné des tickets, ventilations par auteur des fils. ADDITIF,
-- rejouable, réversible (0003_scope_perso.down.sql — la descente additionne les auteurs, elle perd la ventilation).
-- `mr_state.author` : username GitLab de l'auteur de la MR (NULL = inconnu, lignes historiques comprises).
-- `ticket.assignee` : nom affiché Jira de l'assigné courant (NULL = non assigné ou inconnu).
-- `thread_closure_day.author` : '' = total équipe historique / auteur inconnu ; sinon username GitLab de
-- l'auteur de la MR du fil. La PK devient (day, author) : reconstruction de la table (création, copie avec
-- author='', drop/rename) gardée par l'absence de la colonne, pour rester rejouable après le premier passage.
-- À jouer par un rôle propriétaire (admin), jamais par board_app, puis rejouer 0000_role.sql pour les droits du rôle
-- sur la table reconstruite (le DROP TABLE emporte les anciens GRANT).
BEGIN;

ALTER TABLE board.mr_state ADD COLUMN IF NOT EXISTS author text
    CHECK (author IS NULL OR (length(author) BETWEEN 1 AND 64 AND author ~ '^[A-Za-z0-9._-]+$'));
ALTER TABLE board.ticket ADD COLUMN IF NOT EXISTS assignee text
    CHECK (length(assignee) <= 120);

-- Filet si 0002 n'a pas été joué sur cette base (forme de 0002 reprise telle quelle).
CREATE TABLE IF NOT EXISTS board.thread_closure_day (
    day        date PRIMARY KEY,
    closures   integer NOT NULL CHECK (closures >= 0),
    opens      integer NOT NULL DEFAULT 0 CHECK (opens >= 0),
    updated_at timestamptz NOT NULL DEFAULT now()
);

DO $$
BEGIN
    IF EXISTS (SELECT 1 FROM information_schema.columns
               WHERE table_schema = 'board' AND table_name = 'thread_closure_day' AND column_name = 'author') THEN
        RAISE NOTICE 'thread_closure_day deja ventilee par auteur : reconstruction sautee';
    ELSE
        CREATE TABLE board.thread_closure_day_new (
            day        date NOT NULL,
            author     text NOT NULL DEFAULT '' CHECK (length(author) <= 64 AND author ~ '^[A-Za-z0-9._-]*$'),
            closures   integer NOT NULL CHECK (closures >= 0),
            opens      integer NOT NULL DEFAULT 0 CHECK (opens >= 0),
            updated_at timestamptz NOT NULL DEFAULT now(),
            PRIMARY KEY (day, author)
        );
        INSERT INTO board.thread_closure_day_new (day, closures, opens, updated_at)
        SELECT day, closures, opens, updated_at FROM board.thread_closure_day;
        DROP TABLE board.thread_closure_day;
        ALTER TABLE board.thread_closure_day_new RENAME TO thread_closure_day;
    END IF;
END $$;

CREATE INDEX IF NOT EXISTS thread_closure_day_author_idx ON board.thread_closure_day (author, day DESC);

COMMIT;
