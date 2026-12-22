//! duo-routine : sous-routeur `/duo`, protégé par un JWT Logto de l'audience dédiée (`DUO_LOGTO_AUDIENCE`)
//! et une liste blanche par personne (`DUO_CHETANA_SUB` / `DUO_LYS_SUB`, repli e-mail optionnel).
//! Le garde est un `route_layer` : toute route ajoutée ici est protégée d'office.

use axum::{
    extract::{Query, Request, State},
    http::{header, HeaderValue, Method},
    middleware::{from_fn_with_state, Next},
    response::Response,
    routing::{get, patch, post},
    Extension, Json, Router,
};
use chrono::{DateTime, NaiveDate, TimeZone, Utc};
use chrono_tz::Europe::Paris;
use serde::{Deserialize, Serialize};
use sqlx::{FromRow, PgPool};
use std::{
    collections::BTreeSet,
    sync::Arc,
};
use tower_http::cors::{AllowHeaders, CorsLayer};

use crate::auth::{self, Authenticator, Claims};
use crate::error::AppError;

pub const MIN_TARGET: i32 = 5;
pub const MAX_TARGET_CHETANA: i32 = 500;
pub const MAX_TARGET_LYS: i32 = 600;
pub const TARGET_STEP: i32 = 5;
pub const MIN_VALUE: i32 = 1;
pub const MAX_VALUE: i32 = 999;
pub const TIMEZONE: &str = "Europe/Paris";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Person {
    Chetana,
    Lys,
}

impl Person {
    pub fn as_str(self) -> &'static str {
        match self {
            Person::Chetana => "chetana",
            Person::Lys => "lys",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "chetana" => Some(Person::Chetana),
            "lys" => Some(Person::Lys),
            _ => None,
        }
    }

    pub fn max_target(self) -> i32 {
        match self {
            Person::Chetana => MAX_TARGET_CHETANA,
            Person::Lys => MAX_TARGET_LYS,
        }
    }
}

// ── Liste blanche / identification ──────────────────────────────────────────

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DuoAccess {
    chetana_subs: Vec<String>,
    lys_subs: Vec<String>,
    chetana_emails: Vec<String>,
    lys_emails: Vec<String>,
}

fn split_list(raw: &str, lowercase: bool) -> Vec<String> {
    raw.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| if lowercase { s.to_lowercase() } else { s.to_string() })
        .collect()
}

impl DuoAccess {
    pub fn from_env() -> Self {
        Self::from_values(
            &std::env::var("DUO_CHETANA_SUB").unwrap_or_default(),
            &std::env::var("DUO_LYS_SUB").unwrap_or_default(),
            &std::env::var("DUO_CHETANA_EMAIL").unwrap_or_default(),
            &std::env::var("DUO_LYS_EMAIL").unwrap_or_default(),
        )
    }

    pub fn from_values(chetana_sub: &str, lys_sub: &str, chetana_email: &str, lys_email: &str) -> Self {
        DuoAccess {
            chetana_subs: split_list(chetana_sub, false),
            lys_subs: split_list(lys_sub, false),
            chetana_emails: split_list(chetana_email, true),
            lys_emails: split_list(lys_email, true),
        }
    }

    /// Associe les claims à une personne (`chetana` ou `lys`). Le `sub` prime sur l'e-mail ;
    /// rien de configuré, valeur inconnue ou présente dans les deux listes → refus (`None`).
    pub fn identify(&self, claims: &Claims) -> Option<Person> {
        let sub = claims.sub.trim();
        if !sub.is_empty() {
            let is_chetana = self.chetana_subs.iter().any(|s| s == sub);
            let is_lys = self.lys_subs.iter().any(|s| s == sub);
            match (is_chetana, is_lys) {
                (true, false) => return Some(Person::Chetana),
                (false, true) => return Some(Person::Lys),
                (true, true) => return None,
                (false, false) => {}
            }
        }
        let email = claims.email.as_deref().map(|e| e.trim().to_lowercase()).filter(|e| !e.is_empty())?;
        let is_chetana = self.chetana_emails.iter().any(|e| e == &email);
        let is_lys = self.lys_emails.iter().any(|e| e == &email);
        match (is_chetana, is_lys) {
            (true, false) => Some(Person::Chetana),
            (false, true) => Some(Person::Lys),
            _ => None,
        }
    }
}

#[derive(Clone)]
struct DuoAuth {
    authenticator: Option<Arc<Authenticator>>,
    access: Arc<DuoAccess>,
}

pub fn router() -> Router<PgPool> {
    router_with(auth::authenticator_duo(), Arc::new(DuoAccess::from_env()))
}

