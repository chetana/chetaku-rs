//! Mise à jour du suivi du mégaplan Claude Cloud via endpoint HMAC dédié.
//!
//! `POST /cloud/plan-update` : appel serveur-à-serveur (jamais depuis la VM Claude Cloud),
//! secret dédié `CLOUD_PLAN_HMAC_SECRET` (jamais `RUNS_WRITE_TOKEN` ni `BOARD_INGEST_TOKEN`).
//! Signature = HMAC-SHA256(secret, "POST\n/cloud/plan-update\n" + ts + "\n" + nonce + "\n" + sha256(body))
//! fenêtre ±300 s, nonce anti-rejeu, idempotence par `update_id`, schéma fermé, ≤ 16 Ko.
//! `GET /cloud/plan-update` : même garde que `/runs` et `/aujourdhui` (JWT Logto ou jeton machine).

use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use axum::{
    body::Bytes,
    extract::DefaultBodyLimit,
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, MethodRouter},
    Json,
};
use chrono::Utc;
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::{error::AppError, routes::runs, s3cache};

pub const MAX_BODY: usize = 16 * 1024;
const KEY: &str = "cloud/plan-update.json";
const PATH: &str = "/cloud/plan-update";
/// File de travail horaire (FEEDBACK | REVIEW), clé S3 distincte pour ne jamais écraser le jalon du mégaplan.
/// Sous `/cloud/plan-update/...` : le Secret réseau Claude Cloud host/préfixe-scopé l'injecte aussi.
const WORK_KEY: &str = "cloud/plan-update-work-queue.json";
const WORK_PATH: &str = "/cloud/plan-update/work-queue";
const WINDOW_SECS: i64 = 300;
const MAX_NONCES: usize = 4096;
const ROUTE_RPM: usize = 10;

type HmacSha256 = Hmac<Sha256>;

struct State {
    nonces: HashMap<String, Instant>,
    seen_ids: HashSet<String>,
    hits: Vec<Instant>,
}

fn state() -> &'static Mutex<State> {
    static S: OnceLock<Mutex<State>> = OnceLock::new();
    S.get_or_init(|| {
        Mutex::new(State {
            nonces: HashMap::new(),
            seen_ids: HashSet::new(),
            hits: Vec::new(),
        })
    })
}

fn work_state() -> &'static Mutex<State> {
    static S: OnceLock<Mutex<State>> = OnceLock::new();
    S.get_or_init(|| {
        Mutex::new(State {
            nonces: HashMap::new(),
            seen_ids: HashSet::new(),
            hits: Vec::new(),
        })
    })
}

fn ownership_state() -> &'static Mutex<State> {
    static S: OnceLock<Mutex<State>> = OnceLock::new();
    S.get_or_init(|| {
        Mutex::new(State {
            nonces: HashMap::new(),
            seen_ids: HashSet::new(),
            hits: Vec::new(),
        })
    })
}

fn secret() -> Option<String> {
    std::env::var("CLOUD_PLAN_HMAC_SECRET")
        .ok()
        .filter(|s| s.len() >= 32)
}

