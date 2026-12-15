//! Vue par epic de job-dashboard : schéma `board` de la base `chef`, rôle dédié `board_app` (BOARD_DATABASE_URL).
//! Écriture : `POST /board/ingest`, jeton dédié BOARD_INGEST_TOKEN (distinct de RUNS_WRITE_TOKEN), métadonnées validées une à une.
//! Lecture : `GET /board/epics` et `GET /board/week`, JWT Logto + liste blanche uniquement (jamais le jeton machine). Sans configuration → 404.

use axum::{
    extract::{DefaultBodyLimit, State},
    http::{header, HeaderMap, HeaderValue, Method},
    routing::{get, post},
    Json, Router,
};
use chrono::{DateTime, Datelike, NaiveDate, TimeZone, Utc, Weekday};
use chrono_tz::Europe::Paris;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use sqlx::{postgres::PgPoolOptions, PgPool};
use tower_http::cors::{AllowHeaders, CorsLayer};
use std::{
    sync::Mutex,
    time::{Duration, Instant},
};

use crate::error::AppError;
use crate::routes::runs::token_ok;

pub const MAX_BODY: usize = 1024 * 1024;
const MAX_ROWS: usize = 5000;
const CACHE_TTL: Duration = Duration::from_secs(10);

#[derive(Clone)]
pub struct BoardState {
    pool: Option<PgPool>,
    ingest_token: Option<String>,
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
        .route("/board/ingest", post(ingest).layer(DefaultBodyLimit::max(MAX_BODY)))
        .layer(cors)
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
    /// accountId Jira de l'auteur du changement (jamais son nom). Absent = non relu.
    #[serde(default)]
    author: Option<String>,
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
    let total = p.epics.len() + p.tickets.len() + p.ticket_events.len() + p.epic_days.len() + p.mrs.len() + p.items.len() + p.decisions.len();
    if [p.epics.len(), p.tickets.len(), p.ticket_events.len(), p.epic_days.len(), p.mrs.len(), p.items.len(), p.decisions.len()].iter().any(|n| *n > MAX_ROWS) {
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
    }
    for e in &mut p.ticket_events {
        if !ticket_key(&e.ticket_key) || e.from_status.is_empty() || e.to_status.is_empty() {
            return err("transition invalide");
        }
        e.from_status = clip(&e.from_status, 40);
        e.to_status = clip(&e.to_status, 40);
        if e.author.as_deref().is_some_and(|a| a.is_empty() || a.len() > 80 || !a.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, ':' | '_' | '-'))) {
            return err("author invalide (accountId : 1 à 80 caractères [A-Za-z0-9:_-])");
        }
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
    let rows = json!({
        "epics": p.epics, "tickets": p.tickets, "events": p.ticket_events, "days": p.epic_days,
        "mrs": p.mrs, "items": p.items, "decisions": p.decisions,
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

const SQL_TICKETS: &str = "INSERT INTO board.ticket (ticket_key, epic_key, status, created_on, status_changed_at, history_since, observed_at, origin)
    SELECT ticket_key, epic_key, status, created_on, status_changed_at, history_since, observed_at, origin
    FROM jsonb_to_recordset($1::jsonb) AS x(ticket_key text, epic_key text, status text, created_on date, status_changed_at timestamptz, history_since date, observed_at timestamptz, origin text)
    ON CONFLICT (ticket_key) DO UPDATE SET
        epic_key = COALESCE(EXCLUDED.epic_key, board.ticket.epic_key), status = EXCLUDED.status,
        created_on = COALESCE(EXCLUDED.created_on, board.ticket.created_on),
        status_changed_at = COALESCE(EXCLUDED.status_changed_at, board.ticket.status_changed_at),
        history_since = COALESCE(EXCLUDED.history_since, board.ticket.history_since),
        observed_at = EXCLUDED.observed_at, origin = EXCLUDED.origin";

// Un lot peut répéter la même clé (ticket, instant, arrivée) : DISTINCT ON garde l'occurrence qui porte un auteur, sinon ON CONFLICT DO UPDATE refuserait tout le lot.
// Une transition déjà là n'est jamais modifiée, sauf pour y poser l'auteur quand il manquait (rattrapage) ; un auteur connu n'est jamais écrasé.
const SQL_EVENTS: &str = "INSERT INTO board.ticket_status_event (ticket_key, at, from_status, to_status, author)
    SELECT DISTINCT ON (ticket_key, at, to_status) ticket_key, at, from_status, to_status, author FROM jsonb_to_recordset($1::jsonb) AS x(ticket_key text, at timestamptz, from_status text, to_status text, author text)
    ORDER BY ticket_key, at, to_status, (author IS NULL), author, from_status
    ON CONFLICT (ticket_key, at, to_status) DO UPDATE SET author = EXCLUDED.author WHERE board.ticket_status_event.author IS NULL AND EXCLUDED.author IS NOT NULL";

// Une mesure n'est jamais écrasée par une reconstruction ou un import.
const SQL_DAYS: &str = "INSERT INTO board.epic_day (day, epic_key, source, counts)
    SELECT day, epic_key, source, counts FROM jsonb_to_recordset($1::jsonb) AS x(day date, epic_key text, source text, counts jsonb)
    ON CONFLICT (day, epic_key) DO UPDATE SET source = EXCLUDED.source, counts = EXCLUDED.counts
    WHERE board.epic_day.source <> 'mesure' OR EXCLUDED.source = 'mesure'";

// Historique par empreinte : une ligne n'est ajoutée que si l'état observé a changé depuis la dernière.
const SQL_MRS: &str = "WITH n AS (
        SELECT x.*, md5(concat_ws('|', state, head_sha, pipeline, draft, approved, threads_open, threads_to_handle, versions, ticket_key, waiting_role, waiting_since, merged_at)) AS fp
        FROM jsonb_to_recordset($1::jsonb) AS x(mr_iid int, observed_at timestamptz, state text, head_sha text, pipeline text, draft boolean, approved boolean,
             threads_open int, threads_to_handle int, versions int, ticket_key text, waiting_role text, waiting_since timestamptz, merged_at timestamptz))
    INSERT INTO board.mr_state (mr_iid, observed_at, state, head_sha, pipeline, draft, approved, threads_open, threads_to_handle, versions, ticket_key, waiting_role, waiting_since, merged_at, fingerprint)
    SELECT mr_iid, observed_at, state, head_sha, pipeline, draft, approved, threads_open, threads_to_handle, versions, ticket_key, waiting_role, waiting_since, merged_at, fp FROM n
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
    sqlx::query(SQL_DAYS).bind(&c.rows["days"]).execute(&mut *tx).await?;
    sqlx::query(SQL_MRS).bind(&c.rows["mrs"]).execute(&mut *tx).await?;
    sqlx::query(SQL_ITEMS).bind(&c.rows["items"]).execute(&mut *tx).await?;
    sqlx::query(SQL_DECISIONS).bind(&c.rows["decisions"]).execute(&mut *tx).await?;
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

// Retour de fond (même règle que la vue SQL board.alertes_retours, 0002_alerte_retours.sql, source de vérité) : transition vers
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

pub fn assemble_week(days: &[NaiveDate], events: &[WeekEvent], mrs: &[WeekMr], decisions: &[WeekDecision], titles: &Map<String, Value>) -> Value {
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
            "lines": ls.iter().map(|((_, t), cells)| json!({ "ticket": t, "cells": cells })).collect::<Vec<_>>(),
        }));
    }
    json!({
        "days": days.iter().map(|d| json!({ "date": d.to_string(), "label": format!("{} {:02}/{:02}", JOURS[d.weekday().num_days_from_monday() as usize], d.day(), d.month()) })).collect::<Vec<_>>(),
        "rows": rows,
    })
}

