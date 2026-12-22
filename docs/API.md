# API — chetaku-rs

Base URL custom : `https://chetaku.chetana.fr`
Base URL Cloud Run : `https://chetaku.chetana.fr`

## Authentification

Les endpoints en lecture sont **publics**. Les endpoints d'écriture et de sync requièrent un header :

```
x-api-key: <API_KEY>
```

Réponse si clé absente ou invalide : `401 Unauthorized`

---

## GET /health

Vérifie que le service est en ligne.

**Réponse 200 :**
```json
{ "status": "ok", "service": "chetaku-rs" }
```

---

## GET /media

Liste les entrées de la médiathèque.

**Paramètres query :**

| Paramètre | Requis | Valeurs |
|---|---|---|
| `type` | non | `anime`, `game`, `movie`, `series` |
| `status` | non | `completed`, `watching`, `playing`, `dropped`, `plan_to_watch`, `plan_to_play` |

**Exemples :**
```
GET /media                           → toutes les entrées
GET /media?type=anime                → tous les animés
GET /media?type=movie                → tous les films
GET /media?type=game&status=playing  → jeux en cours
```

**Réponse 200 :**
```json
[
  {
    "id": 1,
    "media_type": "anime",
    "external_id": 5114,
    "title": "Fullmetal Alchemist: Brotherhood",
    "title_original": "鋼の錬金術師 FULLMETAL ALCHEMIST",
    "status": "completed",
    "score": 10,
    "episodes_watched": 64,
    "episodes_total": 64,
    "playtime_hours": null,
    "platform": null,
    "cover_url": "https://cdn.myanimelist.net/images/anime/...",
    "genres": ["Action", "Adventure", "Drama", "Fantasy"],
    "creator": "Bones",
    "year": 2009,
    "notes": "Masterpiece",
    "synced_at": "2025-01-15T10:00:00Z",
    "created_at": "2025-01-15T10:00:00Z"
  }
]
```

---

## GET /media/{media_type}/{external_id}

Récupère une entrée par son type et son ID externe (MAL ID, RAWG ID ou TMDB ID).

**Exemple :**
```
GET /media/anime/5114
GET /media/game/3498
GET /media/movie/550
GET /media/series/1396
```

**Réponse 200 :** Objet `MediaEntry` (même format que la liste)

**Réponse 404 :**
```json
{ "error": "not found" }
```

---

## GET /stats

Retourne des statistiques agrégées sur toute la médiathèque.

**Réponse 200 :**
```json
{
  "total_anime": 150,
  "total_games": 45,
  "total_movies": 30,
  "total_series": 12,
  "anime_completed": 120,
  "games_completed": 30,
  "movies_completed": 25,
  "series_completed": 8,
  "anime_watching": 8,
  "games_playing": 3,
  "average_anime_score": 7.84,
  "average_game_score": 8.12,
  "average_movie_score": 7.50,
  "average_series_score": 8.30,
  "total_episodes_watched": 3450,
  "total_playtime_hours": 580,

  "top_genres": [
    { "genre": "Action", "count": 65 }
  ],

  "top_anime_genres": [
    { "genre": "Action", "count": 45, "avg_score": 8.2, "love_score": 369.0 }
  ],

  "top_game_genres": [
    { "genre": "RPG", "count": 12, "avg_score": 8.8, "love_score": 105.6 }
  ],

  "top_movie_genres": [
    { "genre": "Drama", "count": 10, "avg_score": 7.8, "love_score": 78.0 }
  ],

  "top_series_genres": [
    { "genre": "Crime", "count": 5, "avg_score": 9.0, "love_score": 45.0 }
  ],

  "anime_score_distribution": [
    { "score": 8, "count": 45 },
    { "score": 9, "count": 28 },
    { "score": 10, "count": 12 }
  ],

  "game_score_distribution": [
    { "score": 8, "count": 15 }
  ],

  "movie_score_distribution": [
    { "score": 7, "count": 8 }
  ],

  "series_score_distribution": [
    { "score": 9, "count": 4 }
  ],

  "anime_status": [
    { "status": "completed", "count": 120 },
    { "status": "watching", "count": 8 }
  ],

  "game_status": [
    { "status": "completed", "count": 30 }
  ],

  "movie_status": [
    { "status": "completed", "count": 25 }
  ],

  "series_status": [
    { "status": "completed", "count": 8 }
  ],

  "top_anime_studios": [
    { "creator": "Madhouse", "count": 8, "avg_score": 9.1 }
  ],

  "top_game_developers": [
    { "creator": "FromSoftware", "count": 4, "avg_score": 9.5 }
  ],

  "top_movie_directors": [
    { "creator": "Christopher Nolan", "count": 3, "avg_score": 9.2 }
  ],

  "top_series_creators": [
    { "creator": "Vince Gilligan", "count": 2, "avg_score": 9.8 }
  ]
}
```

