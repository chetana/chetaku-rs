//! Vue par epic de job-dashboard : schéma `board` de la base `chef`, rôle dédié `board_app` (BOARD_DATABASE_URL).
//! Écriture : `POST /board/ingest`, jeton dédié BOARD_INGEST_TOKEN (distinct de RUNS_WRITE_TOKEN), métadonnées validées une à une.
//! Lecture : `GET /board/epics`, `GET /board/week`, `GET /board/thread-closures`, `GET /board/week-metrics`,
//! `GET /board/conso`, `GET /board/quality`, `GET /board/corrections-ia` et `GET /board/sql-sessions`, JWT Logto + liste blanche uniquement (jamais le jeton machine). Sans configuration → 404.
//! Les deux compteurs acceptent `?scope=me|team` (défaut `me`, voir `Scope`) et renvoient le scope servi.
//! Conso : agrégats quotidiens par famille (migration 0004), écrit = entrée hors cache_read + sortie.

use axum::{
    extract::{DefaultBodyLimit, Path, Query, State},
    http::{header, HeaderMap, HeaderValue, Method},
    routing::{get, post},
    Json, Router,
};
use uuid::Uuid;
use chrono::{DateTime, Datelike, NaiveDate, TimeZone, Utc, Weekday};
use chrono_tz::Europe::Paris;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use sqlx::{postgres::PgPoolOptions, PgPool};
use tower_http::cors::{AllowHeaders, CorsLayer};
use std::{
    collections::BTreeMap,
    sync::Mutex,
    time::{Duration, Instant},
};

use crate::error::AppError;
use crate::routes::runs::token_ok;

pub const MAX_BODY: usize = 1024 * 1024;
const MAX_ROWS: usize = 5000;
const MAX_CLOSURES_PER_DAY: i32 = 1_000_000;
/// Bornes conso (migration 0004) : très larges devant les volumes observés (~180 M écrit/jour, ~30 k appels),
/// elles refusent les valeurs absurdes sans jamais gêner une mesure réelle.
const MAX_CONSO_TOKENS: i64 = 1_000_000_000_000;
const MAX_CONSO_CALLS: i64 = 10_000_000;
const MAX_CONSO_SESSIONS: i64 = 1_000_000;
/// Familles admises dans `conso_days` : répartition par modèle, `total` (ligne de totaux du collecteur, sessions
/// distinctes tous modèles) et `opencode` (réservé : sessions workers OpenCode si mesurées un jour proprement).
/// `sonnet-5-5` / `sonnet-5-6` (migration 0010) : détail par version, déjà compris dans `sonnet` — jamais additionnés
/// aux totaux. Facultatifs : un envoi sans ce détail reste accepté.
const CONSO_FAMILIES: [&str; 7] = ["sonnet", "haiku", "autre", "opencode", "total", "sonnet-5-5", "sonnet-5-6"];
/// Projets OpenCode (migration 0007) : fermés — chef (djust), moogle (perso), autre. Jamais devinés ni mélangés.
const OPENCODE_PROJECTS: [&str; 3] = ["chef", "moogle", "autre"];
/// Corrections IA (migration 0006) : fonctionnalités admises dans `correction_days` — les quatre
/// `feature` de `correction_event` (djust-sales), plus le volume `ai_event` et la couverture du lien
/// `extraction_id` (`correction_event`). Et métriques fermées, même liste que le CHECK de 0006.
const CORRECTION_FEATURES: [&str; 6] = ["ai_event", "correction_event", "product_matching", "line_extraction", "request_extraction", "unit_recognition"];
const CORRECTION_METRICS: [&str; 21] = [
    "pipeline_run_success", "pipeline_run_failure",
    "llm_call_success", "llm_call_failure", "llm_call_cancelled",
    "ocr_call_success", "ocr_call_failure", "ocr_call_cancelled",
    "matching_matched_n", "matching_needs_review_n", "matching_not_found_n", "matching_needs_deep_n",
    "corrections_linked", "corrections_unlinked",
    "ai_validated", "corrected_any", "corrected_variant", "corrected_qty",
    "confirm_ai", "corrected_account",
    "gestures_learning",
];
/// Borne d'une valeur d'agrégat corrections IA : très large devant les volumes quotidiens attendus
/// (lignes/appels par jour), elle refuse les valeurs absurdes sans gêner une mesure réelle.
const MAX_CORRECTION_VALUE: i64 = 100_000_000;
const CACHE_TTL: Duration = Duration::from_secs(10);

/// Scope personnel (migration 0003) : les compteurs « me » ne comptent que ses MR et ses tickets.
/// `ME_AUTHOR` = username GitLab ; `ME_ASSIGNEE` = nom affiché Jira de l'assigné courant.
pub const ME_AUTHOR: &str = "yin_c";
pub const ME_ASSIGNEE: &str = "Chetana YIN";

/// Qualité (migration 0005) : accountId Jira de Matthieu, auteur des transitions
/// « validés » (vers Terminé/Done) et « retours recette » de la section Qualité.
/// Même constante que côté Semaine (skill semaine-djust-sales) : c'est l'auteur
/// de la transition, lu dans le cache `trans[].by`, pas l'assigné du ticket.
pub const MATTHIEU_ACCOUNT_ID: &str = "622f32ff6a682400696f866a";

/// accountId Jira raisonnable : 1 à 64 caractères parmi lettres, chiffres, `.`, `_`, `-`, `:`.
/// Couvre les deux formes observées dans le cache Semaine : hexadécimal nu (24 car.) et
/// préfixe « 712020: » suivi d'un UUID.
fn account_id_ok(s: &str) -> bool {
    !s.is_empty() && s.len() <= 64 && s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b':'))
}

/// Username GitLab raisonnable : 1 à 64 caractères parmi lettres, chiffres, `.`, `_`, `-`.
fn username_ok(s: &str) -> bool {
    !s.is_empty() && s.len() <= 64 && s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// Identifiant de modèle OpenCode borné et sûr (même liste que le CHECK de 0007).
fn model_name_ok(s: &str) -> bool {
    !s.is_empty() && s.len() <= 64 && s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b':' | b'/' | b'-'))
}

#[derive(Clone)]
pub struct BoardState {
    pool: Option<PgPool>,
    ingest_token: Option<String>,
}

impl BoardState {
    pub fn pool(&self) -> Option<&PgPool> {
        self.pool.as_ref()
    }
}

fn cache() -> &'static Mutex<Option<(Instant, Value)>> {
    static C: std::sync::OnceLock<Mutex<Option<(Instant, Value)>>> = std::sync::OnceLock::new();
    C.get_or_init(|| Mutex::new(None))
}

/// Pool paresseux sur BOARD_DATABASE_URL ; absent → toutes les routes board répondent 404.
pub fn router() -> Router<PgPool> {
    let pool = std::env::var("BOARD_DATABASE_URL").ok().filter(|u| !u.is_empty()).and_then(|u| {
        PgPoolOptions::new()
            .max_connections(3)
            .min_connections(0)
            .idle_timeout(Duration::from_secs(10))
            .connect_lazy(&u)
            .ok()
    });
    router_with(BoardState { pool, ingest_token: std::env::var("BOARD_INGEST_TOKEN").ok() })
}

fn router_with(state: BoardState) -> Router<PgPool> {
    // Lecture depuis le site seulement ; l'envoi des collecteurs (PC) n'est pas une requête de navigateur.
    let cors = CorsLayer::new()
        .allow_origin([HeaderValue::from_static("https://job-dashboard.chetana.fr"), HeaderValue::from_static("http://localhost:5173")])
        .allow_methods([Method::GET])
        .allow_headers(AllowHeaders::list([header::AUTHORIZATION, header::CONTENT_TYPE]));
    Router::new()
        .route("/board/epics", get(epics))
        .route("/board/week", get(week))
        .route("/board/thread-closures", get(thread_closures))
        .route("/board/week-metrics", get(week_metrics))
        .route("/board/conso", get(conso))
        .route("/board/quality", get(quality))
        .route("/board/corrections-ia", get(corrections_ia))
        .route("/board/sql-sessions", get(sql_sessions_list).post(ingest_sql_sessions).layer(DefaultBodyLimit::max(MAX_BODY)))
        .route("/board/sql-sessions/{session_id}", get(sql_session_detail))
        .route("/board/ingest", post(ingest).layer(DefaultBodyLimit::max(MAX_BODY)))
        .layer(cors)
        .merge(crate::routes::cloud_ownership::routes())
        .with_state(state)
}

// ── validation ────────────────────────────────────────────────────────────────

fn ident(s: &str, extra: &str, max: usize) -> bool {
    !s.is_empty() && s.len() <= max && s.bytes().all(|c| c.is_ascii_alphanumeric() || extra.as_bytes().contains(&c))
}

fn source_name(s: &str) -> bool {
    s.as_bytes().first().is_some_and(|c| c.is_ascii_lowercase()) && ident(s, "-_", 32) && !s.bytes().any(|c| c.is_ascii_uppercase())
}

/// `DAI-1346` : 2 à 10 lettres majuscules, tiret, 1 à 6 chiffres.
pub fn ticket_key(s: &str) -> bool {
    match s.split_once('-') {
        Some((p, n)) => (2..=10).contains(&p.len()) && p.bytes().all(|c| c.is_ascii_uppercase()) && (1..=6).contains(&n.len()) && n.bytes().all(|c| c.is_ascii_digit()),
        None => false,
    }
}

fn clip(s: &str, max: usize) -> String {
    s.chars().filter(|c| !c.is_control()).take(max).collect()
}

fn sha(s: &str) -> bool {
    (7..=40).contains(&s.len()) && s.bytes().all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}

