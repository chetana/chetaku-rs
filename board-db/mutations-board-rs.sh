#!/usr/bin/env bash
# Éprouve les tests de src/routes/board.rs : mutations de la fenêtre et du CORS (cargo test dans docker).
# Usage : ./mutations-board-rs.sh   (docker requis)
set -u
HERE="$(cd "$(dirname "$0")" && pwd)"; REPO="$HERE/.."; RS0="$REPO/src/routes/board.rs"; TMP="$(mktemp -d)"; KILLED=0; SURV=0; ERRS=0
trap 'rm -rf "$TMP"' EXIT
mutate() { python3 - "$RS0" "$1" "$2" "$3" <<'PY'
import sys
src, out, a, b = sys.argv[1:]
s = open(src).read()
if s.count(a) != 1: sys.exit(1)
open(out, "w").write(s.replace(a, b))
PY
}
rsmut() { # nom ; ancien ; nouveau
  rm -rf "$TMP/repo"; mkdir "$TMP/repo"; (cd "$REPO" && tar --exclude=./.git --exclude=./target -cf - .) | tar -xf - -C "$TMP/repo"
  mutate "$TMP/repo/src/routes/board.rs" "$2" "$3" || { echo "ERREUR    $1 : texte introuvable ou non unique"; ERRS=$((ERRS+1)); return; }
  out="$(docker run --rm --network host -v "$TMP/repo":/app:Z -v alerte-cargo-cache:/usr/local/cargo/registry -v alerte-cargo-target:/tmp/tgt -e CARGO_TARGET_DIR=/tmp/tgt -w /app rust:1.88-slim bash -c "apt-get update -qq >/dev/null && apt-get install -y -qq pkg-config libssl-dev >/dev/null 2>&1; cargo test routes::board:: 2>&1" 2>&1)"
  if echo "$out" | grep -q "^error\[\|^error: could not compile"; then ERRS=$((ERRS+1)); echo "ERREUR    $1 (ne compile pas : mutation non comptée)"
  elif echo "$out" | grep -q "test result: FAILED"; then KILLED=$((KILLED+1)); echo "TUÉE      $1  ← $(echo "$out" | grep -c '\.\.\. FAILED') test(s) rouge(s)"
  else SURV=$((SURV+1)); echo "SURVIVANTE $1"; fi
}
rsmut "CORS : origine localhost:5173 retirée" ', HeaderValue::from_static("http://localhost:5173")' ''
rsmut "CORS : toutes origines (Any)" '.allow_origin([HeaderValue::from_static("https://job-dashboard.chetana.fr"), HeaderValue::from_static("http://localhost:5173")])' '.allow_origin(tower_http::cors::Any)'
rsmut "CORS : origine de prod retirée" 'HeaderValue::from_static("https://job-dashboard.chetana.fr"), ' ''
rsmut "fenêtre : jours fériés non sautés" "if ouvre(d) {" "if !matches!(d.weekday(), Weekday::Sat | Weekday::Sun) {"
rsmut "fenêtre : dimanche traité comme ouvré" "!matches!(d.weekday(), Weekday::Sat | Weekday::Sun) && !FERIES" "!matches!(d.weekday(), Weekday::Sat) && !FERIES"
rsmut "fériés : Ascension 2027 décalée d'un jour (différence avec la table SQL)" '"2027-05-06"' '"2027-05-07"'
echo "BILAN : $KILLED tuée(s), $SURV survivante(s), $ERRS erreur(s)"
[ "$SURV" = 0 ] && [ "$ERRS" = 0 ] && { echo "TOUTES LES MUTATIONS TUÉES"; exit 0; }
echo "SURVIVANTE(S) OU ERREUR(S) : à traiter"; exit 1