### Champs notables

- **`top_genres`** — Top 10 genres toutes catégories confondues, triés par `count`
- **`top_anime_genres` / `top_game_genres` / `top_movie_genres` / `top_series_genres`** — Top 10 genres pondérés par score, uniquement sur les entrées notées. `love_score = count × avg_score` (équilibre fréquence et qualité)
- **`top_anime_studios` / `top_game_developers` / `top_movie_directors` / `top_series_creators`** — Top 6 créateurs, triés par nombre d'entrées puis par note moyenne
- **`total_episodes_watched`** — comptabilise anime + series

---

## POST /sync/anime

Synchronise des animés depuis l'API Jikan (MyAnimeList). Requiert `x-api-key`.

**Body :**
```json
{
  "mal_ids": [1, 5114, 11061],
  "status": "completed"
}
```

| Champ | Requis | Défaut |
|---|---|---|
| `mal_ids` | oui | — |
| `status` | non | `"completed"` |

**Comportement :**
- Pour chaque `mal_id`, appelle `https://api.jikan.moe/v4/anime/{id}/full`
- Rate limiting : 400 ms entre chaque appel (limite Jikan : 3 req/sec)
- Upsert dans `media_entries` (conflit sur `(media_type, external_id)` → update)
- Les erreurs individuelles sont loggées mais n'interrompent pas le batch

**Réponse 200 :**
```json
{ "synced": 3, "total": 3 }
```

---

## POST /sync/game

Synchronise des jeux depuis l'API RAWG. Requiert `x-api-key`.

**Body :**
```json
{
  "rawg_ids": [3498, 4200],
  "status": "completed",
  "platform": "PC"
}
```

| Champ | Requis | Défaut |
|---|---|---|
| `rawg_ids` | oui | — |
| `status` | non | `"completed"` |
| `platform` | non | `null` |

**Réponse 200 :**
```json
{ "synced": 2, "total": 2 }
```

---

## POST /sync/movie

Synchronise des films depuis l'API TMDB. Requiert `x-api-key`.

**Body :**
```json
{
  "tmdb_ids": [550, 157336],
  "status": "completed"
}
```

| Champ | Requis | Défaut |
|---|---|---|
| `tmdb_ids` | oui | — |
| `status` | non | `"completed"` |

**Comportement :**
- Pour chaque `tmdb_id`, appelle `GET /movie/{id}` + `GET /movie/{id}/credits` (pour le réalisateur)
- Cover : `https://image.tmdb.org/t/p/w500{poster_path}`
- Langue : `language=fr-FR` pour les titres et synopsis localisés
- Upsert dans `media_entries`

**Réponse 200 :**
```json
{ "synced": 2, "total": 2 }
```

---

## POST /sync/series

Synchronise des séries depuis l'API TMDB. Requiert `x-api-key`.

**Body :**
```json
{
  "tmdb_ids": [1396, 60625],
  "status": "completed"
}
```

| Champ | Requis | Défaut |
|---|---|---|
| `tmdb_ids` | oui | — |
| `status` | non | `"completed"` |

**Comportement :**
- Pour chaque `tmdb_id`, appelle `GET /tv/{id}`
- Extrait : créateur (`created_by[0].name`), nombre de saisons, total d'épisodes
- Cover : `https://image.tmdb.org/t/p/w500{poster_path}`
- Langue : `language=fr-FR`

**Réponse 200 :**
```json
{ "synced": 2, "total": 2 }
```

---

## PATCH /media/{id}

Met à jour une entrée existante. Requiert `x-api-key`.

L'`id` est l'identifiant interne PostgreSQL (pas le MAL ID, RAWG ID ou TMDB ID).

