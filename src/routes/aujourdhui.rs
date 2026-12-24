//! Page « Aujourd'hui » de job-dashboard : un seul objet S3, aucune base (la Serverless SQL ne se réveille pas).
//! `POST /aujourdhui` : bilan envoyé par le skill (`x-runs-token` = `RUNS_WRITE_TOKEN`), forme stricte, ≤ 256 Ko.
//! `GET /aujourdhui` : même garde que les lectures de `/runs` (JWT Logto en liste blanche, ou jeton machine).

use axum::{
    body::Bytes,
    extract::DefaultBodyLimit,
    http::{header, HeaderMap},
    response::{IntoResponse, Response},
    routing::{get, MethodRouter},
    Json,
};
use chrono::{DateTime, FixedOffset, NaiveDate, NaiveTime};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::{error::AppError, routes::runs, s3cache};

pub const MAX_BODY: usize = 256 * 1024;
const KEY: &str = "aujourdhui/aujourdhui.json";
const MAX_LINES: usize = 500;
const MAX_TEXT: usize = 2000;

pub fn route<S: Clone + Send + Sync + 'static>() -> MethodRouter<S> {
    get(read).post(write).layer(DefaultBodyLimit::max(MAX_BODY))
}

/// Forme à écrire dans le bucket : seuls les champs connus, ou le motif du refus.
pub fn validate(body: &[u8]) -> Result<Vec<u8>, String> {
    let bilan: Bilan = serde_json::from_slice(body).map_err(|e| format!("JSON invalide: {e}"))?;
    if bilan.version != 1 {
        return Err("version inconnue (1 attendue)".into());
    }
    let out = serde_json::to_value(&bilan).map_err(|e| e.to_string())?;
    bounded(&out)?;
    serde_json::to_vec(&out).map_err(|e| e.to_string())
}

