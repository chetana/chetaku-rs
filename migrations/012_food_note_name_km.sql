-- Migration 012 : food-note traductions (name_km, name_fr, source_lang)
-- Appliquer manuellement : psql -d chetana-portfolio -f migrations/012_food_note_name_km.sql

ALTER TABLE food_note.item ADD COLUMN IF NOT EXISTS name_km TEXT;
ALTER TABLE food_note.item ADD COLUMN IF NOT EXISTS name_fr TEXT;
ALTER TABLE food_note.item ADD COLUMN IF NOT EXISTS source_lang TEXT;