fn err<T>(m: &str) -> Result<T, String> {
    Err(m.to_string())
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Payload {
    source: String,
    started_at: DateTime<Utc>,
    ended_at: DateTime<Utc>,
    status: String,
    #[serde(default)]
    error_class: Option<String>,
    every_seconds: i32,
    #[serde(default)]
    data_as_of: Option<DateTime<Utc>>,
    #[serde(default)]
    epics: Vec<RawEpic>,
    #[serde(default)]
    tickets: Vec<RawTicket>,
    #[serde(default)]
    ticket_events: Vec<RawEvent>,
    #[serde(default)]
    epic_days: Vec<RawEpicDay>,
    #[serde(default)]
    mrs: Vec<RawMr>,
    #[serde(default)]
    items: Vec<RawItem>,
    #[serde(default)]
    decisions: Vec<RawDecision>,
    #[serde(default)]
    thread_closures: Vec<RawThreadClosure>,
    #[serde(default)]
    thread_opens: Vec<RawThreadOpen>,
    #[serde(default)]
    conso_days: Vec<RawConsoDay>,
    #[serde(default)]
    opencode_days: Vec<RawOpenCodeDay>,
    #[serde(default)]
    correction_days: Vec<RawCorrectionDay>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct RawEpic {
    epic_key: String,
    #[serde(default)]
    title: Option<String>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct RawTicket {
    ticket_key: String,
    #[serde(default)]
    epic_key: Option<String>,
    status: String,
    #[serde(default)]
    created_on: Option<NaiveDate>,
    #[serde(default)]
    status_changed_at: Option<DateTime<Utc>>,
    #[serde(default)]
    history_since: Option<NaiveDate>,
    #[serde(default)]
    assignee: Option<String>,
    #[serde(default)]
    title: Option<String>,
    observed_at: DateTime<Utc>,
    origin: String,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct RawEvent {
    ticket_key: String,
    at: DateTime<Utc>,
    from_status: String,
    to_status: String,
    /// accountId Jira de l'auteur (cache Semaine `trans[].by`) ; absent ou null = inconnu,
    /// accepté pendant la fenêtre de déploiement (collecteur antérieur à 0005).
    #[serde(default)]
    author_account_id: Option<String>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct RawEpicDay {
    day: NaiveDate,
    epic_key: String,
    source: String,
    counts: Map<String, Value>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct RawMr {
    mr_iid: i32,
    observed_at: DateTime<Utc>,
    state: String,
    #[serde(default)]
    head_sha: Option<String>,
    #[serde(default)]
    pipeline: Option<String>,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    approved: bool,
    #[serde(default)]
    threads_open: i32,
    #[serde(default)]
    threads_to_handle: i32,
    #[serde(default)]
    versions: Option<i32>,
    #[serde(default)]
    ticket_key: Option<String>,
    #[serde(default)]
    waiting_role: Option<String>,
    #[serde(default)]
    waiting_since: Option<DateTime<Utc>>,
    #[serde(default)]
    merged_at: Option<DateTime<Utc>>,
    #[serde(default)]
    author: Option<String>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct RawItem {
    item_no: i32,
    status: String,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    owner_role: Option<String>,
    #[serde(default)]
    created_at: Option<DateTime<Utc>>,
    #[serde(default)]
    closed_at: Option<DateTime<Utc>>,
    #[serde(default)]
    last_activity_at: Option<DateTime<Utc>>,
    #[serde(default)]
    epic_key: Option<String>,
}

/// Compteur quotidien de fils de review fermés (jour de Paris de la dernière mise à jour
/// du fil — GitLab n'expose pas `resolved_at`, voir le collecteur). Fenêtre glissante
/// envoyée par le collecteur, zéros inclus : l'ingest écrase le jour, il ne l'additionne pas.
#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct RawThreadClosure {
    day: NaiveDate,
    closures: i32,
    /// Auteur de la MR du fil (username GitLab) ; '' = auteur inconnu ou total historique.
    #[serde(default)]
    author: String,
}

/// Fils résolvables créés ce jour-là (1re note résolvable, voir le collecteur). Même fenêtre
/// et même upsert par valeur absolue que RawThreadClosure, colonne `opens` de la même table.
#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct RawThreadOpen {
    day: NaiveDate,
    opens: i32,
    /// Même ventilation que RawThreadClosure.
    #[serde(default)]
    author: String,
}

/// Agrégat quotidien de consommation par famille (migration 0004). Le collecteur envoie les valeurs absolues
/// du jour courant (ligne par famille présente + ligne `total`) ; l'ingest écrase, il n'additionne jamais.
/// `written_tokens` = entrée hors cache_read (input + cache_creation) + sortie ; aucun contenu ne transite.
#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct RawConsoDay {
    day: NaiveDate,
    family: String,
    written_tokens: i64,
    output_tokens: i64,
    calls: i32,
    sessions: i32,
}

/// Agrégat quotidien OpenCode (migration 0007) : une ligne (jour, projet, modèle) = valeurs absolues du jour.
/// `written_tokens` = input + cache.write + output (cache.read exclu) ; reasoning et cache.read sont des stats à part.
#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct RawOpenCodeDay {
    day: NaiveDate,
    project: String,
    model: String,
    written_tokens: i64,
    output_tokens: i64,
    #[serde(default)]
    reasoning_tokens: i64,
    #[serde(default)]
    cache_read_tokens: i64,
    calls: i32,
    sessions: i32,
}

/// Agrégat quotidien de corrections IA (migration 0006) : une ligne (jour, feature, metric) = valeur
/// absolue du jour, produite par le collecteur depuis des agrégats SQL de la base djust-sales (aucun
/// contenu, aucun identifiant métier ne transite). L'ingest écrase, il n'additionne jamais.
#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct RawCorrectionDay {
    day: NaiveDate,
    feature: String,
    metric: String,
    value: i64,
}

/// Session psql locale capturée par le wrapper devsql (migration 0008). Aucun secret n'y transite :
/// le wrapper masque mots de passe d'URL/`PASSWORD '…'`/`\password` avant l'envoi, et le jeton n'est que dans l'en-tête.
#[derive(Debug, Deserialize, Serialize, Clone)]
#[serde(deny_unknown_fields)]
struct RawSqlConnection {
    host: String,
    port: i32,
    database: String,
    user: String,
}

#[derive(Debug, Deserialize, Serialize, Clone)]
#[serde(deny_unknown_fields)]
struct RawSqlSession {
    session_id: Uuid,
    started_at: DateTime<Utc>,
    ended_at: DateTime<Utc>,
    intent: String,
    connection: RawSqlConnection,
    exit_code: i32,
    #[serde(default)]
    psql_version: Option<String>,
    #[serde(default)]
    queries: Vec<String>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct RawDecision {
    line_hash: String,
    decided_on: NaiveDate,
    #[serde(default)]
    item_no: Option<i32>,
    #[serde(default)]
    sujet: Option<String>,
    #[serde(default)]
    statut: Option<String>,
    #[serde(default)]
    epic_key: Option<String>,
    #[serde(default)]
    mr_iid: Option<i32>,
}

/// Lignes nettoyées, prêtes à être envoyées en un seul paramètre jsonb par table.
pub struct Clean {
    pub payload: Payload,
    pub rows: Value,
    pub total: usize,
}

fn opt_key(k: &Option<String>) -> Result<(), String> {
    match k {
        Some(k) if !ticket_key(k) => err("clé de ticket ou d'epic invalide"),
        _ => Ok(()),
    }
}

pub fn validate(body: &[u8]) -> Result<Clean, String> {
    let mut p: Payload = serde_json::from_slice(body).map_err(|e| format!("JSON invalide: {e}"))?;
    if !source_name(&p.source) {
        return err("source invalide (a-z 0-9 - _, ≤ 32)");
    }
    if !["ok", "error", "not_synced"].contains(&p.status.as_str()) {
        return err("status invalide (ok, error, not_synced)");
    }
    if !(30..=604_800).contains(&p.every_seconds) {
        return err("every_seconds hors bornes (30 à 604800)");
    }
    if p.ended_at < p.started_at {
        return err("ended_at avant started_at");
    }
    if let Some(c) = &p.error_class {
        if c.is_empty() || c.len() > 24 || !c.bytes().all(|b| b.is_ascii_lowercase() || b == b'_') {
            return err("error_class invalide (a-z _, ≤ 24)");
        }
    }
    let total = p.epics.len() + p.tickets.len() + p.ticket_events.len() + p.epic_days.len() + p.mrs.len() + p.items.len() + p.decisions.len() + p.thread_closures.len() + p.thread_opens.len() + p.conso_days.len() + p.opencode_days.len() + p.correction_days.len();
    if [p.epics.len(), p.tickets.len(), p.ticket_events.len(), p.epic_days.len(), p.mrs.len(), p.items.len(), p.decisions.len(), p.thread_closures.len(), p.thread_opens.len(), p.conso_days.len(), p.opencode_days.len(), p.correction_days.len()].iter().any(|n| *n > MAX_ROWS) {
        return Err(format!("trop de lignes (≤ {MAX_ROWS} par liste)"));
    }
    for e in &mut p.epics {
        if !ticket_key(&e.epic_key) {
            return err("epic_key invalide");
        }
        e.title = e.title.as_deref().map(|t| clip(t, 120));
    }
    for t in &mut p.tickets {
        if !ticket_key(&t.ticket_key) || !(1..=40).contains(&t.status.chars().count()) {
            return err("ticket invalide (clé ou statut)");
        }
        opt_key(&t.epic_key)?;
        if !["jira", "jira_cache"].contains(&t.origin.as_str()) {
            return err("origin invalide (jira, jira_cache)");
        }
        t.status = clip(&t.status, 40);
        // Assigné courant affiché par Jira : nettoyé comme un titre ; vide après nettoyage = non assigné (null propre).
        if let Some(a) = t.assignee.as_deref() {
            let c = clip(a, 120);
            t.assignee = if c.trim().is_empty() { None } else { Some(c) };
        }
        // Titre Jira du ticket : nettoyé comme epic.title ; vide après nettoyage = null propre.
        if let Some(a) = t.title.as_deref() {
            let c = clip(a, 120);
            t.title = if c.trim().is_empty() { None } else { Some(c) };
        }
    }
    for e in &mut p.ticket_events {
        if !ticket_key(&e.ticket_key) || e.from_status.is_empty() || e.to_status.is_empty() {
            return err("transition invalide");
        }
        if e.author_account_id.as_deref().is_some_and(|a| !account_id_ok(a)) {
            return err("transition invalide (author_account_id illisible)");
        }
        e.from_status = clip(&e.from_status, 40);
        e.to_status = clip(&e.to_status, 40);
    }
    for d in &p.epic_days {
        if !ticket_key(&d.epic_key) || !["mesure", "reconstruit", "import"].contains(&d.source.as_str()) {
            return err("epic_day invalide (clé ou source)");
        }
        if d.counts.len() > 20 || d.counts.iter().any(|(k, v)| k.is_empty() || k.chars().count() > 24 || !v.as_u64().is_some_and(|n| n < 1_000_000)) {
            return err("counts invalide (≤ 20 statuts, entiers positifs)");
        }
    }
    for m in &mut p.mrs {
        if m.mr_iid <= 0 || !["opened", "merged", "closed"].contains(&m.state.as_str()) {
            return err("MR invalide (iid ou state)");
        }
        if m.head_sha.as_deref().is_some_and(|s| !sha(s)) {
            return err("head_sha invalide");
        }
        if m.pipeline.as_deref().is_some_and(|s| s.is_empty() || s.len() > 24 || !s.bytes().all(|b| b.is_ascii_lowercase() || b == b'_')) {
            return err("pipeline invalide (a-z _, ≤ 24)");
        }
        if m.waiting_role.as_deref().is_some_and(|r| r != "relecteur") {
            return err("waiting_role invalide (rôle « relecteur » seulement, jamais une identité)");
        }
        if m.threads_open < 0 || m.threads_to_handle < 0 || m.versions.is_some_and(|v| v < 0) {
            return err("compteur négatif");
        }
        if m.author.as_deref().is_some_and(|a| !username_ok(a)) {
            return err("author invalide (username GitLab, ≤ 64 caractères)");
        }
        opt_key(&m.ticket_key)?;
    }
    for i in &mut p.items {
        if i.item_no <= 0 || i.status.is_empty() || i.status.len() > 24 {
            return err("item invalide");
        }
        opt_key(&i.epic_key)?;
        i.title = i.title.as_deref().map(|t| clip(t, 120));
        i.owner_role = i.owner_role.as_deref().map(|t| clip(t, 24));
    }
    for d in &mut p.decisions {
        if d.line_hash.len() != 40 || !d.line_hash.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) {
            return err("line_hash invalide (sha1 hexadécimal)");
        }
        opt_key(&d.epic_key)?;
        d.sujet = d.sujet.as_deref().map(|t| clip(t, 120));
        d.statut = d.statut.as_deref().map(|t| clip(t, 24));
    }
    {
        // Ventilation par auteur (migration 0003) : le doublon interdit est (jour, auteur), pas le jour seul.
        let mut seen = std::collections::HashSet::new();
        for c in &p.thread_closures {
            if !(0..=MAX_CLOSURES_PER_DAY).contains(&c.closures) {
                return err("thread_closure invalide (closures hors bornes)");
            }
            if !c.author.is_empty() && !username_ok(&c.author) {
                return err("thread_closure invalide (author : username GitLab ou « »)");
            }
            if !seen.insert((c.day, c.author.clone())) {
                return err("thread_closure invalide (jour et auteur en double)");
            }
        }
        let mut seen = std::collections::HashSet::new();
        for c in &p.thread_opens {
            if !(0..=MAX_CLOSURES_PER_DAY).contains(&c.opens) {
                return err("thread_open invalide (opens hors bornes)");
            }
            if !c.author.is_empty() && !username_ok(&c.author) {
                return err("thread_open invalide (author : username GitLab ou « »)");
            }
            if !seen.insert((c.day, c.author.clone())) {
                return err("thread_open invalide (jour et auteur en double)");
            }
        }
    }
    {
        // Conso : famille fermée, compteurs bornés, doublon (jour, famille) refusé (la PK le porterait en 500 sinon).
        let mut seen = std::collections::HashSet::new();
        for c in &p.conso_days {
            if !CONSO_FAMILIES.contains(&c.family.as_str()) {
                return err("conso invalide (famille sonnet, sonnet-5-5, sonnet-5-6, haiku, autre, opencode ou total)");
            }
            if !(0..=MAX_CONSO_TOKENS).contains(&c.written_tokens) || !(0..=MAX_CONSO_TOKENS).contains(&c.output_tokens) {
                return err("conso invalide (tokens hors bornes)");
            }
            if !(0..=MAX_CONSO_CALLS).contains(&i64::from(c.calls)) || !(0..=MAX_CONSO_SESSIONS).contains(&i64::from(c.sessions)) {
                return err("conso invalide (calls ou sessions hors bornes)");
            }
            if !seen.insert((c.day, c.family.clone())) {
                return err("conso invalide (jour et famille en double)");
            }
        }
    }
    {
        // Conso OpenCode : projet et modèle fermés/bornés, valeurs bornées, doublon (jour, projet, modèle) refusé.
        let mut seen = std::collections::HashSet::new();
        for c in &p.opencode_days {
            if !OPENCODE_PROJECTS.contains(&c.project.as_str()) {
                return err("opencode invalide (projet chef, moogle ou autre)");
            }
            if !model_name_ok(&c.model) {
                return err("opencode invalide (modèle 1..64 caractères A-Za-z0-9._:/-)");
            }
            if !(0..=MAX_CONSO_TOKENS).contains(&c.written_tokens) || !(0..=MAX_CONSO_TOKENS).contains(&c.output_tokens)
                || !(0..=MAX_CONSO_TOKENS).contains(&c.reasoning_tokens) || !(0..=MAX_CONSO_TOKENS).contains(&c.cache_read_tokens)
            {
                return err("opencode invalide (tokens hors bornes)");
            }
            if !(0..=MAX_CONSO_CALLS).contains(&i64::from(c.calls)) || !(0..=MAX_CONSO_SESSIONS).contains(&i64::from(c.sessions)) {
                return err("opencode invalide (calls ou sessions hors bornes)");
            }
            if !seen.insert((c.day, c.project.clone(), c.model.clone())) {
                return err("opencode invalide (jour, projet et modèle en double)");
            }
        }
    }
    {
        // Corrections IA : feature et metric fermées, valeur bornée, doublon (jour, feature, metric) refusé.
        let mut seen = std::collections::HashSet::new();
        for c in &p.correction_days {
            if !CORRECTION_FEATURES.contains(&c.feature.as_str()) {
                return err("correction invalide (feature inconnue)");
            }
            if !CORRECTION_METRICS.contains(&c.metric.as_str()) {
                return err("correction invalide (metric inconnue)");
            }
            if !(0..=MAX_CORRECTION_VALUE).contains(&c.value) {
                return err("correction invalide (value hors bornes)");
            }
            if !seen.insert((c.day, c.feature.clone(), c.metric.clone())) {
                return err("correction invalide (jour, feature et metric en double)");
            }
        }
    }
    let rows = json!({
        "epics": p.epics, "tickets": p.tickets, "events": p.ticket_events, "days": p.epic_days,
        "mrs": p.mrs, "items": p.items, "decisions": p.decisions, "thread_closures": p.thread_closures,
        "thread_opens": p.thread_opens, "conso_days": p.conso_days, "opencode_days": p.opencode_days,
        "correction_days": p.correction_days,
    });
    Ok(Clean { payload: p, rows, total })
}

// ── écriture ──────────────────────────────────────────────────────────────────

const SQL_EPICS: &str = "INSERT INTO board.epic (epic_key, title)
    SELECT epic_key, title FROM jsonb_to_recordset($1::jsonb) AS x(epic_key text, title text)
    ON CONFLICT (epic_key) DO UPDATE SET title = COALESCE(EXCLUDED.title, board.epic.title), updated_at = now()";

// Un epic cité par un ticket, un jour ou un item existe toujours (clé étrangère) : créé sans titre s'il manque.
const SQL_EPIC_REFS: &str = "INSERT INTO board.epic (epic_key)
    SELECT DISTINCT k FROM (
        SELECT x.epic_key AS k FROM jsonb_to_recordset($1::jsonb->'tickets') AS x(epic_key text)
        UNION SELECT x.epic_key FROM jsonb_to_recordset($1::jsonb->'days') AS x(epic_key text)
        UNION SELECT x.epic_key FROM jsonb_to_recordset($1::jsonb->'items') AS x(epic_key text)
        UNION SELECT x.epic_key FROM jsonb_to_recordset($1::jsonb->'decisions') AS x(epic_key text)
    ) r WHERE k IS NOT NULL ON CONFLICT (epic_key) DO NOTHING";

// assignee écrasé tel quel, NULL inclus : le collecteur Jira l'émet toujours (lot B, null propre si non
// assigné) ; avant ce lot, la colonne est neuve, donc aucun écrasement de donnée déjà connue.
const SQL_TICKETS: &str = "INSERT INTO board.ticket (ticket_key, epic_key, status, created_on, status_changed_at, history_since, assignee, title, observed_at, origin)
    SELECT ticket_key, epic_key, status, created_on, status_changed_at, history_since, assignee, title, observed_at, origin
    FROM jsonb_to_recordset($1::jsonb) AS x(ticket_key text, epic_key text, status text, created_on date, status_changed_at timestamptz, history_since date, assignee text, title text, observed_at timestamptz, origin text)
    ON CONFLICT (ticket_key) DO UPDATE SET
        epic_key = COALESCE(EXCLUDED.epic_key, board.ticket.epic_key), status = EXCLUDED.status,
        created_on = COALESCE(EXCLUDED.created_on, board.ticket.created_on),
        status_changed_at = COALESCE(EXCLUDED.status_changed_at, board.ticket.status_changed_at),
        history_since = COALESCE(EXCLUDED.history_since, board.ticket.history_since),
        assignee = EXCLUDED.assignee,
        title = COALESCE(EXCLUDED.title, board.ticket.title),
        observed_at = EXCLUDED.observed_at, origin = EXCLUDED.origin";

const SQL_EVENTS: &str = "INSERT INTO board.ticket_status_event (ticket_key, at, from_status, to_status, author_account_id)
    SELECT ticket_key, at, from_status, to_status, author_account_id FROM jsonb_to_recordset($1::jsonb) AS x(ticket_key text, at timestamptz, from_status text, to_status text, author_account_id text)
    ON CONFLICT DO NOTHING";

// Backfill d'auteur (migration 0005) : une ligne déjà en base (PK ticket_key, at, to_status)
// reçoit son author_account_id quand le renvoi le porte ; un renvoi sans auteur (null) ne
// touche à rien, jamais d'écrasement d'un auteur connu par NULL. Séparé de SQL_EVENTS pour
// garder l'insertion en DO NOTHING (tolère les doublons internes au payload).
const SQL_EVENTS_AUTHOR: &str = "UPDATE board.ticket_status_event e SET author_account_id = x.author_account_id
    FROM jsonb_to_recordset($1::jsonb) AS x(ticket_key text, at timestamptz, to_status text, author_account_id text)
    WHERE e.ticket_key = x.ticket_key AND e.at = x.at AND e.to_status = x.to_status
      AND x.author_account_id IS NOT NULL AND e.author_account_id IS DISTINCT FROM x.author_account_id";

// Une mesure n'est jamais écrasée par une reconstruction ou un import.
const SQL_DAYS: &str = "INSERT INTO board.epic_day (day, epic_key, source, counts)
    SELECT day, epic_key, source, counts FROM jsonb_to_recordset($1::jsonb) AS x(day date, epic_key text, source text, counts jsonb)
    ON CONFLICT (day, epic_key) DO UPDATE SET source = EXCLUDED.source, counts = EXCLUDED.counts
    WHERE board.epic_day.source <> 'mesure' OR EXCLUDED.source = 'mesure'";

// Historique par empreinte : une ligne n'est ajoutée que si l'état observé a changé depuis la dernière.
const SQL_MRS: &str = "WITH n AS (
        SELECT x.*, md5(concat_ws('|', state, head_sha, pipeline, draft, approved, threads_open, threads_to_handle, versions, ticket_key, waiting_role, waiting_since, merged_at, author)) AS fp
        FROM jsonb_to_recordset($1::jsonb) AS x(mr_iid int, observed_at timestamptz, state text, head_sha text, pipeline text, draft boolean, approved boolean,
             threads_open int, threads_to_handle int, versions int, ticket_key text, waiting_role text, waiting_since timestamptz, merged_at timestamptz, author text))
    INSERT INTO board.mr_state (mr_iid, observed_at, state, head_sha, pipeline, draft, approved, threads_open, threads_to_handle, versions, ticket_key, waiting_role, waiting_since, merged_at, author, fingerprint)
    SELECT mr_iid, observed_at, state, head_sha, pipeline, draft, approved, threads_open, threads_to_handle, versions, ticket_key, waiting_role, waiting_since, merged_at, author, fp FROM n
    WHERE NOT EXISTS (SELECT 1 FROM (SELECT fingerprint FROM board.mr_state m WHERE m.mr_iid = n.mr_iid ORDER BY id DESC LIMIT 1) l WHERE l.fingerprint = n.fp)";

const SQL_ITEMS: &str = "INSERT INTO board.item (item_no, status, title, owner_role, created_at, closed_at, last_activity_at, epic_key)
    SELECT item_no, status, title, owner_role, created_at, closed_at, last_activity_at, epic_key
    FROM jsonb_to_recordset($1::jsonb) AS x(item_no int, status text, title text, owner_role text, created_at timestamptz, closed_at timestamptz, last_activity_at timestamptz, epic_key text)
    ON CONFLICT (item_no) DO UPDATE SET status = EXCLUDED.status, title = EXCLUDED.title, owner_role = EXCLUDED.owner_role,
        created_at = COALESCE(EXCLUDED.created_at, board.item.created_at), closed_at = EXCLUDED.closed_at,
        last_activity_at = EXCLUDED.last_activity_at, epic_key = COALESCE(EXCLUDED.epic_key, board.item.epic_key)";

const SQL_DECISIONS: &str = "INSERT INTO board.decision (line_hash, decided_on, item_no, sujet, statut, epic_key, mr_iid)
    SELECT line_hash, decided_on, item_no, sujet, statut, epic_key, mr_iid
    FROM jsonb_to_recordset($1::jsonb) AS x(line_hash text, decided_on date, item_no int, sujet text, statut text, epic_key text, mr_iid int)
    ON CONFLICT (line_hash) DO NOTHING";

// Compteur par jour et par auteur, valeur absolue de la fenêtre envoyée par le collecteur (zéros
// inclus) : écrase, n'additionne jamais. Conflit porté par (day, author) depuis la migration 0003.
const SQL_THREAD_CLOSURES: &str = "INSERT INTO board.thread_closure_day (day, closures, author, updated_at)
    SELECT day, closures, COALESCE(author, ''), now() FROM jsonb_to_recordset($1::jsonb) AS x(day date, closures int, author text)
    ON CONFLICT (day, author) DO UPDATE SET closures = EXCLUDED.closures, updated_at = now()";

// closures=0 dans la ligne proposée : la colonne est NOT NULL sans défaut, Postgres la
// vérifie sur la ligne proposée même quand le conflit part en DO UPDATE (vu en prod le
// 15/12 : ingest 500 dès la réémission de thread_opens). En conflit, closures n'est pas touché.
const SQL_THREAD_OPENS: &str = "INSERT INTO board.thread_closure_day (day, closures, opens, author, updated_at)
    SELECT day, 0, opens, COALESCE(author, ''), now() FROM jsonb_to_recordset($1::jsonb) AS x(day date, opens int, author text)
    ON CONFLICT (day, author) DO UPDATE SET opens = EXCLUDED.opens, updated_at = now()";

// Agrégat conso par (jour, famille), valeur absolue du jour envoyée par le collecteur : écrase, n'additionne jamais.
const SQL_CONSO: &str = "INSERT INTO board.conso_day (day, family, written_tokens, output_tokens, calls, sessions, updated_at)
    SELECT day, family, written_tokens, output_tokens, calls, sessions, now()
    FROM jsonb_to_recordset($1::jsonb) AS x(day date, family text, written_tokens bigint, output_tokens bigint, calls int, sessions int)
    ON CONFLICT (day, family) DO UPDATE SET written_tokens = EXCLUDED.written_tokens, output_tokens = EXCLUDED.output_tokens,
        calls = EXCLUDED.calls, sessions = EXCLUDED.sessions, updated_at = now()";

// Agrégat OpenCode par (jour, projet, modèle), valeur absolue du jour envoyée par le collecteur : écrase, n'additionne jamais.
const SQL_CONSO_OPENCODE: &str = "INSERT INTO board.conso_opencode_day (day, project, model, written_tokens, output_tokens, reasoning_tokens, cache_read_tokens, calls, sessions, updated_at)
    SELECT day, project, model, written_tokens, output_tokens, reasoning_tokens, cache_read_tokens, calls, sessions, now()
    FROM jsonb_to_recordset($1::jsonb) AS x(day date, project text, model text, written_tokens bigint, output_tokens bigint, reasoning_tokens bigint, cache_read_tokens bigint, calls int, sessions int)
    ON CONFLICT (day, project, model) DO UPDATE SET written_tokens = EXCLUDED.written_tokens, output_tokens = EXCLUDED.output_tokens,
        reasoning_tokens = EXCLUDED.reasoning_tokens, cache_read_tokens = EXCLUDED.cache_read_tokens,
        calls = EXCLUDED.calls, sessions = EXCLUDED.sessions, updated_at = now()";

// Agrégat corrections IA par (jour, feature, metric), valeur absolue de la fenêtre envoyée par le collecteur :
// écrase, n'additionne jamais.
const SQL_CORRECTIONS: &str = "INSERT INTO board.correction_day (day, feature, metric, value, updated_at)
    SELECT day, feature, metric, value, now()
    FROM jsonb_to_recordset($1::jsonb) AS x(day date, feature text, metric text, value bigint)
    ON CONFLICT (day, feature, metric) DO UPDATE SET value = EXCLUDED.value, updated_at = now()";

// last_ok_at suit l'horloge du serveur ; un passage en erreur ou « non synchronisé » ne l'efface jamais.
const SQL_SOURCE: &str = "INSERT INTO board.source_state (source, status, last_ok_at, last_attempt_at, data_as_of, error_class, every_seconds, rows_written)
    VALUES ($1, $2, CASE WHEN $2 = 'ok' THEN now() END, now(), $3, $4, $5, $6)
    ON CONFLICT (source) DO UPDATE SET status = EXCLUDED.status,
        last_ok_at = COALESCE(EXCLUDED.last_ok_at, board.source_state.last_ok_at),
        last_attempt_at = now(), data_as_of = COALESCE(EXCLUDED.data_as_of, board.source_state.data_as_of),
        error_class = EXCLUDED.error_class, every_seconds = EXCLUDED.every_seconds, rows_written = EXCLUDED.rows_written";

fn pool_of(s: &BoardState) -> Result<&PgPool, AppError> {
    s.pool.as_ref().ok_or(AppError::NotFound)
}

async fn ingest(State(s): State<BoardState>, headers: HeaderMap, body: axum::body::Bytes) -> Result<Json<Value>, AppError> {
    let given = headers.get("x-board-token").and_then(|v| v.to_str().ok()).unwrap_or("");
    if !token_ok(s.ingest_token.as_deref(), given) {
        return Err(AppError::NotFound);
    }
    let pool = pool_of(&s)?;
    let c = validate(&body).map_err(AppError::Validation)?;
    let p = &c.payload;
    let mut tx = pool.begin().await?;
    sqlx::query(SQL_EPICS).bind(&c.rows["epics"]).execute(&mut *tx).await?;
    sqlx::query(SQL_EPIC_REFS).bind(&c.rows).execute(&mut *tx).await?;
    sqlx::query(SQL_TICKETS).bind(&c.rows["tickets"]).execute(&mut *tx).await?;
    sqlx::query(SQL_EVENTS).bind(&c.rows["events"]).execute(&mut *tx).await?;
    sqlx::query(SQL_EVENTS_AUTHOR).bind(&c.rows["events"]).execute(&mut *tx).await?;
    sqlx::query(SQL_DAYS).bind(&c.rows["days"]).execute(&mut *tx).await?;
    sqlx::query(SQL_MRS).bind(&c.rows["mrs"]).execute(&mut *tx).await?;
    sqlx::query(SQL_ITEMS).bind(&c.rows["items"]).execute(&mut *tx).await?;
    sqlx::query(SQL_DECISIONS).bind(&c.rows["decisions"]).execute(&mut *tx).await?;
    sqlx::query(SQL_THREAD_CLOSURES).bind(&c.rows["thread_closures"]).execute(&mut *tx).await?;
    sqlx::query(SQL_THREAD_OPENS).bind(&c.rows["thread_opens"]).execute(&mut *tx).await?;
    sqlx::query(SQL_CONSO).bind(&c.rows["conso_days"]).execute(&mut *tx).await?;
    sqlx::query(SQL_CONSO_OPENCODE).bind(&c.rows["opencode_days"]).execute(&mut *tx).await?;
    sqlx::query(SQL_CORRECTIONS).bind(&c.rows["correction_days"]).execute(&mut *tx).await?;
    sqlx::query(SQL_SOURCE)
        .bind(&p.source).bind(&p.status).bind(p.data_as_of).bind(&p.error_class).bind(p.every_seconds).bind(c.total as i32)
        .execute(&mut *tx).await?;
    sqlx::query("INSERT INTO board.collector_run (source, started_at, ended_at, status, rows_written, error_class) VALUES ($1,$2,$3,$4,$5,$6)")
        .bind(&p.source).bind(p.started_at).bind(p.ended_at).bind(&p.status).bind(c.total as i32).bind(&p.error_class)
        .execute(&mut *tx).await?;
    tx.commit().await?;
    *cache().lock().unwrap() = None;
    *week_cache().lock().unwrap() = None;
    Ok(Json(json!({ "source": p.source, "rows": c.total })))
}

// ── lecture ───────────────────────────────────────────────────────────────────

/// JWT Logto + liste blanche, rien d'autre : le jeton machine ne lit pas le tableau.
async fn guard_jwt(headers: &HeaderMap) -> Result<(), AppError> {
    let Some(jwt) = crate::auth::bearer(headers) else { return Err(AppError::NotFound) };
    let Some(auth) = crate::auth::authenticator() else { return Err(AppError::NotFound) };
    let claims = auth.validate(jwt).await.map_err(|_| AppError::Unauthorized)?;
    if crate::auth::allowed().permits(&claims) { Ok(()) } else { Err(AppError::Unauthorized) }
}

const SQL_EPICS_JSON: &str = "SELECT jsonb_build_object(
    'schema_version', 1,
    'epics', coalesce((SELECT jsonb_agg(card ORDER BY pct DESC NULLS LAST, epic_key) FROM board.v_epic_card), '[]'::jsonb),
    'ticket_titles', coalesce((SELECT jsonb_object_agg(ticket_key, title) FROM board.ticket WHERE title IS NOT NULL), '{}'::jsonb),
    'sources', coalesce((SELECT jsonb_agg(to_jsonb(f) ORDER BY source) FROM board.v_source_freshness f), '[]'::jsonb),
    'alerts', coalesce((SELECT jsonb_agg(to_jsonb(a) ORDER BY kind, ref) FROM board.v_alerts a), '[]'::jsonb))";

async fn epics(State(s): State<BoardState>, headers: HeaderMap) -> Result<Json<Value>, AppError> {
    guard_jwt(&headers).await?;
    let pool = pool_of(&s)?;
    if let Some((at, v)) = cache().lock().unwrap().as_ref() {
        if at.elapsed() < CACHE_TTL {
            return Ok(Json(with_server_time(v.clone())));
        }
    }
    let (v,): (Value,) = sqlx::query_as(SQL_EPICS_JSON).fetch_one(pool).await?;
    *cache().lock().unwrap() = Some((Instant::now(), v.clone()));
    Ok(Json(with_server_time(v)))
}

// L'âge se calcule côté navigateur depuis cette horloge, jamais depuis celle du PC.
fn with_server_time(mut v: Value) -> Value {
    v["server_time"] = json!(Utc::now());
    v
}

// ── page Semaine ──────────────────────────────────────────────────────────────
// Tableau ticket × 5 derniers jours ouvrés : transitions Jira, MR fusionnées ou relancées, décisions. Aucune valeur inventée :
// une case vide reste vide. « Relancée » = nouvelle version observée par le collecteur (jour de l'observation, pas du push).

const SHOWN: [&str; 4] = ["En cours", "Retour recette", "Livré (Dev)", "Terminé"];
const JOURS: [&str; 7] = ["lun.", "mar.", "mer.", "jeu.", "ven.", "sam.", "dim."];

/// Mêmes règles que build-semaine.py (NORM + BNORM) et board.bucket.
fn bucket(s: &str) -> &str {
    match s {
        "In Progress" | "Blocked" | "Tech review" => "En cours",
        "Done" | "Terminé(e)" => "Terminé",
        "To Do" | "Backlog" => "À faire",
        o => o,
    }
}

/// Jours fériés sautés par la fenêtre ; MÊME liste que board.holiday (board-db/0001_board.sql), un test le vérifie. À compléter chaque année, comme la table.
const FERIES: [&str; 12] = [
    "2026-12-25", "2027-01-01", "2027-03-29", "2027-05-01", "2027-05-08", "2027-05-06", "2027-05-17", "2027-07-14", "2027-08-15", "2027-11-01", "2027-11-11", "2027-12-25",
];

fn ouvre(d: NaiveDate) -> bool {
    !matches!(d.weekday(), Weekday::Sat | Weekday::Sun) && !FERIES.iter().any(|f| f.parse::<NaiveDate>().map(|x| x == d).unwrap_or(false))
}

/// 5 derniers jours ouvrés, aujourd'hui inclus s'il l'est, du plus ancien au plus récent ; week-ends ET jours fériés sautés (comme retour_debut côté SQL et bdays de l'artifact, pour que la semaine affichée et la fenêtre de l'alerte coïncident).
pub fn week_days(today: NaiveDate) -> Vec<NaiveDate> {
    let mut v = Vec::with_capacity(5);
    let mut d = today;
    while v.len() < 5 {
        if ouvre(d) {
            v.push(d);
        }
        d = d.pred_opt().unwrap_or(d);
    }
    v.reverse();
    v
}

