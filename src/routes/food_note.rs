//! food-note : sous-routeur `/food-note`, protégé par un JWT Logto de l'audience dédiée + liste blanche de `sub`.

use axum::{
    extract::{Path, State},
    http::{header, HeaderValue, Method},
    middleware::{from_fn_with_state, Next},
    response::Response,
    routing::{delete, get, patch, post},
    Extension, Json, Router,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sqlx::{FromRow, PgPool};
use std::sync::Arc;
use tower_http::cors::{AllowHeaders, CorsLayer};

use crate::auth::{self, Allowed, Authenticator, Claims};
use crate::error::AppError;

#[derive(Clone)]
struct FoodNoteAuth {
    authenticator: Option<Arc<Authenticator>>,
    allowed: Arc<Allowed>,
}

pub fn router() -> Router<PgPool> {
    let cors = CorsLayer::new()
        .allow_origin([
            HeaderValue::from_static("https://food-note.chetana.fr"),
            HeaderValue::from_static("http://localhost:5173"),
        ])
        .allow_methods([Method::GET, Method::POST, Method::PATCH, Method::DELETE])
        .allow_headers(AllowHeaders::list([header::AUTHORIZATION, header::CONTENT_TYPE]));
    Router::new()
        .route("/food-note/me", get(me))
        .route("/food-note/items", get(list_items).post(create_item))
        .route("/food-note/items/{id}", patch(update_item).delete(delete_item))
        .route("/food-note/translate", post(translate))
        .route("/food-note/backfill", post(backfill))
        .layer(axum::middleware::from_fn_with_state(
            FoodNoteAuth {
                authenticator: auth::authenticator_food_note(),
                allowed: auth::allowed_food_note(),
            },
            guard,
        ))
        .layer(cors)
}

async fn guard(State(a): State<FoodNoteAuth>, mut req: axum::extract::Request, next: Next) -> Result<Response, AppError> {
    let token = auth::bearer(req.headers()).ok_or(AppError::Unauthorized)?;
    let authenticator = a.authenticator.as_ref().ok_or(AppError::Unauthorized)?;
    let claims = authenticator.validate(token).await.map_err(|e| {
        tracing::debug!("food-note: jeton refusé: {e}");
        AppError::Unauthorized
    })?;
    if !a.allowed.permits(&claims) {
        tracing::warn!("food-note: sub hors liste blanche: {}", claims.sub);
        return Err(AppError::Forbidden);
    }
    req.extensions_mut().insert(claims);
    Ok(next.run(req).await)
}

async fn me(Extension(claims): Extension<Claims>) -> Json<serde_json::Value> {
    Json(serde_json::json!({ "sub": claims.sub }))
}

// ── Modèle ──────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, FromRow, Serialize)]
struct ItemRow {
    id: i64,
    name: String,
    name_km: Option<String>,
    name_fr: Option<String>,
    source_lang: Option<String>,
    quantity: Option<String>,
    status: String,
    created_by: String,
    created_at: DateTime<Utc>,
    purchased_at: Option<DateTime<Utc>>,
    purchased_by: Option<String>,
    archived_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Serialize)]
struct ItemOut {
    id: i64,
    name: String,
    name_km: Option<String>,
    name_fr: Option<String>,
    source_lang: Option<String>,
    quantity: Option<String>,
    status: String,
    created_by: String,
    created_at: DateTime<Utc>,
    purchased_at: Option<DateTime<Utc>>,
    purchased_by: Option<String>,
    archived_at: Option<DateTime<Utc>>,
}

impl From<ItemRow> for ItemOut {
    fn from(r: ItemRow) -> Self {
        ItemOut {
            id: r.id,
            name: r.name,
            name_km: r.name_km,
            name_fr: r.name_fr,
            source_lang: r.source_lang,
            quantity: r.quantity,
            status: r.status,
            created_by: r.created_by,
            created_at: r.created_at,
            purchased_at: r.purchased_at,
            purchased_by: r.purchased_by,
            archived_at: r.archived_at,
        }
    }
}

// ── Requêtes ────────────────────────────────────────────────────────────────

async fn list_items(State(pool): State<PgPool>) -> Result<Json<Vec<ItemOut>>, AppError> {
    let rows: Vec<ItemRow> = sqlx::query_as(
        "SELECT id, name, name_km, name_fr, source_lang, quantity, status, created_by, created_at, purchased_at, purchased_by, archived_at FROM food_note.item ORDER BY created_at DESC"
    )
    .fetch_all(&pool)
    .await?;
    Ok(Json(rows.into_iter().map(ItemOut::from).collect()))
}