**Body (tous les champs optionnels) :**
```json
{
  "status": "completed",
  "score": 9,
  "episodes_watched": 24,
  "playtime_hours": 80,
  "platform": "PS5",
  "notes": "Excellent jeu"
}
```

**Réponse 200 (succès) :**
```json
{ "updated": true, "id": 42 }
```

**Réponse 200 (aucun champ fourni) :**
```json
{ "updated": false, "reason": "no fields provided" }
```

**Réponse 404 :**
```json
{ "error": "not found" }
```

---

## DELETE /media/{id}

Supprime une entrée. Requiert `x-api-key`.

L'`id` est l'identifiant interne PostgreSQL.

**Réponse 200 :**
```json
{ "deleted": true, "id": 42 }
```

**Réponse 404 :**
```json
{ "error": "not found" }
```

---

---

## GET /strava/activities

Liste les sorties Strava depuis la DB.

**Paramètres query :**

| Paramètre | Requis | Valeurs |
|---|---|---|
| `sport` | non | `cycling`, `running`, `swimming` — absent = toutes |

**Exemples :**
```
GET /strava/activities              → toutes les activités
GET /strava/activities?sport=cycling → sorties vélo
GET /strava/activities?sport=running → sorties course
```

**Réponse 200 :**
```json
[
  {
    "id": 12345678,
    "name": "Sortie matinale",
    "sport_type": "Ride",
    "start_date": "2025-04-15T06:30:00Z",
    "distance_m": 45200.5,
    "moving_time_s": 5400,
    "elapsed_time_s": 5800,
    "elevation_gain_m": 320.0,
    "average_speed_ms": 8.37,
    "max_speed_ms": 14.2,
    "average_watts": 185.0,
    "average_heartrate": 148.0,
    "max_heartrate": 172.0,
    "average_cadence": 88.0,
    "calories": 980.0,
    "kudos_count": 5,
    "pr_count": 1,
    "trainer": false,
    "commute": false,
    "map_polyline": "abcdef...",
    "synced_at": "2025-04-15T10:00:00Z"
  }
]
```

---

## GET /strava/stats

Retourne des statistiques agrégées des activités Strava. Résultat mis en cache dans `stats_cache` (TTL 30s).

**Paramètres query :**

| Paramètre | Requis | Valeurs |
|---|---|---|
| `sport` | non | `cycling`, `running`, `swimming` — absent = toutes |

**Réponse 200 :**
```json
{
  "total_rides": 275,
  "total_km": 4936.0,
  "total_elevation_m": 32450.0,
  "total_moving_time_s": 648000,
  "best_ride_km": 100.1,
  "best_elevation_m": 363.5,
  "average_km_per_ride": 17.9,
  "monthly": [
    { "month": "2025-04", "km": 53.3, "elevation_m": 234.0, "rides": 1 }
  ],
  "by_sport_type": [
    { "sport_type": "Ride", "count": 250, "km": 4500.0 },
    { "sport_type": "VirtualRide", "count": 25, "km": 436.0 }
  ],
  "top_rides": [
    {
      "id": 12345678,
      "name": "Gran Fondo",
      "start_date": "2025-06-01T07:00:00Z",
      "distance_m": 100112.0,
      "elevation_gain_m": 363.5,
      "moving_time_s": 12600,
      "average_speed_ms": 7.95
    }
  ]
}
```

`monthly` couvre les 12 derniers mois. `top_rides` = top 5 par distance.

---

## POST /strava/sync

Synchronise toutes les activités depuis l'API Strava (pagination complète). Requiert `x-api-key`.

**Body :** aucun

**Comportement :**
- Rafraîchit l'access token via le `STRAVA_REFRESH_TOKEN`
- Pagine `GET /athlete/activities?per_page=200&page=N` jusqu'à réponse vide
- 400ms entre chaque page (rate limit Strava : 100 req/15min)
- Upsert dans `strava_activities` (conflit sur `id`)
- Après sync : invalide toutes les clés `strava_%` de `stats_cache`

**Réponse 200 :**
```json
{ "synced": 275, "total": 275 }
```

---

---

## GET /voyage

Liste tous les voyages, triés par `date_start DESC`.

