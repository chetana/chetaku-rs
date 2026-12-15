-- Retour arrière : ne supprime QUE la table créée par 0002_thread_closure_day.sql (le schéma board et 0001 restent).
BEGIN;
DROP TABLE IF EXISTS board.thread_closure_day;
COMMIT;