/// Voie « Secrets réseau » Claude Cloud : le proxy injecte `Authorization: Bearer <secret>`
/// sur les requêtes vers `chetaku.chetana.fr` sans jamais l'exposer à la VM.
/// Comparaison en temps constant ; même secret dédié que la voie HMAC.
fn bearer_ok(headers: &HeaderMap, sec: &str) -> bool {
    let Some(val) = headers.get("authorization").and_then(|v| v.to_str().ok()) else {
        return false;
    };
    let Some(given) = val.strip_prefix("Bearer ") else { return false };
    let a = sec.as_bytes();
    let b = given.trim().as_bytes();
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

fn clean(s: &str) -> bool {
    let low = s.to_ascii_lowercase();
    !["token", "secret", "password", "sk-ant", "glpat-", "@", "http://", "https://", "client"]
        .iter()
        .any(|bad| low.contains(bad))
}

fn safe_id(s: &str) -> bool {
    (3..=80).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'_' || b == b'-')
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Update {
    update_id: String,
    plan_id: String,
    phase: String,
    etat: String,
    avance_pct: u8,
    headline: String,
    preuve: String,
    prochaine_action: String,
}

/// Validation stricte : schéma fermé 8 champs, bornes, motifs interdits. Renvoie le JSON canonique.
pub fn validate(body: &[u8]) -> Result<Vec<u8>, String> {
    if body.len() > MAX_BODY {
        return Err("corps trop volumineux (≤ 16 Ko)".into());
    }
    let u: Update = serde_json::from_slice(body).map_err(|e| format!("schéma fermé attendu (8 champs) : {e}"))?;
    if !safe_id(&u.update_id) || !safe_id(&u.plan_id) {
        return Err("identifiant invalide".into());
    }
    if u.avance_pct > 100 {
        return Err("avance_pct doit être compris entre 0 et 100".into());
    }
    if !["en cours", "bloqué", "terminé"].contains(&u.etat.as_str()) {
        return Err("etat invalide".into());
    }
    let textes = [
        (&u.phase, 80),
        (&u.headline, 300),
        (&u.preuve, 300),
        (&u.prochaine_action, 500),
    ];
    for (s, max) in textes {
        if s.is_empty() || s.len() > max || !clean(s) {
            return Err("texte vide, trop long ou contenant un motif interdit (secret/adresse/lien/donnée client)".into());
        }
    }
    serde_json::to_vec(&u).map_err(|e| e.to_string())
}

/// Vérifie signature HMAC, fenêtre temporelle et anti-rejeu du nonce pour un chemin et un état donnés.
/// Renvoie `true` si `update_id` était déjà connu (idempotence).
fn verify_for(headers: &HeaderMap, body: &[u8], path: &str, st: &Mutex<State>) -> Result<bool, AppError> {
    let sec = secret().ok_or(AppError::Unauthorized)?;
    let get = |k: &str| headers.get(k).and_then(|v| v.to_str().ok()).unwrap_or("").trim();
    let via_bearer = bearer_ok(headers, &sec);
    if !via_bearer {
        let ts = get("x-cloud-timestamp");
        let nonce = get("x-cloud-nonce");
        let sig = get("x-cloud-signature");
        let ts: i64 = ts.parse().map_err(|_| AppError::Unauthorized)?;
        if (Utc::now().timestamp() - ts).abs() > WINDOW_SECS {
            return Err(AppError::Unauthorized);
        }
        if !(16..=64).contains(&nonce.len())
            || !nonce.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
            || sig.len() != 64
            || !sig.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Err(AppError::Unauthorized);
        }
        let digest = hex::encode(Sha256::digest(body));
        let canonical = format!("POST\n{path}\n{ts}\n{nonce}\n{digest}");
        let mut mac = HmacSha256::new_from_slice(sec.as_bytes()).map_err(|_| AppError::Unauthorized)?;
        mac.update(canonical.as_bytes());
        let given = hex::decode(sig).map_err(|_| AppError::Unauthorized)?;
        mac.verify_slice(&given).map_err(|_| AppError::Unauthorized)?;
    }

    let update_id = {
        let v: Value = serde_json::from_slice(body).map_err(|_| AppError::Validation("JSON invalide".into()))?;
        v.get("update_id")
            .or_else(|| v.get("claim_id"))
            .and_then(|x| x.as_str())
            .ok_or(AppError::Validation("update_id manquant".into()))?
            .to_string()
    };
    let now = Instant::now();
    let mut guard = st.lock().unwrap();
    if !via_bearer {
        guard.nonces.retain(|_, t| now.duration_since(*t) < Duration::from_secs(600));
        if guard.nonces.contains_key(get("x-cloud-nonce")) {
            return Err(AppError::Unauthorized);
        }
        guard.nonces.insert(get("x-cloud-nonce").to_string(), now);
        if guard.nonces.len() > MAX_NONCES {
            let oldest = guard.nonces.keys().next().cloned();
            if let Some(k) = oldest {
                guard.nonces.remove(&k);
            }
        }
    }
    Ok(!guard.seen_ids.insert(update_id.clone()))
}

pub fn verify(headers: &HeaderMap, body: &[u8]) -> Result<bool, AppError> {
    verify_for(headers, body, PATH, state())
}

