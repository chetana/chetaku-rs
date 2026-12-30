//! Verrou d'ownership cloud → local (note §11.1 du mégaplan, 30/12/2026).
//!
//! `POST /cloud/ownership` : réservation atomique par référence (`DAI-xxxx` ou `!iid`)
//! avant tout `POST /fire` vers une routine Claude Cloud, pour interdire le double producteur.
//! Même secret dédié que `/cloud/plan-update` (`CLOUD_PLAN_HMAC_SECRET` ou bearer proxy),
//! mais signature liée au chemin `/cloud/ownership`. Schéma fermé, TTL boundé, libération
//! par le seul owner. Écriture dans la base de pilotage `board` (BOARD_DATABASE_URL),
//! jamais dans la prod djust-sales. `GET /cloud/ownership` : garde `runs::guard`.
//! Sans `BOARD_DATABASE_URL` → 404 (comme les routes `/board/*`).

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use axum::{
    body::Bytes,
    extract::{DefaultBodyLimit, State},
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::{
    error::AppError,
    routes::{board::BoardState, cloud_plan_update, runs},
};

pub const PATH: &str = "/cloud/ownership";
const MAX_BODY: usize = 4 * 1024;
const ROUTE_RPM: usize = 10;

fn hits() -> &'static Mutex<Vec<Instant>> {
    static S: OnceLock<Mutex<Vec<Instant>>> = OnceLock::new();
    S.get_or_init(|| Mutex::new(Vec::new()))
}

fn clean(s: &str) -> bool {
    let low = s.to_ascii_lowercase();
    ![
        "token", "secret", "password", "sk-ant", "glpat-", "@", "http://", "https://", "client",
    ]
    .iter()
    .any(|bad| low.contains(bad))
}

fn safe_id(s: &str) -> bool {
    (3..=80).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'_' || b == b'-')
}

fn ref_key_ok(s: &str) -> bool {
    let bytes = s.as_bytes();
    if bytes.first() == Some(&b'#') {
        // Issues GitLab (#251) : même verrou que les MR (!iid) et tickets (DAI-xxxx).
        bytes.len() >= 3
            && bytes.len() <= 7
            && bytes[1..].iter().all(|b| b.is_ascii_digit())
            && bytes[1] != b'0'
    } else if bytes.first() == Some(&b'!') {
        bytes.len() >= 3
            && bytes.len() <= 6
            && bytes[1..].iter().all(|b| b.is_ascii_digit())
            && bytes[1] != b'0'
    } else if s.starts_with("DAI-") {
        bytes.len() >= 7
            && bytes.len() <= 9
            && bytes[4..].iter().all(|b| b.is_ascii_digit())
            && bytes[4] != b'0'
    } else {
        false
    }
}

fn owner_ok(s: &str) -> bool {
    (3..=32).contains(&s.len())
        && s.as_bytes().first().is_some_and(|b| b.is_ascii_lowercase())
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && clean(s)
}

fn branch_ok(s: &str) -> bool {
    s.is_empty()
        || ((1..=80).contains(&s.len())
            && !s.contains("..")
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b'/'))
            && clean(s))
}

fn sha_ok(s: &str) -> bool {
    s.is_empty() || ((7..=40).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_hexdigit()))
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Claim {
    claim_id: String,
    action: String,
    ref_key: String,
    owner: String,
    branch: String,
    sha: String,
    ttl_min: i64,
}

/// Validation stricte avant signature/idempotence. Renvoie le JSON canonique.
pub fn validate(body: &[u8]) -> Result<Vec<u8>, String> {
    if body.len() > MAX_BODY {
        return Err("corps trop volumineux (≤ 4 Ko)".into());
    }
    let c: Claim = serde_json::from_slice(body)
        .map_err(|e| format!("schéma fermé attendu (7 champs) : {e}"))?;
    if !safe_id(&c.claim_id) || !clean(&c.claim_id) {
        return Err("claim_id invalide".into());
    }
    if !["claim", "release", "heartbeat"].contains(&c.action.as_str()) {
        return Err("action invalide (claim|release|heartbeat)".into());
    }
    if !ref_key_ok(&c.ref_key) {
        return Err("ref_key invalide : DAI-xxxx, !iid ou #issue attendu".into());
    }
    if !owner_ok(&c.owner) {
        return Err("owner invalide".into());
    }
    if !branch_ok(&c.branch) || !sha_ok(&c.sha) {
        return Err("branche ou SHA invalide".into());
    }
    if !(5..=240).contains(&c.ttl_min) {
        return Err("ttl_min doit être compris entre 5 et 240".into());
    }
    serde_json::to_vec(&c).map_err(|e| e.to_string())
}

