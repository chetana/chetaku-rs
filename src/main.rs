mod auth;
mod db;
mod error;
mod models;
mod routes;
mod s3cache;
mod sync;

use axum::{Router, extract::DefaultBodyLimit, routing::{get, patch, post, put}};
use axum::{extract::Request, http::StatusCode, middleware::{from_fn, Next}, response::Response};
use tower_http::cors::{AllowHeaders, Any, CorsLayer};
use tower_http::trace::TraceLayer;
use tracing_subscriber::{layer::SubscriberExt, util::SubscriberInitExt};
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

// ── Rate-limit par IP (protection anti-bot / anti-abus de coût) ──────────────
// Fenêtre glissante en mémoire : RL_MAX requêtes par IP sur RL_WINDOW → 429 au-delà.
// Best-effort : l'état est perdu au scale-to-zero (sans gravité pour une protection).
const RL_WINDOW: Duration = Duration::from_secs(60);
const RL_MAX: usize = 120; // 120 req/min/IP : large pour un humain, borne un bot

fn rl_map() -> &'static Mutex<HashMap<String, Vec<Instant>>> {
    static M: OnceLock<Mutex<HashMap<String, Vec<Instant>>>> = OnceLock::new();
    M.get_or_init(|| Mutex::new(HashMap::new()))
}

// IP du client derrière Cloudflare puis Caddy. X-Forwarded-For se lit par la DROITE : Cloudflare AJOUTE l'IP réelle à ce qu'envoie
// le client, donc le premier élément est falsifiable (un bot en tire une IP neuve par requête et contourne la limite).
// 1) CF-Connecting-IP (posé par Cloudflare ; Caddy le retire des requêtes qui ne viennent pas de Cloudflare, voir infra/box/Caddyfile),
// 2) sinon le DERNIER élément de X-Forwarded-For (ajouté par notre proxy), 3) sinon « unknown ».
fn client_ip(req: &Request) -> String {
    let h = req.headers();
    let valid = |s: &str| s.parse::<std::net::IpAddr>().is_ok();
    h.get("cf-connecting-ip")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| valid(s))
        .or_else(|| {
            h.get("x-forwarded-for")
                .and_then(|v| v.to_str().ok())
                .and_then(|s| s.rsplit(',').next())
                .map(str::trim)
                .filter(|s| !s.is_empty())
        })
        .map(str::to_string)
        .unwrap_or_else(|| "unknown".to_string())
}

