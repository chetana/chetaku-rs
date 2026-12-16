-- Corrections IA quotidiennes (job-dashboard, page Semaine, section « Corrections IA »). ADDITIF, rejouable,
-- réversible (0006_corrections_ia.down.sql). Une ligne par (jour de Paris, feature, metric) : value = agrégat
-- absolu du jour produit par le collecteur (collect_corrections_ia.py, SELECT agrégés uniquement sur la base
-- djust-sales via le tunnel prod ouvert par Chetana) et écrasé à chaque passage, jamais additionné.
-- Dimensions :
--   feature = 'ai_event' (volume IA : runs pipeline, appels LLM/OCR, entonnoir matching Σn),
--             'correction_event' (couverture du lien extraction_id : linked / unlinked),
--             'product_matching' | 'line_extraction' | 'request_extraction' | 'unit_recognition'
--             (fonctionnalités de correction_event) ;
--   metric  = nom fermé dans le CHECK ci-dessous (même vocabulaire que CORRECTION_METRICS côté API).
-- Le taux de correction affiché n'est PAS calculé ici : il se déduit côté API/front du couple
-- (product_matching.ai_validated, product_matching.corrected_any) — voir GET /board/corrections-ia.
-- À jouer par un rôle propriétaire (admin), jamais par board_app, puis rejouer 0000_role.sql pour les droits du rôle.
BEGIN;

CREATE TABLE IF NOT EXISTS board.correction_day (
    day       date NOT NULL,
    feature   text NOT NULL CHECK (feature IN ('ai_event', 'correction_event', 'product_matching', 'line_extraction', 'request_extraction', 'unit_recognition')),
    metric    text NOT NULL CHECK (metric IN (
        'pipeline_run_success', 'pipeline_run_failure',
        'llm_call_success', 'llm_call_failure', 'llm_call_cancelled',
        'ocr_call_success', 'ocr_call_failure', 'ocr_call_cancelled',
        'matching_matched_n', 'matching_needs_review_n', 'matching_not_found_n', 'matching_needs_deep_n',
        'corrections_linked', 'corrections_unlinked',
        'ai_validated', 'corrected_any', 'corrected_variant', 'corrected_qty',
        'confirm_ai', 'corrected_account',
        'gestures_learning'
    )),
    value     bigint NOT NULL CHECK (value >= 0),
    updated_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (day, feature, metric)
);

CREATE INDEX IF NOT EXISTS correction_day_day_idx ON board.correction_day (day DESC);

COMMIT;
