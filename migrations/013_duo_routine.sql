-- Migration 013 : duo routine (pompes Chetana / planche Lys)
-- Appliquer manuellement (jamais automatiquement en prod) :
--   psql "$DATABASE_URL" -f migrations/013_duo_routine.sql
-- ou, si la base locale s'appelle chet :
--   psql -d chet -f migrations/013_duo_routine.sql

CREATE SCHEMA IF NOT EXISTS duo_routine;

CREATE TABLE IF NOT EXISTS duo_routine.profile (
    person      TEXT PRIMARY KEY CHECK (person IN ('chetana', 'lys')),
    name        TEXT NOT NULL,
    exercise    TEXT NOT NULL CHECK (exercise IN ('pushups', 'plank')),
    unit        TEXT NOT NULL CHECK (unit IN ('reps', 'seconds')),
    target      INTEGER NOT NULL CHECK (target > 0),
    updated_at  TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE TABLE IF NOT EXISTS duo_routine.completion (
    day          DATE NOT NULL,
    person       TEXT NOT NULL REFERENCES duo_routine.profile(person),
    value        INTEGER NOT NULL CHECK (value > 0),
    goal         INTEGER NOT NULL CHECK (goal > 0),
    completed_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (day, person)
);

CREATE INDEX IF NOT EXISTS duo_routine_completion_person_day_idx
    ON duo_routine.completion (person, day);

-- Seed idempotent des deux profils par défaut.
INSERT INTO duo_routine.profile (person, name, exercise, unit, target) VALUES
    ('chetana', 'Chetana', 'pushups', 'reps', 20),
    ('lys', 'Lys', 'plank', 'seconds', 20)
ON CONFLICT (person) DO NOTHING;