**Réponse 200 :**
```json
[
  {
    "id": 1,
    "title": "Cambodge — mars 2024",
    "country_code": "KH",
    "country_name": "Cambodge",
    "continent": "Asie",
    "date_start": "2024-03-10",
    "date_end": "2024-03-25",
    "lat": 11.55,
    "lng": 104.9167,
    "distance_km": 17500,
    "cover_gcs_path": "voyages/cambodge-2024/cover.jpg",
    "notes": "Angkor Wat au lever du soleil.",
    "created_at": "2025-01-01T00:00:00Z"
  }
]
```

---

## GET /voyage/stats

Statistiques agrégées des voyages. Résultat mis en cache (`voyage_stats`, TTL 30s).

**Réponse 200 :**
```json
{
  "total_trips": 12,
  "total_countries": 8,
  "total_km": 145000,
  "continents": ["Asie", "Europe"],
  "by_year": [
    { "year": 2024, "trips": 3 },
    { "year": 2023, "trips": 2 }
  ]
}
```

---

## POST /voyage

Crée un voyage. Requiert `x-api-key`.

**Body :**
```json
{
  "title": "Cambodge — mars 2024",
  "country_code": "KH",
  "country_name": "Cambodge",
  "continent": "Asie",
  "date_start": "2024-03-10",
  "date_end": "2024-03-25",
  "lat": 11.55,
  "lng": 104.9167,
  "distance_km": 17500,
  "cover_gcs_path": "voyages/cambodge-2024/cover.jpg",
  "notes": "Angkor Wat au lever du soleil."
}
```

`cover_gcs_path` et `notes` sont optionnels.

**Réponse 200 :**
```json
{ "created": true, "id": 1 }
```

---

## PATCH /voyage/{id}

Met à jour un voyage. Requiert `x-api-key`. Tous les champs sont optionnels.

**Body :**
```json
{
  "title": "Cambodge — mars 2024 ✨",
  "notes": "Texte mis à jour",
  "cover_gcs_path": "voyages/cambodge-2024/cover-v2.jpg",
  "distance_km": 18000
}
```

**Réponse 200 :**
```json
{ "updated": true, "id": 1 }
```

---

## DELETE /voyage/{id}

Supprime un voyage. Requiert `x-api-key`.

**Réponse 200 :**
```json
{ "deleted": true, "id": 1 }
```

**Réponse 404 :**
```json
{ "error": "not found" }
```

---

## Codes d'erreur

| Code | Description |
|---|---|
| `200` | Succès |
| `400` | Validation — champ requis manquant ou invalide |
| `401` | `x-api-key` absent ou invalide |
| `404` | Ressource introuvable |
| `500` | Erreur base de données |
| `502` | Erreur API externe (Jikan, RAWG, TMDB) |

Format d'erreur :
```json
{ "error": "description de l'erreur" }
```

---

## Portfolio (publics)

### GET /blog

Articles publiés, triés par date décroissante.

**Réponse 200 :** tableau de `{ id, slug, title_fr, title_en, title_km?, excerpt_fr, excerpt_en, excerpt_km?, tags, created_at, updated_at }`

### GET /blog/{slug}

Article complet par slug (champs + `content_fr`, `content_en`, `content_km?`). `404` si non publié.

### GET /projects

Projets triés par date décroissante. Champs : `{ id, slug, title_fr, title_en, description_fr, description_en, tags, github_url?, demo_url?, image_url?, project_type?, featured, created_at }`

### GET /projects/{slug}

Projet par slug.

### GET /experiences

Expériences triées par `sort_order ASC`. Champs : `{ id, company, role_fr, role_en, date_start, date_end?, location?, bullets_fr, bullets_en, sort_order }`

### GET /skills

Skills triés par catégorie puis `sort_order`. Champs : `{ id, category, name, color?, sort_order? }`

---

## Contact (publics)

### GET /comments/{post_id}

Commentaires approuvés d'un article, triés par date décroissante.

**Réponse 200 :** `[{ id, post_id, author_name, content, created_at }]`

### POST /comments

Soumet un commentaire. Anti-spam : longueur max 1000 chars, max 2 liens http.

**Body :**
```json
{
  "post_id": 1,
  "author_name": "Alice",
  "content": "Super article !",
  "honeypot": ""
}
```

**Réponse 200 :** `{ "created": true }`

### POST /messages

Formulaire de contact. Honeypot via champ `honeypot` (doit être vide).