/// Même secret dédié, mais signature liée à un autre chemin (ex. `/cloud/ownership`).
/// Le HMAC couvre le chemin : une signature pour `/cloud/plan-update` ne vaut pas ici.
pub fn verify_path(headers: &HeaderMap, body: &[u8], path: &str) -> Result<bool, AppError> {
    verify_for(headers, body, path, ownership_state())
}

async fn write_for(headers: HeaderMap, body: Bytes, path: &str, key: &str, st: &Mutex<State>) -> Result<Json<Value>, AppError> {
    // Valide TOUJOURS avant l'idempotence : un corps signé mais mal formé ne doit jamais
    // bénéficier du 200 « duplicate » d'un update_id déjà connu.
    let out = validate(&body).map_err(AppError::Validation)?;
    let duplicate = verify_for(&headers, &body, path, st)?;
    if duplicate {
        tracing::info!("{path} idempotent");
        return Ok(Json(json!({ "ok": true, "duplicate": true })));
    }
    let mut stored = json!({ "recu_le": Utc::now().to_rfc3339() });
    let parsed: Value = serde_json::from_slice(&out).unwrap_or(Value::Null);
    if let (Some(obj), Some(upd)) = (stored.as_object_mut(), parsed.as_object()) {
        for (k, v) in upd {
            obj.insert(k.clone(), v.clone());
        }
    }
    s3cache::put_raw(key, stored.to_string().as_bytes())
        .await
        .map_err(|e| {
            tracing::warn!("{path}: écriture S3 échouée: {e}");
            AppError::Storage
        })?;
    tracing::info!(
        "{path} ok update_id={} plan_id={}",
        parsed.get("update_id").and_then(|v| v.as_str()).unwrap_or("?"),
        parsed.get("plan_id").and_then(|v| v.as_str()).unwrap_or("?")
    );
    Ok(Json(json!({ "ok": true })))
}

async fn read_for(headers: HeaderMap, path: &str, key: &str) -> Result<Response, AppError> {
    runs::guard(&headers).await?;
    let found = s3cache::get_raw(key).await.map_err(|e| {
        tracing::warn!("{path}: lecture S3 échouée: {e}");
        AppError::Storage
    })?;
    let body = found.ok_or(AppError::NotFound)?;
    Ok(([(header::CONTENT_TYPE, "application/json"), (header::CACHE_CONTROL, "no-store")], body).into_response())
}

async fn write(headers: HeaderMap, body: Bytes) -> Result<Json<Value>, AppError> {
    write_for(headers, body, PATH, KEY, state()).await
}

async fn read(headers: HeaderMap) -> Result<Response, AppError> {
    read_for(headers, PATH, KEY).await
}

async fn write_work(headers: HeaderMap, body: Bytes) -> Result<Json<Value>, AppError> {
    write_for(headers, body, WORK_PATH, WORK_KEY, work_state()).await
}

async fn read_work(headers: HeaderMap) -> Result<Response, AppError> {
    read_for(headers, WORK_PATH, WORK_KEY).await
}

pub fn route<S: Clone + Send + Sync + 'static>() -> MethodRouter<S> {
    get(read)
        .post(write)
        .layer(DefaultBodyLimit::max(MAX_BODY))
        .layer(axum::middleware::from_fn(|req: axum::extract::Request, next: axum::middleware::Next| async move {
            if req.method() == axum::http::Method::POST {
                let mut st = state().lock().unwrap();
                let now = Instant::now();
                st.hits.retain(|t| now.duration_since(*t) < Duration::from_secs(60));
                if st.hits.len() >= ROUTE_RPM {
                    return Err(StatusCode::TOO_MANY_REQUESTS);
                }
                st.hits.push(now);
            }
            Ok(next.run(req).await)
        }))
}

