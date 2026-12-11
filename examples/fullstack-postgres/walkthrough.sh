#!/usr/bin/env bash
# The RADIS durability story, narrated, in 9 acts and about 40 seconds:
#
#   1. postgres comes up; the app migrates and seeds it
#   2. radis-edge goes in front of the app
#   3. a client warms one article through the edge (miss, then hit)
#   4. the relay — the only thing that talks to the edge — is stopped
#   5. an editor changes the article, straight at the app, bypassing the edge
#   6. psql: the new article row AND a pending invalidation intent, one commit
#   7. the edge is still serving yesterday's bytes, and is right to
#   8. the relay starts again and delivers the invalidation on its own
#   9. the client gets the new article
#
# The point is act 6: between the commit and the delivery there is a window
# where the cache is wrong, and the system survives it because the intent to
# fix it is already durable. Kill the machine anywhere in that window and the
# next start still invalidates.
#
# Run from anywhere. Requires docker (for postgres) and the two binaries:
#   cargo build -p fullstack-postgres -p radis-edge
set -euo pipefail

script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
repo_root="$(cd "$script_dir/../.." && pwd)"
compose=(docker compose -f "$script_dir/docker-compose.yml")

# Prefer release binaries if they are lying around, but debug is fine here:
# nothing in this walkthrough is about throughput.
pick_bin() {
  local name="$1"
  for profile in release debug; do
    if [[ -x "$repo_root/target/$profile/$name" ]]; then
      echo "$repo_root/target/$profile/$name"
      return 0
    fi
  done
  echo "walkthrough: missing binary: $name" >&2
  echo "run first: cargo build -p fullstack-postgres -p radis-edge" >&2
  return 1
}

app_bin="$(pick_bin fullstack-postgres)"
edge_bin="$(pick_bin radis-edge)"

app_addr="127.0.0.1:3000"
edge_addr="127.0.0.1:8080"
database_url="postgres://radis:radis@127.0.0.1:5432/radis"
auth_token="demo-secret"
article_id=1

app_url="http://$app_addr"
edge_url="http://$edge_addr"
article_url="$edge_url/article/$article_id"
edge_status_url="$edge_url/.well-known/radis/status"

log_dir="$(mktemp -d)"
app_pid=""
edge_pid=""

cleanup() {
  local status=$?
  trap - EXIT INT TERM
  # radis-edge (pingora) treats SIGTERM as a *graceful* shutdown with a
  # multi-minute grace period, so a plain `kill` would hang this script;
  # SIGINT is pingora's fast-shutdown signal. The app has no custom signal
  # handling beyond ctrl-c, so SIGTERM is right for it.
  if [[ -n "$edge_pid" ]]; then
    kill -INT "$edge_pid" 2>/dev/null || true
    wait "$edge_pid" 2>/dev/null || true
  fi
  if [[ -n "$app_pid" ]]; then
    kill "$app_pid" 2>/dev/null || true
    wait "$app_pid" 2>/dev/null || true
  fi
  rm -rf "$log_dir"
  if (( status != 0 )); then
    echo
    echo "walkthrough: failed (exit $status). Logs were in $log_dir." >&2
  fi
  exit "$status"
}
trap cleanup EXIT INT TERM

# Poll a URL until it answers or a deadline passes — no fixed sleeps.
wait_for() {
  local url="$1" deadline_s="$2" name="$3"
  local deadline=$((SECONDS + deadline_s))
  until curl -fsS -o /dev/null "$url" 2>/dev/null; do
    if (( SECONDS >= deadline )); then
      echo "walkthrough: timed out after ${deadline_s}s waiting for $name at $url" >&2
      return 1
    fi
    sleep 0.2
  done
}

psql_do() {
  "${compose[@]}" exec -T postgres psql -U radis -d radis "$@"
}

act() {
  echo
  echo "════════════════════════════════════════════════════════════════════"
  echo "  $*"
  echo "════════════════════════════════════════════════════════════════════"
}