fn paris_day(t: DateTime<Utc>) -> NaiveDate {
    t.with_timezone(&Paris).date_naive()
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct WeekEvent {
    pub ticket_key: String,
    pub epic_key: Option<String>,
    pub at: DateTime<Utc>,
    pub from_status: String,
    pub to_status: String,
    pub author: Option<String>,
}

// Retour de fond (même règle que la vue SQL board.alertes_retours, 0011_alerte_retours.sql, source de vérité) : transition vers
// « Retour recette » faite par Matthieu (accountId, relu dans le changelog Jira le 14/12/2026) depuis « Livré (Dev) », « To Do » ou un statut terminé (« Done », « Terminé », « Terminé(e) » : noms Jira bruts ; décision du 14/12).
// Ici la règle sert seulement à poser la pastille « retour » sur la transition ; le dédoublonnage et le seuil sont ceux de la vue.
const RETOUR_AUTEUR: &str = "622f32ff6a682400696f866a";
const RETOUR_DEPARTS: [&str; 5] = ["Livré (Dev)", "To Do", "Done", "Terminé", "Terminé(e)"];
const RETOUR_ARRIVEE: &str = "Retour recette";

fn retour_de_fond(e: &WeekEvent) -> bool {
    e.author.as_deref() == Some(RETOUR_AUTEUR) && e.to_status == RETOUR_ARRIVEE && RETOUR_DEPARTS.contains(&e.from_status.as_str())
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct WeekMr {
    pub id: i64,
    pub mr_iid: i32,
    pub observed_at: DateTime<Utc>,
    pub state: String,
    pub versions: Option<i32>,
    pub ticket_key: Option<String>,
    pub epic_key: Option<String>,
    pub merged_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct WeekDecision {
    pub decided_on: NaiveDate,
    pub item_no: Option<i32>,
    pub sujet: Option<String>,
    pub statut: Option<String>,
    pub epic_key: Option<String>,
}

type LineKey = (Option<String>, Option<String>); // (epic, ticket)

fn natural(k: &Option<String>) -> (u8, String, u32) {
    match k {
        None => (1, String::new(), 0),
        Some(k) => {
            let (p, n) = k.split_once('-').unwrap_or((k, "0"));
            (0, p.to_string(), n.parse().unwrap_or(0))
        }
    }
}

pub fn assemble_week(days: &[NaiveDate], events: &[WeekEvent], mrs: &[WeekMr], decisions: &[WeekDecision], titles: &Map<String, Value>, ticket_titles: &Map<String, Value>) -> Value {
    use std::collections::BTreeMap;
    let col = |d: NaiveDate| days.iter().position(|x| *x == d);
    let empty = || json!({ "transitions": [], "mrs": [], "decisions": [] });
    let mut lines: BTreeMap<LineKey, Vec<Value>> = BTreeMap::new();
    let mut put = |key: LineKey, c: usize, field: &str, item: Value| {
        let cells = lines.entry(key).or_insert_with(|| (0..days.len()).map(|_| empty()).collect());
        cells[c][field].as_array_mut().unwrap().push(item);
    };

    let mut evs: Vec<&WeekEvent> = events.iter().collect();
    evs.sort_by_key(|e| e.at);
    for e in evs {
        let (from, to) = (bucket(&e.from_status), bucket(&e.to_status));
        let Some(c) = col(paris_day(e.at)) else { continue };
        if !SHOWN.contains(&to) {
            continue;
        }
        let back = retour_de_fond(e);
        put((e.epic_key.clone(), Some(e.ticket_key.clone())), c, "transitions", json!({ "at": e.at, "from": from, "to": to, "back": back }));
    }

    let mut by_iid: BTreeMap<i32, Vec<&WeekMr>> = BTreeMap::new();
    for m in mrs {
        by_iid.entry(m.mr_iid).or_default().push(m);
    }
    for (iid, mut rows) in by_iid {
        rows.sort_by_key(|m| m.id);
        let mut prev: Option<i32> = None;
        let mut merged_done = false;
        for m in rows {
            let key = (m.epic_key.clone(), m.ticket_key.clone());
            if m.state == "merged" && !merged_done {
                merged_done = true;
                if let Some(c) = m.merged_at.and_then(|t| col(paris_day(t))) {
                    put(key.clone(), c, "mrs", json!({ "iid": iid, "label": "fusionnée", "version": null }));
                }
            }
            if let (Some(v), Some(p)) = (m.versions, prev) {
                if v > p {
                    if let Some(c) = col(paris_day(m.observed_at)) {
                        put(key, c, "mrs", json!({ "iid": iid, "label": "relancée", "version": v }));
                    }
                }
            }
            prev = m.versions.or(prev);
        }
    }

    let mut seen = std::collections::HashSet::new();
    for d in decisions {
        let Some(c) = col(d.decided_on) else { continue };
        if !seen.insert((d.decided_on, d.sujet.clone(), d.epic_key.clone())) {
            continue;
        }
        put((d.epic_key.clone(), None), c, "decisions", json!({ "item": d.item_no, "sujet": d.sujet, "statut": d.statut }));
    }

    let mut rows: Vec<Value> = Vec::new();
    let mut epics: Vec<Option<String>> = lines.keys().map(|(e, _)| e.clone()).collect();
    epics.dedup();
    epics.sort_by_key(natural);
    epics.dedup();
    for e in epics {
        let mut ls: Vec<(&LineKey, &Vec<Value>)> = lines.iter().filter(|((ek, _), _)| *ek == e).collect();
        ls.sort_by_key(|((_, t), _)| natural(t));
        rows.push(json!({
            "epic_key": e,
            "title": e.as_ref().and_then(|k| titles.get(k)).cloned().unwrap_or(Value::Null),
            "lines": ls.iter().map(|((_, t), cells)| json!({ "ticket": t, "title": t.as_ref().and_then(|k| ticket_titles.get(k)).cloned().unwrap_or(Value::Null), "cells": cells })).collect::<Vec<_>>(),
        }));
    }
    json!({
        "days": days.iter().map(|d| json!({ "date": d.to_string(), "label": format!("{} {:02}/{:02}", JOURS[d.weekday().num_days_from_monday() as usize], d.day(), d.month()) })).collect::<Vec<_>>(),
        "rows": rows,
    })
}

const SQL_WEEK_EVENTS: &str = "SELECT e.ticket_key, t.epic_key, e.at, e.from_status, e.to_status, e.author_account_id AS author
    FROM board.ticket_status_event e LEFT JOIN board.ticket t USING (ticket_key) WHERE e.at >= $1 ORDER BY e.at";
// MR touchées par la fenêtre, avec tout leur historique (la comparaison de versions a besoin de la ligne précédente).
const SQL_WEEK_MRS: &str = "SELECT m.id, m.mr_iid, m.observed_at, m.state, m.versions, m.ticket_key, t.epic_key, m.merged_at
    FROM board.mr_state m LEFT JOIN board.ticket t USING (ticket_key)
    WHERE m.mr_iid IN (SELECT mr_iid FROM board.mr_state WHERE observed_at >= $1 OR merged_at >= $1) ORDER BY m.mr_iid, m.id";
const SQL_WEEK_DECISIONS: &str = "SELECT DISTINCT ON (decided_on, sujet, epic_key) decided_on, item_no, sujet, statut, epic_key
    FROM board.decision WHERE decided_on >= $1::date ORDER BY decided_on, sujet, epic_key, line_hash";
const SQL_WEEK_META: &str = "SELECT jsonb_build_object(
    'titles', coalesce((SELECT jsonb_object_agg(epic_key, title) FROM board.epic WHERE title IS NOT NULL), '{}'::jsonb),
    'ticket_titles', coalesce((SELECT jsonb_object_agg(ticket_key, title) FROM board.ticket WHERE title IS NOT NULL), '{}'::jsonb),
    'sources', coalesce((SELECT jsonb_agg(to_jsonb(f) ORDER BY source) FROM board.v_source_freshness f), '[]'::jsonb),
    'alerts', coalesce((SELECT jsonb_agg(to_jsonb(a) ORDER BY kind, ref) FROM board.v_alerts a), '[]'::jsonb))";

fn week_cache() -> &'static Mutex<Option<(Instant, Value)>> {
    static C: std::sync::OnceLock<Mutex<Option<(Instant, Value)>>> = std::sync::OnceLock::new();
    C.get_or_init(|| Mutex::new(None))
}

async fn week(State(s): State<BoardState>, headers: HeaderMap) -> Result<Json<Value>, AppError> {
    guard_jwt(&headers).await?;
    let pool = pool_of(&s)?;
    if let Some((at, v)) = week_cache().lock().unwrap().as_ref() {
        if at.elapsed() < CACHE_TTL {
            return Ok(Json(with_server_time(v.clone())));
        }
    }
    let days = week_days(Utc::now().with_timezone(&Paris).date_naive());
    let start = Paris.from_local_datetime(&days[0].and_hms_opt(0, 0, 0).unwrap()).earliest().map(|t| t.with_timezone(&Utc)).unwrap_or_else(Utc::now);
    let events: Vec<WeekEvent> = sqlx::query_as(SQL_WEEK_EVENTS).bind(start).fetch_all(pool).await?;
    let mrs: Vec<WeekMr> = sqlx::query_as(SQL_WEEK_MRS).bind(start).fetch_all(pool).await?;
    let decisions: Vec<WeekDecision> = sqlx::query_as(SQL_WEEK_DECISIONS).bind(start).fetch_all(pool).await?;
    let (meta,): (Value,) = sqlx::query_as(SQL_WEEK_META).fetch_one(pool).await?;
    let titles = meta["titles"].as_object().cloned().unwrap_or_default();
    let ticket_titles = meta["ticket_titles"].as_object().cloned().unwrap_or_default();
    let mut v = assemble_week(&days, &events, &mrs, &decisions, &titles, &ticket_titles);
    v["schema_version"] = json!(1);
    v["sources"] = meta["sources"].clone();
    v["alerts"] = meta["alerts"].clone();
    *week_cache().lock().unwrap() = Some((Instant::now(), v.clone()));
    Ok(Json(with_server_time(v)))
}

// ── compteur quotidien de fils fermés ─────────────────────────────────────────
// Série jour → nombre de fils de review entièrement résolus, datée au jour de Paris de
// la dernière mise à jour du fil (le collecteur documente l'approximation : GitLab
// n'expose pas `resolved_at`). Fenêtre remplie à zéro, `total_7d` = somme des 7 derniers jours.

/// Périmètre des compteurs : `me` (ses MR, ses tickets) ou `team` (tout le monde, comportement historique).
/// Défaut `me` ; toute valeur autre que `team` explicite retombe sur `me` (jamais de 400 sur ce paramètre).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    Me,
    Team,
}

impl Scope {
    pub fn as_str(&self) -> &'static str {
        match self {
            Scope::Me => "me",
            Scope::Team => "team",
        }
    }
}

pub fn parse_scope(raw: Option<&str>) -> Scope {
    match raw {
        Some("team") => Scope::Team,
        _ => Scope::Me,
    }
}

#[derive(Debug, Deserialize)]
struct ThreadClosuresParams {
    #[serde(default)]
    days: Option<String>,
    #[serde(default)]
    scope: Option<String>,
}

/// Fenêtre demandée bornée 1..60, défaut 14 (même clamping silencieux que runs::clamp_limit).
pub fn clamp_days(raw: Option<&str>) -> i64 {
    raw.and_then(|s| s.parse::<i64>().ok()).unwrap_or(14).clamp(1, 60)
}

pub fn assemble_thread_closures(today: NaiveDate, rows: &[(NaiveDate, i32)], days: i64, scope: Scope) -> Value {
    use std::collections::BTreeMap;
    let by_day: BTreeMap<NaiveDate, i32> = rows.iter().copied().collect();
    let start = today - chrono::Duration::days(days - 1);
    let window: Vec<(NaiveDate, i32)> = (0..days)
        .map(|i| {
            let d = start + chrono::Duration::days(i);
            (d, by_day.get(&d).copied().unwrap_or(0))
        })
        .collect();
    let total_7d: i64 = window.iter().rev().take(7).map(|(_, n)| i64::from(*n)).sum();
    let total_window: i64 = window.iter().map(|(_, n)| i64::from(*n)).sum();
    json!({
        "schema_version": 1,
        "scope": scope.as_str(),
        "window_days": days,
        "days": window.iter().map(|(d, n)| json!({ "day": d.to_string(), "closures": n })).collect::<Vec<_>>(),
        "total_7d": total_7d,
        "total_window": total_window,
    })
}

async fn thread_closures(
    State(s): State<BoardState>,
    headers: HeaderMap,
    Query(params): Query<ThreadClosuresParams>,
) -> Result<Json<Value>, AppError> {
    guard_jwt(&headers).await?;
    let pool = pool_of(&s)?;
    let days = clamp_days(params.days.as_deref());
    let scope = parse_scope(params.scope.as_deref());
    let today = Utc::now().with_timezone(&Paris).date_naive();
    let start = today - chrono::Duration::days(days - 1);
    // Pas de cache 10 s comme les autres lectures : la fenêtre varie avec `days`, la requête est triviale.
    // Équipe = somme de toutes les ventilations (author='' historique inclus) ; perso = ses seules MR.
    let rows: Vec<(NaiveDate, i32)> = match scope {
        Scope::Team => {
            sqlx::query_as(
                "SELECT day, sum(closures)::int FROM board.thread_closure_day WHERE day >= $1 AND day <= $2 GROUP BY day ORDER BY day",
            )
            .bind(start)
            .bind(today)
            .fetch_all(pool)
            .await?
        }
        Scope::Me => {
            sqlx::query_as(
                "SELECT day, sum(closures)::int FROM board.thread_closure_day WHERE day >= $1 AND day <= $2 AND author = $3 GROUP BY day ORDER BY day",
            )
            .bind(start)
            .bind(today)
            .bind(ME_AUTHOR)
            .fetch_all(pool)
            .await?
        }
    };
    Ok(Json(with_server_time(assemble_thread_closures(today, &rows, days, scope))))
}

// ── compteurs quotidiens de la page Semaine ───────────────────────────────────
// Endpoint séparé de /board/week (même garde JWT) : si la table thread_closure_day
// n'existe pas encore (migration 0002 non jouée), GET /board/week-metrics échoue seul
// et la page Semaine reste servie — les compteurs s'affichent alors en « indisponibles ».
// Par jour ouvré (mêmes 5 jours que /board/week, zéro-remplissage) :
//   closures      fils entièrement résolus datés au jour de leur dernière mise à jour
//                 (approximation documentée dans le collecteur) ;
//   ouverts       fils résolvables créés ce jour-là (1re note résolvable) ;
//   merged        MR distinctes fusionnées ce jour-là (merged_at, jour de Paris) ;
//   livre_termine tickets distincts passés en Livré (Dev) ou Terminé (bucket(to_status)) ;
//   retours       tickets distincts passés en Retour recette.

pub fn assemble_week_metrics(
    today: NaiveDate,
    fermes: &[(NaiveDate, i32, i32)],
    merged: &[(NaiveDate, i32)],
    livre: &[(NaiveDate, i32)],
    retours: &[(NaiveDate, i32)],
    scope: Scope,
) -> Value {
    use std::collections::BTreeMap;
    let fmap: BTreeMap<NaiveDate, (i32, i32)> = fermes.iter().map(|(d, c, o)| (*d, (*c, *o))).collect();
    let mmap: BTreeMap<NaiveDate, i32> = merged.iter().copied().collect();
    let lmap: BTreeMap<NaiveDate, i32> = livre.iter().copied().collect();
    let rmap: BTreeMap<NaiveDate, i32> = retours.iter().copied().collect();
    let days = week_days(today);
    let mut tot = [0i64; 5];
    let rows: Vec<Value> = days
        .iter()
        .map(|d| {
            let (c, o) = fmap.get(d).copied().unwrap_or((0, 0));
            let m = mmap.get(d).copied().unwrap_or(0);
            let l = lmap.get(d).copied().unwrap_or(0);
            let r = rmap.get(d).copied().unwrap_or(0);
            for (i, n) in [c, o, m, l, r].iter().enumerate() {
                tot[i] += i64::from(*n);
            }
            json!({
                "date": d.to_string(),
                "label": format!("{} {:02}/{:02}", JOURS[d.weekday().num_days_from_monday() as usize], d.day(), d.month()),
                "closures": c, "ouverts": o, "merged": m, "livre_termine": l, "retours": r,
            })
        })
        .collect();
    json!({
        "schema_version": 1,
        "scope": scope.as_str(),
        "days": rows,
        "totals": { "closures": tot[0], "ouverts": tot[1], "merged": tot[2], "livre_termine": tot[3], "retours": tot[4] },
    })
}

#[derive(Debug, Deserialize)]
struct WeekMetricsParams {
    #[serde(default)]
    scope: Option<String>,
}

// Équipe : somme de toutes les ventilations par auteur (author='' historique inclus), comportement historique.
// Perso (`me`) : fils des seules MR de ME_AUTHOR ; MR fusionnées de ce même auteur. Pour les tickets,
// l'attribution passe par l'assigné COURANT (`board.ticket.assignee` joint sur l'événement) : approximation
// assumée — l'historique des réassignations n'est pas stocké, un événement passé est attribué à qui tient
// le ticket aujourd'hui. Un ticket sans ligne `board.ticket` (ou sans assigné) ne compte pas en scope perso.
const SQL_WM_FERMES: &str = "SELECT day, sum(closures)::int, sum(opens)::int FROM board.thread_closure_day WHERE day >= $1 AND day <= $2 GROUP BY day ORDER BY day";
const SQL_WM_FERMES_ME: &str = "SELECT day, sum(closures)::int, sum(opens)::int FROM board.thread_closure_day WHERE day >= $1 AND day <= $2 AND author = $3 GROUP BY day ORDER BY day";
const SQL_WM_MERGED: &str = "SELECT (merged_at AT TIME ZONE 'Europe/Paris')::date AS day, count(DISTINCT mr_iid)::int AS n
    FROM board.mr_state WHERE state = 'merged' AND merged_at IS NOT NULL
      AND (merged_at AT TIME ZONE 'Europe/Paris')::date BETWEEN $1 AND $2 GROUP BY day ORDER BY day";
const SQL_WM_MERGED_ME: &str = "SELECT (merged_at AT TIME ZONE 'Europe/Paris')::date AS day, count(DISTINCT mr_iid)::int AS n
    FROM board.mr_state WHERE state = 'merged' AND merged_at IS NOT NULL AND author = $3
      AND (merged_at AT TIME ZONE 'Europe/Paris')::date BETWEEN $1 AND $2 GROUP BY day ORDER BY day";
const SQL_WM_LIVRE: &str = "SELECT (at AT TIME ZONE 'Europe/Paris')::date AS day, count(DISTINCT ticket_key)::int AS n
    FROM board.ticket_status_event WHERE board.bucket(to_status) IN ('Livré (Dev)', 'Terminé')
      AND (at AT TIME ZONE 'Europe/Paris')::date BETWEEN $1 AND $2 GROUP BY day ORDER BY day";
const SQL_WM_LIVRE_ME: &str = "SELECT (e.at AT TIME ZONE 'Europe/Paris')::date AS day, count(DISTINCT e.ticket_key)::int AS n
    FROM board.ticket_status_event e JOIN board.ticket t ON t.ticket_key = e.ticket_key
    WHERE board.bucket(e.to_status) IN ('Livré (Dev)', 'Terminé') AND t.assignee = $3
      AND (e.at AT TIME ZONE 'Europe/Paris')::date BETWEEN $1 AND $2 GROUP BY day ORDER BY day";
const SQL_WM_RETOURS: &str = "SELECT (at AT TIME ZONE 'Europe/Paris')::date AS day, count(DISTINCT ticket_key)::int AS n
    FROM board.ticket_status_event WHERE board.bucket(to_status) = 'Retour recette'
      AND (at AT TIME ZONE 'Europe/Paris')::date BETWEEN $1 AND $2 GROUP BY day ORDER BY day";
const SQL_WM_RETOURS_ME: &str = "SELECT (e.at AT TIME ZONE 'Europe/Paris')::date AS day, count(DISTINCT e.ticket_key)::int AS n
    FROM board.ticket_status_event e JOIN board.ticket t ON t.ticket_key = e.ticket_key
    WHERE board.bucket(e.to_status) = 'Retour recette' AND t.assignee = $3
      AND (e.at AT TIME ZONE 'Europe/Paris')::date BETWEEN $1 AND $2 GROUP BY day ORDER BY day";

async fn week_metrics(State(s): State<BoardState>, headers: HeaderMap, Query(params): Query<WeekMetricsParams>) -> Result<Json<Value>, AppError> {
    guard_jwt(&headers).await?;
    let pool = pool_of(&s)?;
    let scope = parse_scope(params.scope.as_deref());
    let today = Utc::now().with_timezone(&Paris).date_naive();
    let days = week_days(today);
    let (start, end) = (days[0], *days.last().unwrap());
    let (fermes, merged, livre, retours): (Vec<(NaiveDate, i32, i32)>, Vec<(NaiveDate, i32)>, Vec<(NaiveDate, i32)>, Vec<(NaiveDate, i32)>) = match scope {
        Scope::Team => {
            let fermes: Vec<(NaiveDate, i32, i32)> = sqlx::query_as(SQL_WM_FERMES).bind(start).bind(end).fetch_all(pool).await?;
            let merged: Vec<(NaiveDate, i32)> = sqlx::query_as(SQL_WM_MERGED).bind(start).bind(end).fetch_all(pool).await?;
            let livre: Vec<(NaiveDate, i32)> = sqlx::query_as(SQL_WM_LIVRE).bind(start).bind(end).fetch_all(pool).await?;
            let retours: Vec<(NaiveDate, i32)> = sqlx::query_as(SQL_WM_RETOURS).bind(start).bind(end).fetch_all(pool).await?;
            (fermes, merged, livre, retours)
        }
        Scope::Me => {
            let fermes: Vec<(NaiveDate, i32, i32)> = sqlx::query_as(SQL_WM_FERMES_ME).bind(start).bind(end).bind(ME_AUTHOR).fetch_all(pool).await?;
            let merged: Vec<(NaiveDate, i32)> = sqlx::query_as(SQL_WM_MERGED_ME).bind(start).bind(end).bind(ME_AUTHOR).fetch_all(pool).await?;
            let livre: Vec<(NaiveDate, i32)> = sqlx::query_as(SQL_WM_LIVRE_ME).bind(start).bind(end).bind(ME_ASSIGNEE).fetch_all(pool).await?;
            let retours: Vec<(NaiveDate, i32)> = sqlx::query_as(SQL_WM_RETOURS_ME).bind(start).bind(end).bind(ME_ASSIGNEE).fetch_all(pool).await?;
            (fermes, merged, livre, retours)
        }
    };
    Ok(Json(with_server_time(assemble_week_metrics(today, &fermes, &merged, &livre, &retours, scope))))
}

// ── consommation quotidienne (section Conso de la page Semaine) ────────────────
// Endpoint séparé de /board/week (même garde JWT) : si la table conso_day n'existe pas
// encore (migration 0004 non jouée) ou si la route n'est pas déployée, la section Conso
// s'affiche en « indisponible » sans casser la page — comme les compteurs ci-dessus.
// Définitions (collecteur, migration 0004) : écrit = entrée hors cache_read
// (input_tokens + cache_creation_input_tokens) + output_tokens ; sessions = fichiers
// jsonl avec usage ce jour-là. Fenêtre calendaire (week-end inclus, contrairement aux
// 5 jours ouvrés de /board/week) : `?days=N` = N derniers jours finissant aujourd'hui
// (Paris), borné 1..60 ; sans paramètre exploitable = semaine en cours (lundi → aujourd'hui)
// prolongée aux jours précédents disponibles en base, 60 jours maximum en arrière.

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct ConsoRow {
    pub day: NaiveDate,
    pub family: String,
    pub written_tokens: i64,
    pub output_tokens: i64,
    pub calls: i32,
    pub sessions: i32,
}

/// Consommation OpenCode quotidienne par (jour, projet, modèle) — migration 0007.
/// `written_tokens` = input + cache.write + output (cache.read exclu) ; reasoning/cache_read à part.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct OpenCodeRow {
    pub day: NaiveDate,
    pub project: String,
    pub model: String,
    pub written_tokens: i64,
    pub output_tokens: i64,
    pub reasoning_tokens: i64,
    pub cache_read_tokens: i64,
    pub calls: i32,
    pub sessions: i32,
}

/// Lundi de la semaine de `today` (Paris, côté appelant).
pub fn monday_of(today: NaiveDate) -> NaiveDate {
    today - chrono::Duration::days(today.weekday().num_days_from_monday() as i64)
}

/// `?days=N` exploitable seulement si numérique : alors borné 1..60. Absent ou non numérique → None
/// (mode par défaut du handler : semaine en cours + précédents disponibles). Jamais de 400 ici.
pub fn clamp_conso_days(raw: Option<&str>) -> Option<i64> {
    raw.and_then(|s| s.parse::<i64>().ok()).map(|n| n.clamp(1, 60))
}

#[derive(Debug, Deserialize)]
struct ConsoParams {
    #[serde(default)]
    days: Option<String>,
}

fn conso_family_json(written: i64, output: i64, calls: i32, sessions: i32) -> Value {
    json!({ "written_tokens": written, "output_tokens": output, "calls": calls, "sessions": sessions })
}

pub fn assemble_conso(today: NaiveDate, start: NaiveDate, rows: &[ConsoRow]) -> Value {
    use std::collections::BTreeMap;
    let start = if start > today { today } else { start };
    let monday = monday_of(today);
    let by: BTreeMap<(NaiveDate, String), &ConsoRow> = rows.iter().map(|r| ((r.day, r.family.clone()), r)).collect();
    let fam = |d: NaiveDate, f: &str| by.get(&(d, f.to_string())).copied();
    // Totaux d'une sélection de jours : écrit/sortie/appels/sessions du jour (ligne `total` si présente,
    // sinon somme sonnet+haiku+autre) et écrit par famille. La ligne `opencode` ne nourrit jamais ces totaux :
    // ses sessions ont leur propre champ, ses tokens éventuels sont hors périmètre Claude.
    let mut tot = [0i64; 4]; // écrit, sortie, appels, sessions
    let mut tot_fam = [0i64; 3]; // écrit sonnet, haiku, autre
    let mut wk = [0i64; 4];
    let mut wk_fam = [0i64; 3];
    let mut days: Vec<Value> = Vec::new();
    let mut d = start;
    while d <= today {
        let (s, h, a) = (fam(d, "sonnet"), fam(d, "haiku"), fam(d, "autre"));
        let total_row = fam(d, "total");
        let measured = total_row.is_some() || s.is_some() || h.is_some() || a.is_some();
        let (sw, so, sc, ss) = s.map(|r| (r.written_tokens, r.output_tokens, r.calls, r.sessions)).unwrap_or((0, 0, 0, 0));
        let (hw, ho, hc, hs) = h.map(|r| (r.written_tokens, r.output_tokens, r.calls, r.sessions)).unwrap_or((0, 0, 0, 0));
        let (aw, ao, ac, as_) = a.map(|r| (r.written_tokens, r.output_tokens, r.calls, r.sessions)).unwrap_or((0, 0, 0, 0));
        let (written, output, calls, sessions) = match total_row {
            // Sessions = fichiers distincts tous modèles (ligne `total`) : sommer les sessions par famille
            // double-compterait les fichiers ayant utilisé plusieurs modèles dans la journée.
            Some(t) => (t.written_tokens, t.output_tokens, i64::from(t.calls), i64::from(t.sessions)),
            None => (sw + hw + aw, so + ho + ao, i64::from(sc) + i64::from(hc) + i64::from(ac), i64::from(ss) + i64::from(hs) + i64::from(as_)),
        };
        let denom = sw + hw + aw;
        let haiku_share = if measured && denom > 0 { Some(hw as f64 / denom as f64) } else { None };
        tot[0] += written; tot[1] += output; tot[2] += calls; tot[3] += sessions;
        tot_fam[0] += sw; tot_fam[1] += hw; tot_fam[2] += aw;
        if d >= monday {
            wk[0] += written; wk[1] += output; wk[2] += calls; wk[3] += sessions;
            wk_fam[0] += sw; wk_fam[1] += hw; wk_fam[2] += aw;
        }
        // Détail Sonnet par version : null tant qu'aucune ligne de détail n'existe ce jour-là (historique), jamais un
        // zéro inventé ; dès qu'une version est détaillée, l'autre absente vaut 0.
        let (s55, s56) = (fam(d, "sonnet-5-5"), fam(d, "sonnet-5-6"));
        let detail = |r: Option<&ConsoRow>| {
            if s55.is_none() && s56.is_none() {
                return Value::Null;
            }
            r.map(|r| conso_family_json(r.written_tokens, r.output_tokens, r.calls, r.sessions)).unwrap_or_else(|| conso_family_json(0, 0, 0, 0))
        };
        days.push(json!({
            "day": d.to_string(),
            "date": d.to_string(),
            "label": format!("{} {:02}/{:02}", JOURS[d.weekday().num_days_from_monday() as usize], d.day(), d.month()),
            "measured": measured,
            "written_tokens": written,
            "output_tokens": output,
            "calls": calls,
            "sessions": sessions,
            "families": {
                "sonnet": conso_family_json(sw, so, sc, ss),
                "haiku": conso_family_json(hw, ho, hc, hs),
                "autre": conso_family_json(aw, ao, ac, as_),
                "sonnet_5_5": detail(s55),
                "sonnet_5_6": detail(s56),
            },
            "opencode_sessions": fam(d, "opencode").map(|r| r.sessions),
            "haiku_share": haiku_share,
        }));
        d = d.succ_opt().unwrap_or(d);
        if d == start {
            break; // succ_opt a échoué (date extrême) : pas de boucle infinie
        }
    }
    let totals = |t: &[i64; 4], tf: &[i64; 3]| {
        let denom: i64 = tf.iter().sum();
        json!({
            "written_tokens": t[0], "output_tokens": t[1], "calls": t[2], "sessions": t[3],
            "sonnet_written": tf[0], "haiku_written": tf[1], "autre_written": tf[2],
            "haiku_share": if denom > 0 { Some(tf[1] as f64 / denom as f64) } else { None },
        })
    };
    json!({
        "schema_version": 1,
        "start": start.to_string(),
        "end": today.to_string(),
        "window_days": days.len(),
        "days": days,
        "totals": totals(&tot, &tot_fam),
        "week_totals": totals(&wk, &wk_fam),
    })
}