#[derive(Debug, Deserialize)]
struct CreateBody {
    name: String,
    name_km: Option<String>,
    name_fr: Option<String>,
    source_lang: Option<String>,
    quantity: Option<String>,
}

async fn create_item(
    State(pool): State<PgPool>,
    Extension(claims): Extension<Claims>,
    axum::Json(body): axum::Json<CreateBody>,
) -> Result<(axum::http::StatusCode, Json<ItemOut>), AppError> {
    let row: ItemRow = sqlx::query_as(
        "INSERT INTO food_note.item (name, name_km, name_fr, source_lang, quantity, status, created_by) VALUES ($1, $2, $3, $4, $5, 'todo', $6) RETURNING id, name, name_km, name_fr, source_lang, quantity, status, created_by, created_at, purchased_at, purchased_by, archived_at"
    )
    .bind(&body.name)
    .bind(&body.name_km)
    .bind(&body.name_fr)
    .bind(&body.source_lang)
    .bind(&body.quantity)
    .bind(&claims.sub)
    .fetch_one(&pool)
    .await?;
    Ok((axum::http::StatusCode::CREATED, Json(ItemOut::from(row))))
}

#[derive(Debug, Deserialize)]
struct UpdateBody {
    status: Option<String>,
}

async fn update_item(
    State(pool): State<PgPool>,
    Extension(claims): Extension<Claims>,
    Path(id): Path<i64>,
    axum::Json(body): axum::Json<UpdateBody>,
) -> Result<Json<ItemOut>, AppError> {
    let mut tx = pool.begin().await?;
    let current: (String,) = sqlx::query_as("SELECT status FROM food_note.item WHERE id = $1 FOR UPDATE")
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(AppError::NotFound)?;
    let new_status = body.status.unwrap_or(current.0);
    if !["todo", "done", "archived"].contains(&new_status.as_str()) {
        return Err(AppError::Validation(format!("status invalide (attendu: todo, done, archived)")));
    }
    let (purchased_at, purchased_by, archived_at) = match new_status.as_str() {
        "done" => (Some(chrono::Utc::now()), Some(claims.sub.clone()), None),
        "archived" => {
            // Garder purchased_at/purchased_by existants, seulement archived_at change
            let (pa, pb): (Option<chrono::DateTime<chrono::Utc>>, Option<String>) = sqlx::query_as(
                "SELECT purchased_at, purchased_by FROM food_note.item WHERE id = $1"
            )
            .bind(id)
            .fetch_one(&mut *tx)
            .await?;
            (pa, pb, Some(chrono::Utc::now()))
        }
        _ => (None, None, None),
    };
    sqlx::query(
        "UPDATE food_note.item SET status = $2, purchased_at = $3, purchased_by = $4, archived_at = $5 WHERE id = $1"
    )
    .bind(id)
    .bind(&new_status)
    .bind(purchased_at)
    .bind(&purchased_by)
    .bind(archived_at)
    .execute(&mut *tx)
    .await?;
    let row: ItemRow = sqlx::query_as(
        "SELECT id, name, name_km, name_fr, source_lang, quantity, status, created_by, created_at, purchased_at, purchased_by, archived_at FROM food_note.item WHERE id = $1"
    )
    .bind(id)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Json(ItemOut::from(row)))
}

async fn translate_text(text: &str, to: &str) -> Result<String, AppError> {
    if text.chars().count() > 200 {
        return Err(AppError::Validation("texte trop long (max 200 caractères)".into()));
    }
    let api_key = std::env::var("OPENCODE_API_KEY").map_err(|_| AppError::Unavailable)?;
    let prompt = if to == "km" {
        format!(
            "Traduis ce terme alimentaire en khmer. Réponds UNIQUEMENT avec la traduction khmère, rien d'autre, pas d'explication.             Les termes alimentaires courants en khmer utilisent souvent des emprunts français ou anglais             (ex: café = កាហ្វេ, beurre = ប័រ, pomme = ប៉ុម, carotte = ការ៉ុត, citron = ក្រូច).             Ne traduis pas littéralement si un emprunt existe. Texte : {}",
            text
        )
    } else {
        format!(
            "Traduis ce texte en français. Réponds UNIQUEMENT avec la traduction, rien d'autre. Texte : {}",
            text
        )
    };

    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(20))
        .build()
        .map_err(|e| AppError::ExternalApi(e.to_string()))?;
    let resp = client
        .post("https://opencode.ai/inference/go/openai/v1/chat/completions")
        .header("Authorization", format!("Bearer {}", api_key))
        .header("Content-Type", "application/json")
        .header("User-Agent", "chetaku-rs/1.0")
        .header("x-opencode-session", "food-note-translate")
        .json(&serde_json::json!({
            "model": "glm-5.3-flash",
            "messages": [{"role": "user", "content": prompt}],
            "max_tokens": 200
        }))
        .send()
        .await
        .map_err(|e| AppError::ExternalApi(e.to_string()))?;

    let json: serde_json::Value = resp.json().await.map_err(|e| AppError::ExternalApi(e.to_string()))?;
    let raw = json["choices"][0]["message"]["content"]
        .as_str()
        .unwrap_or("")
        .trim();

    let translation = if to == "km" {
        raw.chars()
            .filter(|c| (*c >= '\u{1780}' && *c <= '\u{17FF}') || *c == ' ' || *c == '\u{17D4}' || *c == '\u{17D5}')
            .collect::<String>()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
    } else {
        raw.to_string()
    };

    Ok(translation)
}