/// Bornes communes à tout le document : longueur des textes et des listes.
fn bounded(v: &Value) -> Result<(), String> {
    match v {
        Value::String(s) if s.chars().count() > MAX_TEXT => Err(format!("texte trop long (≤ {MAX_TEXT})")),
        Value::Array(a) if a.len() > MAX_LINES => Err(format!("liste trop longue (≤ {MAX_LINES})")),
        Value::Array(a) => a.iter().try_for_each(bounded),
        Value::Object(o) => o.values().try_for_each(bounded),
        _ => Ok(()),
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Bilan {
    version: u8,
    genere_le: Stamp,
    #[serde(default)]
    depuis: Option<Stamp>,
    #[serde(default)]
    snapshot_reference: Option<Stamp>,
    blocs: Blocs,
    /// Facultatif : les envois antérieurs ne l'ont pas.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    chronologie: Option<Chronologie>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Chronologie {
    jour: Day,
    lignes: Vec<Evenement>,
    #[serde(default)]
    decisions: Vec<DecisionDuJour>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    exclusions: Option<Exclusions>,
    #[serde(default)]
    limites: Vec<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Exclusions {
    #[serde(default)]
    bots: u32,
    #[serde(default)]
    sonar: u32,
    #[serde(default)]
    suppressions: u32,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
enum TypeEvenement {
    Merge,
    Mr,
    Review,
    Push,
    Jira,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Evenement {
    heure: Hour,
    r#type: TypeEvenement,
    libelle: String,
    titre: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    acteur: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    r#ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    lien: Option<HttpsUrl>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    epic: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    source: Option<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct DecisionDuJour {
    sujet: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reponse: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    item: Option<u64>,
}

/// Texte d'une forme imposée, réécrit tel que reçu.
macro_rules! checked_text {
    ($name:ident, $why:literal, $ok:expr) => {
        #[derive(Serialize)]
        #[serde(transparent)]
        struct $name(String);

        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
                let s = String::deserialize(d)?;
                let ok: fn(&str) -> bool = $ok;
                if !ok(&s) {
                    return Err(serde::de::Error::custom($why));
                }
                Ok($name(s))
            }
        }
    };
}
checked_text!(Day, "jour attendu au format AAAA-MM-JJ", |s| s.len() == 10 && NaiveDate::parse_from_str(s, "%Y-%m-%d").is_ok());
checked_text!(Hour, "heure attendue au format HH:MM", |s| s.len() == 5 && NaiveTime::parse_from_str(s, "%H:%M").is_ok());
checked_text!(HttpsUrl, "lien https attendu", |s| s.starts_with("https://"));

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Blocs {
    chantiers: Block<Chantier>,
    bots: Block<Bot>,
    decisions: Block<Decision>,
    mr: Block<Mr>,
    recettes: Block<Recette>,
    conso: Block<Conso>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Block<T> {
    source: String,
    maj: Option<Stamp>,
    #[serde(default)]
    partiel: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    erreur: Option<String>,
    lignes: Vec<T>,
}

/// Date ISO avec fuseau, réécrite telle que reçue.
#[derive(Serialize)]
#[serde(transparent)]
struct Stamp(String);

impl<'de> Deserialize<'de> for Stamp {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        DateTime::<FixedOffset>::parse_from_rfc3339(&s).map_err(serde::de::Error::custom)?;
        Ok(Stamp(s))
    }
}

macro_rules! line {
    ($name:ident { $($req:ident),* ; $($opt:ident: $ty:ty),* }) => {
        #[derive(Deserialize, Serialize)]
        #[serde(deny_unknown_fields)]
        struct $name {
            $($req: String,)*
            $(#[serde(default, skip_serializing_if = "Option::is_none")] $opt: Option<$ty>,)*
        }
    };
}
line!(Chantier { id ; titre: String, attend: String, mouvements: Vec<Mouvement>, etat: String, avance: String, preuve: String, raison: String, dernier_mouvement: Stamp, prochaine_action: String });
line!(Mouvement { r#type, r#ref, apres ; titre: String, lien: String, avant: String, attend: String });
line!(Bot { nom ; fait: Vec<String>, en_attente: Vec<String> });
line!(Decision { sujet ; r#ref: String, depuis: Stamp });
line!(Mr { r#ref ; etat: String, attend: String, depuis: Stamp });
line!(Recette { r#ref ; etat: String, detail: String });
line!(Conso { libelle ; valeur: String, niveau: String });

async fn write(headers: HeaderMap, body: Bytes) -> Result<Json<Value>, AppError> {
    let given = headers.get("x-runs-token").and_then(|v| v.to_str().ok()).unwrap_or("");
    if !runs::token_ok(std::env::var("RUNS_WRITE_TOKEN").ok().as_deref(), given) {
        return Err(AppError::Unauthorized);
    }
    let out = validate(&body).map_err(AppError::Validation)?;
    s3cache::put_raw(KEY, &out).await.map_err(|e| {
        tracing::warn!("aujourdhui: écriture S3 échouée: {e}");
        AppError::Storage
    })?;
    Ok(Json(json!({ "ok": true })))
}

async fn read(headers: HeaderMap) -> Result<Response, AppError> {
    runs::guard(&headers).await?;
    let found = s3cache::get_raw(KEY).await.map_err(|e| {
        tracing::warn!("aujourdhui: lecture S3 échouée: {e}");
        AppError::Storage
    })?;
    let body = found.ok_or(AppError::NotFound)?;
    Ok(([(header::CONTENT_TYPE, "application/json"), (header::CACHE_CONTROL, "no-store")], body).into_response())
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{body::Body, http::{Request, StatusCode}, Router};
    use tower::ServiceExt;

    fn bilan() -> Value {
        let block = |lignes: Value| json!({ "source": "demo", "maj": "2030-01-15T12:00:00+01:00", "lignes": lignes });
        json!({
            "version": 1,
            "genere_le": "2030-01-15T12:05:00+01:00",
            "depuis": "2030-01-15T08:00:00+01:00",
            "snapshot_reference": null,
            "blocs": {
                "chantiers": block(json!([{ "id": "epic-demo", "etat": "en cours", "avance": "oui", "preuve": "!900 mergée" }])),
                "bots": block(json!([{ "nom": "Bot Alpha", "fait": ["x"], "en_attente": [] }])),
                "decisions": block(json!([{ "ref": "item 1", "sujet": "?" }])),
                "mr": block(json!([{ "ref": "!901", "etat": "conflit" }])),
                "recettes": block(json!([{ "ref": "DEMO-1", "etat": "verdict_attendu" }])),
                "conso": { "source": "demo", "maj": null, "partiel": true, "erreur": "non lu", "lignes": [{ "libelle": "Quota", "valeur": "40 %", "niveau": "ok" }] },
            }
        })
    }

    fn check(v: &Value) -> Result<Vec<u8>, String> {
        validate(v.to_string().as_bytes())
    }

    #[test]
    fn accepte_un_bilan_et_garde_son_contenu() {
        let out: Value = serde_json::from_slice(&check(&bilan()).unwrap()).unwrap();
        assert_eq!(out["blocs"]["chantiers"]["lignes"][0]["preuve"], "!900 mergée");
        assert_eq!(out["blocs"]["decisions"]["lignes"][0]["ref"], "item 1");
        assert_eq!(out["genere_le"], "2030-01-15T12:05:00+01:00");
    }

    #[test]
    fn garde_le_detail_des_mouvements_et_accepte_les_champs_nuls() {
        let mut v = bilan();
        let c = &mut v["blocs"]["chantiers"]["lignes"][0];
        c["titre"] = json!("Épic de démonstration");
        c["attend"] = Value::Null;
        c["mouvements"] = json!([{ "type": "mr", "ref": "!900", "titre": "Démo", "lien": "https://example.test/900", "avant": null, "apres": "mergée", "attend": null }]);
        let out: Value = serde_json::from_slice(&check(&v).unwrap()).unwrap();
        let c = &out["blocs"]["chantiers"]["lignes"][0];
        assert_eq!(c["titre"], "Épic de démonstration");
        assert_eq!(c["mouvements"][0]["type"], "mr");
        assert_eq!(c["mouvements"][0]["ref"], "!900");
        assert_eq!(c["mouvements"][0]["apres"], "mergée");
    }

    #[test]
    fn refuse_un_mouvement_mal_forme() {
        let ok = json!({ "type": "mr", "ref": "!900", "apres": "mergée" });
        let cases = [
            ("champ inconnu", json!([{ "type": "mr", "ref": "!900", "apres": "x", "client": "y" }])),
            ("apres absent", json!([{ "type": "mr", "ref": "!900" }])),
            ("texte trop long", json!([{ "type": "mr", "ref": "!900", "apres": "a".repeat(MAX_TEXT + 1) }])),
            ("trop de mouvements", json!(vec![ok.clone(); MAX_LINES + 1])),
        ];
        for (name, mouvements) in cases {
            let mut v = bilan();
            v["blocs"]["chantiers"]["lignes"][0]["mouvements"] = mouvements;
            assert!(check(&v).is_err(), "accepté à tort : {name}");
        }
    }

    #[test]
    fn refuse_tout_ecart_de_forme() {
        type Edit = fn(&mut Value);
        let edits: [(&str, Edit); 10] = [
            ("version", |v| v["version"] = json!(2)),
            ("date", |v| v["genere_le"] = json!("ce matin")),
            ("date de bloc", |v| v["blocs"]["mr"]["maj"] = json!("hier")),
            ("champ racine inconnu", |v| v["token"] = json!("x")),
            ("bloc inconnu", |v| v["blocs"]["extra"] = json!({})),
            ("bloc manquant", |v| { v["blocs"].as_object_mut().unwrap().remove("conso"); }),
            ("champ de ligne inconnu", |v| v["blocs"]["mr"]["lignes"][0]["client"] = json!("x")),
            ("ligne non objet", |v| v["blocs"]["bots"]["lignes"] = json!(["x"])),
            ("texte trop long", |v| v["blocs"]["decisions"]["lignes"][0]["sujet"] = json!("a".repeat(MAX_TEXT + 1))),
            ("trop de lignes", |v| v["blocs"]["decisions"]["lignes"] = json!(vec![json!({ "ref": "r", "sujet": "s" }); MAX_LINES + 1])),
        ];
        for (name, edit) in edits {
            let mut v = bilan();
            edit(&mut v);
            assert!(check(&v).is_err(), "accepté à tort : {name}");
        }
        assert!(validate(b"pas du json").is_err());
        assert!(validate(b"[]").is_err());
    }

    async fn status(method: &str, headers: &[(&str, &str)], body: Vec<u8>) -> StatusCode {
        let mut r = Request::builder().method(method).uri("/aujourdhui");
        for (k, v) in headers {
            r = r.header(*k, *v);
        }
        let app: Router = Router::new().route("/aujourdhui", route());
        app.oneshot(r.body(Body::from(body)).unwrap()).await.unwrap().status()
    }

    fn avec_chronologie() -> Value {
        let mut v = bilan();
        v["chronologie"] = json!({
            "jour": "2030-01-15",
            "lignes": [
                { "heure": "09:05", "type": "merge", "libelle": "MR mergée", "acteur": "personne_demo", "titre": "Démo", "ref": "!900", "lien": "https://example.test/900", "epic": "Épic démo", "source": "GitLab" },
                { "heure": "10:00", "type": "jira", "libelle": "A → B", "titre": "DEMO-1", "lien": null }
            ],
            "decisions": [{ "sujet": "Question ?", "reponse": "Oui", "item": 12 }],
            "exclusions": { "bots": 3, "sonar": 2, "suppressions": 1 },
            "limites": ["Historique Jira tronqué"]
        });
        v
    }

    #[test]
    fn accepte_la_chronologie_et_reste_compatible_sans() {
        let out: Value = serde_json::from_slice(&check(&avec_chronologie()).unwrap()).unwrap();
        let c = &out["chronologie"];
        assert_eq!(c["lignes"][0]["type"], "merge");
        assert_eq!(c["lignes"][0]["ref"], "!900");
        assert_eq!(c["decisions"][0]["item"], 12);
        assert_eq!(c["exclusions"]["sonar"], 2);
        assert_eq!(c["limites"][0], "Historique Jira tronqué");
        let sans: Value = serde_json::from_slice(&check(&bilan()).unwrap()).unwrap();
        assert!(sans.get("chronologie").is_none());
    }

    #[test]
    fn refuse_une_chronologie_mal_formee() {
        type Edit = fn(&mut Value);
        let edits: [(&str, Edit); 11] = [
            ("champ inconnu", |c| c["client"] = json!("x")),
            ("champ de ligne inconnu", |c| c["lignes"][0]["detail"] = json!("x")),
            ("champ de décision inconnu", |c| c["decisions"][0]["source"] = json!("x")),
            ("exclusion inconnue", |c| c["exclusions"]["bot"] = json!(1)),
            ("sans heure", |c| { c["lignes"][0].as_object_mut().unwrap().remove("heure"); }),
            ("heure", |c| c["lignes"][0]["heure"] = json!("9h05")),
            ("jour", |c| c["jour"] = json!("15/01/2030")),
            ("type", |c| c["lignes"][0]["type"] = json!("autre")),
            ("lien non https", |c| c["lignes"][0]["lien"] = json!("http://example.test")),
            ("texte trop long", |c| c["limites"] = json!(["a".repeat(MAX_TEXT + 1)])),
            ("trop de lignes", |c| c["lignes"] = json!(vec![c["lignes"][0].clone(); MAX_LINES + 1])),
        ];
        for (name, edit) in edits {
            let mut v = avec_chronologie();
            edit(&mut v["chronologie"]);
            assert!(check(&v).is_err(), "accepté à tort : {name}");
        }
    }

    #[tokio::test]
    async fn corps_au_dela_de_256_ko_refuse_en_413() {
        assert_eq!(status("POST", &[], vec![b' '; MAX_BODY + 1]).await, StatusCode::PAYLOAD_TOO_LARGE);
    }

    #[tokio::test]
    async fn sans_jeton_ni_session_rien_ne_passe() {
        assert_eq!(status("POST", &[], bilan().to_string().into_bytes()).await, StatusCode::UNAUTHORIZED);
        assert_eq!(status("POST", &[("x-runs-token", "faux-jeton-de-test-000")], b"{}".to_vec()).await, StatusCode::UNAUTHORIZED);
        assert_eq!(status("GET", &[], Vec::new()).await, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn aucune_autre_methode_d_ecriture() {
        for m in ["PUT", "PATCH", "DELETE"] {
            assert_eq!(status(m, &[], Vec::new()).await, StatusCode::METHOD_NOT_ALLOWED, "{m}");
        }
    }
}