#[derive(Debug, Clone, Copy, Default)]
struct OcAgg {
    written: i64,
    output: i64,
    reasoning: i64,
    cache_read: i64,
    calls: i64,
    sessions: i64,
}

impl OcAgg {
    fn add_row(&mut self, r: &OpenCodeRow) {
        self.written += r.written_tokens;
        self.output += r.output_tokens;
        self.reasoning += r.reasoning_tokens;
        self.cache_read += r.cache_read_tokens;
        self.calls += i64::from(r.calls);
        self.sessions += i64::from(r.sessions);
    }
    fn add(&mut self, o: &OcAgg) {
        self.written += o.written;
        self.output += o.output;
        self.reasoning += o.reasoning;
        self.cache_read += o.cache_read;
        self.calls += o.calls;
        self.sessions += o.sessions;
    }
    fn fields(&self) -> Map<String, Value> {
        let mut m = Map::new();
        m.insert("written_tokens".into(), json!(self.written));
        m.insert("output_tokens".into(), json!(self.output));
        m.insert("reasoning_tokens".into(), json!(self.reasoning));
        m.insert("cache_read_tokens".into(), json!(self.cache_read));
        m.insert("calls".into(), json!(self.calls));
        m.insert("sessions".into(), json!(self.sessions));
        m
    }
    fn json(&self) -> Value {
        Value::Object(self.fields())
    }
}

fn oc_totals_json(
    all: &OcAgg,
    projects: &BTreeMap<String, OcAgg>,
    models: &BTreeMap<String, OcAgg>,
    model_projects: &BTreeMap<(String, String), OcAgg>,
    measured_days: i64,
) -> Value {
    let mut proj = Map::new();
    for p in OPENCODE_PROJECTS {
        proj.insert(p.to_string(), projects.get(p).copied().unwrap_or_default().json());
    }
    let mut mods = Map::new();
    for (m, agg) in models {
        let mut mp = Map::new();
        for p in OPENCODE_PROJECTS {
            mp.insert(p.to_string(), model_projects.get(&(m.clone(), p.to_string())).copied().unwrap_or_default().json());
        }
        let mut obj = agg.fields();
        obj.insert("projects".into(), Value::Object(mp));
        mods.insert(m.clone(), Value::Object(obj));
    }
    let mut out = all.fields();
    out.insert("measured_days".into(), json!(measured_days));
    out.insert("projects".into(), Value::Object(proj));
    out.insert("models".into(), Value::Object(mods));
    Value::Object(out)
}

/// Bloc `opencode` de GET /board/conso : jours × projet × modèle + totaux fenêtre/semaine.
/// Les jours sans donnée restent zéro-remplis avec `measured: false` (jamais un zéro inventé).
/// Sessions d'un jour = distinctes depuis la ligne conso_day family='opencode' quand elle existe
/// (sinon somme des cellules, repli documenté) ; sessions par projet/modèle = somme des cellules
/// (peuvent se recouper si une même session change de modèle le même jour).
pub fn assemble_opencode(today: NaiveDate, start: NaiveDate, rows: &[OpenCodeRow], conso_rows: &[ConsoRow]) -> Value {
    use std::collections::BTreeMap;
    let start = if start > today { today } else { start };
    let monday = monday_of(today);
    let mut cells: BTreeMap<(NaiveDate, String, String), OcAgg> = BTreeMap::new();
    for r in rows {
        cells.entry((r.day, r.project.clone(), r.model.clone())).or_default().add_row(r);
    }
    let oc_family: BTreeMap<NaiveDate, &ConsoRow> = conso_rows.iter().filter(|r| r.family == "opencode").map(|r| (r.day, r)).collect();
    let mut tot = OcAgg::default();
    let mut wk = OcAgg::default();
    let mut tot_p: BTreeMap<String, OcAgg> = BTreeMap::new();
    let mut wk_p: BTreeMap<String, OcAgg> = BTreeMap::new();
    let mut tot_m: BTreeMap<String, OcAgg> = BTreeMap::new();
    let mut wk_m: BTreeMap<String, OcAgg> = BTreeMap::new();
    let mut tot_mp: BTreeMap<(String, String), OcAgg> = BTreeMap::new();
    let mut wk_mp: BTreeMap<(String, String), OcAgg> = BTreeMap::new();
    let mut tot_md = 0i64;
    let mut wk_md = 0i64;
    let mut days: Vec<Value> = Vec::new();
    let mut d = start;
    loop {
        if d > today {
            break;
        }
        let day_cells: Vec<((String, String), OcAgg)> = cells
            .iter()
            .filter(|((day, _, _), _)| *day == d)
            .map(|((_, p, m), a)| ((p.clone(), m.clone()), *a))
            .collect();
        let has_cells = !day_cells.is_empty();
        let fam = oc_family.get(&d).copied();
        let measured = has_cells || fam.is_some();
        let cells_sum = day_cells.iter().fold(OcAgg::default(), |mut acc, (_, a)| {
            acc.add(a);
            acc
        });
        let (day_all, day_sessions) = match (has_cells, fam) {
            (true, Some(f)) => (OcAgg { sessions: i64::from(f.sessions), ..cells_sum }, i64::from(f.sessions)),
            (true, None) => (cells_sum, cells_sum.sessions),
            (false, Some(f)) => (
                OcAgg {
                    written: f.written_tokens,
                    output: f.output_tokens,
                    calls: i64::from(f.calls),
                    sessions: i64::from(f.sessions),
                    ..OcAgg::default()
                },
                i64::from(f.sessions),
            ),
            (false, None) => (OcAgg::default(), 0),
        };
        let mut proj_models: BTreeMap<String, BTreeMap<String, OcAgg>> = BTreeMap::new();
        let mut model_projs: BTreeMap<String, BTreeMap<String, OcAgg>> = BTreeMap::new();
        for ((p, m), a) in &day_cells {
            proj_models.entry(p.clone()).or_default().insert(m.clone(), *a);
            model_projs.entry(m.clone()).or_default().insert(p.clone(), *a);
        }
        let mut proj_map = Map::new();
        for p in OPENCODE_PROJECTS {
            let mut models_json = Map::new();
            let mut p_agg = OcAgg::default();
            if let Some(mm) = proj_models.get(p) {
                for (m, a) in mm {
                    p_agg.add(a);
                    models_json.insert(m.clone(), a.json());
                }
            }
            let mut obj = p_agg.fields();
            obj.insert("models".into(), Value::Object(models_json));
            proj_map.insert(p.to_string(), Value::Object(obj));
        }
        let mut models_map = Map::new();
        for (m, pm) in &model_projs {
            let mut p_json = Map::new();
            let mut m_agg = OcAgg::default();
            for p in OPENCODE_PROJECTS {
                let a = pm.get(p).copied().unwrap_or_default();
                m_agg.add(&a);
                p_json.insert(p.to_string(), a.json());
            }
            let mut obj = m_agg.fields();
            obj.insert("projects".into(), Value::Object(p_json));
            models_map.insert(m.clone(), Value::Object(obj));
        }
        if measured {
            tot.add(&day_all);
            tot_md += 1;
            if d >= monday {
                wk.add(&day_all);
                wk_md += 1;
            }
        }
        for ((p, m), a) in &day_cells {
            tot_p.entry(p.clone()).or_default().add(a);
            tot_m.entry(m.clone()).or_default().add(a);
            tot_mp.entry((m.clone(), p.clone())).or_default().add(a);
            if d >= monday {
                wk_p.entry(p.clone()).or_default().add(a);
                wk_m.entry(m.clone()).or_default().add(a);
                wk_mp.entry((m.clone(), p.clone())).or_default().add(a);
            }
        }
        let mut obj = day_all.fields();
        obj.insert("day".into(), json!(d.to_string()));
        obj.insert("date".into(), json!(d.to_string()));
        obj.insert("label".into(), json!(format!("{} {:02}/{:02}", JOURS[d.weekday().num_days_from_monday() as usize], d.day(), d.month())));
        obj.insert("measured".into(), json!(measured));
        obj.insert("sessions".into(), json!(day_sessions));
        obj.insert("projects".into(), Value::Object(proj_map));
        obj.insert("models".into(), Value::Object(models_map));
        days.push(Value::Object(obj));
        d = match d.succ_opt() {
            Some(n) => n,
            None => break,
        };
    }
    json!({
        "schema_version": 1,
        "days": days,
        "totals": oc_totals_json(&tot, &tot_p, &tot_m, &tot_mp, tot_md),
        "week_totals": oc_totals_json(&wk, &wk_p, &wk_m, &wk_mp, wk_md),
    })
}

pub fn assemble_conso_response(today: NaiveDate, start: NaiveDate, rows: &[ConsoRow], open_rows: &[OpenCodeRow]) -> Value {
    let mut body = assemble_conso(today, start, rows);
    body["opencode"] = assemble_opencode(today, start, open_rows, rows);
    body
}

const SQL_CONSO_DAY: &str = "SELECT day, family, written_tokens, output_tokens, calls, sessions
    FROM board.conso_day WHERE day >= $1 AND day <= $2 ORDER BY day, family";
const SQL_OPENCODE_DAY: &str = "SELECT day, project, model, written_tokens, output_tokens, reasoning_tokens, cache_read_tokens, calls, sessions
    FROM board.conso_opencode_day WHERE day >= $1 AND day <= $2 ORDER BY day, project, model";
// Le prolongement par défaut suit les jours Claude mesurés : une ligne `opencode` (historique
// OpenCode complet, sans corrélation Claude) n'élargit pas la fenêtre par défaut à 60 jours.
const SQL_CONSO_MIN_DAY: &str = "SELECT min(day) FROM board.conso_day WHERE family <> 'opencode' AND day <= $1";

async fn conso(State(s): State<BoardState>, headers: HeaderMap, Query(params): Query<ConsoParams>) -> Result<Json<Value>, AppError> {
    guard_jwt(&headers).await?;
    let pool = pool_of(&s)?;
    let today = Utc::now().with_timezone(&Paris).date_naive();
    let start = match clamp_conso_days(params.days.as_deref()) {
        Some(n) => today - chrono::Duration::days(n - 1),
        None => {
            // Semaine en cours prolongée aux précédents disponibles, 60 jours maximum en arrière.
            let monday = monday_of(today);
            let (min_day,): (Option<NaiveDate>,) = sqlx::query_as(SQL_CONSO_MIN_DAY).bind(today).fetch_one(pool).await?;
            let earliest = min_day.filter(|x| *x <= monday).unwrap_or(monday);
            let floor = today - chrono::Duration::days(59);
            if earliest < floor { floor } else { earliest }
        }
    };
    let rows: Vec<ConsoRow> = sqlx::query_as(SQL_CONSO_DAY).bind(start).bind(today).fetch_all(pool).await?;
    // Migration 0007 non jouée (table absente) : bloc opencode vide plutôt qu'un 500 qui
    // emporterait aussi la conso Claude. Toute autre erreur remonte.
    let open_rows: Vec<OpenCodeRow> = match sqlx::query_as(SQL_OPENCODE_DAY).bind(start).bind(today).fetch_all(pool).await {
        Ok(v) => v,
        Err(sqlx::Error::Database(db)) if db.code().as_deref() == Some("42P01") => Vec::new(),
        Err(e) => return Err(e.into()),
    };
    Ok(Json(with_server_time(assemble_conso_response(today, start, &rows, &open_rows))))
}

// ── qualité quotidienne (section Qualité de la page Semaine) ────────────────────
// Endpoint séparé de /board/week (même garde JWT) : tant que la migration 0005 n'est pas
// jouée (colonne author_account_id absente) ou la route pas déployée, la section s'affiche
// en « pas encore disponible » sans casser la page — comme Conso.
// Définitions, par jour de Paris et par transition comptée (ticket_status_event, SQL) :
//   validated_matthieu  transitions vers Terminé/Done (board.bucket) par Matthieu ;
//   returns_matthieu    transitions vers « Retour recette » par Matthieu, dédupliquées comme
//                       l'alerte retours de fond de build-semaine.py : deux passages du même
//                       auteur sur le même ticket à moins de 10 minutes = un seul retour compté
//                       (chaînage sur le passage précédent, gardé ou non). Les validés ne sont
//                       pas dédupliqués. Portée : toutes les transitions vers Retour recette par
//                       Matthieu (le filtre de départs Livré/To Do/Terminé propre à
//                       retours_de_fond n'est pas repris ici ; sur la fenêtre vérifiée
//                       08→15/12 les deux périmètres donnent le même compte) ;
//   delivered_all       transitions vers « Livré (Dev) », tous auteurs (inconnu inclus) ;
//   delivered_matthieu  idem, par Matthieu seul.
//   ratio_pct           retours Matthieu / livrés tous auteurs × 100 (null si livrés = 0).
// Un jour est *mesuré* s'il contient au moins une transition avec auteur connu : avant le
// backfill, les jours 100 % sans auteur (et les jours sans aucune transition) répondent
// measured=false — jamais un 0 inventé, le front affiche « non mesuré ». Les totaux ne
// somment que les jours mesurés (même périmètre pour le numérateur et le dénominateur).
// Fenêtre calendaire glissante : `?days=N` = N derniers jours finissant aujourd'hui (Paris),
// borné 1..60, défaut 14 (clamp_days, jamais de 400).

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct QualityRow {
    pub day: NaiveDate,
    pub validated_matthieu: i32,
    pub returns_matthieu: i32,
    pub delivered_all: i32,
    pub delivered_matthieu: i32,
    pub measured: bool,
}

#[derive(Debug, Deserialize)]
struct QualityParams {
    #[serde(default)]
    days: Option<String>,
}

/// Pourcentage à une décimale, null quand le dénominateur est nul (jamais de ratio inventé).
fn ratio_pct(returns: i64, delivered: i64) -> Option<f64> {
    if delivered > 0 {
        Some((1000.0 * returns as f64 / delivered as f64).round() / 10.0)
    } else {
        None
    }
}

pub fn assemble_quality(today: NaiveDate, start: NaiveDate, rows: &[QualityRow], measured_from: Option<NaiveDate>) -> Value {
    use std::collections::BTreeMap;
    let start = if start > today { today } else { start };
    let by: BTreeMap<NaiveDate, &QualityRow> = rows.iter().map(|r| (r.day, r)).collect();
    let mut tot = [0i64; 4]; // validés Matthieu, retours Matthieu, livrés tous auteurs, livrés Matthieu
    let mut measured_days = 0i64;
    let mut days: Vec<Value> = Vec::new();
    let mut d = start;
    while d <= today {
        let row = by.get(&d).copied();
        let measured = row.is_some_and(|r| r.measured);
        let (validated, returns, delivered, delivered_m) = match row {
            Some(r) => (r.validated_matthieu, r.returns_matthieu, r.delivered_all, r.delivered_matthieu),
            None => (0, 0, 0, 0),
        };
        if measured {
            measured_days += 1;
            tot[0] += i64::from(validated);
            tot[1] += i64::from(returns);
            tot[2] += i64::from(delivered);
            tot[3] += i64::from(delivered_m);
        }
        days.push(json!({
            "day": d.to_string(),
            "date": d.to_string(),
            "label": format!("{} {:02}/{:02}", JOURS[d.weekday().num_days_from_monday() as usize], d.day(), d.month()),
            "measured": measured,
            "validated_matthieu": validated,
            "returns_matthieu": returns,
            "delivered_all": delivered,
            "delivered_matthieu": delivered_m,
            "ratio_pct": if measured { ratio_pct(i64::from(returns), i64::from(delivered)) } else { None },
        }));
        d = d.succ_opt().unwrap_or(d);
        if d == start {
            break; // succ_opt a échoué (date extrême) : pas de boucle infinie
        }
    }
    json!({
        "schema_version": 1,
        "start": start.to_string(),
        "end": today.to_string(),
        "window_days": days.len(),
        "measured_from": measured_from.map(|x| x.to_string()),
        "matthieu_account_id": MATTHIEU_ACCOUNT_ID,
        "days": days,
        "totals": {
            "validated_matthieu": tot[0], "returns_matthieu": tot[1],
            "delivered_all": tot[2], "delivered_matthieu": tot[3],
            "ratio_pct": ratio_pct(tot[1], tot[2]),
            "measured_days": measured_days,
        },
    })
}

// Retours dédupliqués (règle build-semaine.py retours_de_fond, DELAI_DOUBLON = 10 min) : le CTE
// `rr` calcule, sur TOUT l'historique des passages Retour recette par Matthieu (chaînage `prev`
// compris avant la fenêtre, comme le `prev` Python mis à jour à chaque passage filtré), si le
// passage est gardé : premier passage du ticket, ou écart >= 10 minutes depuis le précédent.
const SQL_QUALITY_DAY: &str = "WITH rr AS (
    SELECT ticket_key, (at AT TIME ZONE 'Europe/Paris')::date AS day,
        CASE WHEN lag(at) OVER w IS NULL OR at - lag(at) OVER w >= interval '10 minutes' THEN 1 ELSE 0 END AS garde
    FROM board.ticket_status_event
    WHERE board.bucket(to_status) = 'Retour recette' AND author_account_id = $3
    WINDOW w AS (PARTITION BY ticket_key ORDER BY at)
)
SELECT (e.at AT TIME ZONE 'Europe/Paris')::date AS day,
    (count(*) FILTER (WHERE board.bucket(e.to_status) = 'Terminé' AND e.author_account_id = $3))::int AS validated_matthieu,
    coalesce(max(r.retours), 0)::int AS returns_matthieu,
    (count(*) FILTER (WHERE board.bucket(e.to_status) = 'Livré (Dev)'))::int AS delivered_all,
    (count(*) FILTER (WHERE board.bucket(e.to_status) = 'Livré (Dev)' AND e.author_account_id = $3))::int AS delivered_matthieu,
    bool_or(e.author_account_id IS NOT NULL) AS measured
    FROM board.ticket_status_event e
    LEFT JOIN (SELECT day, count(*)::int AS retours FROM rr WHERE garde = 1 GROUP BY day) r
        ON r.day = (e.at AT TIME ZONE 'Europe/Paris')::date
    WHERE (e.at AT TIME ZONE 'Europe/Paris')::date BETWEEN $1 AND $2 GROUP BY (e.at AT TIME ZONE 'Europe/Paris')::date ORDER BY day";
const SQL_QUALITY_MEASURED_FROM: &str = "SELECT min((at AT TIME ZONE 'Europe/Paris')::date) FROM board.ticket_status_event WHERE author_account_id IS NOT NULL";

async fn quality(State(s): State<BoardState>, headers: HeaderMap, Query(params): Query<QualityParams>) -> Result<Json<Value>, AppError> {
    guard_jwt(&headers).await?;
    let pool = pool_of(&s)?;
    let today = Utc::now().with_timezone(&Paris).date_naive();
    let days = clamp_days(params.days.as_deref());
    let start = today - chrono::Duration::days(days - 1);
    let (measured_from,): (Option<NaiveDate>,) = sqlx::query_as(SQL_QUALITY_MEASURED_FROM).fetch_one(pool).await?;
    let rows: Vec<QualityRow> = sqlx::query_as(SQL_QUALITY_DAY).bind(start).bind(today).bind(MATTHIEU_ACCOUNT_ID).fetch_all(pool).await?;
    Ok(Json(with_server_time(assemble_quality(today, start, &rows, measured_from))))
}

// ── corrections IA quotidiennes (section Corrections IA de la page Semaine) ─────
// Endpoint séparé de /board/week (même garde JWT) : tant que la migration 0006 n'est pas jouée,
// la section s'affiche en « pas encore disponible » sans casser la page — comme Conso/Qualité.
// Définitions (collecteur, migration 0006 ; agrégats SQL sur la base djust-sales, par jour de Paris) :
//   ai_validated      lignes IA validées par un humain : confirm product_matching avec proposition
//                     figée non vide (dénominateur canonique du guide de justesse djust-sales §2) ;
//   corrected_any     parmi elles, celles dont le produit OU la quantité retenus diffèrent de la
//                     proposition (corrected_variant / corrected_qty en donnent le détail) ;
//   correction_rate_pct = corrected_any / ai_validated × 100 (null si ai_validated = 0).
// Le taux ne rapporte donc PAS les corrections à ai_event : un run n'est pas une ligne, l'événement
// de correction est daté du jour de validation (pas du run) et extraction_id n'est rempli que depuis
// l'enrichissement du 14/12/2026 — les compteurs corrections_linked/unlinked exposent cette couverture
// à titre de diagnostic, jamais comme dénominateur. ai_event reste le volume (runs, appels, entonnoir).
// Un jour est *mesuré* si le collecteur a émis ses lignes pour ce jour (ai_validated présent, zéros
// inclus) : avant le premier passage, measured=false — jamais un 0 inventé. Les totaux ne somment que
// les jours mesurés. Fenêtre glissante `?days=N` bornée 1..60, défaut 14 (clamp_days, jamais de 400).

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct CorrectionRow {
    pub day: NaiveDate,
    pub feature: String,
    pub metric: String,
    pub value: i64,
}

#[derive(Debug, Deserialize)]
struct CorrectionsParams {
    #[serde(default)]
    days: Option<String>,
}

/// Part des corrections rattachées à une extraction (extraction_id non NULL) : diagnostic de
/// couverture du lien correction↔run, jamais un taux de justesse. Null si aucun événement.
fn linked_share(linked: i64, unlinked: i64) -> Option<f64> {
    if linked + unlinked > 0 {
        Some(linked as f64 / (linked + unlinked) as f64)
    } else {
        None
    }
}