const SQL_WEEK_EVENTS: &str = "SELECT e.ticket_key, t.epic_key, e.at, e.from_status, e.to_status, e.author
    FROM board.ticket_status_event e LEFT JOIN board.ticket t USING (ticket_key) WHERE e.at >= $1 ORDER BY e.at";
// MR touchées par la fenêtre, avec tout leur historique (la comparaison de versions a besoin de la ligne précédente).
const SQL_WEEK_MRS: &str = "SELECT m.id, m.mr_iid, m.observed_at, m.state, m.versions, m.ticket_key, t.epic_key, m.merged_at
    FROM board.mr_state m LEFT JOIN board.ticket t USING (ticket_key)
    WHERE m.mr_iid IN (SELECT mr_iid FROM board.mr_state WHERE observed_at >= $1 OR merged_at >= $1) ORDER BY m.mr_iid, m.id";
const SQL_WEEK_DECISIONS: &str = "SELECT DISTINCT ON (decided_on, sujet, epic_key) decided_on, item_no, sujet, statut, epic_key
    FROM board.decision WHERE decided_on >= $1::date ORDER BY decided_on, sujet, epic_key, line_hash";
const SQL_WEEK_META: &str = "SELECT jsonb_build_object(
    'titles', coalesce((SELECT jsonb_object_agg(epic_key, title) FROM board.epic WHERE title IS NOT NULL), '{}'::jsonb),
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
    let mut v = assemble_week(&days, &events, &mrs, &decisions, &titles);
    v["schema_version"] = json!(1);
    v["sources"] = meta["sources"].clone();
    v["alerts"] = meta["alerts"].clone();
    *week_cache().lock().unwrap() = Some((Instant::now(), v.clone()));
    Ok(Json(with_server_time(v)))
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
        let v = assemble_week(&days, &ev, &[], &[], &Map::new());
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
        let back = |e: WeekEvent| assemble_week(&days, &[e], &[], &[], &Map::new())["rows"][0]["lines"][0]["cells"][3]["transitions"][0]["back"].clone();
        assert_eq!(RETOUR_AUTEUR, "622f32ff6a682400696f866a", "accountId de Matthieu : identique à 0002_alerte_retours.sql et build-semaine.py");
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
    fn auteur_de_transition_accepte_un_account_id_et_refuse_le_reste() {
        let ev = |a: Value| base(json!({ "ticket_events": [{ "ticket_key": "DAI-1", "at": "2026-12-14T10:00:00Z", "from_status": "Livré (Dev)", "to_status": "Retour recette", "author": a }] }));
        assert!(validate(&ev(json!("622f32ff6a682400696f866a"))).is_ok());
        assert!(validate(&ev(json!("712020:5bc3cd2a-59bd-4fda-80e2-977d408b9f58"))).is_ok());
        assert!(validate(&ev(json!(null))).is_ok());
        assert!(validate(&ev(json!("Matthieu Blot"))).is_err(), "un nom n'est pas un accountId");
        assert!(validate(&ev(json!(""))).is_err());
        assert!(validate(&ev(json!("a".repeat(81)))).is_err());
        assert!(validate(&ev(json!("a".repeat(80)))).is_ok(), "80 caractères = limite acceptée");
        assert!(validate(&ev(json!("a_b"))).is_ok(), "underscore accepté");
        assert!(validate(&ev(json!("ABC"))).is_ok(), "majuscules acceptées");
        let qm = format!("qm:{}:{}", "5bc3cd2a-59bd-4fda-80e2-977d408b9f58", "0123abcd-59bd-4fda-80e2-977d408b9f58");
        assert!(validate(&ev(json!(qm))).is_ok(), "forme qm:uuid:uuid");
        assert!(validate(&ev(json!("é0123"))).is_err(), "accent refusé");
        assert!(validate(&ev(json!("a b"))).is_err(), "espace refusé");
        assert!(validate(&ev(json!("a.b"))).is_err(), "point refusé");
        assert!(validate(&ev(json!("a@b"))).is_err(), "arobase refusé");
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
        let v = assemble_week(&days, &[], &mrs, &[], &Map::new());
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
        let v = assemble_week(&days, &[], &[], &dec, &Map::new());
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
        let v = assemble_week(&days, &ev, &[], &[], &titles);
        let keys: Vec<Value> = v["rows"].as_array().unwrap().iter().map(|r| r["epic_key"].clone()).collect();
        assert_eq!(keys, vec![json!("DAI-1346"), json!("DAI-1460"), Value::Null]);
        assert_eq!(v["rows"][0]["title"], "Fichiers");
    }

    #[test]
    fn jours_serialises_en_iso_et_etiquette_francaise() {
        let days = week_days(d("2026-12-14"));
        let v = assemble_week(&days, &[], &[], &[], &Map::new());
        assert_eq!(v["days"][0], json!({ "date": "2026-12-08", "label": "mar. 08/12" }));
        assert_eq!(v["days"].as_array().unwrap().len(), 5);
        assert_eq!(v["rows"].as_array().unwrap().len(), 0);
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
