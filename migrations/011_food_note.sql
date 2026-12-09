-- Migration 011 : food-note (liste de courses partagée)
-- Appliquer manuellement : psql -d chet -f migrations/011_food_note.sql

CREATE SCHEMA IF NOT EXISTS food_note;

CREATE TABLE IF NOT EXISTS food_note.item (
    id          BIGSERIAL PRIMARY KEY,
    name        TEXT NOT NULL,
    quantity    TEXT,
    status      TEXT NOT NULL DEFAULT 'todo' CHECK (status IN ('todo', 'done', 'archived')),
    created_by  TEXT NOT NULL,
    created_at  TIMESTAMPTZ NOT NULL DEFAULT now(),
    purchased_at TIMESTAMPTZ,
    purchased_by TEXT,
    archived_at  TIMESTAMPTZ
);

CREATE INDEX IF NOT EXISTS food_note_item_status_idx ON food_note.item (status);
CREATE INDEX IF NOT EXISTS food_note_item_created_at_idx ON food_note.item (created_at DESC);