**Body :**
```json
{
  "name": "Alice",
  "email": "alice@example.com",
  "content": "Bonjour !",
  "honeypot": ""
}
```

**Réponse 200 :** `{ "created": true }`

---

## Admin — write endpoints (protégés `x-api-key`)

Consommés exclusivement par `admin.chetana.dev` via le proxy `chetana-admin` (qui injecte la clé).

### Blog

| Méthode | Endpoint | Description |
|---|---|---|
| POST | `/blog` | Crée un article (`slug`, `title_fr`, `title_en`, `content_fr`, `content_en`, `excerpt_fr`, `excerpt_en` requis) |
| PATCH | `/blog/{slug}` | Met à jour les champs fournis + `updated_at = NOW()` |
| DELETE | `/blog/{slug}` | Supprime l'article |

### Projects

| Méthode | Endpoint | Description |
|---|---|---|
| POST | `/projects` | Crée un projet (`slug`, `title_fr`, `title_en`, `description_fr`, `description_en` requis) |
| PATCH | `/projects/{slug}` | Met à jour les champs fournis |
| DELETE | `/projects/{slug}` | Supprime le projet |

### Experiences

| Méthode | Endpoint | Description |
|---|---|---|
| POST | `/experiences` | Crée une expérience (`company`, `role_fr`, `role_en`, `date_start` requis) |
| PATCH | `/experiences/{id}` | Met à jour les champs fournis |
| DELETE | `/experiences/{id}` | Supprime l'expérience |

### Skills

| Méthode | Endpoint | Description |
|---|---|---|
| POST | `/skills` | Crée un skill (`category`, `name` requis) |
| PATCH | `/skills/{id}` | Met à jour les champs fournis |
| DELETE | `/skills/{id}` | Supprime le skill |

Toutes les réponses write : `{ "created": true, "id": N }` ou `{ "updated": true }` ou `{ "deleted": true }`

## Suivi des automatisations (`/runs`, `/automations/status`, `/digest`)

Rapports envoyés par des automatisations locales et lus par un tableau de bord. Données minimales (compteurs, statuts, liens), jamais de contenu client.

**Authentification** : `x-runs-token: <RUNS_WRITE_TOKEN>` (écriture et lecture « machine ») ou `Authorization: Bearer <JWT Logto>` pour la lecture (JWKS `{LOGTO_ENDPOINT}/oidc/jwks`, issuer `{LOGTO_ENDPOINT}/oidc`, audience `LOGTO_AUDIENCE`, puis liste blanche `DASHBOARD_ALLOWED_SUBS` / `DASHBOARD_ALLOWED_EMAILS`). Sans token valide : `404` (route masquée) ; bearer invalide ou non autorisé : `401`. Token absent ou < 16 caractères côté serveur : tout est refusé.

### POST /runs
Corps JSON (≤ 512 Ko, champs inconnus refusés) :