async fn rate_limit(req: Request, next: Next) -> Result<Response, StatusCode> {
    let ip = client_ip(&req);
    let now = Instant::now();
    {
        let mut map = rl_map().lock().unwrap();
        let hits = map.entry(ip).or_default();
        hits.retain(|t| now.duration_since(*t) < RL_WINDOW);
        if hits.len() >= RL_MAX {
            return Err(StatusCode::TOO_MANY_REQUESTS);
        }
        hits.push(now);
        // nettoyage opportuniste pour borner la mémoire
        if map.len() > 5000 {
            map.retain(|_, v| v.iter().any(|t| now.duration_since(*t) < RL_WINDOW));
        }
    }
    Ok(next.run(req).await)
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    // Charge .env si présent (dev local)
    dotenvy::dotenv().ok();

    // Logs
    tracing_subscriber::registry()
        .with(tracing_subscriber::EnvFilter::try_from_default_env()
            .unwrap_or_else(|_| "chetaku=debug,tower_http=debug".into()))
        .with(tracing_subscriber::fmt::layer())
        .init();

    // Pool DB (paresseux : ne se connecte pas au boot)
    let pool = db::create_pool().await?;
    // Migrations : PAS à chaque démarrage (ça réveillerait la Serverless SQL à chaque cold-start).
    // Le schéma prod est stable ; pour appliquer une nouvelle migration, déployer avec RUN_MIGRATIONS=1.
    if std::env::var("RUN_MIGRATIONS").as_deref() == Ok("1") {
        db::run_migrations(&pool).await?;
    } else {
        tracing::info!("migrations ignorées au boot (RUN_MIGRATIONS!=1) — base non réveillée");
    }

    // CORS — autorise chetana.dev + chetlys + localhost dev
    let cors = CorsLayer::new()
        .allow_origin([
            "https://chetana.fr".parse().unwrap(),
            "https://chetana.dev".parse().unwrap(),
            "https://happy-lys-2026.chetana.fr".parse().unwrap(),
            "https://job-dashboard.chetana.fr".parse().unwrap(),
            "https://chetlys.vercel.app".parse().unwrap(),
            "http://localhost:3000".parse().unwrap(),
            "http://localhost:5173".parse().unwrap(),
        ])
        .allow_methods(Any)
        .allow_headers(AllowHeaders::mirror_request());

    // Router
    let app = Router::new()
        .route("/health",                    get(routes::health::handler))
        // ── medialist / strava / voyage RETIRÉS (2026-08-10) : expérimentations sans valeur CV
        //    qui réveillaient la Serverless SQL (bots/crawls) → endpoints supprimés = 0 fuite.
        //    Le code des handlers reste dans routes/ (dormant) au cas où on rebâtirait plus tard.
        // Portfolio / CV
        .route("/blog",                      get(routes::blog::list))
        .route("/blog/{slug}",               get(routes::blog::get_one))
        .route("/projects",                  get(routes::portfolio::list_projects))
        .route("/projects/{slug}",           get(routes::portfolio::get_project))
        .route("/experiences",               get(routes::portfolio::list_experiences))
        .route("/skills",                    get(routes::portfolio::list_skills))
        // happy-lys-2026 : état des bons à valoir (objet S3 fixe, secret dans l'URL, schéma strict)
        .route("/happy-lys/{token}/state",   get(routes::happy_lys::get_state)
                                              .put(routes::happy_lys::put_state).layer(DefaultBodyLimit::max(4096)))
        // Automatisations : rapports des timers (token machine RUNS_WRITE_TOKEN)
        .route("/runs",                      post(routes::runs::create).layer(DefaultBodyLimit::max(routes::runs::MAX_BODY))
                                              .get(routes::runs::list))
        .route("/impacts",                   get(routes::impacts::list))
        .route("/live-sessions",             get(routes::live_sessions::list))
        .route("/live-sessions/{machine}",   put(routes::live_sessions::put).layer(DefaultBodyLimit::max(routes::live_sessions::MAX_BODY)))
        .route("/automations/status",        get(routes::automations::status))
        .route("/digest",                    get(routes::digest::digest))
        .route("/runs/summary",              get(routes::runs::summary))
        .route("/runs/{id}",                 get(routes::runs::get_one))
        .route("/runs/{id}/report",          get(routes::runs::report))
        // job-dashboard, page « Aujourd'hui » : bilan en objet S3 (POST jeton machine, GET JWT)
        .route("/aujourdhui",                routes::aujourdhui::route())
        // Mégaplan Claude Cloud : update HMAC dédié (POST serveur-à-serveur, GET JWT)
        .route("/cloud/plan-update",        routes::cloud_plan_update::route())
        .route("/cloud/plan-update/work-queue", routes::cloud_plan_update::work_queue_route())
        // Contact
        .route("/comments/{post_id}",        get(routes::contact::list_comments))
        .route("/comments",                  post(routes::contact::create_comment))
        .route("/messages",                  post(routes::contact::create_message))
        // Admin write endpoints (protected by x-api-key)
        .route("/blog",                      post(routes::admin::create_blog))
        .route("/blog/{slug}",               patch(routes::admin::update_blog).delete(routes::admin::delete_blog))
        .route("/projects",                  post(routes::admin::create_project))
        .route("/projects/{slug}",           patch(routes::admin::update_project).delete(routes::admin::delete_project))
        .route("/experiences",               post(routes::admin::create_experience))
        .route("/experiences/{id}",          patch(routes::admin::update_experience).delete(routes::admin::delete_experience))
        .route("/skills",                    post(routes::admin::create_skill))
        .route("/skills/{id}",               patch(routes::admin::update_skill).delete(routes::admin::delete_skill))
        .layer(cors)
        // /lys porte son propre CORS et son garde d'auth ; TraceLayer et rate_limit ci-dessous le couvrent aussi.
        .merge(routes::lys::router())
        .merge(routes::food_note::router())
        .merge(routes::duo::router())
        .merge(routes::dossiers::router())
        .merge(routes::board::router())
        .layer(TraceLayer::new_for_http())
        .layer(from_fn(rate_limit))
        .with_state(pool);

    let port = std::env::var("PORT").unwrap_or_else(|_| "8080".to_string());
    let addr = format!("0.0.0.0:{port}");
    tracing::info!("chetaku-rs listening on {addr}");

    let listener = tokio::net::TcpListener::bind(&addr).await?;
    axum::serve(listener, app).await?;
    Ok(())
}

#[cfg(test)]
mod rate_limit_tests {
    use super::*;
    use axum::{body::Body, routing::get as g};
    use tower::ServiceExt;

    // Même empilement que `main` : un fallback 404 (chemin de scanner) doit être limité comme le reste.
    fn app() -> Router {
        Router::new().route("/ok", g(|| async { "ok" })).fallback(|| async { StatusCode::NOT_FOUND }).layer(from_fn(rate_limit))
    }

    async fn hit(path: &str, headers: &[(&str, &str)]) -> StatusCode {
        let mut r = axum::http::Request::builder().uri(path);
        for (k, v) in headers {
            r = r.header(*k, *v);
        }
        app().oneshot(r.body(Body::empty()).unwrap()).await.unwrap().status()
    }

    #[tokio::test]
    async fn limite_aussi_les_chemins_inconnus() {
        let h = [("cf-connecting-ip", "198.51.100.10")];
        for _ in 0..RL_MAX {
            assert_eq!(hit("/wp-admin/.env", &h).await, StatusCode::NOT_FOUND);
        }
        assert_eq!(hit("/wp-admin/.env", &h).await, StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(hit("/ok", &h).await, StatusCode::TOO_MANY_REQUESTS, "le quota est partagé entre toutes les routes");
    }

    #[tokio::test]
    async fn un_xff_forge_a_gauche_ne_contourne_pas_la_limite() {
        for i in 0..RL_MAX {
            let forge = format!("10.9.{}.{}, 203.0.113.7", i / 250, i % 250);
            assert_eq!(hit("/ok", &[("x-forwarded-for", &forge)]).await, StatusCode::OK);
        }
        assert_eq!(hit("/ok", &[("x-forwarded-for", "10.99.99.99, 203.0.113.7")]).await, StatusCode::TOO_MANY_REQUESTS);
    }

    #[tokio::test]
    async fn cf_connecting_ip_invalide_est_ignore() {
        let h = [("cf-connecting-ip", "pas-une-ip"), ("x-forwarded-for", "192.0.2.55")];
        for _ in 0..RL_MAX {
            hit("/ok", &h).await;
        }
        assert_eq!(hit("/ok", &[("x-forwarded-for", "192.0.2.55")]).await, StatusCode::TOO_MANY_REQUESTS);
    }
}
