-- À jouer APRÈS 0001_board.down.sql : retire les droits puis le rôle.
REASSIGN OWNED BY board_app TO CURRENT_USER;
DROP OWNED BY board_app;
DROP ROLE IF EXISTS board_app;