narrate() {
  echo "  » $*"
}

show_cmd() {
  echo "\$ $*"
}

pause() {
  sleep "${1:-1.2}"
}

for addr in "$app_addr" "$edge_addr"; do
  port="${addr##*:}"
  if (command -v ss >/dev/null && ss -ltn 2>/dev/null | grep -q ":$port ") ; then
    echo "walkthrough: port $port is already in use; stop whatever is on it first" >&2
    exit 1
  fi
done

# --- Act 1: postgres, migrated and seeded ----------------------------------
act "1. Postgres, and an application that migrates and seeds it on start"

show_cmd "docker compose -f examples/fullstack-postgres/docker-compose.yml up -d --wait"
"${compose[@]}" up -d --wait >"$log_dir/compose.log" 2>&1
narrate "postgres is healthy on 127.0.0.1:5432"

# Make the run idempotent: a previous walkthrough's rows would make the
# outbox evidence below ambiguous. (The tables may not exist yet on a first
# run, which is fine.)
psql_do -q -c "TRUNCATE articles, radis_outbox RESTART IDENTITY" >/dev/null 2>&1 || true

show_cmd "fullstack-postgres --relay-paused --admin-control --edge-token $auth_token --app-origin $edge_url"
DATABASE_URL="$database_url" "$app_bin" \
  --listen "$app_addr" \
  --edge-invalidate-url "$edge_url/.well-known/radis/invalidate" \
  --edge-token "$auth_token" \
  --app-origin "$edge_url" \
  --relay-paused --admin-control \
  >"$log_dir/app.log" 2>&1 &
app_pid=$!
wait_for "$app_url/healthz" 30 "the application"
narrate "migrations applied, seed articles inserted, listening on $app_addr"
narrate "the relay starts PAUSED: nothing in this process will talk to the edge yet"
pause

# --- Act 2: the edge --------------------------------------------------------
act "2. radis-edge in front of it"

show_cmd "radis-edge --listen $edge_addr --origin $app_addr --auth-token $auth_token --invalidate-origin $edge_url"
"$edge_bin" --listen "$edge_addr" --origin "$app_addr" --auth-token "$auth_token" \
  --invalidate-origin "$edge_url" \
  >"$log_dir/edge.log" 2>&1 &
edge_pid=$!
wait_for "$edge_status_url" 30 "radis-edge"
narrate "clients now talk to $edge_addr; the application is behind it"
pause

# --- Act 3: warm the cache --------------------------------------------------
act "3. A client reads the article through the edge: miss, then hit"

show_cmd "curl -si $article_url"
curl -sSi "$article_url" | grep -Ei "^cache-control|^cdn-cache-control|^cache-groups|^cache-status|<h1>|^<p>"
narrate "the application declared its own caching and grouping — no CDN dashboard involved"
echo
show_cmd "curl -si $article_url    # again"
curl -sSi "$article_url" | grep -Ei "^cache-status|<h1>"
narrate "hit: this one never reached the application"
pause

# --- Act 4: stop the delivery mechanism -------------------------------------
act "4. Stop the relay — the only thing in this system that talks to the edge"

show_cmd "curl -X POST $app_url/admin/relay/pause"
curl -sS -X POST "$app_url/admin/relay/pause"
narrate "stand-in for every way delivery can be missing: crashed, redeploying,"
narrate "partitioned from the edge, or simply not scheduled yet."
pause

# --- Act 5: the edit ---------------------------------------------------------
act "5. An editor changes the article — straight at the app, bypassing the edge"

show_cmd "curl -i -X POST --data 'title=…&body=…' $app_url/article/$article_id/edit"
curl -sSi -X POST \
  --data 'title=Own+your+delivery+(corrected)&body=The+price+was+wrong.+This+is+the+corrected+text.' \
  "$app_url/article/$article_id/edit" | grep -Ei "^HTTP|^location|^cache-control|^cache-group-invalidation|committed"