| Champ | Type | Règle |
|---|---|---|
| `run_id` | string | unique, `[A-Za-z0-9._:-]`, ≤ 128 ; idempotent (un doublon répond `200`, rien n'est modifié) |
| `automation` | string | `[a-z0-9-]`, ≤ 64 |
| `started_at`, `ended_at` | RFC 3339 | `ended_at` ≥ `started_at` |
| `status` | string | `ok`, `noop`, `alert`, `error` |
| `headline` | string | une ligne, ≤ 300 |
| `metrics` | objet | ≤ 64 Ko |
| `items` | tableau | `[{kind, ref, url, title, action, from, to}]`, ≤ 64 Ko |
| `impact` | objet | `{summary, areas[]}` |
| `report_md` | string | ≤ 256 Ko, écrit sur S3 (`reports/<automation>/<AAAA-MM-JJ>/<run_id>.md`) **avant** la ligne Postgres ; S3 indisponible → `502` |

Réponses : `201 {id, run_id, created: true}`, `200 {run_id, created: false}`, `400` validation, `413` corps trop gros.

### GET /runs
Filtres : `from`, `to` (RFC 3339, UTC), `automation`, `status`, `limit` (1–500, défaut 100). Renvoie `{runs: [...]}` (sans `items`).

### GET /runs/summary?group=hour|day|month
Compteurs par tranche (`total, ok, noop, alert, error`), tranches en **heure de Paris** (`bucket` = `AAAA-MM-JJTHH:MM:SS`), mêmes filtres.

### GET /runs/{id} · GET /runs/{id}/report
Détail complet (avec `items`, `impact`) · rapport markdown lu sur S3 (`404` s'il n'y en a pas, `502` si S3 est indisponible).

### GET /automations/status
Dernier passage de chaque automatisation et état : `a_jour`, `en_cours` (échéance passée dans le délai de grâce), `en_retard`, `non_planifie`. Les calendriers sont recopiés dans `SCHEDULES` (`src/routes/automations.rs`), heure de Paris.

### GET /digest?from=&to=&automation=
Synthèse déterministe (gabarits, sans LLM) : `text`, `runs`, `active`, `by_status`, `changes`, `areas`, `impacts`. `from` par défaut = minuit à Paris, `to` = maintenant ; passer `from` = dernière consultation donne « ce qui a bougé ».

### GET /impacts
Historique des **changements** portés par les automatisations, regroupés en heure de Paris. Filtres : `group` (`day` par défaut, `week` = lundi, `month`), `from`/`to` (RFC 3339, défaut : 30 jours), `scope` (`changes` par défaut ; `all` ajoute les vérifications `recheck`, `attend`, `reserve`, `a_avancer`, `resume`), `area` (ex. `MR !1200`, `DAI-1042` : chronologie d'un seul élément). Toute action inconnue compte comme un changement.

Réponse : `{group, tz, scope, area, total, areas: [{area, count}] (15 premières), buckets: [{bucket, changes, runs, events}]}` (tranches de la plus récente à la plus ancienne). Chaque événement : `{at, run_id, automation, kind, ref, area, action, title, url, from, to, summary, times}`. Une même action sur un même élément n'est comptée qu'une fois par tranche (`times` = nombre de passages qui l'ont répétée, `at` = le premier). Lecture : token machine ou JWT Logto, comme `/runs`.

### PUT /live-sessions/{machine} · GET /live-sessions
Sessions Claude Code **actives**, une ligne par machine, remplacée à chaque envoi (aucun historique). Même authentification que `/runs` : `PUT` avec `x-runs-token` seul (sinon `404`), `GET` avec le token machine ou un JWT Logto en liste blanche.

`PUT` : `{machine}` en `[a-z0-9-]` ≤ 64 ; corps ≤ 256 Ko, `{reported_at, sessions}` avec ≤ 200 sessions `{session_id, name, kind, status, cwd, pid, started_at}` et, facultatifs, `title` (≤ 160), `last_prompt` (≤ 300), `doing` (≤ 400), `todos` (≤ 30 × `{content ≤ 200, status}`), `link` (uniquement `https://claude.ai/code/session_…`, sinon écarté) et `last_activity_at`. `session_id`, `kind` et `status` sont des identifiants stricts (`[A-Za-z0-9_-]`, ≤ 64/24/24), `name` ≤ 120 et `cwd` ≤ 300 sont tronqués, caractères de contrôle retirés. Réponse `200 {machine, sessions}`.

`GET` : `{server_time, stale_after_secs, machines: [{machine, sessions, reported_at, updated_at, age_secs, stale}]}`. Une machine silencieuse depuis plus de 150 s (horloge du serveur) est `stale` : ses dernières sessions restent visibles mais ne sont pas actives.

Migration : `migrations/006_live_sessions.sql` (à jouer avec `psql`, comme la 005).

Migration : `migrations/005_automation_runs.sql` (rejouable ; le serveur ne migre pas au démarrage sans `RUN_MIGRATIONS=1`).

---

## Routine duo (`/duo`)

Suit la routine sportive à deux : **Chetana** fait des pompes (`pushups`, `reps`) et **Lys** tient une planche (`plank`, `seconds`). Les profils et validations sont stockés dans le schéma PostgreSQL `duo_routine` (migration `migrations/013_duo_routine.sql`). Site statique séparé, CORS limité à `https://duo.chetana.fr`, `http://localhost:5173` et `http://127.0.0.1:5173` (méthodes `GET/POST/PATCH/DELETE`, en-têtes `Authorization` et `Content-Type`).

### Authentification

Tous les endpoints exigent `Authorization: Bearer <JWT Logto>` :

- JWKS `{LOGTO_ENDPOINT}/oidc/jwks`, issuer `{LOGTO_ENDPOINT}/oidc`, audience `DUO_LOGTO_AUDIENCE`.
- Liste blanche par personne : `DUO_CHETANA_SUB` / `DUO_LYS_SUB` (un ou plusieurs `sub` séparés par des virgules), avec repli optionnel sur l'e-mail du jeton via `DUO_CHETANA_EMAIL` / `DUO_LYS_EMAIL` si le `sub` n'est pas reconnu. Le `sub` prime sur l'e-mail. Sans aucune variable configurée, tout est refusé (`403`).
- Réponses : `401` sans jeton / jeton invalide / `LOGTO_ENDPOINT` ou `DUO_LOGTO_AUDIENCE` absent ; `403` jeton valide mais `sub` (et e-mail) hors liste blanche ou configuration ambiguë.
- Le rate-limit global par IP de `main.rs` s'applique aussi à `/duo`.

### GET /duo/state?month=YYYY-MM

Retourne l'état complet. `month` est optionnel (défaut : mois courant à Paris) ; format strict `AAAA-MM`, sinon `400`.

**Réponse 200 :**
```json
{
  "me": "chetana",
  "today": "2026-12-22",
  "timezone": "Europe/Paris",
  "profiles": {
    "chetana": {"person":"chetana","name":"Chetana","exercise":"pushups","unit":"reps","target":20},
    "lys": {"person":"lys","name":"Lys","exercise":"plank","unit":"seconds","target":20}
  },
  "today_completions": {
    "chetana": {"value":20,"goal":20,"completed_at":"2026-12-22T08:05:00Z"},
    "lys": null
  },
  "streaks": {"chetana":4,"lys":3,"duo":3,"best_duo":7,"best_chetana":5,"best_lys":4},
  "month": "2026-12",
  "days": [
    {"day":"2026-12-01","chetana":true,"lys":true,"both":true},
    {"day":"2026-12-02","chetana":true,"lys":false,"both":false}
  ]
}
```

- `days` : jours du mois demandé où au moins une personne a validé, triés croissant ; `both` vaut `true` si les deux ont validé.
- `today` et `today_completions` regardent le jour civil à **Europe/Paris** (été/hiver gérés).
- `streaks` : séries courantes arrêtées à aujourd'hui. Si aujourd'hui n'est pas encore validé, la série reste vivante jusqu'à la fin de journée et se compte depuis hier ; si hier manque et aujourd'hui est validé, la série vaut `1`. `duo` = jours où les deux ont validé. `best_*` = plus longue série de tous les temps.

### POST /duo/validate

Enregistre ou remplace la validation du jour (date de Paris) pour l'utilisateur courant.

**Body :**
```json
{ "value": 25 }
```
`value` est optionnel : absent ou `null` → la valeur prend l'objectif (`target`) du profil courant. Contraintes : entier `1..999` (sinon `400`). Le `goal` enregistré est un instantané du `target` courant du profil. `completed_at` est remis à `now()` lors d'un remplacement.

**Réponse 200 :** état complet (même format que `GET /duo/state`, mois courant à Paris).

### DELETE /duo/validate

Retire la validation du jour (date de Paris) de l'utilisateur courant. Idempotent.

**Réponse 200 :** état complet.

### PATCH /duo/settings

Met à jour l'objectif du profil de l'utilisateur courant uniquement.

**Body :**
```json
{ "target": 30 }
```
Bornes par personne : Chetana `5..500` (pompes), Lys `5..600` (secondes de planche), multiples de `5` (`step 5`) ; hors bornes ou pas multiple de 5 → `400`.

**Réponse 200 :** état complet.

### Migration

À appliquer manuellement (jamais automatiquement en prod, le serveur ne migre pas sans `RUN_MIGRATIONS=1`) :

```bash
psql "$DATABASE_URL" -f migrations/013_duo_routine.sql
# ou base locale « chet » :
psql -d chet -f migrations/013_duo_routine.sql
```

Variables d'environnement à configurer au déploiement : `LOGTO_ENDPOINT` (déjà présent), `DUO_LOGTO_AUDIENCE`, `DUO_CHETANA_SUB`, `DUO_LYS_SUB` et, en repli optionnel, `DUO_CHETANA_EMAIL`, `DUO_LYS_EMAIL`.