pub fn assemble_corrections(today: NaiveDate, start: NaiveDate, rows: &[CorrectionRow], measured_from: Option<NaiveDate>) -> Value {
    use std::collections::BTreeMap;
    let start = if start > today { today } else { start };
    let by: BTreeMap<(NaiveDate, String, String), i64> = rows
        .iter()
        .map(|r| ((r.day, r.feature.clone(), r.metric.clone()), r.value))
        .collect();
    let get = |d: NaiveDate, f: &str, m: &str| by.get(&(d, f.to_string(), m.to_string())).copied().unwrap_or(0);
    let has = |d: NaiveDate, f: &str, m: &str| by.contains_key(&(d, f.to_string(), m.to_string()));
    // Totaux fenêtre (jours mesurés seuls) : validated, corrected_any, corrected_variant, corrected_qty,
    // runs ok, runs échec, appels LLM (sommes des trois issues), appels OCR, matching Σn (4 issues),
    // gestes product_matching, line_extraction, request_extraction, unit_recognition, confirm_ai,
    // corrected_account, linked, unlinked.
    let mut tot = [0i64; 20];
    let mut measured_days = 0i64;
    let mut days: Vec<Value> = Vec::new();
    let mut d = start;
    while d <= today {
        let measured = has(d, "product_matching", "ai_validated");
        let validated = get(d, "product_matching", "ai_validated");
        let corrected_any = get(d, "product_matching", "corrected_any");
        let corrected_variant = get(d, "product_matching", "corrected_variant");
        let corrected_qty = get(d, "product_matching", "corrected_qty");
        let runs_ok = get(d, "ai_event", "pipeline_run_success");
        let runs_fail = get(d, "ai_event", "pipeline_run_failure");
        let llm_ok = get(d, "ai_event", "llm_call_success");
        let llm_fail = get(d, "ai_event", "llm_call_failure");
        let llm_cancelled = get(d, "ai_event", "llm_call_cancelled");
        let ocr_ok = get(d, "ai_event", "ocr_call_success");
        let ocr_fail = get(d, "ai_event", "ocr_call_failure");
        let ocr_cancelled = get(d, "ai_event", "ocr_call_cancelled");
        let m_matched = get(d, "ai_event", "matching_matched_n");
        let m_review = get(d, "ai_event", "matching_needs_review_n");
        let m_notfound = get(d, "ai_event", "matching_not_found_n");
        let m_deep = get(d, "ai_event", "matching_needs_deep_n");
        let g_pm = get(d, "product_matching", "gestures_learning");
        let g_le = get(d, "line_extraction", "gestures_learning");
        let g_re = get(d, "request_extraction", "gestures_learning");
        let g_ur = get(d, "unit_recognition", "gestures_learning");
        let confirm_ai = get(d, "request_extraction", "confirm_ai");
        let corrected_account = get(d, "request_extraction", "corrected_account");
        let linked = get(d, "correction_event", "corrections_linked");
        let unlinked = get(d, "correction_event", "corrections_unlinked");
        if measured {
            measured_days += 1;
            for (i, v) in [validated, corrected_any, corrected_variant, corrected_qty, runs_ok, runs_fail, llm_ok + llm_fail + llm_cancelled, ocr_ok + ocr_fail + ocr_cancelled, m_matched, m_review, m_notfound, m_deep, g_pm, g_le, g_re, g_ur, confirm_ai, corrected_account, linked, unlinked].iter().enumerate() {
                tot[i] += *v;
            }
        }
        days.push(json!({
            "day": d.to_string(),
            "date": d.to_string(),
            "label": format!("{} {:02}/{:02}", JOURS[d.weekday().num_days_from_monday() as usize], d.day(), d.month()),
            "measured": measured,
            "ai_validated": validated,
            "corrected_any": corrected_any,
            "corrected_variant": corrected_variant,
            "corrected_qty": corrected_qty,
            "correction_rate_pct": if measured { ratio_pct(corrected_any, validated) } else { None },
            "pipeline_run_success": runs_ok,
            "pipeline_run_failure": runs_fail,
            "llm_calls": llm_ok + llm_fail + llm_cancelled,
            "ocr_calls": ocr_ok + ocr_fail + ocr_cancelled,
            "matching_matched_n": m_matched,
            "matching_needs_review_n": m_review,
            "matching_not_found_n": m_notfound,
            "matching_needs_deep_n": m_deep,
            "gestures_learning": {
                "product_matching": g_pm, "line_extraction": g_le,
                "request_extraction": g_re, "unit_recognition": g_ur,
            },
            "confirm_ai": confirm_ai,
            "corrected_account": corrected_account,
            "corrections_linked": linked,
            "corrections_unlinked": unlinked,
            "linked_share": if measured { linked_share(linked, unlinked) } else { None },
        }));
        d = d.succ_opt().unwrap_or(d);
        if d == start {
            break; // succ_opt a échoué (date extrême) : pas de boucle infinie
        }
    }
    let (t_confirm_ai, t_corrected_account, t_linked, t_unlinked) = (tot[16], tot[17], tot[18], tot[19]);
    json!({
        "schema_version": 1,
        "start": start.to_string(),
        "end": today.to_string(),
        "window_days": days.len(),
        "measured_from": measured_from.map(|x| x.to_string()),
        "days": days,
        "totals": {
            "ai_validated": tot[0], "corrected_any": tot[1],
            "corrected_variant": tot[2], "corrected_qty": tot[3],
            "correction_rate_pct": ratio_pct(tot[1], tot[0]),
            "pipeline_run_success": tot[4], "pipeline_run_failure": tot[5],
            "llm_calls": tot[6], "ocr_calls": tot[7],
            "matching_matched_n": tot[8], "matching_needs_review_n": tot[9],
            "matching_not_found_n": tot[10], "matching_needs_deep_n": tot[11],
            "gestures_learning": {
                "product_matching": tot[12], "line_extraction": tot[13],
                "request_extraction": tot[14], "unit_recognition": tot[15],
            },
            "confirm_ai": t_confirm_ai, "corrected_account": t_corrected_account,
            "corrections_linked": t_linked, "corrections_unlinked": t_unlinked,
            "linked_share": linked_share(t_linked, t_unlinked),
            "measured_days": measured_days,
        },
    })
}

const SQL_CORRECTION_DAY: &str = "SELECT day, feature, metric, value FROM board.correction_day
    WHERE day >= $1 AND day <= $2 ORDER BY day, feature, metric";
const SQL_CORRECTION_MIN_DAY: &str = "SELECT min(day) FROM board.correction_day WHERE day <= $1";

async fn corrections_ia(State(s): State<BoardState>, headers: HeaderMap, Query(params): Query<CorrectionsParams>) -> Result<Json<Value>, AppError> {
    guard_jwt(&headers).await?;
    let pool = pool_of(&s)?;
    let today = Utc::now().with_timezone(&Paris).date_naive();
    let days = clamp_days(params.days.as_deref());
    let start = today - chrono::Duration::days(days - 1);
    let (measured_from,): (Option<NaiveDate>,) = sqlx::query_as(SQL_CORRECTION_MIN_DAY).bind(today).fetch_one(pool).await?;
    let rows: Vec<CorrectionRow> = sqlx::query_as(SQL_CORRECTION_DAY).bind(start).bind(today).fetch_all(pool).await?;
    Ok(Json(with_server_time(assemble_corrections(today, start, &rows, measured_from))))
}

// ── requêtes SQL locales (section « Requêtes en local », wrapper devsql, migration 0008) ─────
// Écriture : POST /board/sql-sessions, jeton x-board-token du collecteur (BOARD_INGEST_TOKEN jamais public).
// Lecture : GET /board/sql-sessions et /board/sql-sessions/{id}, JWT Logto + liste blanche uniquement.
// Idempotence : session_id UUID clé primaire, un renvoi du même spool est ignoré (ON CONFLICT DO NOTHING),
// ni doublon ni écrasement. raw conserve le JSON nettoyé du wrapper ; les requêtes sont ordonnées par seq.

const MAX_SQL_QUERIES: usize = 5000;
const MAX_SQL_QUERY_CHARS: usize = 100_000;

fn sql_label(raw: &str, max: usize) -> Option<String> {
    let c = clip(raw.trim(), max);
    let t = c.trim();
    if t.is_empty() { None } else { Some(t.to_string()) }
}

/// Accepte un objet session, un tableau de sessions ou du JSONL (une session par ligne non vide).
pub fn parse_sql_batch(body: &[u8]) -> Result<Vec<RawSqlSession>, String> {
    if body.iter().all(|b| b.is_ascii_whitespace()) {
        return err("corps vide");
    }
    if let Ok(v) = serde_json::from_slice::<Value>(body) {
        let items = match &v {
            Value::Array(a) => a.clone(),
            Value::Object(_) => vec![v.clone()],
            _ => return err("JSON attendu : objet, tableau ou JSONL"),
        };
        let mut out = Vec::with_capacity(items.len());
        for it in items {
            let s: RawSqlSession = serde_json::from_value(it).map_err(|e| format!("session invalide: {e}"))?;
            out.push(s);
        }
        return Ok(out);
    }
    let text = std::str::from_utf8(body).map_err(|_| "UTF-8 invalide".to_string())?;
    let mut out = Vec::new();
    for (i, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let s: RawSqlSession = serde_json::from_str(line).map_err(|e| format!("JSONL ligne {}: {e}", i + 1))?;
        out.push(s);
    }
    if out.is_empty() {
        return err("aucune session");
    }
    Ok(out)
}

pub fn validate_sql_session(mut s: RawSqlSession) -> Result<RawSqlSession, String> {
    if s.ended_at < s.started_at {
        return err("ended_at avant started_at");
    }
    s.intent = sql_label(&s.intent, 500).ok_or_else(|| "intent vide".to_string())?;
    s.connection.host = sql_label(&s.connection.host, 255).ok_or_else(|| "host vide".to_string())?;
    s.connection.database = sql_label(&s.connection.database, 128).ok_or_else(|| "database vide".to_string())?;
    s.connection.user = sql_label(&s.connection.user, 128).ok_or_else(|| "user vide".to_string())?;
    if !(1..=65535).contains(&s.connection.port) {
        return err("port hors bornes (1 à 65535)");
    }
    s.psql_version = s.psql_version.as_deref().and_then(|v| sql_label(v, 64));
    if s.queries.len() > MAX_SQL_QUERIES {
        return err("trop de requêtes (≤ 5000)");
    }
    let mut queries = Vec::with_capacity(s.queries.len());
    for q in s.queries.drain(..) {
        if q.contains('\0') {
            return err("requête avec caractère NUL");
        }
        if q.chars().count() > MAX_SQL_QUERY_CHARS {
            return err("requête trop longue (≤ 100000 caractères)");
        }
        if !q.trim().is_empty() {
            queries.push(q);
        }
    }
    s.queries = queries;
    Ok(s)
}

#[derive(Debug, Clone, sqlx::FromRow)]
struct SqlSessionRow {
    session_id: Uuid,
    started_at: DateTime<Utc>,
    ended_at: DateTime<Utc>,
    intent: String,
    host: String,
    port: i32,
    database: String,
    db_user: String,
    exit_code: i32,
    psql_version: Option<String>,
    queries_count: i32,
    received_at: DateTime<Utc>,
}

fn sql_session_json(r: &SqlSessionRow) -> Value {
    json!({
        "session_id": r.session_id.to_string(),
        "started_at": r.started_at,
        "ended_at": r.ended_at,
        "intent": r.intent,
        "host": r.host,
        "port": r.port,
        "database": r.database,
        "user": r.db_user,
        "exit_code": r.exit_code,
        "psql_version": r.psql_version,
        "query_count": r.queries_count,
        "received_at": r.received_at,
    })
}

#[derive(Debug, Deserialize)]
struct SqlSessionsParams {
    #[serde(default)]
    days: Option<String>,
    #[serde(default)]
    from: Option<String>,
    #[serde(default)]
    to: Option<String>,
    #[serde(default)]
    intent: Option<String>,
    #[serde(default)]
    host: Option<String>,
    #[serde(default)]
    port: Option<String>,
    #[serde(default)]
    database: Option<String>,
    #[serde(default)]
    user: Option<String>,
    #[serde(default, alias = "search")]
    q: Option<String>,
    #[serde(default)]
    limit: Option<String>,
    #[serde(default)]
    offset: Option<String>,
}

fn sql_opt_param(raw: &Option<String>, max: usize) -> Option<String> {
    raw.as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.chars().take(max).collect())
}

/// Borne de période : date `AAAA-MM-JJ` (début de journée UTC, ou fin de journée pour `to`) ou RFC3339.
fn parse_sql_bound(raw: &str, end: bool) -> Result<DateTime<Utc>, String> {
    if let Ok(d) = NaiveDate::parse_from_str(raw, "%Y-%m-%d") {
        let time = if end {
            chrono::NaiveTime::from_hms_micro_opt(23, 59, 59, 999_999).ok_or_else(|| "borne invalide".to_string())?
        } else {
            chrono::NaiveTime::from_hms_opt(0, 0, 0).ok_or_else(|| "borne invalide".to_string())?
        };
        return Ok(Utc.from_utc_datetime(&d.and_time(time)));
    }
    DateTime::parse_from_rfc3339(raw)
        .map(|d| d.with_timezone(&Utc))
        .map_err(|_| format!("borne de date invalide: {raw} (AAAA-MM-JJ ou RFC3339)"))
}

fn sql_period(params: &SqlSessionsParams, now: DateTime<Utc>) -> Result<(DateTime<Utc>, Option<DateTime<Utc>>), String> {
    let from_raw = params.from.as_deref().map(str::trim).filter(|s| !s.is_empty());
    let to_raw = params.to.as_deref().map(str::trim).filter(|s| !s.is_empty());
    let days = params.days.as_deref().and_then(|s| s.parse::<i64>().ok()).map(|n| n.clamp(1, 365)).unwrap_or(30);
    let from = match from_raw {
        Some(s) => Some(parse_sql_bound(s, false)?),
        None => None,
    };
    let to = match to_raw {
        Some(s) => Some(parse_sql_bound(s, true)?),
        None => None,
    };
    let start = from.unwrap_or_else(|| now - chrono::Duration::days(days));
    if let Some(e) = to {
        if e < start {
            return err("borne `to` avant `from`");
        }
    }
    Ok((start, to))
}

const SQL_SQL_INSERT_SESSION: &str = "INSERT INTO board.sql_session
    (session_id, started_at, ended_at, intent, host, port, database, db_user, exit_code, psql_version, queries_count, raw)
    VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12)
    ON CONFLICT (session_id) DO NOTHING RETURNING session_id";
const SQL_SQL_INSERT_QUERY: &str = "INSERT INTO board.sql_query (session_id, seq, query)
    VALUES ($1,$2,$3) ON CONFLICT (session_id, seq) DO NOTHING";
const SQL_SQL_SESSION_COLS: &str = "s.session_id, s.started_at, s.ended_at, s.intent, s.host, s.port, s.database, s.db_user, s.exit_code, s.psql_version, s.queries_count, s.received_at";
const SQL_SQL_SESSION_FILTERS: &str = "FROM board.sql_session s
    WHERE s.started_at >= $1
      AND ($2::timestamptz IS NULL OR s.started_at <= $2)
      AND ($3::text IS NULL OR position(lower($3) in lower(s.intent)) > 0)
      AND ($4::text IS NULL OR s.host = $4)
      AND ($5::int IS NULL OR s.port = $5)
      AND ($6::text IS NULL OR s.database = $6)
      AND ($7::text IS NULL OR s.db_user = $7)
      AND ($8::text IS NULL OR EXISTS (SELECT 1 FROM board.sql_query q WHERE q.session_id = s.session_id AND position(lower($8) in lower(q.query)) > 0))";

async fn ingest_sql_sessions(State(s): State<BoardState>, headers: HeaderMap, body: axum::body::Bytes) -> Result<Json<Value>, AppError> {
    let given = headers.get("x-board-token").and_then(|v| v.to_str().ok()).unwrap_or("");
    if !token_ok(s.ingest_token.as_deref(), given) {
        return Err(AppError::NotFound);
    }
    let pool = pool_of(&s)?;
    let batch = parse_sql_batch(&body).map_err(AppError::Validation)?;
    if batch.is_empty() {
        return Err(AppError::Validation("aucune session".into()));
    }
    let mut clean = Vec::with_capacity(batch.len());
    for raw in batch {
        clean.push(validate_sql_session(raw).map_err(AppError::Validation)?);
    }
    let mut tx = pool.begin().await?;
    let mut inserted = 0i64;
    let mut duplicates = 0i64;
    for sess in &clean {
        let raw_json = serde_json::to_value(sess).unwrap_or(Value::Null);
        let inserted_row: Option<(Uuid,)> = sqlx::query_as(SQL_SQL_INSERT_SESSION)
            .bind(sess.session_id)
            .bind(sess.started_at)
            .bind(sess.ended_at)
            .bind(&sess.intent)
            .bind(&sess.connection.host)
            .bind(sess.connection.port)
            .bind(&sess.connection.database)
            .bind(&sess.connection.user)
            .bind(sess.exit_code)
            .bind(&sess.psql_version)
            .bind(sess.queries.len() as i32)
            .bind(&raw_json)
            .fetch_optional(&mut *tx)
            .await?;
        if inserted_row.is_some() {
            inserted += 1;
            for (seq, query) in sess.queries.iter().enumerate() {
                sqlx::query(SQL_SQL_INSERT_QUERY)
                    .bind(sess.session_id)
                    .bind(seq as i32)
                    .bind(query)
                    .execute(&mut *tx)
                    .await?;
            }
        } else {
            duplicates += 1;
        }
    }
    tx.commit().await?;
    Ok(Json(json!({ "received": clean.len(), "inserted": inserted, "duplicates": duplicates })))
}

async fn sql_sessions_list_impl(state: &BoardState, params: SqlSessionsParams) -> Result<Json<Value>, AppError> {
    let pool = pool_of(state)?;
    let (start, to) = sql_period(&params, Utc::now()).map_err(AppError::Validation)?;
    let intent = sql_opt_param(&params.intent, 500);
    let host = sql_opt_param(&params.host, 255);
    let database = sql_opt_param(&params.database, 128);
    let user = sql_opt_param(&params.user, 128);
    let q = sql_opt_param(&params.q, 200);
    let port = match params.port.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(s) => Some(s.parse::<i32>().map_err(|_| AppError::Validation("port invalide (entier attendu)".into()))?),
        None => None,
    };
    let limit = params.limit.as_deref().and_then(|s| s.parse::<i64>().ok()).unwrap_or(50).clamp(1, 200);
    let offset = params.offset.as_deref().and_then(|s| s.parse::<i64>().ok()).unwrap_or(0).clamp(0, 1_000_000);
    let count_sql = format!("SELECT count(*)::bigint {SQL_SQL_SESSION_FILTERS}");
    let list_sql = format!("SELECT {SQL_SQL_SESSION_COLS} {SQL_SQL_SESSION_FILTERS} ORDER BY s.started_at DESC, s.session_id LIMIT $9 OFFSET $10");
    let (total,): (i64,) = sqlx::query_as(&count_sql)
        .bind(start).bind(to).bind(intent.as_deref()).bind(host.as_deref()).bind(port)
        .bind(database.as_deref()).bind(user.as_deref()).bind(q.as_deref())
        .fetch_one(pool).await?;
    let rows: Vec<SqlSessionRow> = sqlx::query_as(&list_sql)
        .bind(start).bind(to).bind(intent.as_deref()).bind(host.as_deref()).bind(port)
        .bind(database.as_deref()).bind(user.as_deref()).bind(q.as_deref())
        .bind(limit).bind(offset)
        .fetch_all(pool).await?;
    let sessions: Vec<Value> = rows.iter().map(sql_session_json).collect();
    Ok(Json(json!({
        "schema_version": 1,
        "server_time": Utc::now(),
        "total": total,
        "limit": limit,
        "offset": offset,
        "sessions": sessions,
    })))
}

async fn sql_session_detail_impl(state: &BoardState, id: &str) -> Result<Json<Value>, AppError> {
    let pool = pool_of(state)?;
    let id = Uuid::parse_str(id.trim()).map_err(|_| AppError::NotFound)?;
    let one_sql = format!("SELECT {SQL_SQL_SESSION_COLS} FROM board.sql_session s WHERE s.session_id = $1");
    let row: Option<SqlSessionRow> = sqlx::query_as(&one_sql).bind(id).fetch_optional(pool).await?;
    let row = row.ok_or(AppError::NotFound)?;
    let queries: Vec<(i32, String)> = sqlx::query_as("SELECT seq, query FROM board.sql_query WHERE session_id = $1 ORDER BY seq")
        .bind(id)
        .fetch_all(pool)
        .await?;
    let mut body = sql_session_json(&row);
    body["queries"] = Value::Array(queries.into_iter().map(|(seq, query)| json!({ "seq": seq, "query": query })).collect());
    Ok(Json(with_server_time(body)))
}

async fn sql_sessions_list(State(s): State<BoardState>, headers: HeaderMap, Query(params): Query<SqlSessionsParams>) -> Result<Json<Value>, AppError> {
    guard_jwt(&headers).await?;
    sql_sessions_list_impl(&s, params).await
}