pub fn work_queue_route<S: Clone + Send + Sync + 'static>() -> MethodRouter<S> {
    get(read_work)
        .post(write_work)
        .layer(DefaultBodyLimit::max(MAX_BODY))
        .layer(axum::middleware::from_fn(|req: axum::extract::Request, next: axum::middleware::Next| async move {
            if req.method() == axum::http::Method::POST {
                let mut st = work_state().lock().unwrap();
                let now = Instant::now();
                st.hits.retain(|t| now.duration_since(*t) < Duration::from_secs(60));
                if st.hits.len() >= ROUTE_RPM {
                    return Err(StatusCode::TOO_MANY_REQUESTS);
                }
                st.hits.push(now);
            }
            Ok(next.run(req).await)
        }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{body::Body, http::Request, Router};
    use tower::ServiceExt;

    fn payload() -> Value {
        payload_id("update-20261229-test")
    }

    fn payload_id(id: &str) -> Value {
        json!({
            "update_id": id,
            "plan_id": "mega-plan-claude-cloud",
            "phase": "S1",
            "etat": "en cours",
            "avance_pct": 70,
            "headline": "MR watch vérifié",
            "preuve": "session_01U63Z2wcGTVkSmmKN8gkqrT",
            "prochaine_action": "Mesurer les runs Orca évités"
        })
    }

    fn sign(body: &[u8], ts: i64, nonce: &str, sec: &str) -> String {
        let digest = hex::encode(Sha256::digest(body));
        let canonical = format!("POST\n{PATH}\n{ts}\n{nonce}\n{digest}");
        let mut mac = HmacSha256::new_from_slice(sec.as_bytes()).unwrap();
        mac.update(canonical.as_bytes());
        hex::encode(mac.finalize().into_bytes())
    }

    #[test]
    fn valide_un_objet_ferme_et_refuse_les_ecarts() {
        assert!(validate(payload().to_string().as_bytes()).is_ok());
        let mut v = payload();
        v["inconnu"] = json!("x");
        assert!(validate(v.to_string().as_bytes()).is_err());
        let mut v = payload();
        v["avance_pct"] = json!(101);
        assert!(validate(v.to_string().as_bytes()).is_err());
        let mut v = payload();
        v["headline"] = json!("voici un token sk-ant-123456789012");
        assert!(validate(v.to_string().as_bytes()).is_err());
        let mut v = payload();
        v["preuve"] = json!("contact@exemple.fr");
        assert!(validate(v.to_string().as_bytes()).is_err());
        assert!(validate(vec![b' '; MAX_BODY + 1].as_slice()).is_err());
    }

    #[tokio::test]
    async fn champ_inconnu_refuse_meme_avec_update_id_deja_vu() {
        std::env::set_var("CLOUD_PLAN_HMAC_SECRET", "0123456789abcdef0123456789abcdef");
        let app: Router = Router::new().route(PATH, route());
        let mut v = payload();
        v["inconnu"] = json!("x");
        let body = v.to_string();
        let ts = Utc::now().timestamp();
        let nonce = "nonce-regression-000001";
        let r = Request::builder()
            .method("POST")
            .uri(PATH)
            .header("x-cloud-timestamp", ts.to_string())
            .header("x-cloud-nonce", nonce)
            .header("x-cloud-signature", sign(body.as_bytes(), ts, nonce, "0123456789abcdef0123456789abcdef"))
            .body(Body::from(body))
            .unwrap();
        assert_eq!(app.oneshot(r).await.unwrap().status(), StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn secret_reseau_bearer_accepte_sans_hmac_et_refuse_faux() {
        let sec = "0123456789abcdef0123456789abcdef";
        std::env::set_var("CLOUD_PLAN_HMAC_SECRET", sec);
        let app: Router = Router::new().route(PATH, route());
        let body = payload_id("update-20261229-bearer").to_string();
        let mut h = HeaderMap::new();
        h.insert("authorization", format!("Bearer {sec}").parse().unwrap());
        assert!(matches!(verify(&h, body.as_bytes()), Ok(false)));
        h.insert("authorization", format!("Bearer {}", "0".repeat(32)).parse().unwrap());
        assert!(matches!(verify(&h, body.as_bytes()), Err(AppError::Unauthorized)));
        // champ inconnu toujours refusé avant l'idempotence, même avec Bearer valide
        let mut v = payload();
        v["inconnu"] = json!("x");
        let r = Request::builder()
            .method("POST")
            .uri(PATH)
            .header("authorization", format!("Bearer {sec}"))
            .body(Body::from(v.to_string()))
            .unwrap();
        assert_eq!(app.oneshot(r).await.unwrap().status(), StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn verifie_hmac_fenetre_rejeu_et_idempotence() {
        let sec = "0123456789abcdef0123456789abcdef";
        std::env::set_var("CLOUD_PLAN_HMAC_SECRET", sec);
        let body = payload().to_string();
        let ts = Utc::now().timestamp();
        let nonce = "nonce-test-00000001";
        let mut h = HeaderMap::new();
        h.insert("x-cloud-timestamp", ts.to_string().parse().unwrap());
        h.insert("x-cloud-nonce", nonce.parse().unwrap());
        h.insert("x-cloud-signature", sign(body.as_bytes(), ts, nonce, sec).parse().unwrap());
        assert!(matches!(verify(&h, body.as_bytes()), Ok(false)));
        // rejeu du même nonce → refus
        assert!(matches!(verify(&h, body.as_bytes()), Err(AppError::Unauthorized)));
        // même update_id, nonce neuf → idempotent
        let nonce2 = "nonce-test-00000002";
        h.insert("x-cloud-nonce", nonce2.parse().unwrap());
        h.insert("x-cloud-signature", sign(body.as_bytes(), ts, nonce2, sec).parse().unwrap());
        assert!(matches!(verify(&h, body.as_bytes()), Ok(true)));
        // signature fausse → refus
        h.insert("x-cloud-signature", "0".repeat(64).parse().unwrap());
        assert!(verify(&h, body.as_bytes()).is_err());
        // horodatage hors fenêtre → refus
        let old = ts - WINDOW_SECS - 10;
        let nonce3 = "nonce-test-00000003";
        h.insert("x-cloud-timestamp", old.to_string().parse().unwrap());
        h.insert("x-cloud-nonce", nonce3.parse().unwrap());
        h.insert("x-cloud-signature", sign(body.as_bytes(), old, nonce3, sec).parse().unwrap());
        assert!(verify(&h, body.as_bytes()).is_err());
        // corps trop grand → 413 sur la route
        let app: Router = Router::new().route(PATH, route());
        let r = Request::builder().method("POST").uri(PATH).body(Body::from(vec![b' '; MAX_BODY + 1])).unwrap();
        assert_eq!(app.oneshot(r).await.unwrap().status(), StatusCode::PAYLOAD_TOO_LARGE);
    }

    #[tokio::test]
    async fn file_de_travail_signature_liee_au_chemin_et_bearer_accepte() {
        let sec = "0123456789abcdef0123456789abcdef";
        std::env::set_var("CLOUD_PLAN_HMAC_SECRET", sec);
        let body = payload_id("work-queue-20261230-test").to_string();
        let ts = Utc::now().timestamp();
        let nonce = "work-nonce-00000001";
        let digest = hex::encode(Sha256::digest(body.as_bytes()));
        let canonical = format!("POST\n{WORK_PATH}\n{ts}\n{nonce}\n{digest}");
        let mut mac = HmacSha256::new_from_slice(sec.as_bytes()).unwrap();
        mac.update(canonical.as_bytes());
        let sig = hex::encode(mac.finalize().into_bytes());
        let mut h = HeaderMap::new();
        h.insert("x-cloud-timestamp", ts.to_string().parse().unwrap());
        h.insert("x-cloud-nonce", nonce.parse().unwrap());
        h.insert("x-cloud-signature", sig.parse().unwrap());
        assert!(matches!(verify_for(&h, body.as_bytes(), WORK_PATH, work_state()), Ok(false)));
        // la signature de /cloud/plan-update ne doit pas servir sur /cloud/plan-update/work-queue
        assert!(matches!(
            verify_for(&h, body.as_bytes(), PATH, state()),
            Err(AppError::Unauthorized)
        ));
        // Bearer (secret réseau host/préfixe-scopé) accepté sur la file de travail
        h.insert("authorization", format!("Bearer {sec}").parse().unwrap());
        assert!(matches!(
            verify_for(&h, body.as_bytes(), WORK_PATH, work_state()),
            Ok(true)
        ));
    }
}