narrate "no cache-group-invalidation header: this response is not how the intent travels."
narrate "The edge never saw this request and cannot be told by it — which is exactly the"
narrate "situation a cron job, an admin tool or a webhook is always in."
pause

# --- Act 6: the evidence -----------------------------------------------------
act "6. What committed? Ask Postgres."

show_cmd "psql -c 'SELECT id, title FROM articles WHERE id = $article_id'"
psql_do -c "SELECT id, title FROM articles WHERE id = $article_id"

show_cmd "psql -c 'SELECT id, groups, delivered_at, attempts FROM radis_outbox'"
psql_do -c "SELECT id, groups, delivered_at, attempts FROM radis_outbox"

echo
echo "  ██████████████████████████████████████████████████████████████████"
echo "  ██                                                              ██"
echo "  ██     COMMITTED STATE  =  COMMITTED DELIVERY INTENT            ██"
echo "  ██                                                              ██"
echo "  ██     one transaction wrote both rows. delivered_at is NULL:   ██"
echo "  ██     nothing has been delivered, and nothing can be lost.     ██"
echo "  ██                                                              ██"
echo "  ██████████████████████████████████████████████████████████████████"
echo
narrate "Kill the machine right now. On restart the relay finds that row and delivers it."
narrate "The invalidation cannot be lost without also losing the edit that requires it."
pause 2

# --- Act 7: the honest intermediate state ------------------------------------
act "7. Meanwhile, the edge is still serving the old article — correctly"

show_cmd "curl -si $article_url"
curl -sSi "$article_url" | grep -Ei "^cache-status|<h1>|^<p>"
narrate "hit, old bytes. No invalidation has been delivered, and the application"
narrate "promised a 60-second shared lifetime. Durability is not immediacy — what is"
narrate "guaranteed is that this window ends, not that it never opens."
pause

# --- Act 8: resume delivery ---------------------------------------------------
act "8. Start the relay again"

show_cmd "curl -X POST $app_url/admin/relay/resume"
curl -sS -X POST "$app_url/admin/relay/resume"

show_cmd "psql -c 'SELECT id, delivered_at FROM radis_outbox'   # polling until delivered"
deadline=$((SECONDS + 30))
until psql_do -tAq -c "SELECT count(*) FROM radis_outbox WHERE delivered_at IS NULL" | grep -q '^0$'; do
  if (( SECONDS >= deadline )); then
    echo "walkthrough: the relay never delivered the invalidation" >&2
    psql_do -c "SELECT id, attempts, last_error FROM radis_outbox" >&2
    exit 1
  fi
  sleep 0.2
done
psql_do -c "SELECT id, groups, delivered_at IS NOT NULL AS delivered, attempts FROM radis_outbox"
narrate "the relay read the row, built Cache-Group-Invalidation and RADIS-Invalidation-Origin"
narrate "with radis-http, POSTed them to $edge_url/.well-known/radis/invalidate, got 204,"
narrate "and only then marked the row."
pause

# --- Act 9: the client sees the change ----------------------------------------
act "9. The same client request as act 7"

show_cmd "curl -si $article_url"
curl -sSi "$article_url" | grep -Ei "^HTTP|^cache-status|<h1>|^<p>"
narrate "fwd=miss — the invalidated entry could not be served, so the edge"
narrate "refetched. The client has the corrected article."
echo
narrate "Nothing in the mutation path ever contacted the edge. No transaction was ever"
narrate "held open across a network call. The edit was committed and answered while the"
narrate "edge was, as far as the application knew, unreachable — and the cache still"
narrate "converged, because the intent to invalidate it was written where it could not"
narrate "be lost: in the same commit as the change."
echo
narrate "postgres is still running. Stop it with:"
narrate "  docker compose -f examples/fullstack-postgres/docker-compose.yml down -v"
echo