fn router_with(authenticator: Option<Arc<Authenticator>>, access: Arc<DuoAccess>) -> Router<PgPool> {
    let cors = CorsLayer::new()
        .allow_origin([
            HeaderValue::from_static("https://duo.chetana.fr"),
            HeaderValue::from_static("http://localhost:5173"),
            HeaderValue::from_static("http://127.0.0.1:5173"),
        ])
        .allow_methods([Method::GET, Method::POST, Method::PATCH, Method::DELETE])
        .allow_headers(AllowHeaders::list([header::AUTHORIZATION, header::CONTENT_TYPE]));
    Router::new()
        .route("/duo/state", get(get_state))
        .route("/duo/validate", post(validate).delete(delete_validation))
        .route("/duo/settings", patch(update_settings))
        .route_layer(from_fn_with_state(DuoAuth { authenticator, access }, guard))
        // CORS à l'extérieur du garde : un préflight n'a pas d'Authorization.
        .layer(cors)
}

async fn guard(State(a): State<DuoAuth>, mut req: Request, next: Next) -> Result<Response, AppError> {
    let token = auth::bearer(req.headers()).ok_or(AppError::Unauthorized)?;
    let authenticator = a.authenticator.as_ref().ok_or(AppError::Unauthorized)?;
    let claims = authenticator.validate(token).await.map_err(|e| {
        tracing::debug!("duo: jeton refusé: {e}");
        AppError::Unauthorized
    })?;
    let Some(person) = a.access.identify(&claims) else {
        tracing::warn!("duo: sub hors liste blanche: {}", claims.sub);
        return Err(AppError::Forbidden);
    };
    req.extensions_mut().insert(person);
    Ok(next.run(req).await)
}

// ── Bornes et validation ────────────────────────────────────────────────────

pub fn validate_target(person: Person, target: i32) -> Result<i32, String> {
    let max = person.max_target();
    if !(MIN_TARGET..=max).contains(&target) {
        return Err(format!("target hors bornes ({MIN_TARGET}..{max})"));
    }
    if target % TARGET_STEP != 0 {
        return Err(format!("target doit être un multiple de {TARGET_STEP}"));
    }
    Ok(target)
}

pub fn validate_value(value: i32) -> Result<i32, String> {
    if !(MIN_VALUE..=MAX_VALUE).contains(&value) {
        return Err(format!("value hors bornes ({MIN_VALUE}..{MAX_VALUE})"));
    }
    Ok(value)
}

// ── Mois et fuseau ──────────────────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MonthRange {
    pub key: String,
    pub start: NaiveDate,
    pub end: NaiveDate,
}

/// `YYYY-MM` strict (année sur 4 chiffres, mois 01..12) → bornes inclusives du mois.
pub fn parse_month(s: &str) -> Result<MonthRange, String> {
    let b = s.as_bytes();
    if b.len() != 7
        || b[4] != b'-'
        || !b[..4].iter().all(|c| c.is_ascii_digit())
        || !b[5..].iter().all(|c| c.is_ascii_digit())
    {
        return Err("month invalide (format attendu AAAA-MM)".to_string());
    }
    let year: i32 = s[..4].parse().map_err(|_| "month invalide".to_string())?;
    let month: u32 = s[5..].parse().map_err(|_| "month invalide".to_string())?;
    let start = NaiveDate::from_ymd_opt(year, month, 1).ok_or_else(|| "month invalide".to_string())?;
    let (next_year, next_month) = if month == 12 { (year + 1, 1) } else { (year, month + 1) };
    let next = NaiveDate::from_ymd_opt(next_year, next_month, 1).ok_or_else(|| "month invalide".to_string())?;
    let end = next.pred_opt().ok_or_else(|| "month invalide".to_string())?;
    Ok(MonthRange { key: s.to_string(), start, end })
}

pub fn month_of(day: NaiveDate) -> MonthRange {
    let key = day.format("%Y-%m").to_string();
    match parse_month(&key) {
        Ok(range) => range,
        Err(_) => MonthRange { key, start: day, end: day },
    }
}

/// Date civile à Paris pour un instant UTC (gère été UTC+2 / hiver UTC+1).
pub fn paris_date(dt: DateTime<Utc>) -> NaiveDate {
    dt.with_timezone(&Paris).date_naive()
}

pub fn paris_today() -> NaiveDate {
    paris_date(Utc::now())
}

