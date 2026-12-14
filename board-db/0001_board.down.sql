-- Retour arrière : ne supprime QUE le schéma board créé par 0001_board.sql (aucun autre objet de la base).
BEGIN;
DROP SCHEMA IF EXISTS board CASCADE;
COMMIT;