async fn sql_session_detail(State(s): State<BoardState>, headers: HeaderMap, Path(id): Path<String>) -> Result<Json<Value>, AppError> {
    guard_jwt(&headers).await?;
    sql_session_detail_impl(&s, &id).await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base(extra: Value) -> Vec<u8> {
        let mut v = json!({ "source": "gitlab", "started_at": "2026-12-14T10:00:00Z", "ended_at": "2026-12-14T10:00:05Z", "status": "ok", "every_seconds": 300 });
        for (k, x) in extra.as_object().unwrap() {
            v[k] = x.clone();
        }
        serde_json::to_vec(&v).unwrap()
    }

    #[test]
    fn accepte_une_charge_minimale_et_complete() {
        assert_eq!(validate(&base(json!({}))).unwrap().total, 0);
        let c = validate(&base(json!({
            "epics": [{ "epic_key": "DAI-1346", "title": "Fichiers" }],
            "tickets": [{ "ticket_key": "DAI-1350", "epic_key": "DAI-1346", "status": "En cours", "observed_at": "2026-12-14T10:00:00Z", "origin": "jira_cache" }],
            "mrs": [{ "mr_iid": 1883, "observed_at": "2026-12-14T10:00:00Z", "state": "opened", "head_sha": "35dd3a355", "pipeline": "running", "ticket_key": "DAI-1350" }],
            "epic_days": [{ "day": "2026-12-14", "epic_key": "DAI-1346", "source": "mesure", "counts": { "En cours": 3, "Terminé": 9 } }],
        }))).unwrap();
        assert_eq!(c.total, 4);
    }

    #[test]
    fn refuse_champ_inconnu_texte_libre_et_identite() {
        assert!(validate(&base(json!({ "mrs": [{ "mr_iid": 1, "observed_at": "2026-12-14T10:00:00Z", "state": "opened", "description": "texte libre" }] }))).is_err());
        assert!(validate(&base(json!({ "mrs": [{ "mr_iid": 1, "observed_at": "2026-12-14T10:00:00Z", "state": "opened", "waiting_role": "kevin.tang2" }] }))).is_err());
        assert!(validate(&base(json!({ "decisions": [{ "line_hash": "a".repeat(40), "decided_on": "2026-12-14", "question": "?" }] }))).is_err());
    }

    #[test]
    fn refuse_cles_statuts_et_sources_dangereux() {
        for bad in [json!({ "source": "Git Lab" }), json!({ "source": "../x" }), json!({ "status": "fini" }), json!({ "every_seconds": 5 }), json!({ "error_class": "Auth; DROP" })] {
            assert!(validate(&base(bad.clone())).is_err(), "{bad}");
        }
        for k in ["dai-1", "DAI-", "DAI-1234567", "DAI-12a", "X-1", "DAI-1; DROP"] {
            assert!(!ticket_key(k), "{k}");
        }
        assert!(ticket_key("DAI-1346"));
        assert!(validate(&base(json!({ "tickets": [{ "ticket_key": "DAI-1", "status": "x", "observed_at": "2026-12-14T10:00:00Z", "origin": "autre" }] }))).is_err());
    }

    #[test]
    fn tronque_les_titres_et_borne_les_listes() {
        let c = validate(&base(json!({ "epics": [{ "epic_key": "DAI-1", "title": format!("a\u{0007}{}", "x".repeat(500)) }] }))).unwrap();
        assert_eq!(c.payload.epics[0].title.as_deref().unwrap().chars().count(), 120);
        let many: Vec<Value> = (0..=MAX_ROWS).map(|i| json!({ "epic_key": format!("DAI-{}", i % 999 + 1) })).collect();
        assert!(validate(&base(json!({ "epics": many }))).is_err());
    }

    #[test]
    fn refuse_des_comptes_non_entiers_ou_trop_nombreux() {
        let d = |counts: Value| json!({ "epic_days": [{ "day": "2026-12-14", "epic_key": "DAI-1", "source": "mesure", "counts": counts }] });
        assert!(validate(&base(d(json!({ "Terminé": -1 })))).is_err());
        assert!(validate(&base(d(json!({ "Terminé": "x" })))).is_err());
        assert!(validate(&base(d(json!({ "Terminé": 2 })))).is_ok());
    }

    // ── compteur quotidien de fils fermés ──

    #[test]
    fn thread_closures_acceptes_absents_ou_non_et_comptes_dans_total() {
        // Rétrocompatibilité : un payload sans la clé reste accepté tel quel.
        assert_eq!(validate(&base(json!({}))).unwrap().total, 0);
        let c = validate(&base(json!({
            "thread_closures": [{ "day": "2026-12-15", "closures": 7 }, { "day": "2026-12-14", "closures": 0 }],
        })))
        .unwrap();
        assert_eq!(c.total, 2);
    }

    #[test]
    fn thread_closures_refuse_negatif_trop_grand_doublon_et_jour_invalide() {
        assert!(validate(&base(json!({ "thread_closures": [{ "day": "2026-12-15", "closures": -1 }] }))).is_err());
        assert!(validate(&base(json!({ "thread_closures": [{ "day": "2026-12-15", "closures": 1_000_001 }] }))).is_err());
        assert!(validate(&base(json!({ "thread_closures": [{ "day": "2026-12-15", "closures": "7" }] }))).is_err());
        assert!(validate(&base(json!({
            "thread_closures": [{ "day": "2026-12-15", "closures": 1 }, { "day": "2026-12-15", "closures": 2 }],
        })))
        .is_err());
        assert!(validate(&base(json!({ "thread_closures": [{ "day": "2026-13-15", "closures": 1 }] }))).is_err());
    }

    #[test]
    fn thread_opens_acceptes_et_refus_comptes_dans_total() {
        // Rétrocompatibilité : payload sans thread_opens accepté (autres collecteurs).
        assert_eq!(validate(&base(json!({ "thread_closures": [{ "day": "2026-12-15", "closures": 7 }] }))).unwrap().total, 1);
        let c = validate(&base(json!({
            "thread_opens": [{ "day": "2026-12-15", "opens": 4 }, { "day": "2026-12-14", "opens": 0 }],
        })))
        .unwrap();
        assert_eq!(c.total, 2);
        assert!(validate(&base(json!({ "thread_opens": [{ "day": "2026-12-15", "opens": -1 }] }))).is_err());
        assert!(validate(&base(json!({
            "thread_opens": [{ "day": "2026-12-15", "opens": 1 }, { "day": "2026-12-15", "opens": 2 }],
        })))
        .is_err());
    }

    #[test]
    fn fenetre_thread_closures_defaut_14_borne_1_60() {
        assert_eq!(clamp_days(None), 14);
        assert_eq!(clamp_days(Some("7")), 7);
        assert_eq!(clamp_days(Some("0")), 1);
        assert_eq!(clamp_days(Some("-3")), 1);
        assert_eq!(clamp_days(Some("61")), 60);
        assert!(clamp_days(Some("abc")) == 14);
    }

    #[test]
    fn serie_thread_closures_zero_remplie_totaux_et_hors_fenetre_ignores() {
        let rows = vec![(d("2026-12-14"), 3), (d("2026-12-09"), 5), (d("2026-12-05"), 4), (d("2026-11-01"), 99)];
        let v = assemble_thread_closures(d("2026-12-15"), &rows, 14, Scope::Team);
        let days = v["days"].as_array().unwrap();
        assert_eq!(days.len(), 14);
        assert_eq!(days[0], json!({ "day": "2026-12-02", "closures": 0 }));
        assert_eq!(days[12], json!({ "day": "2026-12-14", "closures": 3 }));
        assert_eq!(days[13], json!({ "day": "2026-12-15", "closures": 0 }));
        assert_eq!(v["window_days"], 14);
        assert_eq!(v["total_7d"], 8); // 09/12 (5) + 14/12 (3) ; le 05/12 est hors des 7 derniers jours
        assert_eq!(v["total_window"], 12); // le 01/11 est hors fenêtre
        // Fenêtre d'un jour : seul aujourd'hui compte.
        let v1 = assemble_thread_closures(d("2026-12-15"), &rows, 1, Scope::Team);
        assert_eq!(v1["days"], json!([{ "day": "2026-12-15", "closures": 0 }]));
        assert_eq!(v1["total_7d"], 0);
    }

    #[test]
    fn week_metrics_zero_remplis_sur_les_5_jours_ouvres_et_totaux() {
        // mardi 15/12/2026 : fenêtre = mer. 09, jeu. 10, ven. 11, lun. 14, mar. 15 (week-end sauté)
        let fermes = vec![(d("2026-12-15"), 7, 3), (d("2026-12-09"), 5, 4), (d("2026-12-08"), 9, 9)];
        let merged = vec![(d("2026-12-14"), 2)];
        let livre = vec![(d("2026-12-14"), 1), (d("2026-12-15"), 3)];
        let retours = vec![(d("2026-12-10"), 1)];
        let v = assemble_week_metrics(d("2026-12-15"), &fermes, &merged, &livre, &retours, Scope::Team);
        let days = v["days"].as_array().unwrap();
        assert_eq!(days.len(), 5);
        assert_eq!(days[0], json!({ "date": "2026-12-09", "label": "mer. 09/12", "closures": 5, "ouverts": 4, "merged": 0, "livre_termine": 0, "retours": 0 }));
        assert_eq!(days[2], json!({ "date": "2026-12-11", "label": "ven. 11/12", "closures": 0, "ouverts": 0, "merged": 0, "livre_termine": 0, "retours": 0 }));
        assert_eq!(days[4], json!({ "date": "2026-12-15", "label": "mar. 15/12", "closures": 7, "ouverts": 3, "merged": 0, "livre_termine": 3, "retours": 0 }));
        // Le 08/12 est hors fenêtre : ni ligne ni total.
        assert_eq!(v["totals"], json!({ "closures": 12, "ouverts": 7, "merged": 2, "livre_termine": 4, "retours": 1 }));
    }

    // ── scope perso (migration 0003) ──

    #[test]
    fn scope_defaut_me_team_seulement_sur_la_valeur_explicite() {
        assert_eq!(parse_scope(None), Scope::Me);
        assert_eq!(parse_scope(Some("me")), Scope::Me);
        assert_eq!(parse_scope(Some("team")), Scope::Team);
        // Valeur inconnue ou casse différente : repli silencieux sur `me`, jamais d'erreur.
        assert_eq!(parse_scope(Some("ME")), Scope::Me);
        assert_eq!(parse_scope(Some("equipe")), Scope::Me);
        assert_eq!(parse_scope(Some("")), Scope::Me);
        assert_eq!(Scope::Me.as_str(), "me");
        assert_eq!(Scope::Team.as_str(), "team");
    }

    #[test]
    fn ingest_sans_champs_scope_reste_le_comportement_v93() {
        // Payloads des collecteurs actuels (avant le lot B) : aucun champ scope, acceptés tels quels.
        let c = validate(&base(json!({
            "tickets": [{ "ticket_key": "DAI-1350", "status": "En cours", "observed_at": "2026-12-14T10:00:00Z", "origin": "jira_cache" }],
            "mrs": [{ "mr_iid": 1883, "observed_at": "2026-12-14T10:00:00Z", "state": "opened" }],
            "thread_closures": [{ "day": "2026-12-15", "closures": 7 }],
            "thread_opens": [{ "day": "2026-12-15", "opens": 4 }],
        })))
        .unwrap();
        assert_eq!(c.rows["tickets"][0]["assignee"], Value::Null);
        assert_eq!(c.rows["mrs"][0]["author"], Value::Null);
        assert_eq!(c.rows["thread_closures"][0]["author"], "");
        assert_eq!(c.rows["thread_opens"][0]["author"], "");
    }

    #[test]
    fn ingest_titre_ticket_nettoye_ou_null_propre() {
        let c = validate(&base(json!({
            "tickets": [
                { "ticket_key": "DAI-1350", "status": "En cours", "title": "Afficher\u{0007} le titre", "observed_at": "2026-12-14T10:00:00Z", "origin": "jira_cache" },
                { "ticket_key": "DAI-1351", "status": "En cours", "title": "   ", "observed_at": "2026-12-14T10:00:00Z", "origin": "jira_cache" },
                { "ticket_key": "DAI-1352", "status": "En cours", "title": null, "observed_at": "2026-12-14T10:00:00Z", "origin": "jira_cache" },
                { "ticket_key": "DAI-1353", "status": "En cours", "title": "x".repeat(300), "observed_at": "2026-12-14T10:00:00Z", "origin": "jira_cache" },
                { "ticket_key": "DAI-1354", "status": "En cours", "observed_at": "2026-12-14T10:00:00Z", "origin": "jira_cache" },
            ],
        })))
        .unwrap();
        let t = &c.rows["tickets"];
        assert!(!t[0]["title"].as_str().unwrap().contains('\u{0007}'), "caractère de contrôle retiré");
        assert!(t[0]["title"].as_str().unwrap().starts_with("Afficher"));
        assert_eq!(t[1]["title"], Value::Null);
        assert_eq!(t[2]["title"], Value::Null);
        assert_eq!(t[3]["title"].as_str().unwrap().chars().count(), 120);
        assert_eq!(t[4]["title"], Value::Null);
    }

    #[test]
    fn semaine_expose_le_titre_du_ticket_ou_null() {
        let days = week_days(d("2026-12-14"));
        let ev = vec![
            WeekEvent { ticket_key: "DAI-1350".into(), epic_key: Some("DAI-1346".into()), at: at("2026-12-11T10:00:00Z"), from_status: "En cours".into(), to_status: "Livré (Dev)".into(), author: None },
            WeekEvent { ticket_key: "DAI-1351".into(), epic_key: Some("DAI-1346".into()), at: at("2026-12-11T10:00:00Z"), from_status: "En cours".into(), to_status: "Livré (Dev)".into(), author: None },
        ];
        let mut tt = Map::new();
        tt.insert("DAI-1350".into(), json!("Afficher le titre"));
        let v = assemble_week(&days, &ev, &[], &[], &Map::new(), &tt);
        let lines = &v["rows"][0]["lines"];
        assert_eq!(lines[0]["ticket"], "DAI-1350");
        assert_eq!(lines[0]["title"], "Afficher le titre");
        assert_eq!(lines[1]["ticket"], "DAI-1351");
        assert_eq!(lines[1]["title"], Value::Null);
    }

    #[test]
    fn ingest_scope_personnel_accepte_et_ventile_par_auteur() {
        let c = validate(&base(json!({
            "tickets": [{ "ticket_key": "DAI-1350", "status": "En cours", "assignee": "Chetana YIN", "observed_at": "2026-12-14T10:00:00Z", "origin": "jira_cache" }],
            "mrs": [{ "mr_iid": 1883, "observed_at": "2026-12-14T10:00:00Z", "state": "merged", "author": "yin_c" }],
            "thread_closures": [
                { "day": "2026-12-15", "closures": 3, "author": "yin_c" },
                { "day": "2026-12-15", "closures": 5, "author": "kevin.tang2" },
                { "day": "2026-12-15", "closures": 1 },
            ],
            "thread_opens": [{ "day": "2026-12-15", "opens": 2, "author": "yin_c" }],
        })))
        .unwrap();
        assert_eq!(c.rows["tickets"][0]["assignee"], "Chetana YIN");
        assert_eq!(c.rows["mrs"][0]["author"], "yin_c");
        // Même jour, trois auteurs : aucune collision, le total compte les trois lignes (1 ticket + 1 MR + 3 fermetures + 1 ouverture).
        assert_eq!(c.total, 6);
    }

    #[test]
    fn ingest_scope_refuse_doublon_jour_auteur_et_usernames_illisibles() {
        // Doublon (jour, auteur) refusé ; même jour sous un autre auteur accepté.
        assert!(validate(&base(json!({
            "thread_closures": [{ "day": "2026-12-15", "closures": 1, "author": "yin_c" }, { "day": "2026-12-15", "closures": 2, "author": "yin_c" }],
        })))
        .is_err());
        assert!(validate(&base(json!({
            "thread_opens": [{ "day": "2026-12-15", "opens": 1, "author": "yin_c" }, { "day": "2026-12-15", "opens": 2, "author": "yin_c" }],
        })))
        .is_err());
        assert!(validate(&base(json!({ "mrs": [{ "mr_iid": 1, "observed_at": "2026-12-14T10:00:00Z", "state": "opened", "author": "yin c" }] }))).is_err());
        assert!(validate(&base(json!({ "mrs": [{ "mr_iid": 1, "observed_at": "2026-12-14T10:00:00Z", "state": "opened", "author": "" }] }))).is_err());
        assert!(validate(&base(json!({ "thread_closures": [{ "day": "2026-12-15", "closures": 1, "author": "a;b" }] }))).is_err());
        assert!(validate(&base(json!({ "thread_opens": [{ "day": "2026-12-15", "opens": 1, "author": &"x".repeat(65) }] }))).is_err());
    }

    #[test]
    fn assignee_vide_ou_non_imprimable_devient_null_propre() {
        let c = validate(&base(json!({
            "tickets": [
                { "ticket_key": "DAI-1350", "status": "En cours", "assignee": "", "observed_at": "2026-12-14T10:00:00Z", "origin": "jira_cache" },
                { "ticket_key": "DAI-1351", "status": "En cours", "assignee": "\u{0007}", "observed_at": "2026-12-14T10:00:00Z", "origin": "jira_cache" },
                { "ticket_key": "DAI-1352", "status": "En cours", "assignee": null, "observed_at": "2026-12-14T10:00:00Z", "origin": "jira_cache" },
            ],
        })))
        .unwrap();
        assert!(c.rows["tickets"].as_array().unwrap().iter().all(|t| t["assignee"] == Value::Null));
    }

    #[test]
    fn compteurs_renvoient_le_scope_servi_et_requetes_me_filtrees() {
        // Le front s'appuie sur ce champ pour repérer une API pré-scope (qui ignore ?scope=).
        let v = assemble_thread_closures(d("2026-12-15"), &[], 14, Scope::Me);
        assert_eq!(v["scope"], "me");
        let w = assemble_week_metrics(d("2026-12-15"), &[], &[], &[], &[], Scope::Team);
        assert_eq!(w["scope"], "team");
        // Les requêtes perso filtrent sur l'auteur / l'assigné courant ; les requêtes équipe somment tout.
        assert!(SQL_WM_FERMES_ME.contains("author = $3"));
        assert!(SQL_WM_MERGED_ME.contains("author = $3"));
        assert!(SQL_WM_LIVRE_ME.contains("assignee = $3") && SQL_WM_LIVRE_ME.contains("JOIN board.ticket"));
        assert!(SQL_WM_RETOURS_ME.contains("assignee = $3"));
        assert!(SQL_WM_FERMES.contains("sum(closures)") && !SQL_WM_FERMES.contains("author"));
        assert!(SQL_WM_LIVRE.contains("ticket_status_event") && !SQL_WM_LIVRE.contains("assignee"));
        // Les upserts portent (day, author) et les entrées complètes portent la colonne.
        assert!(SQL_THREAD_CLOSURES.contains("ON CONFLICT (day, author)"));
        assert!(SQL_THREAD_OPENS.contains("ON CONFLICT (day, author)"));
        assert!(SQL_MRS.contains("author") && SQL_TICKETS.contains("assignee"));
    }

    // ── consommation quotidienne (migration 0004) ──

    fn crow(day: &str, family: &str, written: i64, output: i64, calls: i32, sessions: i32) -> ConsoRow {
        ConsoRow { day: d(day), family: family.into(), written_tokens: written, output_tokens: output, calls, sessions }
    }

    #[test]
    fn conso_accepte_absent_ou_present_et_compte_dans_total() {
        // Rétrocompatibilité : payload sans conso_days accepté tel quel (autres collecteurs).
        assert_eq!(validate(&base(json!({}))).unwrap().total, 0);
        let c = validate(&base(json!({
            "conso_days": [
                { "day": "2026-12-15", "family": "sonnet", "written_tokens": 72700000, "output_tokens": 9400000, "calls": 11805, "sessions": 223 },
                { "day": "2026-12-15", "family": "haiku", "written_tokens": 49400000, "output_tokens": 5700000, "calls": 4065, "sessions": 134 },
                { "day": "2026-12-15", "family": "total", "written_tokens": 122100000, "output_tokens": 15100000, "calls": 15870, "sessions": 356 },
            ],
        })))
        .unwrap();
        assert_eq!(c.total, 3);
        assert_eq!(c.rows["conso_days"][0]["family"], "sonnet");
    }

    #[test]
    fn conso_accepte_le_detail_sonnet_par_version() {
        for f in ["sonnet-5-5", "sonnet-5-6"] {
            let v = json!({ "day": "2026-12-15", "family": f, "written_tokens": 1, "output_tokens": 1, "calls": 1, "sessions": 1 });
            assert!(validate(&base(json!({ "conso_days": [v] }))).is_ok(), "{f}");
        }
    }

    #[test]
    fn conso_detail_sonnet_expose_sans_gonfler_les_totaux() {
        let rows = [
            crow("2026-12-14", "sonnet", 40, 4, 1, 1),
            crow("2026-12-15", "sonnet", 100, 10, 3, 2),
            crow("2026-12-15", "sonnet-5-6", 70, 7, 2, 1),
        ];
        let v = assemble_conso(d("2026-12-15"), d("2026-12-14"), &rows);
        // Historique sans détail : null, pas zéro.
        assert!(v["days"][0]["families"]["sonnet_5_5"].is_null());
        assert!(v["days"][0]["families"]["sonnet_5_6"].is_null());
        assert_eq!(v["days"][1]["families"]["sonnet_5_6"]["written_tokens"], 70);
        assert_eq!(v["days"][1]["families"]["sonnet_5_5"]["written_tokens"], 0);
        // Le détail est compris dans `sonnet` : ni le jour (sans ligne total) ni la fenêtre ne l'additionnent.
        assert_eq!(v["days"][1]["written_tokens"], 100);
        assert_eq!(v["totals"]["written_tokens"], 140);
        assert_eq!(v["totals"]["sonnet_written"], 140);
    }

    #[test]
    fn migration_0010_admet_les_familles_de_l_api() {
        let sql = include_str!("../../board-db/0010_conso_sonnet.sql");
        for f in CONSO_FAMILIES {
            assert!(sql.contains(&format!("'{f}'")), "{f}");
        }
    }

    #[test]
    fn conso_refuse_famille_inconnue_negatifs_doublon_et_champ_en_trop() {
        let one = |v: Value| validate(&base(json!({ "conso_days": [v] }))).is_err();
        assert!(one(json!({ "day": "2026-12-15", "family": "gpt", "written_tokens": 1, "output_tokens": 1, "calls": 1, "sessions": 1 })));
        assert!(one(json!({ "day": "2026-12-15", "family": "Sonnet", "written_tokens": 1, "output_tokens": 1, "calls": 1, "sessions": 1 })));
        assert!(one(json!({ "day": "2026-12-15", "family": "sonnet", "written_tokens": -1, "output_tokens": 1, "calls": 1, "sessions": 1 })));
        assert!(one(json!({ "day": "2026-12-15", "family": "sonnet", "written_tokens": 1, "output_tokens": 1, "calls": -1, "sessions": 1 })));
        assert!(one(json!({ "day": "2026-12-15", "family": "sonnet", "written_tokens": 1, "output_tokens": 1, "calls": 1, "sessions": 1, "note": "texte libre" })));
        assert!(one(json!({ "day": "2026-12-15", "family": "sonnet", "written_tokens": 1_000_000_000_001_i64, "output_tokens": 1, "calls": 1, "sessions": 1 })));
        assert!(validate(&base(json!({
            "conso_days": [
                { "day": "2026-12-15", "family": "sonnet", "written_tokens": 1, "output_tokens": 1, "calls": 1, "sessions": 1 },
                { "day": "2026-12-15", "family": "sonnet", "written_tokens": 2, "output_tokens": 2, "calls": 2, "sessions": 2 },
            ],
        })))
        .is_err());
        // Même jour, famille différente : accepté.
        assert!(validate(&base(json!({
            "conso_days": [
                { "day": "2026-12-15", "family": "sonnet", "written_tokens": 1, "output_tokens": 1, "calls": 1, "sessions": 1 },
                { "day": "2026-12-15", "family": "haiku", "written_tokens": 2, "output_tokens": 2, "calls": 2, "sessions": 2 },
            ],
        })))
        .is_ok());
    }

    #[test]
    fn conso_fenetre_days_defaut_semaine_et_bornes() {
        assert_eq!(clamp_conso_days(None), None);
        assert_eq!(clamp_conso_days(Some("7")), Some(7));
        assert_eq!(clamp_conso_days(Some("0")), Some(1));
        assert_eq!(clamp_conso_days(Some("61")), Some(60));
        assert_eq!(clamp_conso_days(Some("-3")), Some(1));
        // Non numérique : mode par défaut (semaine + précédents), jamais d'erreur.
        assert_eq!(clamp_conso_days(Some("abc")), None);
        assert_eq!(clamp_conso_days(Some("")), None);
        // mardi 15/12/2026 : lundi = 14/12
        assert_eq!(monday_of(d("2026-12-15")), d("2026-12-14"));
        assert_eq!(monday_of(d("2026-12-13")), d("2026-12-07")); // dimanche → lundi précédent
        assert!(SQL_CONSO.contains("ON CONFLICT (day, family)"));
        assert!(SQL_CONSO_DAY.contains("board.conso_day"));
    }

    #[test]
    fn conso_assemble_zero_rempli_totaux_semaine_et_part_haiku() {
        // Fenêtre sam. 12 → mar. 15 (week-end inclus, contrairement aux compteurs 5 jours ouvrés).
        let rows = vec![
            crow("2026-12-12", "sonnet", 75, 10, 5, 3),
            crow("2026-12-12", "haiku", 25, 5, 2, 2),
            crow("2026-12-12", "total", 100, 15, 7, 4), // sessions distinctes (3 + 2 = 5 surcompterait)
            crow("2026-12-15", "sonnet", 60, 6, 4, 2),
            crow("2026-12-15", "haiku", 40, 4, 3, 2),
            crow("2026-12-15", "opencode", 0, 0, 0, 11),
        ];
        let v = assemble_conso(d("2026-12-15"), d("2026-12-12"), &rows);
        let days = v["days"].as_array().unwrap();
        assert_eq!(days.len(), 4);
        // Samedi mesuré : sessions depuis la ligne total, part Haiku 25/100, OpenCode absent → null.
        assert_eq!(days[0]["day"], "2026-12-12");
        assert_eq!(days[0]["measured"], true);
        assert_eq!(days[0]["sessions"], 4);
        assert_eq!(days[0]["written_tokens"], 100);
        assert_eq!(days[0]["haiku_share"], 0.25);
        assert_eq!(days[0]["opencode_sessions"], Value::Null);
        assert_eq!(days[0]["families"]["sonnet"]["sessions"], 3);
        // Dimanche sans aucune ligne : non mesuré, zéros, part Haiku null.
        assert_eq!(days[1]["measured"], false);
        assert_eq!(days[1]["written_tokens"], 0);
        assert_eq!(days[1]["haiku_share"], Value::Null);
        // Mardi sans ligne total : totaux = somme des familles (100 écrit, 4 sessions ventilées).
        assert_eq!(days[3]["written_tokens"], 100);
        assert_eq!(days[3]["sessions"], 4);
        assert_eq!(days[3]["opencode_sessions"], 11);
        assert_eq!(days[3]["haiku_share"], 0.4);
        // Totaux fenêtre (sam. → mar.) et semaine (lun. → mar. seulement).
        assert_eq!(v["totals"]["written_tokens"], 200);
        assert_eq!(v["totals"]["haiku_written"], 65);
        assert_eq!(v["totals"]["haiku_share"], 0.325);
        assert_eq!(v["week_totals"]["written_tokens"], 100);
        assert_eq!(v["week_totals"]["haiku_share"], 0.4);
        assert_eq!(v["window_days"], 4);
        assert_eq!(v["start"], "2026-12-12");
    }

    #[test]
    fn conso_opencode_ne_nourrit_pas_les_totaux_claude() {
        // Une ligne opencode seule : jour non mesuré côté Claude, sessions OpenCode quand même exposées,
        // et ses tokens éventuels n'entrent ni dans written ni dans la part Haiku.
        let rows = vec![
            crow("2026-12-15", "opencode", 999, 888, 42, 13),
            crow("2026-12-15", "haiku", 50, 5, 2, 1),
        ];
        let v = assemble_conso(d("2026-12-15"), d("2026-12-15"), &rows);
        let day = &v["days"][0];
        assert_eq!(day["measured"], true); // haiku présent
        assert_eq!(day["written_tokens"], 50);
        assert_eq!(day["haiku_share"], 1.0);
        assert_eq!(day["opencode_sessions"], 13);
        let v2 = assemble_conso(d("2026-12-15"), d("2026-12-15"), &[crow("2026-12-15", "opencode", 0, 0, 0, 3)]);
        assert_eq!(v2["days"][0]["measured"], false);
        assert_eq!(v2["days"][0]["opencode_sessions"], 3);
        assert_eq!(v2["totals"]["written_tokens"], 0);
        assert_eq!(v2["totals"]["haiku_share"], Value::Null);
    }

    // ── consommation OpenCode (migration 0007) ──

    fn ocrow(day: &str, project: &str, model: &str, written: i64, output: i64, calls: i32, sessions: i32) -> OpenCodeRow {
        OpenCodeRow {
            day: d(day), project: project.into(), model: model.into(), written_tokens: written, output_tokens: output,
            reasoning_tokens: 0, cache_read_tokens: 0, calls, sessions,
        }
    }

    #[test]
    fn opencode_accepte_absent_ou_present_et_compte_dans_total() {
        // Rétrocompatibilité : payload sans opencode_days accepté tel quel (collecteurs antérieurs).
        assert_eq!(validate(&base(json!({}))).unwrap().total, 0);
        let c = validate(&base(json!({
            "opencode_days": [
                { "day": "2026-12-15", "project": "chef", "model": "deepseek-v4.1-flash", "written_tokens": 100, "output_tokens": 10, "reasoning_tokens": 2, "cache_read_tokens": 50, "calls": 3, "sessions": 2 },
            ],
        })))
        .unwrap();
        assert_eq!(c.total, 1);
        assert_eq!(c.rows["opencode_days"][0]["project"], "chef");
        assert_eq!(c.rows["opencode_days"][0]["model"], "deepseek-v4.1-flash");
        // reasoning/cache_read optionnels : 0 par défaut, jamais refusés.
        let c2 = validate(&base(json!({
            "opencode_days": [
                { "day": "2026-12-15", "project": "moogle", "model": "glm-5.2", "written_tokens": 1, "output_tokens": 1, "calls": 1, "sessions": 1 },
            ],
        })))
        .unwrap();
        assert_eq!(c2.rows["opencode_days"][0]["reasoning_tokens"], 0);
        assert_eq!(c2.rows["opencode_days"][0]["cache_read_tokens"], 0);
    }

    #[test]
    fn opencode_refuse_projet_modele_bornes_doublon_et_champ_en_trop() {
        let one = |v: Value| validate(&base(json!({ "opencode_days": [v] }))).is_err();
        let ok = |k: &str, val: Value| {
            let mut o = json!({ "day": "2026-12-15", "project": "chef", "model": "glm-5.2", "written_tokens": 1, "output_tokens": 1, "calls": 1, "sessions": 1 });
            o[k] = val;
            o
        };
        assert!(one(ok("project", json!("gpt"))));
        assert!(one(ok("project", json!("Chef"))));
        assert!(one(ok("model", json!(""))));
        assert!(one(ok("model", json!("a b"))));
        assert!(one(ok("model", json!("x".repeat(65)))));
        assert!(one(ok("written_tokens", json!(-1))));
        assert!(one(ok("output_tokens", json!(-1))));
        assert!(one(ok("reasoning_tokens", json!(-1))));
        assert!(one(ok("cache_read_tokens", json!(-1))));
        assert!(one(ok("written_tokens", json!(1_000_000_000_001_i64))));
        assert!(one(ok("calls", json!(-1))));
        assert!(one(ok("calls", json!(10_000_001))));
        assert!(one(ok("sessions", json!(1_000_001))));
        assert!(one(ok("note", json!("texte libre"))));
        assert!(validate(&base(json!({
            "opencode_days": [
                { "day": "2026-12-15", "project": "chef", "model": "glm-5.2", "written_tokens": 1, "output_tokens": 1, "calls": 1, "sessions": 1 },
                { "day": "2026-12-15", "project": "chef", "model": "glm-5.2", "written_tokens": 2, "output_tokens": 2, "calls": 2, "sessions": 2 },
            ],
        })))
        .is_err());
        // Même jour, autre modèle ou autre projet : accepté.
        assert!(validate(&base(json!({
            "opencode_days": [
                { "day": "2026-12-15", "project": "chef", "model": "glm-5.2", "written_tokens": 1, "output_tokens": 1, "calls": 1, "sessions": 1 },
                { "day": "2026-12-15", "project": "chef", "model": "deepseek-v4.1-flash", "written_tokens": 2, "output_tokens": 2, "calls": 2, "sessions": 2 },
                { "day": "2026-12-15", "project": "moogle", "model": "glm-5.2", "written_tokens": 3, "output_tokens": 3, "calls": 3, "sessions": 3 },
            ],
        })))
        .is_ok());
        assert!(SQL_CONSO_OPENCODE.contains("board.conso_opencode_day"));
        assert!(SQL_CONSO_OPENCODE.contains("ON CONFLICT (day, project, model)"));
        assert!(SQL_OPENCODE_DAY.contains("board.conso_opencode_day"));
        assert!(SQL_CONSO_MIN_DAY.contains("family <> 'opencode'"));
    }

    #[test]
    fn opencode_assemble_jours_partiels_projets_modeles_et_totaux() {
        // Fenêtre sam. 12 → mar. 15 : dim. 13 sans donnée (zéro-rempli, non mesuré), semaine = lun. 14 → mar. 15.
        let rows = vec![
            OpenCodeRow { reasoning_tokens: 2, cache_read_tokens: 50, ..ocrow("2026-12-15", "chef", "deepseek-v4.1-flash", 100, 10, 3, 2) },
            ocrow("2026-12-15", "chef", "glm-5.2", 40, 4, 1, 1),
            ocrow("2026-12-15", "moogle", "deepseek-v4.1-flash", 30, 3, 1, 1),
            ocrow("2026-12-14", "autre", "big-pickle", 5, 1, 1, 1),
            ocrow("2026-12-12", "moogle", "muse-ember-1.1-free", 9, 1, 1, 1),
        ];
        let conso_rows = vec![
            crow("2026-12-15", "opencode", 170, 17, 5, 3), // distincts tous projets/modèles = 3, pas la somme 4 des cellules
            crow("2026-12-12", "opencode", 9, 1, 1, 1),
        ];
        let v = assemble_opencode(d("2026-12-15"), d("2026-12-12"), &rows, &conso_rows);
        let days = v["days"].as_array().unwrap();
        assert_eq!(days.len(), 4);
        assert_eq!(days[0]["day"], "2026-12-12");
        assert_eq!(days[0]["written_tokens"], 9);
        // Dimanche 13 : aucune donnée → non mesuré, zéros, jamais un 0 inventé.
        assert_eq!(days[1]["measured"], false);
        assert_eq!(days[1]["written_tokens"], 0);
        assert_eq!(days[1]["sessions"], 0);
        // Lundi 14 : pas de ligne conso opencode → repli documenté = somme des sessions cellules (1).
        assert_eq!(days[2]["measured"], true);
        assert_eq!(days[2]["written_tokens"], 5);
        assert_eq!(days[2]["sessions"], 1);
        // Mardi 15 : sessions du jour depuis conso_day family='opencode' (3), ventilation projets/modèles.
        let d15 = &days[3];
        assert_eq!(d15["measured"], true);
        assert_eq!(d15["written_tokens"], 170);
        assert_eq!(d15["output_tokens"], 17);
        assert_eq!(d15["reasoning_tokens"], 2);
        assert_eq!(d15["cache_read_tokens"], 50);
        assert_eq!(d15["calls"], 5);
        assert_eq!(d15["sessions"], 3);
        assert_eq!(d15["projects"]["chef"]["written_tokens"], 140);
        assert_eq!(d15["projects"]["chef"]["models"]["deepseek-v4.1-flash"]["written_tokens"], 100);
        assert_eq!(d15["projects"]["chef"]["models"]["glm-5.2"]["written_tokens"], 40);
        assert_eq!(d15["projects"]["moogle"]["written_tokens"], 30);
        assert_eq!(d15["projects"]["autre"]["written_tokens"], 0);
        assert_eq!(d15["models"]["deepseek-v4.1-flash"]["written_tokens"], 130);
        assert_eq!(d15["models"]["deepseek-v4.1-flash"]["projects"]["chef"]["written_tokens"], 100);
        assert_eq!(d15["models"]["deepseek-v4.1-flash"]["projects"]["moogle"]["written_tokens"], 30);
        // Totaux fenêtre (12→15) et semaine (14→15 seulement).
        assert_eq!(v["totals"]["written_tokens"], 184);
        assert_eq!(v["totals"]["sessions"], 5);
        assert_eq!(v["totals"]["measured_days"], 3);
        assert_eq!(v["totals"]["projects"]["chef"]["written_tokens"], 140);
        assert_eq!(v["totals"]["projects"]["moogle"]["written_tokens"], 39);
        assert_eq!(v["totals"]["projects"]["autre"]["written_tokens"], 5);
        assert_eq!(v["totals"]["models"]["deepseek-v4.1-flash"]["written_tokens"], 130);
        assert_eq!(v["totals"]["models"]["muse-ember-1.1-free"]["written_tokens"], 9);
        assert_eq!(v["week_totals"]["written_tokens"], 175);
        assert_eq!(v["week_totals"]["sessions"], 4);
        assert_eq!(v["week_totals"]["measured_days"], 2);
        assert_eq!(v["week_totals"]["projects"]["moogle"]["written_tokens"], 30);
        assert_eq!(v["week_totals"]["projects"]["autre"]["written_tokens"], 5);
    }

    #[test]
    fn conso_response_garde_totaux_claude_et_expose_opencode() {
        let conso_rows = vec![
            crow("2026-12-15", "sonnet", 50, 5, 2, 1),
            crow("2026-12-15", "haiku", 50, 5, 2, 1),
            crow("2026-12-15", "total", 100, 10, 4, 2),
            crow("2026-12-15", "opencode", 999, 88, 42, 11),
        ];
        let open_rows = vec![
            OpenCodeRow { reasoning_tokens: 3, cache_read_tokens: 7, ..ocrow("2026-12-15", "chef", "deepseek-v4.1-flash", 200, 20, 2, 2) },
        ];
        let v = assemble_conso_response(d("2026-12-15"), d("2026-12-14"), &conso_rows, &open_rows);
        // Conso Claude inchangée : la ligne opencode et le bloc opencode n'entrent dans aucun total Claude.
        assert_eq!(v["days"][1]["written_tokens"], 100);
        assert_eq!(v["days"][1]["opencode_sessions"], 11);
        assert_eq!(v["totals"]["written_tokens"], 100);
        assert_eq!(v["totals"]["haiku_share"], 0.5);
        assert_eq!(v["week_totals"]["written_tokens"], 100);
        // Bloc opencode présent avec les jours de la fenêtre, même avant toute donnée.
        assert_eq!(v["opencode"]["days"].as_array().unwrap().len(), 2);
        assert_eq!(v["opencode"]["days"][0]["measured"], false);
        assert_eq!(v["opencode"]["days"][1]["measured"], true);
        assert_eq!(v["opencode"]["days"][1]["written_tokens"], 200);
        assert_eq!(v["opencode"]["days"][1]["sessions"], 11); // distincts depuis conso_day family='opencode'
        assert_eq!(v["opencode"]["totals"]["written_tokens"], 200);
        assert_eq!(v["opencode"]["totals"]["projects"]["chef"]["written_tokens"], 200);
        assert_eq!(v["opencode"]["totals"]["models"]["deepseek-v4.1-flash"]["calls"], 2);
        // Sans aucun jour opencode dans la fenêtre : bloc présent, tous non mesurés.
        let empty = assemble_conso_response(d("2026-12-15"), d("2026-12-15"), &[crow("2026-12-15", "sonnet", 1, 1, 1, 1)], &[]);
        assert_eq!(empty["opencode"]["days"][0]["measured"], false);
        assert_eq!(empty["opencode"]["totals"]["measured_days"], 0);
        assert_eq!(empty["opencode"]["totals"]["written_tokens"], 0);
    }

    // ── qualité quotidienne (migration 0005) ──

    fn qrow(day: &str, validated_matthieu: i32, returns_matthieu: i32, delivered_all: i32, delivered_matthieu: i32, measured: bool) -> QualityRow {
        QualityRow { day: d(day), validated_matthieu, returns_matthieu, delivered_all, delivered_matthieu, measured }
    }

    #[test]
    fn quality_events_sans_auteur_acceptes_avec_auteur_comptes_et_illisibles_refuses() {
        // Rétrocompatibilité : transition sans author_account_id (collecteur antérieur à 0005) acceptée, auteur null.
        let c = validate(&base(json!({
            "ticket_events": [{ "ticket_key": "DAI-1350", "at": "2026-12-14T10:00:00Z", "from_status": "En cours", "to_status": "Livré (Dev)" }],
        })))
        .unwrap();
        assert_eq!(c.rows["events"][0]["author_account_id"], Value::Null);
        // Avec auteur : accepté tel quel, les deux formes Jira observées (hexadécimal nu, préfixe 712020: + UUID).
        let c = validate(&base(json!({
            "ticket_events": [
                { "ticket_key": "DAI-1350", "at": "2026-12-14T10:00:00Z", "from_status": "Livré (Dev)", "to_status": "Retour recette", "author_account_id": MATTHIEU_ACCOUNT_ID },
                { "ticket_key": "DAI-1351", "at": "2026-12-14T11:00:00Z", "from_status": "En cours", "to_status": "Livré (Dev)", "author_account_id": "712020:5bc3cd2a-59bd-4fda-80e2-977d408b9f58" },
            ],
        })))
        .unwrap();
        assert_eq!(c.total, 2);
        assert_eq!(c.rows["events"][0]["author_account_id"], MATTHIEU_ACCOUNT_ID);
        // Illisibles refusés : vide, espaces, ponctuation libre, trop long.
        let one = |a: Value| {
            validate(&base(json!({
                "ticket_events": [{ "ticket_key": "DAI-1350", "at": "2026-12-14T10:00:00Z", "from_status": "En cours", "to_status": "Done", "author_account_id": a }],
            })))
            .is_err()
        };
        assert!(one(json!("")));
        assert!(one(json!("a b")));
        assert!(one(json!("a;b")));
        assert!(one(Value::String("x".repeat(65))));
        // L'insertion garde le DO NOTHING historique ; le remplissage d'auteur est un UPDATE séparé qui ignore les null.
        assert!(SQL_EVENTS.contains("author_account_id") && SQL_EVENTS.contains("ON CONFLICT DO NOTHING"));
        assert!(SQL_EVENTS_AUTHOR.contains("UPDATE board.ticket_status_event") && SQL_EVENTS_AUTHOR.contains("x.author_account_id IS NOT NULL"));
    }

    #[test]
    fn quality_requetes_sql_filtrees_par_auteur_et_bucket() {
        assert_eq!(MATTHIEU_ACCOUNT_ID, "622f32ff6a682400696f866a");
        assert!(SQL_QUALITY_DAY.contains("board.ticket_status_event"));
        assert!(SQL_QUALITY_DAY.contains("board.bucket(e.to_status) = 'Terminé'"));
        assert!(SQL_QUALITY_DAY.contains("board.bucket(to_status) = 'Retour recette'"));
        assert!(SQL_QUALITY_DAY.contains("board.bucket(e.to_status) = 'Livré (Dev)'"));
        assert!(SQL_QUALITY_DAY.contains("author_account_id = $3"));
        assert!(SQL_QUALITY_DAY.contains("bool_or(e.author_account_id IS NOT NULL)"));
        // Dédup retours façon build-semaine.py : chaînage lag par ticket, écart >= 10 minutes gardé.
        assert!(SQL_QUALITY_DAY.contains("lag(at) OVER w"));
        assert!(SQL_QUALITY_DAY.contains("interval '10 minutes'"));
        assert!(SQL_QUALITY_DAY.contains("garde = 1"));
        assert!(SQL_QUALITY_MEASURED_FROM.contains("author_account_id IS NOT NULL"));
        // La fenêtre qualité réutilise le clamping des fils fermés : défaut 14, borné 1..60.
        assert_eq!(clamp_days(None), 14);
        assert_eq!(clamp_days(Some("14")), 14);
    }

    #[test]
    fn quality_assemble_jours_non_mesures_totaux_mesures_et_ratio() {
        // Fenêtre 12→15/12. Le 12 n'a que des transitions sans auteur (mesuré=false) :
        // ses livrés réels restent dans le payload mais hors totaux et sans ratio.
        let rows = vec![
            qrow("2026-12-12", 0, 0, 5, 0, false),
            qrow("2026-12-14", 6, 13, 11, 1, true),
            qrow("2026-12-15", 10, 11, 18, 0, true),
        ];
        let v = assemble_quality(d("2026-12-15"), d("2026-12-12"), &rows, Some(d("2026-12-08")));
        let days = v["days"].as_array().unwrap();
        assert_eq!(days.len(), 4);
        assert_eq!(days[0]["measured"], false);
        assert_eq!(days[0]["delivered_all"], 5); // brut conservé, jamais présenté comme mesuré côté front
        assert_eq!(days[0]["ratio_pct"], Value::Null);
        // Dimanche sans aucune transition : non mesuré, pas un zéro déguisé.
        assert_eq!(days[1]["measured"], false);
        assert_eq!(days[1]["validated_matthieu"], 0);
        assert_eq!(days[1]["ratio_pct"], Value::Null);
        assert_eq!(days[2]["validated_matthieu"], 6);
        assert_eq!(days[2]["returns_matthieu"], 13);
        assert_eq!(days[2]["delivered_all"], 11);
        assert_eq!(days[2]["delivered_matthieu"], 1);
        assert_eq!(days[2]["ratio_pct"], 118.2); // 13 retours Matthieu / 11 livrés tous auteurs
        assert_eq!(days[3]["ratio_pct"], 61.1); // 11 / 18
        // Totaux sur les seuls jours mesurés (14 + 15) : les 5 livrés non mesurés du 12 en sont exclus.
        assert_eq!(v["totals"], json!({
            "validated_matthieu": 16, "returns_matthieu": 24, "delivered_all": 29,
            "delivered_matthieu": 1, "ratio_pct": 82.8, "measured_days": 2,
        }));
        assert_eq!(v["measured_from"], "2026-12-08");
        assert_eq!(v["matthieu_account_id"], MATTHIEU_ACCOUNT_ID);
        assert_eq!(v["window_days"], 4);
    }

    #[test]
    fn quality_sans_aucun_auteur_mesure_from_nul_et_ratio_null_si_aucun_livre() {
        // Aucun auteur backfillé : measured_from null, tous les jours non mesurés, totaux à zéro mesuré.
        let v = assemble_quality(d("2026-12-15"), d("2026-12-14"), &[], None);
        assert_eq!(v["measured_from"], Value::Null);
        assert_eq!(v["totals"]["measured_days"], 0);
        assert_eq!(v["totals"]["ratio_pct"], Value::Null);
        // Jour mesuré mais zéro livré : ratio null, jamais une division par zéro ni un pourcentage inventé.
        let v = assemble_quality(d("2026-12-15"), d("2026-12-15"), &[qrow("2026-12-15", 2, 0, 0, 0, true)], Some(d("2026-12-15")));
        let day = &v["days"][0];
        assert_eq!(day["measured"], true);
        assert_eq!(day["ratio_pct"], Value::Null);
        assert_eq!(v["totals"]["ratio_pct"], Value::Null);
        assert_eq!(ratio_pct(1, 3), Some(33.3));
        assert_eq!(ratio_pct(0, 5), Some(0.0));
    }

    // ── corrections IA quotidiennes (migration 0006) ──

    fn crow2(day: &str, feature: &str, metric: &str, value: i64) -> CorrectionRow {
        CorrectionRow { day: d(day), feature: feature.into(), metric: metric.into(), value }
    }

    #[test]
    fn corrections_accepte_absent_ou_present_et_refuse_inconnu_negatif_doublon() {
        // Rétrocompatibilité : payload sans correction_days accepté tel quel (autres collecteurs).
        assert_eq!(validate(&base(json!({}))).unwrap().total, 0);
        let c = validate(&base(json!({
            "correction_days": [
                { "day": "2026-12-15", "feature": "product_matching", "metric": "ai_validated", "value": 42 },
                { "day": "2026-12-15", "feature": "ai_event", "metric": "pipeline_run_success", "value": 7 },
            ],
        })))
        .unwrap();
        assert_eq!(c.total, 2);
        let one = |v: Value| validate(&base(json!({ "correction_days": [v] }))).is_err();
        assert!(one(json!({ "day": "2026-12-15", "feature": "inconnu", "metric": "ai_validated", "value": 1 })));
        assert!(one(json!({ "day": "2026-12-15", "feature": "ai_event", "metric": "texte_libre", "value": 1 })));
        assert!(one(json!({ "day": "2026-12-15", "feature": "ai_event", "metric": "pipeline_run_success", "value": -1 })));
        assert!(one(json!({ "day": "2026-12-15", "feature": "ai_event", "metric": "pipeline_run_success", "value": 100_000_001 })));
        assert!(one(json!({ "day": "2026-12-15", "feature": "ai_event", "metric": "pipeline_run_success", "value": 1, "tenant": "secret" })));
        assert!(validate(&base(json!({
            "correction_days": [
                { "day": "2026-12-15", "feature": "ai_event", "metric": "pipeline_run_success", "value": 1 },
                { "day": "2026-12-15", "feature": "ai_event", "metric": "pipeline_run_success", "value": 2 },
            ],
        })))
        .is_err());
        // Même jour, metric différente : accepté.
        assert!(validate(&base(json!({
            "correction_days": [
                { "day": "2026-12-15", "feature": "ai_event", "metric": "pipeline_run_success", "value": 1 },
                { "day": "2026-12-15", "feature": "ai_event", "metric": "pipeline_run_failure", "value": 0 },
            ],
        })))
        .is_ok());
        assert!(SQL_CORRECTIONS.contains("ON CONFLICT (day, feature, metric)"));
    }

    #[test]
    fn corrections_assemble_jours_mesures_totaux_et_taux() {
        // 14/12 mesuré explicitement (ai_validated présent, corrigés 3/40 dont variante 2 + quantité 1) ;
        // 15/12 sans aucune ligne : non mesuré, compteurs bruts à zéro mais JAMAIS présentés comme mesurés,
        // taux null et hors totaux (ses 0 ne diluent pas la fenêtre mesurée).
        let rows = vec![
            crow2("2026-12-14", "product_matching", "ai_validated", 40),
            crow2("2026-12-14", "product_matching", "corrected_any", 3),
            crow2("2026-12-14", "product_matching", "corrected_variant", 2),
            crow2("2026-12-14", "product_matching", "corrected_qty", 1),
            crow2("2026-12-14", "ai_event", "pipeline_run_success", 9),
            crow2("2026-12-14", "ai_event", "pipeline_run_failure", 1),
            crow2("2026-12-14", "ai_event", "llm_call_success", 100),
            crow2("2026-12-14", "ai_event", "llm_call_cancelled", 5),
            crow2("2026-12-14", "ai_event", "matching_needs_review_n", 12),
            crow2("2026-12-14", "line_extraction", "gestures_learning", 4),
            crow2("2026-12-14", "correction_event", "corrections_linked", 30),
            crow2("2026-12-14", "correction_event", "corrections_unlinked", 10),
        ];
        let v = assemble_corrections(d("2026-12-15"), d("2026-12-14"), &rows, Some(d("2026-12-14")));
        let days = v["days"].as_array().unwrap();
        assert_eq!(days.len(), 2);
        assert_eq!(days[0]["measured"], true);
        assert_eq!(days[0]["ai_validated"], 40);
        assert_eq!(days[0]["correction_rate_pct"], 7.5); // 3 corrigées / 40 validées IA
        assert_eq!(days[0]["llm_calls"], 105); // succès + annulés (échecs absents = 0)
        assert_eq!(days[0]["gestures_learning"]["line_extraction"], 4);
        assert_eq!(days[0]["linked_share"], 0.75); // diagnostic de couverture, pas un taux de justesse
        assert_eq!(days[1]["measured"], false);
        assert_eq!(days[1]["correction_rate_pct"], Value::Null);
        assert_eq!(days[1]["linked_share"], Value::Null);
        assert_eq!(v["totals"]["ai_validated"], 40);
        assert_eq!(v["totals"]["corrected_any"], 3);
        assert_eq!(v["totals"]["correction_rate_pct"], 7.5);
        assert_eq!(v["totals"]["llm_calls"], 105);
        assert_eq!(v["totals"]["measured_days"], 1);
        assert_eq!(v["totals"]["linked_share"], 0.75);
        assert_eq!(v["measured_from"], "2026-12-14");
    }

    #[test]
    fn corrections_sans_mesure_ou_sans_validee_taux_null_jamais_invente() {
        // Aucun passage collecteur : measured_from null, tous non mesurés, aucun taux.
        let v = assemble_corrections(d("2026-12-15"), d("2026-12-14"), &[], None);
        assert_eq!(v["measured_from"], Value::Null);
        assert_eq!(v["totals"]["measured_days"], 0);
        assert_eq!(v["totals"]["correction_rate_pct"], Value::Null);
        assert_eq!(v["totals"]["linked_share"], Value::Null);
        // Jour mesuré (collecteur passé, grille à zéro) sans ligne validée : taux null, pas 0 %.
        let rows = vec![crow2("2026-12-15", "product_matching", "ai_validated", 0)];
        let v = assemble_corrections(d("2026-12-15"), d("2026-12-15"), &rows, Some(d("2026-12-15")));
        let day = &v["days"][0];
        assert_eq!(day["measured"], true);
        assert_eq!(day["correction_rate_pct"], Value::Null);
        assert_eq!(linked_share(0, 0), None);
        assert_eq!(linked_share(1, 3), Some(0.25));
        // Fenêtre qualité réutilisée : défaut 14, borné 1..60.
        assert_eq!(clamp_days(None), 14);
        assert!(SQL_CORRECTION_DAY.contains("board.correction_day"));
    }

    // ── page Semaine ──
    fn d(s: &str) -> NaiveDate {
        s.parse().unwrap()
    }
    fn at(s: &str) -> DateTime<Utc> {
        s.parse().unwrap()
    }

    #[test]
    fn fenetre_de_cinq_jours_ouvres_sans_week_end() {
        // lundi 14/12/2026 : remonte sur la semaine précédente, week-end sauté
        let w = week_days(d("2026-12-14"));
        assert_eq!(w, vec![d("2026-12-08"), d("2026-12-09"), d("2026-12-10"), d("2026-12-11"), d("2026-12-14")]);
        // dimanche : le dernier jour ouvré est le vendredi
        assert_eq!(week_days(d("2026-12-13")).last(), Some(&d("2026-12-11")));
    }

    #[test]
    fn transition_rangee_par_ticket_et_jour_paris_avec_statuts_normalises() {
        let days = week_days(d("2026-12-14"));
        let ev = vec![
            // 23:30 UTC le 10 = 00:30 le 11 à Paris
            WeekEvent { ticket_key: "DAI-1350".into(), epic_key: Some("DAI-1346".into()), at: at("2026-12-10T23:30:00Z"), from_status: "In Progress".into(), to_status: "Livré (Dev)".into(), author: None },
            // statut non affiché (À faire) : ignoré
            WeekEvent { ticket_key: "DAI-1351".into(), epic_key: Some("DAI-1346".into()), at: at("2026-12-09T09:00:00Z"), from_status: "Backlog".into(), to_status: "To Do".into(), author: None },
        ];
        let v = assemble_week(&days, &ev, &[], &[], &Map::new(), &Map::new());
        let line = &v["rows"][0]["lines"][0];
        assert_eq!(v["rows"].as_array().unwrap().len(), 1);
        assert_eq!(v["rows"][0]["epic_key"], "DAI-1346");
        assert_eq!(line["ticket"], "DAI-1350");
        assert_eq!(line["cells"][3]["transitions"][0]["from"], "En cours");
        assert_eq!(line["cells"][3]["transitions"][0]["to"], "Livré (Dev)");
        assert_eq!(line["cells"][2]["transitions"].as_array().unwrap().len(), 0);
    }

    #[test]
    fn pastille_retour_seulement_pour_un_retour_de_fond() {
        let days = week_days(d("2026-12-14"));
        let ev = |from: &str, to: &str, author: Option<&str>| WeekEvent {
            ticket_key: "DAI-9".into(), epic_key: None, at: at("2026-12-11T10:00:00Z"), from_status: from.into(), to_status: to.into(), author: author.map(String::from),
        };
        let back = |e: WeekEvent| assemble_week(&days, &[e], &[], &[], &Map::new(), &Map::new())["rows"][0]["lines"][0]["cells"][3]["transitions"][0]["back"].clone();
        assert_eq!(RETOUR_AUTEUR, "622f32ff6a682400696f866a", "accountId de Matthieu : identique à 0011_alerte_retours.sql et build-semaine.py");
        assert_eq!(RETOUR_DEPARTS, ["Livré (Dev)", "To Do", "Done", "Terminé", "Terminé(e)"], "mêmes départs que board.retour_departs()");
        assert_eq!(back(ev("Livré (Dev)", "Retour recette", Some(RETOUR_AUTEUR))), true);
        assert_eq!(back(ev("To Do", "Retour recette", Some(RETOUR_AUTEUR))), true);
        assert_eq!(back(ev("Done", "Retour recette", Some(RETOUR_AUTEUR))), true, "retour depuis Terminé : compte (décision du 14/12)");
        assert_eq!(back(ev("Terminé", "Retour recette", Some(RETOUR_AUTEUR))), true, "départ « Terminé » (nom brut Jira)");
        assert_eq!(back(ev("Terminé(e)", "Retour recette", Some(RETOUR_AUTEUR))), true, "départ « Terminé(e) » (nom brut Jira)");
        assert_eq!(back(ev("Terminé(e)", "Retour recette", Some("615d6168a707100069a57c89"))), false, "Terminé(e) → Retour recette d'un autre auteur");
        assert_eq!(back(ev("Done", "Retour recette", Some("615d6168a707100069a57c89"))), false, "Done → Retour recette d'un autre auteur");
        assert_eq!(back(ev("Done", "Livré (Dev)", Some(RETOUR_AUTEUR))), false, "Done → Livré (Dev) n'est pas un retour");
        assert_eq!(back(ev("Livré (Dev)", "Retour recette", Some("615d6168a707100069a57c89"))), false, "recette de Chetana : pas un retour de fond");
        assert_eq!(back(ev("Livré (Dev)", "Retour recette", None)), false, "auteur non relu");
        assert_eq!(back(ev("In Progress", "Retour recette", Some(RETOUR_AUTEUR))), false, "départ non retenu");
        assert_eq!(back(ev("Retour recette", "In Progress", Some(RETOUR_AUTEUR))), false, "Retour recette → En cours n'est plus un retour");
        assert_eq!(back(ev("Livré (Dev)", "Done", Some(RETOUR_AUTEUR))), false, "arrivée autre que Retour recette (Matthieu clôt un ticket)");
    }

    #[test]
    fn mr_fusionnee_et_relancee_seulement_sur_changement_observe() {
        let days = week_days(d("2026-12-14"));
        let mr = |id, iid, obs: &str, state: &str, v: Option<i32>, merged: Option<&str>| WeekMr {
            id, mr_iid: iid, observed_at: at(obs), state: state.into(), versions: v, ticket_key: Some("DAI-1350".into()),
            epic_key: Some("DAI-1346".into()), merged_at: merged.map(at),
        };
        let mrs = vec![
            mr(1, 1883, "2026-12-08T08:00:00Z", "opened", Some(1), None), // 1re observation : ni « ouverte » ni « relancée »
            mr(2, 1883, "2026-12-10T08:00:00Z", "opened", Some(2), None), // v2 observée le 10
            mr(3, 1883, "2026-12-11T08:00:00Z", "opened", Some(2), None), // même version : rien
            mr(4, 1883, "2026-12-14T08:00:00Z", "merged", Some(2), Some("2026-12-14T07:50:00Z")),
            mr(5, 1900, "2026-12-14T08:00:00Z", "merged", Some(1), Some("2026-11-02T07:50:00Z")), // fusionnée hors fenêtre
        ];
        let v = assemble_week(&days, &[], &mrs, &[], &Map::new(), &Map::new());
        let cells = &v["rows"][0]["lines"][0]["cells"];
        assert_eq!(cells[2]["mrs"][0], json!({ "iid": 1883, "label": "relancée", "version": 2 }));
        assert_eq!(cells[3]["mrs"].as_array().unwrap().len(), 0);
        assert_eq!(cells[4]["mrs"][0], json!({ "iid": 1883, "label": "fusionnée", "version": null }));
        assert_eq!(v["rows"].as_array().unwrap().len(), 1, "MR 1900 hors fenêtre ignorée");
    }

    #[test]
    fn decisions_dedoublonnees_dans_la_ligne_epic_sans_ticket() {
        let days = week_days(d("2026-12-14"));
        let dec = vec![
            WeekDecision { decided_on: d("2026-12-11"), item_no: Some(7), sujet: Some("Garder le rate-limit".into()), statut: Some("tranchée".into()), epic_key: Some("DAI-1346".into()) },
            WeekDecision { decided_on: d("2026-12-11"), item_no: Some(7), sujet: Some("Garder le rate-limit".into()), statut: Some("tranchée".into()), epic_key: Some("DAI-1346".into()) },
            WeekDecision { decided_on: d("2026-11-01"), item_no: None, sujet: Some("hors fenêtre".into()), statut: None, epic_key: None },
        ];
        let v = assemble_week(&days, &[], &[], &dec, &Map::new(), &Map::new());
        let line = &v["rows"][0]["lines"][0];
        assert_eq!(line["ticket"], Value::Null);
        assert_eq!(line["cells"][3]["decisions"].as_array().unwrap().len(), 1);
        assert_eq!(v["rows"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn titre_epic_repris_et_lignes_triees_epics_nommes_puis_hors_epic() {
        let days = week_days(d("2026-12-14"));
        let ev = vec![
            WeekEvent { ticket_key: "DAI-9".into(), epic_key: None, at: at("2026-12-11T10:00:00Z"), from_status: "En cours".into(), to_status: "Terminé".into(), author: None },
            WeekEvent { ticket_key: "DAI-2".into(), epic_key: Some("DAI-1460".into()), at: at("2026-12-11T10:00:00Z"), from_status: "En cours".into(), to_status: "Terminé".into(), author: None },
            WeekEvent { ticket_key: "DAI-1".into(), epic_key: Some("DAI-1346".into()), at: at("2026-12-11T10:00:00Z"), from_status: "En cours".into(), to_status: "Terminé".into(), author: None },
        ];
        let mut titles = Map::new();
        titles.insert("DAI-1346".into(), json!("Fichiers"));
        let v = assemble_week(&days, &ev, &[], &[], &titles, &Map::new());
        let keys: Vec<Value> = v["rows"].as_array().unwrap().iter().map(|r| r["epic_key"].clone()).collect();
        assert_eq!(keys, vec![json!("DAI-1346"), json!("DAI-1460"), Value::Null]);
        assert_eq!(v["rows"][0]["title"], "Fichiers");
    }

    #[test]
    fn jours_serialises_en_iso_et_etiquette_francaise() {
        let days = week_days(d("2026-12-14"));
        let v = assemble_week(&days, &[], &[], &[], &Map::new(), &Map::new());
        assert_eq!(v["days"][0], json!({ "date": "2026-12-08", "label": "mar. 08/12" }));
        assert_eq!(v["days"].as_array().unwrap().len(), 5);
        assert_eq!(v["rows"].as_array().unwrap().len(), 0);
    }

    // ── requêtes SQL locales (migration 0008) ──

    fn sql_obj(id: &str, started: &str, ended: &str, intent: &str, queries: Value) -> Value {
        json!({
            "session_id": id,
            "started_at": started,
            "ended_at": ended,
            "intent": intent,
            "connection": { "host": "127.0.0.1", "port": 5432, "database": "chef", "user": "sales" },
            "exit_code": 0,
            "psql_version": "psql (PostgreSQL) 19.0",
            "queries": queries,
        })
    }

    fn sql_params() -> SqlSessionsParams {
        SqlSessionsParams {
            days: None, from: None, to: None, intent: None, host: None, port: None,
            database: None, user: None, q: None, limit: None, offset: None,
        }
    }

    #[test]
    fn sql_batch_accepte_objet_tableau_et_jsonl() {
        let a = sql_obj("11111111-1111-4111-8111-111111111111", "2026-12-16T09:00:00Z", "2026-12-16T09:01:00Z", "un", json!(["SELECT 1;"]));
        let b = sql_obj("22222222-2222-4222-8222-222222222222", "2026-12-16T10:00:00Z", "2026-12-16T10:01:00Z", "deux", json!([]));
        assert_eq!(parse_sql_batch(a.to_string().as_bytes()).unwrap().len(), 1);
        assert_eq!(parse_sql_batch(json!([a, b]).to_string().as_bytes()).unwrap().len(), 2);
        let ndjson = format!("{a}\n\n{b}\n");
        assert_eq!(parse_sql_batch(ndjson.as_bytes()).unwrap().len(), 2);
        assert!(parse_sql_batch(b"  \n").is_err());
        assert!(parse_sql_batch(b"[]").unwrap().is_empty());
        assert!(parse_sql_batch(b"{\"session_id\":1}").is_err());
        let mut unknown = a.clone();
        unknown["connexion"] = json!("libre");
        assert!(parse_sql_batch(unknown.to_string().as_bytes()).is_err());
        let bad_line = format!("{a}\n{{pas du json}}\n");
        assert!(parse_sql_batch(bad_line.as_bytes()).is_err());
    }

    #[test]
    fn sql_validation_borne_et_nettoie_les_champs() {
        let ok = sql_obj("11111111-1111-4111-8111-111111111111", "2026-12-16T09:81:00Z", "2026-12-16T09:01:00Z", "x", json!([]));
        assert!(parse_sql_batch(ok.to_string().as_bytes()).is_err(), "heure invalide");
        let raw = parse_sql_batch(sql_obj("11111111-1111-4111-8111-111111111111", "2026-12-16T09:00:00Z", "2026-12-16T09:01:00Z", "  mon intention  ", json!(["SELECT 1;", "   ", "SELECT 2;"]))
            .to_string().as_bytes()).unwrap().remove(0);
        let c = validate_sql_session(raw.clone()).unwrap();
        assert_eq!(c.intent, "mon intention");
        assert_eq!(c.queries, vec!["SELECT 1;", "SELECT 2;"]);
        let mut bad = raw.clone(); bad.ended_at = raw.started_at - chrono::Duration::seconds(1);
        assert!(validate_sql_session(bad).is_err());
        let mut bad = raw.clone(); bad.intent = "   ".into();
        assert!(validate_sql_session(bad).is_err());
        let mut bad = raw.clone(); bad.connection.port = 0;
        assert!(validate_sql_session(bad).is_err());
        let mut bad = raw.clone(); bad.connection.port = 70000;
        assert!(validate_sql_session(bad).is_err());
        let mut bad = raw.clone(); bad.connection.host = "  ".into();
        assert!(validate_sql_session(bad).is_err());
        let mut bad = raw.clone(); bad.queries = vec!["a\0b".into()];
        assert!(validate_sql_session(bad).is_err());
        let mut bad = raw.clone(); bad.queries = vec!["x".repeat(MAX_SQL_QUERY_CHARS + 1)];
        assert!(validate_sql_session(bad).is_err());
        let mut bad = raw; bad.queries = vec!["SELECT 1;".into(); MAX_SQL_QUERIES + 1];
        assert!(validate_sql_session(bad).is_err());
    }

    #[test]
    fn sql_periode_days_et_bornes_from_to() {
        let now = at("2026-12-16T12:00:00Z");
        let (start, end) = sql_period(&sql_params(), now).unwrap();
        assert_eq!(start, at("2026-11-16T12:00:00Z"));
        assert_eq!(end, None);
        let mut p = sql_params(); p.days = Some("7".into());
        assert_eq!(sql_period(&p, now).unwrap().0, at("2026-12-09T12:00:00Z"));
        p.days = Some("0".into());
        assert_eq!(sql_period(&p, now).unwrap().0, at("2026-12-15T12:00:00Z"));
        p.days = Some("9999".into());
        assert_eq!(sql_period(&p, now).unwrap().0, now - chrono::Duration::days(365));
        p.days = Some("abc".into());
        assert_eq!(sql_period(&p, now).unwrap().0, at("2026-11-16T12:00:00Z"));
        let mut p = sql_params(); p.from = Some("2026-12-01".into()); p.to = Some("2026-12-15".into());
        let (start, end) = sql_period(&p, now).unwrap();
        assert_eq!(start, at("2026-12-01T00:00:00Z"));
        assert_eq!(end, Some(at("2026-12-15T23:59:59.999999Z")));
        let mut p = sql_params(); p.from = Some("2026-12-16T08:00:00+01:00".into()); p.to = Some("2026-12-16T09:00:00Z".into());
        let (start, end) = sql_period(&p, now).unwrap();
        assert_eq!(start, at("2026-12-16T07:00:00Z"));
        assert_eq!(end, Some(at("2026-12-16T09:00:00Z")));
        let mut p = sql_params(); p.from = Some("2026-12-16".into()); p.to = Some("2026-12-15".into());
        assert!(sql_period(&p, now).is_err());
        let mut p = sql_params(); p.from = Some("demain".into());
        assert!(sql_period(&p, now).is_err());
    }

    #[tokio::test]
    async fn sql_auth_refusee_sans_jeton_ni_jwt() {
        let state = BoardState { pool: None, ingest_token: Some("0123456789abcdef0123".into()) };
        let body = axum::body::Bytes::from_static(b"{}");
        assert!(matches!(ingest_sql_sessions(State(state.clone()), HeaderMap::new(), body.clone()).await, Err(AppError::NotFound)));
        let mut h = HeaderMap::new();
        h.insert("x-board-token", HeaderValue::from_static("mauvais-jeton-0123456789"));
        assert!(matches!(ingest_sql_sessions(State(state.clone()), h, body).await, Err(AppError::NotFound)));
        assert!(matches!(sql_sessions_list(State(state.clone()), HeaderMap::new(), Query(sql_params())).await, Err(AppError::NotFound)));
        assert!(matches!(sql_session_detail(State(state.clone()), HeaderMap::new(), Path("11111111-1111-4111-8111-111111111111".into())).await, Err(AppError::NotFound)));
        let mut h = HeaderMap::new();
        h.insert(header::AUTHORIZATION, HeaderValue::from_static("Bearer pas-un-jwt"));
        assert!(sql_session_detail(State(state), h, Path("11111111-1111-4111-8111-111111111111".into())).await.is_err());
    }

    async fn sql_test_pool() -> Option<PgPool> {
        let Ok(url) = std::env::var("BOARD_SQL_TEST_DATABASE_URL") else {
            eprintln!("IGNORÉ: BOARD_SQL_TEST_DATABASE_URL absent");
            return None;
        };
        if !(url.contains("@127.0.0.1") || url.contains("@localhost")) {
            eprintln!("IGNORÉ: base de test non locale");
            return None;
        }
        Some(PgPoolOptions::new().max_connections(2).connect(&url).await.expect("connexion PG jetable"))
    }

    fn sql_auth_headers(token: &str) -> HeaderMap {
        let mut h = HeaderMap::new();
        h.insert("x-board-token", HeaderValue::from_str(token).unwrap());
        h
    }

    #[tokio::test]
    async fn sql_ingest_idempotence_filtres_et_detail_sur_pg_jetable() {
        let Some(pool) = sql_test_pool().await else { return; };
        let token = "0123456789abcdef0123";
        let state = BoardState { pool: Some(pool.clone()), ingest_token: Some(token.into()) };
        let marker = format!("test-{}", Uuid::new_v4());
        let id1 = Uuid::new_v4();
        let id2 = Uuid::new_v4();
        let now = Utc::now();
        let s1 = json!({
            "session_id": id1, "started_at": now - chrono::Duration::hours(2), "ended_at": now - chrono::Duration::hours(1),
            "intent": "test DAI-9998 trial_alert", "connection": { "host": marker, "port": 5432, "database": "devdb", "user": "sales" },
            "exit_code": 0, "psql_version": "psql (PostgreSQL) 19.0", "queries": ["SELECT 1;", "SELECT 2;"],
        });
        let s2 = json!({
            "session_id": id2, "started_at": now - chrono::Duration::days(40), "ended_at": now - chrono::Duration::days(39),
            "intent": "autre intention", "connection": { "host": marker, "port": 5433, "database": "otherdb", "user": "other" },
            "exit_code": 1, "queries": ["DELETE FROM secret_thing;"],
        });
        let body = axum::body::Bytes::from(format!("{s1}\n{s2}\n"));
        // Jeton absent ou faux avec une vraie base : refus avant toute écriture.
        assert!(matches!(ingest_sql_sessions(State(state.clone()), HeaderMap::new(), body.clone()).await, Err(AppError::NotFound)));
        assert!(matches!(ingest_sql_sessions(State(state.clone()), sql_auth_headers("faux-jeton-0123456789"), body.clone()).await, Err(AppError::NotFound)));
        let first = ingest_sql_sessions(State(state.clone()), sql_auth_headers(token), body).await.unwrap().0;
        assert_eq!((first["received"].as_u64(), first["inserted"].as_u64(), first["duplicates"].as_u64()), (Some(2), Some(2), Some(0)));
        // Rejeu du même lot (mêmes UUID) : aucune duplication ni écrasement.
        let mut s1_modified = s1.clone();
        s1_modified["intent"] = json!("INTENTION ECRASEE");
        let replay = axum::body::Bytes::from(json!([s1_modified, s2]).to_string());
        let second = ingest_sql_sessions(State(state.clone()), sql_auth_headers(token), replay).await.unwrap().0;
        assert_eq!((second["inserted"].as_u64(), second["duplicates"].as_u64()), (Some(0), Some(2)));

        let list = |mut p: SqlSessionsParams| { p.host = Some(marker.clone()); async { sql_sessions_list_impl(&state, p).await.unwrap().0 } };
        let default = list(sql_params()).await;
        assert_eq!(default["total"], 1, "40 jours hors fenêtre par défaut 30 j");
        assert_eq!(default["sessions"][0]["session_id"], json!(id1.to_string()));
        let mut p = sql_params(); p.days = Some("60".into());
        let two = list(p).await;
        assert_eq!(two["total"], 2);
        assert_eq!(two["sessions"][0]["session_id"], json!(id1.to_string()));
        assert_eq!(two["sessions"][0]["query_count"], 2);
        assert_eq!(two["sessions"][0]["user"], "sales");
        assert_eq!(two["sessions"][0]["intent"], "test DAI-9998 trial_alert");
        assert_eq!(two["sessions"][1]["session_id"], json!(id2.to_string()));
        let mut p = sql_params(); p.days = Some("60".into()); p.limit = Some("1".into()); p.offset = Some("1".into());
        let page = list(p).await;
        assert_eq!(page["total"], 2);
        assert_eq!(page["sessions"].as_array().unwrap().len(), 1);
        assert_eq!(page["sessions"][0]["session_id"], json!(id2.to_string()));
        let mut p = sql_params(); p.days = Some("60".into()); p.intent = Some("TRIAL_ALERT".into());
        assert_eq!(list(p).await["total"], 1);
        let mut p = sql_params(); p.days = Some("60".into()); p.port = Some("5433".into());
        assert_eq!(list(p).await["sessions"][0]["session_id"], json!(id2.to_string()));
        let mut p = sql_params(); p.days = Some("60".into()); p.database = Some("devdb".into());
        assert_eq!(list(p).await["sessions"][0]["session_id"], json!(id1.to_string()));
        let mut p = sql_params(); p.days = Some("60".into()); p.user = Some("other".into());
        assert_eq!(list(p).await["sessions"][0]["session_id"], json!(id2.to_string()));
        let mut p = sql_params(); p.days = Some("60".into()); p.q = Some("select 2".into());
        assert_eq!(list(p).await["total"], 1);
        let mut p = sql_params(); p.days = Some("60".into()); p.q = Some("SECRET_THING".into());
        assert_eq!(list(p).await["sessions"][0]["session_id"], json!(id2.to_string()));
        let mut p = sql_params(); p.days = Some("60".into()); p.q = Some("introuvable-xyz".into());
        assert_eq!(list(p).await["total"], 0);
        let mut p = sql_params(); p.from = Some((now - chrono::Duration::minutes(150)).to_rfc3339()); p.to = Some((now - chrono::Duration::minutes(30)).to_rfc3339());
        assert_eq!(list(p).await["sessions"][0]["session_id"], json!(id1.to_string()));
        let mut p = sql_params(); p.port = Some("abc".into());
        assert!(sql_sessions_list_impl(&state, p).await.is_err());

        let detail = sql_session_detail_impl(&state, &id1.to_string()).await.unwrap().0;
        assert_eq!(detail["intent"], "test DAI-9998 trial_alert");
        assert_eq!(detail["queries"], json!([{"seq": 0, "query": "SELECT 1;"}, {"seq": 1, "query": "SELECT 2;"}]));
        assert!(matches!(sql_session_detail_impl(&state, &Uuid::new_v4().to_string()).await, Err(AppError::NotFound)));
        assert!(matches!(sql_session_detail_impl(&state, "pas-un-uuid").await, Err(AppError::NotFound)));
        sqlx::query("DELETE FROM board.sql_session WHERE host = $1").bind(&marker).execute(&pool).await.ok();
    }

    #[test]
    fn fenetre_saute_les_jours_feries() {
        // lundi 28/12/2026 : le vendredi 25/12 (Noël) est sauté
        assert_eq!(week_days(d("2026-12-28")), vec![d("2026-12-21"), d("2026-12-22"), d("2026-12-23"), d("2026-12-24"), d("2026-12-28")]);
        // mardi 05/01/2027 : le vendredi 01/01 est sauté
        assert_eq!(week_days(d("2027-01-05")), vec![d("2026-12-29"), d("2026-12-30"), d("2026-12-31"), d("2027-01-04"), d("2027-01-05")]);
    }

    #[test]
    fn liste_des_feries_identique_a_la_table_sql() {
        let sql = include_str!("../../board-db/0001_board.sql");
        let bloc = &sql[sql.find("INSERT INTO board.holiday").unwrap()..];
        let bloc = &bloc[..bloc.find(';').unwrap()];
        let mut sql_days: Vec<&str> = bloc.split('\'').filter(|t| t.len() == 10 && t.as_bytes()[4] == b'-').collect();
        sql_days.sort();
        let mut rust_days: Vec<&str> = FERIES.to_vec();
        rust_days.sort();
        assert_eq!(rust_days, sql_days);
    }

    #[tokio::test]
    async fn cors_accepte_deux_origines_et_refuse_les_autres() {
        use axum::{body::Body, http::Request};
        use tower::ServiceExt;
        async fn origine_renvoyee(origin: &str) -> Option<String> {
            let app = router_with(BoardState { pool: None, ingest_token: None }).with_state(PgPool::connect_lazy("postgres://x@127.0.0.1:1/x").unwrap());
            let req = Request::builder().uri("/board/epics").header("origin", origin).body(Body::empty()).unwrap();
            let resp = app.oneshot(req).await.unwrap();
            resp.headers().get("access-control-allow-origin").map(|v| v.to_str().unwrap().to_string())
        }
        assert_eq!(origine_renvoyee("https://job-dashboard.chetana.fr").await.as_deref(), Some("https://job-dashboard.chetana.fr"));
        assert_eq!(origine_renvoyee("http://localhost:5173").await.as_deref(), Some("http://localhost:5173"));
        assert_eq!(origine_renvoyee("https://evil.example").await, None);
        assert_eq!(origine_renvoyee("http://localhost:5174").await, None);
    }

    #[tokio::test]
    async fn cors_preflight_annonce_get_seul_et_les_deux_en_tetes_autorises() {
        use axum::{body::Body, http::Request};
        use tower::ServiceExt;
        let app = router_with(BoardState { pool: None, ingest_token: None }).with_state(PgPool::connect_lazy("postgres://x@127.0.0.1:1/x").unwrap());
        let req = Request::builder()
            .method("OPTIONS")
            .uri("/board/epics")
            .header("origin", "https://job-dashboard.chetana.fr")
            .header("access-control-request-method", "POST")
            .header("access-control-request-headers", "authorization,content-type")
            .body(Body::empty())
            .unwrap();
        let resp = app.oneshot(req).await.unwrap();
        let h = |n: &str| resp.headers().get(n).map(|v| v.to_str().unwrap().to_ascii_lowercase());
        assert_eq!(h("access-control-allow-methods").as_deref(), Some("get"), "seule la lecture est autorisée depuis le navigateur");
        let mut en_tetes: Vec<String> = h("access-control-allow-headers").unwrap().split(',').map(|x| x.trim().to_string()).collect();
        en_tetes.sort();
        assert_eq!(en_tetes, vec!["authorization", "content-type"]);
    }
}