// ── Modèle de réponse ───────────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProfileOut {
    pub person: String,
    pub name: String,
    pub exercise: String,
    pub unit: String,
    pub target: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProfilesOut {
    pub chetana: ProfileOut,
    pub lys: ProfileOut,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CompletionOut {
    pub value: i32,
    pub goal: i32,
    pub completed_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TodayCompletions {
    pub chetana: Option<CompletionOut>,
    pub lys: Option<CompletionOut>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct StreaksOut {
    pub chetana: i32,
    pub lys: i32,
    pub duo: i32,
    pub best_duo: i32,
    pub best_chetana: i32,
    pub best_lys: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DayOut {
    pub day: String,
    pub chetana: bool,
    pub lys: bool,
    pub both: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct StateOut {
    pub me: String,
    pub today: String,
    pub timezone: String,
    pub profiles: ProfilesOut,
    pub today_completions: TodayCompletions,
    pub streaks: StreaksOut,
    pub month: String,
    pub days: Vec<DayOut>,
}

// ── Lignes SQL ──────────────────────────────────────────────────────────────

#[derive(Debug, Clone, FromRow)]
struct ProfileRow {
    person: String,
    name: String,
    exercise: String,
    unit: String,
    target: i32,
}

#[derive(Debug, Clone, FromRow)]
struct CompletionRow {
    day: NaiveDate,
    person: String,
    value: i32,
    goal: i32,
    completed_at: DateTime<Utc>,
}

#[derive(Debug, Clone, FromRow)]
struct DayPersonRow {
    day: NaiveDate,
    person: String,
}

// ── Calculs purs ────────────────────────────────────────────────────────────

/// Série courante arrêtée à `today` : si aujourd'hui est validé, on compte depuis aujourd'hui ;
/// sinon la série reste vivante jusqu'à la fin de journée et on compte depuis hier.
pub fn current_streak(days: &BTreeSet<NaiveDate>, today: NaiveDate) -> i32 {
    let mut cursor = if days.contains(&today) {
        today
    } else {
        match today.pred_opt() {
            Some(yesterday) => yesterday,
            None => return 0,
        }
    };
    let mut count = 0;
    loop {
        if !days.contains(&cursor) {
            break;
        }
        count += 1;
        cursor = match cursor.pred_opt() {
            Some(prev) => prev,
            None => break,
        };
    }
    count
}

/// Plus longue suite de jours consécutifs, toutes périodes confondues.
pub fn best_streak(days: &BTreeSet<NaiveDate>) -> i32 {
    let mut best = 0;
    let mut current = 0;
    let mut prev: Option<NaiveDate> = None;
    for &day in days {
        current = match prev {
            Some(p) if p.succ_opt() == Some(day) => current + 1,
            _ => 1,
        };
        if current > best {
            best = current;
        }
        prev = Some(day);
    }
    best
}

pub fn month_days(month: &MonthRange, rows: &[CompletionRow]) -> Vec<DayOut> {
    let mut chetana_days = BTreeSet::new();
    let mut lys_days = BTreeSet::new();
    for r in rows {
        if r.day < month.start || r.day > month.end {
            continue;
        }
        match Person::parse(&r.person) {
            Some(Person::Chetana) => {
                chetana_days.insert(r.day);
            }
            Some(Person::Lys) => {
                lys_days.insert(r.day);
            }
            None => {}
        }
    }
    let all_days: BTreeSet<NaiveDate> = chetana_days.union(&lys_days).copied().collect();
    all_days
        .into_iter()
        .map(|day| {
            let chetana = chetana_days.contains(&day);
            let lys = lys_days.contains(&day);
            DayOut { day: day.format("%Y-%m-%d").to_string(), chetana, lys, both: chetana && lys }
        })
        .collect()
}

pub fn today_completions(rows: &[CompletionRow]) -> TodayCompletions {
    let find = |person: Person| {
        rows.iter()
            .find(|r| Person::parse(&r.person) == Some(person))
            .map(|r| CompletionOut { value: r.value, goal: r.goal, completed_at: r.completed_at })
    };
    TodayCompletions { chetana: find(Person::Chetana), lys: find(Person::Lys) }
}

pub fn streaks_from_days(all_days: &[(NaiveDate, Person)], today: NaiveDate) -> StreaksOut {
    let mut chetana_days = BTreeSet::new();
    let mut lys_days = BTreeSet::new();
    for &(day, person) in all_days {
        match person {
            Person::Chetana => {
                chetana_days.insert(day);
            }
            Person::Lys => {
                lys_days.insert(day);
            }
        }
    }
    let duo_days: BTreeSet<NaiveDate> = chetana_days.intersection(&lys_days).copied().collect();
    StreaksOut {
        chetana: current_streak(&chetana_days, today),
        lys: current_streak(&lys_days, today),
        duo: current_streak(&duo_days, today),
        best_duo: best_streak(&duo_days),
        best_chetana: best_streak(&chetana_days),
        best_lys: best_streak(&lys_days),
    }
}

#[allow(clippy::too_many_arguments)]
pub fn build_state(
    me: Person,
    today: NaiveDate,
    month: &MonthRange,
    profiles: ProfilesOut,
    month_rows: &[CompletionRow],
    today_rows: &[CompletionRow],
    all_days: &[(NaiveDate, Person)],
) -> StateOut {
    StateOut {
        me: me.as_str().to_string(),
        today: today.format("%Y-%m-%d").to_string(),
        timezone: TIMEZONE.to_string(),
        profiles,
        today_completions: today_completions(today_rows),
        streaks: streaks_from_days(all_days, today),
        month: month.key.clone(),
        days: month_days(month, month_rows),
    }
}

// ── Chargement DB ───────────────────────────────────────────────────────────

async fn load_profiles(pool: &PgPool) -> Result<ProfilesOut, AppError> {
    let rows: Vec<ProfileRow> = sqlx::query_as(
        "SELECT person, name, exercise, unit, target FROM duo_routine.profile WHERE person IN ('chetana', 'lys')",
    )
    .fetch_all(pool)
    .await?;
    let to_out = |r: &ProfileRow| ProfileOut {
        person: r.person.clone(),
        name: r.name.clone(),
        exercise: r.exercise.clone(),
        unit: r.unit.clone(),
        target: r.target,
    };
    let chetana = rows
        .iter()
        .find(|r| r.person == "chetana")
        .map(to_out)
        .ok_or(AppError::Db(sqlx::Error::RowNotFound))?;
    let lys = rows
        .iter()
        .find(|r| r.person == "lys")
        .map(to_out)
        .ok_or(AppError::Db(sqlx::Error::RowNotFound))?;
    Ok(ProfilesOut { chetana, lys })
}

async fn load_state(pool: &PgPool, me: Person, today: NaiveDate, month: &MonthRange) -> Result<StateOut, AppError> {
    let profiles = load_profiles(pool).await?;
    let month_rows: Vec<CompletionRow> = sqlx::query_as(
        "SELECT day, person, value, goal, completed_at FROM duo_routine.completion WHERE day >= $1 AND day <= $2 ORDER BY day, person",
    )
    .bind(month.start)
    .bind(month.end)
    .fetch_all(pool)
    .await?;
    let today_rows: Vec<CompletionRow> = sqlx::query_as(
        "SELECT day, person, value, goal, completed_at FROM duo_routine.completion WHERE day = $1 ORDER BY person",
    )
    .bind(today)
    .fetch_all(pool)
    .await?;
    let all_rows: Vec<DayPersonRow> = sqlx::query_as(
        "SELECT day, person FROM duo_routine.completion ORDER BY day, person",
    )
    .fetch_all(pool)
    .await?;
    let all_days: Vec<(NaiveDate, Person)> = all_rows
        .iter()
        .filter_map(|r| Person::parse(&r.person).map(|p| (r.day, p)))
        .collect();
    Ok(build_state(me, today, month, profiles, &month_rows, &today_rows, &all_days))
}

// ── Handlers ────────────────────────────────────────────────────────────────

#[derive(Debug, Deserialize, Default)]
struct StateQuery {
    #[serde(default)]
    month: Option<String>,
}

async fn get_state(
    State(pool): State<PgPool>,
    Extension(me): Extension<Person>,
    Query(q): Query<StateQuery>,
) -> Result<Json<StateOut>, AppError> {
    let today = paris_today();
    let month = match q.month.as_deref() {
        Some(m) => parse_month(m).map_err(AppError::Validation)?,
        None => month_of(today),
    };
    Ok(Json(load_state(&pool, me, today, &month).await?))
}

#[derive(Debug, Deserialize)]
struct ValidateBody {
    #[serde(default)]
    value: Option<i32>,
}

async fn validate(
    State(pool): State<PgPool>,
    Extension(me): Extension<Person>,
    Json(body): Json<ValidateBody>,
) -> Result<Json<StateOut>, AppError> {
    let today = paris_today();
    let target: i32 = sqlx::query_as::<_, (i32,)>("SELECT target FROM duo_routine.profile WHERE person = $1")
        .bind(me.as_str())
        .fetch_optional(&pool)
        .await?
        .ok_or(AppError::Db(sqlx::Error::RowNotFound))?
        .0;
    let value = match body.value {
        Some(v) => validate_value(v).map_err(AppError::Validation)?,
        None => validate_value(target).map_err(AppError::Validation)?,
    };
    sqlx::query(
        "INSERT INTO duo_routine.completion (day, person, value, goal, completed_at) VALUES ($1, $2, $3, $4, now()) \
         ON CONFLICT (day, person) DO UPDATE SET value = EXCLUDED.value, goal = EXCLUDED.goal, completed_at = now()",
    )
    .bind(today)
    .bind(me.as_str())
    .bind(value)
    .bind(target)
    .execute(&pool)
    .await?;
    let month = month_of(today);
    Ok(Json(load_state(&pool, me, today, &month).await?))
}

async fn delete_validation(
    State(pool): State<PgPool>,
    Extension(me): Extension<Person>,
) -> Result<Json<StateOut>, AppError> {
    let today = paris_today();
    sqlx::query("DELETE FROM duo_routine.completion WHERE day = $1 AND person = $2")
        .bind(today)
        .bind(me.as_str())
        .execute(&pool)
        .await?;
    let month = month_of(today);
    Ok(Json(load_state(&pool, me, today, &month).await?))
}

#[derive(Debug, Deserialize)]
struct SettingsBody {
    target: i32,
}

async fn update_settings(
    State(pool): State<PgPool>,
    Extension(me): Extension<Person>,
    Json(body): Json<SettingsBody>,
) -> Result<Json<StateOut>, AppError> {
    let target = validate_target(me, body.target).map_err(AppError::Validation)?;
    let result = sqlx::query("UPDATE duo_routine.profile SET target = $2, updated_at = now() WHERE person = $1")
        .bind(me.as_str())
        .bind(target)
        .execute(&pool)
        .await?;
    if result.rows_affected() == 0 {
        return Err(AppError::Db(sqlx::Error::RowNotFound));
    }
    let today = paris_today();
    let month = month_of(today);
    Ok(Json(load_state(&pool, me, today, &month).await?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;
    use serde_json::json;

    fn d(s: &str) -> NaiveDate {
        NaiveDate::parse_from_str(s, "%Y-%m-%d").unwrap()
    }

    fn claims(sub: &str, email: Option<&str>) -> Claims {
        Claims { sub: sub.to_string(), email: email.map(String::from) }
    }

    fn profiles() -> ProfilesOut {
        ProfilesOut {
            chetana: ProfileOut {
                person: "chetana".into(),
                name: "Chetana".into(),
                exercise: "pushups".into(),
                unit: "reps".into(),
                target: 20,
            },
            lys: ProfileOut {
                person: "lys".into(),
                name: "Lys".into(),
                exercise: "plank".into(),
                unit: "seconds".into(),
                target: 20,
            },
        }
    }

    fn row(day: &str, person: &str, value: i32, goal: i32) -> CompletionRow {
        CompletionRow {
            day: d(day),
            person: person.into(),
            value,
            goal,
            completed_at: Utc.with_ymd_and_hms(2026, 12, 22, 8, 5, 0).unwrap(),
        }
    }

    // ── mapping sub → personne ──

    #[test]
    fn identifie_par_sub_chetana_ou_lys() {
        let access = DuoAccess::from_values("sub-chetana", "sub-lys", "", "");
        assert_eq!(access.identify(&claims("sub-chetana", None)), Some(Person::Chetana));
        assert_eq!(access.identify(&claims("sub-lys", None)), Some(Person::Lys));
        assert_eq!(access.identify(&claims("sub-inconnu", None)), None);
        assert_eq!(access.identify(&claims("", None)), None);
    }

    #[test]
    fn accepte_des_listes_separees_par_virgules() {
        let access = DuoAccess::from_values("sub-c1, sub-c2", "sub-l1", "", "");
        assert_eq!(access.identify(&claims("sub-c2", None)), Some(Person::Chetana));
        assert_eq!(access.identify(&claims("sub-l1", None)), Some(Person::Lys));
        assert_eq!(access.identify(&claims("sub-c1", Some("autre@example.com"))), Some(Person::Chetana));
    }

    #[test]
    fn repli_email_si_sub_non_reconnu_et_email_present() {
        let access = DuoAccess::from_values("sub-chetana", "sub-lys", "Chetana@Example.com", "lys@example.com");
        assert_eq!(access.identify(&claims("autre", Some("chetana@example.com"))), Some(Person::Chetana));
        assert_eq!(access.identify(&claims("autre", Some(" LYS@example.com "))), Some(Person::Lys));
        assert_eq!(access.identify(&claims("autre", Some("intrus@example.com"))), None);
        assert_eq!(access.identify(&claims("autre", None)), None);
        // Le sub configuré prime sur l'e-mail.
        assert_eq!(access.identify(&claims("sub-lys", Some("chetana@example.com"))), Some(Person::Lys));
    }

    #[test]
    fn rien_de_configure_refuse_tout() {
        let access = DuoAccess::from_values("", " , ", "", "");
        assert_eq!(access.identify(&claims("sub-chetana", Some("chetana@example.com"))), None);
        assert_eq!(access.identify(&claims("", None)), None);
        assert_eq!(DuoAccess::default().identify(&claims("u1", Some("a@b.c"))), None);
    }

    #[test]
    fn configuration_ambigue_refuse() {
        let access = DuoAccess::from_values("meme-sub", "meme-sub", "meme@example.com", "meme@example.com");
        assert_eq!(access.identify(&claims("meme-sub", None)), None);
        assert_eq!(access.identify(&claims("autre", Some("meme@example.com"))), None);
    }

    // ── bornes target / value ──

    #[test]
    fn target_borne_par_personne_et_multiple_de_5() {
        assert_eq!(validate_target(Person::Chetana, 5), Ok(5));
        assert_eq!(validate_target(Person::Chetana, 20), Ok(20));
        assert_eq!(validate_target(Person::Chetana, 500), Ok(500));
        assert!(validate_target(Person::Chetana, 4).is_err());
        assert!(validate_target(Person::Chetana, 505).is_err());
        assert!(validate_target(Person::Chetana, 12).is_err());
        assert!(validate_target(Person::Chetana, 0).is_err());
        assert!(validate_target(Person::Chetana, -10).is_err());

        assert_eq!(validate_target(Person::Lys, 5), Ok(5));
        assert_eq!(validate_target(Person::Lys, 600), Ok(600));
        assert!(validate_target(Person::Lys, 505).is_ok());
        assert!(validate_target(Person::Lys, 601).is_err());
        assert!(validate_target(Person::Lys, 7).is_err());
    }

    #[test]
    fn value_accepte_1_a_999() {
        assert_eq!(validate_value(1), Ok(1));
        assert_eq!(validate_value(999), Ok(999));
        assert_eq!(validate_value(20), Ok(20));
        assert!(validate_value(0).is_err());
        assert!(validate_value(1000).is_err());
        assert!(validate_value(-1).is_err());
    }

    // ── séries ──

    #[test]
    fn serie_courante_aujourdhui_valide() {
        let days: BTreeSet<NaiveDate> = ["2026-12-19", "2026-12-20", "2026-12-21", "2026-12-22"]
            .iter()
            .map(|s| d(s))
            .collect();
        assert_eq!(current_streak(&days, d("2026-12-22")), 4);
    }

    #[test]
    fn serie_courante_aujourdhui_non_valide_compte_depuis_hier() {
        let days: BTreeSet<NaiveDate> = ["2026-12-19", "2026-12-20", "2026-12-21"].iter().map(|s| d(s)).collect();
        assert_eq!(current_streak(&days, d("2026-12-22")), 3);
    }

    #[test]
    fn serie_courante_hier_manquant_et_aujourdhui_valide_donne_1() {
        let days: BTreeSet<NaiveDate> = ["2026-12-22"].iter().map(|s| d(s)).collect();
        assert_eq!(current_streak(&days, d("2026-12-22")), 1);
    }

    #[test]
    fn serie_courante_trou_ou_rien_donne_0() {
        let days: BTreeSet<NaiveDate> = ["2026-12-19", "2026-12-21", "2026-12-22"].iter().map(|s| d(s)).collect();
        // 22 et 21 validés, 20 manque → 2
        assert_eq!(current_streak(&days, d("2026-12-22")), 2);
        let days_gap: BTreeSet<NaiveDate> = ["2026-12-19", "2026-12-20"].iter().map(|s| d(s)).collect();
        // ni aujourd'hui ni hier
        assert_eq!(current_streak(&days_gap, d("2026-12-22")), 0);
        assert_eq!(current_streak(&BTreeSet::new(), d("2026-12-22")), 0);
    }

    #[test]
    fn meilleure_serie_tous_les_temps() {
        let days: BTreeSet<NaiveDate> = ["2026-12-01", "2026-12-02", "2026-12-03", "2026-12-10", "2026-12-11"]
            .iter()
            .map(|s| d(s))
            .collect();
        assert_eq!(best_streak(&days), 3);
        assert_eq!(best_streak(&BTreeSet::new()), 0);
        let one: BTreeSet<NaiveDate> = ["2026-12-22"].iter().map(|s| d(s)).collect();
        assert_eq!(best_streak(&one), 1);
    }

    #[test]
    fn series_personnes_et_duo_avec_intersection() {
        let all = [
            (d("2026-12-19"), Person::Chetana),
            (d("2026-12-19"), Person::Lys),
            (d("2026-12-20"), Person::Chetana),
            (d("2026-12-20"), Person::Lys),
            (d("2026-12-21"), Person::Chetana),
            (d("2026-12-21"), Person::Lys),
            (d("2026-12-22"), Person::Chetana),
        ];
        let s = streaks_from_days(&all, d("2026-12-22"));
        assert_eq!(s.chetana, 4);
        assert_eq!(s.lys, 3);
        assert_eq!(s.duo, 3);
        assert_eq!(s.best_chetana, 4);
        assert_eq!(s.best_lys, 3);
        assert_eq!(s.best_duo, 3);
    }

    // ── mois, jours, fuseau ──

    #[test]
    fn parse_month_valide_et_bornes() {
        let m = parse_month("2026-12").unwrap();
        assert_eq!(m.key, "2026-12");
        assert_eq!(m.start, d("2026-12-01"));
        assert_eq!(m.end, d("2026-12-31"));

        let feb = parse_month("2026-02").unwrap();
        assert_eq!(feb.end, d("2026-02-28"));
        let leap = parse_month("2024-02").unwrap();
        assert_eq!(leap.end, d("2024-02-29"));
        assert_eq!(parse_month("2026-01").unwrap().end, d("2026-01-31"));
    }

    #[test]
    fn parse_month_refuse_format_et_mois_invalides() {
        for bad in ["", "2026", "2026-1", "2026-13", "2026-00", "2026-12-01", "abcd-12", "2026/12", " 2026-12", "2026-12 "] {
            assert!(parse_month(bad).is_err(), "{bad:?} devrait être refusé");
        }
    }

    #[test]
    fn month_of_donne_le_mois_civil() {
        let m = month_of(d("2026-12-22"));
        assert_eq!(m.key, "2026-12");
        assert_eq!(m.start, d("2026-12-01"));
        assert_eq!(m.end, d("2026-12-31"));
    }

    #[test]
    fn fuseau_paris_hiver_et_ete() {
        let hiver = Utc.with_ymd_and_hms(2026, 12, 22, 23, 30, 0).unwrap();
        assert_eq!(paris_date(hiver), d("2026-12-23"));
        let ete = Utc.with_ymd_and_hms(2026, 7, 1, 22, 30, 0).unwrap();
        assert_eq!(paris_date(ete), d("2026-07-02"));
        let ete_avant = Utc.with_ymd_and_hms(2026, 7, 1, 21, 59, 0).unwrap();
        assert_eq!(paris_date(ete_avant), d("2026-07-01"));
        let hiver_avant = Utc.with_ymd_and_hms(2026, 12, 22, 22, 59, 0).unwrap();
        assert_eq!(paris_date(hiver_avant), d("2026-12-22"));
    }

    #[test]
    fn jours_du_mois_tries_avec_both_uniquement_si_les_deux() {
        let month = parse_month("2026-12").unwrap();
        let rows = vec![
            row("2026-12-02", "chetana", 20, 20),
            row("2026-12-01", "lys", 20, 20),
            row("2026-12-01", "chetana", 15, 20),
            row("2026-12-05", "lys", 25, 20),
        ];
        let days = month_days(&month, &rows);
        assert_eq!(
            days,
            vec![
                DayOut { day: "2026-12-01".into(), chetana: true, lys: true, both: true },
                DayOut { day: "2026-12-02".into(), chetana: true, lys: false, both: false },
                DayOut { day: "2026-12-05".into(), chetana: false, lys: true, both: false },
            ]
        );
    }

    // ── construction state ──

    #[test]
    fn construit_le_state_complet_au_format_du_contrat() {
        let month = parse_month("2026-12").unwrap();
        let month_rows = vec![
            row("2026-12-01", "chetana", 20, 20),
            row("2026-12-01", "lys", 20, 20),
            row("2026-12-02", "chetana", 20, 20),
            row("2026-12-19", "chetana", 20, 20),
            row("2026-12-19", "lys", 20, 20),
            row("2026-12-20", "chetana", 20, 20),
            row("2026-12-20", "lys", 20, 20),
            row("2026-12-21", "chetana", 20, 20),
            row("2026-12-21", "lys", 20, 20),
            row("2026-12-22", "chetana", 20, 20),
        ];
        let today_rows = vec![row("2026-12-22", "chetana", 20, 20)];
        let all_days = vec![
            (d("2026-12-01"), Person::Chetana),
            (d("2026-12-01"), Person::Lys),
            (d("2026-12-02"), Person::Chetana),
            (d("2026-12-19"), Person::Chetana),
            (d("2026-12-19"), Person::Lys),
            (d("2026-12-20"), Person::Chetana),
            (d("2026-12-20"), Person::Lys),
            (d("2026-12-21"), Person::Chetana),
            (d("2026-12-21"), Person::Lys),
            (d("2026-12-22"), Person::Chetana),
        ];
        let state = build_state(Person::Chetana, d("2026-12-22"), &month, profiles(), &month_rows, &today_rows, &all_days);
        let v = serde_json::to_value(&state).unwrap();
        assert_eq!(v["me"], json!("chetana"));
        assert_eq!(v["today"], json!("2026-12-22"));
        assert_eq!(v["timezone"], json!("Europe/Paris"));
        assert_eq!(v["month"], json!("2026-12"));
        assert_eq!(v["profiles"]["chetana"], json!({"person":"chetana","name":"Chetana","exercise":"pushups","unit":"reps","target":20}));
        assert_eq!(v["profiles"]["lys"], json!({"person":"lys","name":"Lys","exercise":"plank","unit":"seconds","target":20}));
        assert_eq!(
            v["today_completions"]["chetana"],
            json!({"value":20,"goal":20,"completed_at":"2026-12-22T08:05:00Z"})
        );
        assert_eq!(v["today_completions"]["lys"], json!(null));
        assert_eq!(
            v["streaks"],
            json!({"chetana":4,"lys":3,"duo":3,"best_duo":3,"best_chetana":4,"best_lys":3})
        );
        let days = v["days"].as_array().unwrap();
        assert_eq!(days.len(), 6);
        assert_eq!(days[0], json!({"day":"2026-12-01","chetana":true,"lys":true,"both":true}));
        assert_eq!(days[1], json!({"day":"2026-12-02","chetana":true,"lys":false,"both":false}));
        assert_eq!(days[5], json!({"day":"2026-12-22","chetana":true,"lys":false,"both":false}));
    }

    #[test]
    fn state_sans_completion_du_jour_ni_historique() {
        let month = parse_month("2026-12").unwrap();
        let state = build_state(Person::Lys, d("2026-12-22"), &month, profiles(), &[], &[], &[]);
        let v = serde_json::to_value(&state).unwrap();
        assert_eq!(v["me"], json!("lys"));
        assert_eq!(v["today_completions"]["chetana"], json!(null));
        assert_eq!(v["today_completions"]["lys"], json!(null));
        assert_eq!(v["streaks"], json!({"chetana":0,"lys":0,"duo":0,"best_duo":0,"best_chetana":0,"best_lys":0}));
        assert_eq!(v["days"], json!([]));
    }

    #[test]
    fn jours_hors_mois_ignores_et_personne_inconnue_ignoree() {
        let month = parse_month("2026-12").unwrap();
        let rows = vec![
            row("2026-11-30", "chetana", 20, 20),
            row("2027-01-01", "lys", 20, 20),
            row("2026-12-03", "inconnu", 20, 20),
        ];
        assert!(month_days(&month, &rows).is_empty());
    }

    // ── garde HTTP : 401 / 403 / 200 ──

    const ISS: &str = "https://auth.example/oidc";
    const AUD: &str = "https://duo.chetana.fr/api";
    const SECRET: &[u8] = b"secret-de-test-duo-suffisamment-long";

    fn test_authenticator() -> Option<Arc<Authenticator>> {
        let mut keys = auth::KeyMap::new();
        keys.insert(
            "k1".into(),
            (jsonwebtoken::Algorithm::HS256, jsonwebtoken::DecodingKey::from_secret(SECRET)),
        );
        Some(Arc::new(Authenticator::with_static_keys(ISS, AUD, keys)))
    }

    fn test_token(sub: &str, email: Option<&str>, aud: &str) -> String {
        let mut header = jsonwebtoken::Header::new(jsonwebtoken::Algorithm::HS256);
        header.kid = Some("k1".into());
        let claims = json!({
            "iss": ISS,
            "aud": aud,
            "sub": sub,
            "exp": Utc::now().timestamp() + 600,
            "email": email,
        });
        jsonwebtoken::encode(&header, &claims, &jsonwebtoken::EncodingKey::from_secret(SECRET)).unwrap()
    }

    fn test_app(access: DuoAccess) -> Router {
        let state = DuoAuth { authenticator: test_authenticator(), access: Arc::new(access) };
        Router::new()
            .route("/duo/test", axum::routing::get(|| async { "ok" }))
            .route_layer(from_fn_with_state(state, guard))
    }

    async fn test_status(app: Router, bearer: Option<&str>) -> axum::http::StatusCode {
        use tower::ServiceExt;
        let mut req = axum::http::Request::builder().uri("/duo/test");
        if let Some(t) = bearer {
            req = req.header("authorization", format!("Bearer {t}"));
        }
        app.oneshot(req.body(axum::body::Body::empty()).unwrap()).await.unwrap().status()
    }

    #[tokio::test]
    async fn garde_renvoie_401_sans_jeton_ou_jeton_invalide() {
        let access = DuoAccess::from_values("sub-c", "sub-l", "", "");
        assert_eq!(test_status(test_app(access.clone()), None).await, axum::http::StatusCode::UNAUTHORIZED);
        assert_eq!(
            test_status(test_app(access.clone()), Some("pas.un.jwt")).await,
            axum::http::StatusCode::UNAUTHORIZED
        );
        let autre_audience = test_token("sub-c", None, "https://autre.chetana.fr/api");
        assert_eq!(
            test_status(test_app(access), Some(&autre_audience)).await,
            axum::http::StatusCode::UNAUTHORIZED
        );
    }

    #[tokio::test]
    async fn garde_renvoie_403_hors_liste_ou_config_vide() {
        let access = DuoAccess::from_values("sub-c", "sub-l", "", "");
        let inconnu = test_token("sub-inconnu", Some("x@example.com"), AUD);
        assert_eq!(
            test_status(test_app(access), Some(&inconnu)).await,
            axum::http::StatusCode::FORBIDDEN
        );
        let valide = test_token("sub-c", None, AUD);
        assert_eq!(
            test_status(test_app(DuoAccess::default()), Some(&valide)).await,
            axum::http::StatusCode::FORBIDDEN
        );
    }

    #[tokio::test]
    async fn garde_laisse_passer_chetana_et_lys() {
        let access = DuoAccess::from_values("sub-c", "sub-l", "", "");
        let c = test_token("sub-c", None, AUD);
        let l = test_token("sub-l", None, AUD);
        assert_eq!(test_status(test_app(access.clone()), Some(&c)).await, axum::http::StatusCode::OK);
        assert_eq!(test_status(test_app(access), Some(&l)).await, axum::http::StatusCode::OK);
    }
}