async fn write(
    State(state): State<BoardState>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, AppError> {
    // Valide TOUJOURS avant l'idempotence et l'accès à la base.
    let out = validate(&body).map_err(AppError::Validation)?;
    cloud_plan_update::verify_path(&headers, &out, PATH)?;
    let pool = state.pool().ok_or(AppError::NotFound)?;
    let c: Claim = serde_json::from_slice(&out).unwrap();
    let mut tx = pool.begin().await?;

    let result = match c.action.as_str() {
        "claim" => {
            // Purge d'une réservation expirée ou libérée, puis insertion atomique :
            // un seul owner gagne, même si deux fires partent à la même seconde.
            sqlx::query("DELETE FROM board.cloud_ownership WHERE ref_key = $1 AND (released_at IS NOT NULL OR expires_at < now())")
                .bind(&c.ref_key)
                .execute(&mut *tx)
                .await?;
            let row: Option<(String, String, DateTime<Utc>)> = sqlx::query_as(
                "INSERT INTO board.cloud_ownership (ref_key, owner, branch, sha, claim_id, expires_at)
                 VALUES ($1, $2, $3, $4, $5, now() + make_interval(mins => $6::int))
                 ON CONFLICT (ref_key) DO NOTHING
                 RETURNING claim_id, owner, expires_at",
            )
            .bind(&c.ref_key)
            .bind(&c.owner)
            .bind(&c.branch)
            .bind(&c.sha)
            .bind(&c.claim_id)
            .bind(c.ttl_min)
            .fetch_optional(&mut *tx)
            .await?;
            match row {
                Some((claim_id, owner, expires_at)) => {
                    tx.commit().await?;
                    Ok((
                        StatusCode::OK,
                        Json(json!({ "ok": true, "ref_key": c.ref_key, "owner": owner,
                        "claim_id": claim_id, "expires_at": expires_at })),
                    )
                        .into_response())
                }
                None => {
                    let cur: Option<(String, String)> = sqlx::query_as(
                        "SELECT owner, claim_id FROM board.cloud_ownership WHERE ref_key = $1",
                    )
                    .bind(&c.ref_key)
                    .fetch_optional(&mut *tx)
                    .await?;
                    tx.commit().await?;
                    if let Some((owner, claim_id)) = cur {
                        if claim_id == c.claim_id && owner == c.owner {
                            Ok(Json(json!({ "ok": true, "duplicate": true })).into_response())
                        } else {
                            Ok((
                                StatusCode::CONFLICT,
                                Json(json!({
                                    "ok": false, "conflict": true, "owner": owner
                                })),
                            )
                                .into_response())
                        }
                    } else {
                        Err(AppError::Unprocessable(
                            "concurrence sur la réservation".into(),
                        ))
                    }
                }
            }
        }
        "release" => {
            let row: Option<(String,)> = sqlx::query_as(
                "UPDATE board.cloud_ownership SET released_at = now()
                 WHERE ref_key = $1 AND owner = $2 AND released_at IS NULL AND expires_at > now()
                 RETURNING ref_key",
            )
            .bind(&c.ref_key)
            .bind(&c.owner)
            .fetch_optional(&mut *tx)
            .await?;
            tx.commit().await?;
            Ok(Json(json!({ "ok": row.is_some(), "released": row.is_some() })).into_response())
        }
        _ => {
            let row: Option<(String,)> = sqlx::query_as(
                "UPDATE board.cloud_ownership
                 SET expires_at = now() + make_interval(mins => $3::int), branch = $4, sha = $5
                 WHERE ref_key = $1 AND owner = $2 AND released_at IS NULL AND expires_at > now()
                 RETURNING ref_key",
            )
            .bind(&c.ref_key)
            .bind(&c.owner)
            .bind(c.ttl_min)
            .bind(&c.branch)
            .bind(&c.sha)
            .fetch_optional(&mut *tx)
            .await?;
            tx.commit().await?;
            Ok(Json(json!({ "ok": row.is_some(), "active": row.is_some() })).into_response())
        }
    };
    result
}

/// État des réservations actives (lecture seule, garde `runs::guard`).
async fn read(
    State(state): State<BoardState>,
    headers: HeaderMap,
) -> Result<Json<Value>, AppError> {
    runs::guard(&headers).await?;
    let pool = state.pool().ok_or(AppError::NotFound)?;
    let rows: Vec<(
        String,
        String,
        String,
        String,
        String,
        DateTime<Utc>,
        DateTime<Utc>,
    )> = sqlx::query_as(
        "SELECT ref_key, owner, branch, sha, claim_id, claimed_at, expires_at
         FROM board.cloud_ownership
         WHERE released_at IS NULL AND expires_at > now()
         ORDER BY ref_key",
    )
    .fetch_all(pool)
    .await?;
    let active: Vec<Value> = rows
        .into_iter()
        .map(
            |(ref_key, owner, branch, sha, claim_id, claimed_at, expires_at)| {
                json!({ "ref_key": ref_key, "owner": owner, "branch": branch, "sha": sha,
                "claim_id": claim_id, "claimed_at": claimed_at, "expires_at": expires_at })
            },
        )
        .collect();
    Ok(Json(json!({ "active": active, "count": active.len() })))
}

pub fn routes() -> Router<BoardState> {
    Router::new()
        .route(PATH, get(read).post(write))
        .layer(DefaultBodyLimit::max(MAX_BODY))
        .layer(axum::middleware::from_fn(
            |req: axum::extract::Request, next: axum::middleware::Next| async move {
                if req.method() == axum::http::Method::POST {
                    let mut guard = hits().lock().unwrap();
                    let now = Instant::now();
                    guard.retain(|t| now.duration_since(*t) < Duration::from_secs(60));
                    if guard.len() >= ROUTE_RPM {
                        return Err(StatusCode::TOO_MANY_REQUESTS);
                    }
                    guard.push(now);
                }
                Ok(next.run(req).await)
            },
        ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn claim() -> Value {
        json!({ "claim_id": "fire-251-claim", "action": "claim", "ref_key": "DAI-1103",
            "owner": "revue-mr", "branch": "fix/dai-1103", "sha": "1e09578", "ttl_min": 120 })
    }
    fn bytes(v: &Value) -> Vec<u8> {
        serde_json::to_vec(v).unwrap()
    }

    #[test]
    fn valide_une_reservation_complete() {
        assert!(validate(&bytes(&claim())).is_ok());
    }

    #[test]
    fn schema_ferme_et_actions() {
        let mut v = claim();
        v["extra"] = json!("x");
        assert!(validate(&bytes(&v)).is_err());
        v = claim();
        v["action"] = json!("merge");
        assert!(validate(&bytes(&v)).is_err());
        for action in ["claim", "release", "heartbeat"] {
            let mut x = claim();
            x["action"] = json!(action);
            assert!(validate(&bytes(&x)).is_ok(), "action {action}");
        }
    }

    #[test]
    fn ref_key_strict_et_ttl_borne() {
        for bad in ["DAI-", "DAI-01", "DAI-1103;DROP", "!0", "!abc", "#0", "#abc", "yin_c"] {
            let mut v = claim();
            v["ref_key"] = json!(bad);
            assert!(validate(&bytes(&v)).is_err(), "ref_key {bad}");
        }
        for ok in ["DAI-1103", "!2168", "#251"] {
            let mut v = claim();
            v["ref_key"] = json!(ok);
            assert!(validate(&bytes(&v)).is_ok(), "ref_key {ok}");
        }
        for ttl in [-1, 0, 4, 241] {
            let mut v = claim();
            v["ttl_min"] = json!(ttl);
            assert!(validate(&bytes(&v)).is_err(), "ttl {ttl}");
        }
    }

    #[test]
    fn refuse_secrets_liens_et_branche_traversante() {
        for (k, val) in [
            ("claim_id", "sk-ant-secret123456"),
            ("branch", "https://x/y"),
            ("branch", "../main"),
            ("owner", "Chef"),
        ] {
            let mut v = claim();
            v[k] = json!(val);
            assert!(validate(&bytes(&v)).is_err(), "{k}={val}");
        }
    }
}