#[derive(Debug, Deserialize)]
struct TranslateBody {
    text: String,
    to: String,
}

#[derive(Debug, Serialize)]
struct TranslateOut {
    translation: String,
}

async fn translate(
    Extension(claims): Extension<Claims>,
    axum::Json(body): axum::Json<TranslateBody>,
) -> Result<Json<TranslateOut>, AppError> {
    let translation = translate_text(&body.text, &body.to).await?;
    Ok(Json(TranslateOut { translation }))
}

async fn backfill(
    State(pool): State<PgPool>,
    Extension(claims): Extension<Claims>,
) -> Result<Json<serde_json::Value>, AppError> {
    let rows: Vec<ItemRow> = sqlx::query_as(
        "SELECT id, name, name_km, name_fr, source_lang, quantity, status, created_by, created_at, purchased_at, purchased_by, archived_at          FROM food_note.item          WHERE (name_km IS NULL OR btrim(name_km) = '') OR (name_fr IS NULL OR btrim(name_fr) = '')          ORDER BY created_at DESC          LIMIT 200"
    )
    .fetch_all(&pool)
    .await?;

    let mut updated = 0i64;
    let mut errors: Vec<String> = Vec::new();

    for r in rows {
        let mut km = r.name_km.clone().unwrap_or_default();
        let mut fr = r.name_fr.clone().unwrap_or_default();
        if fr.trim().is_empty() {
            fr = r.name.clone();
        }
        let km_empty = km.trim().is_empty();
        let fr_empty = fr.trim().is_empty();

        if km_empty && fr_empty {
            continue;
        }

        if km_empty && !fr_empty {
            match translate_text(fr.trim(), "km").await {
                Ok(tr) if !tr.trim().is_empty() => {
                    if let Err(e) = sqlx::query("UPDATE food_note.item SET name_km = $2 WHERE id = $1")
                        .bind(r.id)
                        .bind(&tr)
                        .execute(&pool)
                        .await
                    {
                        errors.push(format!("{}: db {}", r.id, e));
                    } else {
                        updated += 1;
                    }
                }
                Ok(_) => errors.push(format!("{}: traduction khmer vide", r.id)),
                Err(e) => errors.push(format!("{}: {}", r.id, e)),
            }
        } else if fr_empty && !km_empty {
            match translate_text(km.trim(), "fr").await {
                Ok(tr) if !tr.trim().is_empty() => {
                    if let Err(e) = sqlx::query("UPDATE food_note.item SET name = $2, name_fr = $3 WHERE id = $1")
                        .bind(r.id)
                        .bind(&tr)
                        .bind(&tr)
                        .execute(&pool)
                        .await
                    {
                        errors.push(format!("{}: db {}", r.id, e));
                    } else {
                        updated += 1;
                    }
                }
                Ok(_) => errors.push(format!("{}: traduction française vide", r.id)),
                Err(e) => errors.push(format!("{}: {}", r.id, e)),
            }
        }
    }

    Ok(Json(serde_json::json!({
        "updated": updated,
        "errors": errors
    })))
}

async fn delete_item(
    State(pool): State<PgPool>,
    Path(id): Path<i64>,
) -> Result<axum::http::StatusCode, AppError> {
    let found = sqlx::query("DELETE FROM food_note.item WHERE id = $1")
        .bind(id)
        .execute(&pool)
        .await?
        .rows_affected();
    if found == 0 {
        return Err(AppError::NotFound);
    }
    Ok(axum::http::StatusCode::NO_CONTENT)
}