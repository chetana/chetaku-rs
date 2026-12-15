-- Retour arrière de 0003 : retire author/assignee et rend à thread_closure_day sa PK (day) de 0002,
-- en additionnant les ventilations par auteur (la ventilation est perdue, les totaux par jour sont conservés).
-- Rejouable : chaque étape est gardée par l'existence de la colonne qu'elle retire.
BEGIN;

ALTER TABLE board.mr_state DROP COLUMN IF EXISTS author;
ALTER TABLE board.ticket DROP COLUMN IF EXISTS assignee;

DO $$
BEGIN
    IF EXISTS (SELECT 1 FROM information_schema.columns
               WHERE table_schema = 'board' AND table_name = 'thread_closure_day' AND column_name = 'author') THEN
        CREATE TABLE board.thread_closure_day_old (
            day        date PRIMARY KEY,
            closures   integer NOT NULL CHECK (closures >= 0),
            opens      integer NOT NULL DEFAULT 0 CHECK (opens >= 0),
            updated_at timestamptz NOT NULL DEFAULT now()
        );
        INSERT INTO board.thread_closure_day_old (day, closures, opens, updated_at)
        SELECT day, sum(closures)::integer, sum(opens)::integer, max(updated_at)
        FROM board.thread_closure_day GROUP BY day;
        DROP TABLE board.thread_closure_day;
        ALTER TABLE board.thread_closure_day_old RENAME TO thread_closure_day;
    END IF;
END $$;

COMMIT;
