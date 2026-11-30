#!/bin/bash
# Drives the real window (Xvfb + xdotool) through the everyday session on PostgreSQL and on CrateDB, and checks
# what happened from the statement trace (DIBI_TRACE=1) and from the database itself, never from pixels.
# Screenshots of every step are kept for a human to look at.
#
#   scripts/gui-smoke.sh                 # both engines
#   scripts/gui-smoke.sh postgres        # one engine
#   BIN=target/debug/dibi-app OUT=/tmp/smoke scripts/gui-smoke.sh
#
# Needs: Xvfb, xdotool, ImageMagick `import`, psql, PostgreSQL on 127.0.0.1:5434 (user postgres, database dibi,
# trusted on localhost) and CrateDB on localhost:5433 (user crate). Coordinates are those of a 1280x800 window;
# they change when the layout does, and a failing step says which one it was.
set -uo pipefail
cd "$(dirname "$0")/.."

BIN=${BIN:-$([ -x target/release/dibi-app ] && echo target/release/dibi-app || echo target/debug/dibi-app)}
OUT=${OUT:-$(mktemp -d /tmp/dibi-smoke.XXXXXX)}
DISPLAY_NUM=${DISPLAY_NUM:-97}
export DISPLAY=:$DISPLAY_NUM
FAILED=0
APP_PID=""

pass() { echo "  ok    $1"; }
fail() { echo "  FAIL  $1"; FAILED=1; }

cleanup() {
  [ -n "$APP_PID" ] && kill "$APP_PID" 2>/dev/null
  [ -n "${XVFB_PID:-}" ] && kill "$XVFB_PID" 2>/dev/null
}
trap cleanup EXIT

Xvfb ":$DISPLAY_NUM" -screen 0 1280x800x24 >/dev/null 2>&1 &
XVFB_PID=$!
sleep 2

# wait_for PATTERN SECONDS: the trace gets a line matching the extended regex PATTERN.
wait_for() {
  local pattern=$1 secs=${2:-15} i
  for ((i = 0; i < secs * 4; i++)); do
    grep -Eq -- "$pattern" "$TRACE" && return 0
    sleep 0.25
  done
  return 1
}
shot() { import -window root "$OUT/$ENGINE-$1.png"; }
click() { xdotool mousemove "$1" "$2" click 1; }
dclick() { xdotool mousemove "$1" "$2" click --repeat 2 --delay 80 1; }
typing() { xdotool type --delay 35 -- "$1"; }

# smoke ENGINE driver host port user database schema table_row_y
smoke() {
  ENGINE=$1 DRIVER=$2 HOST=$3 PORT=$4 USER=$5 DB=$6 SCHEMA=$7 ROW_Y=$8
  local psql="psql -h $HOST -p $PORT -U $USER -d $DB -X -q -At"
  echo "== $ENGINE"
  $psql -c "DROP TABLE IF EXISTS $SCHEMA.smoke_items" >/dev/null 2>&1
  $psql -c "CREATE TABLE $SCHEMA.smoke_items (id INT PRIMARY KEY, qty INT, name TEXT)" >/dev/null || { fail "cannot create the fixture"; return; }
  $psql -c "INSERT INTO $SCHEMA.smoke_items SELECT g, g, 'item ' || g FROM generate_series(1, 30) g" >/dev/null
  $psql -c "REFRESH TABLE $SCHEMA.smoke_items" >/dev/null 2>&1   # CrateDB only; PostgreSQL has no such statement

  export XDG_CONFIG_HOME=$OUT/$ENGINE-config
  mkdir -p "$XDG_CONFIG_HOME/dibi"
  printf '[smoke %s]\ndriver = %s\nhost = %s\nport = %s\nuser = %s\ndatabase = %s\n' \
    "$ENGINE" "$DRIVER" "$HOST" "$PORT" "$USER" "$DB" >"$XDG_CONFIG_HOME/dibi/connections.conf"
  TRACE=$OUT/$ENGINE-trace.log
  DIBI_TRACE=1 "$BIN" >"$TRACE" 2>&1 &
  APP_PID=$!
  sleep 6
  xdotool windowfocus "$(xdotool search --name DiBi | head -1)" 2>/dev/null
  shot 0-launcher

  # 1. Connect: double-click the saved connection.
  dclick 600 80
  wait_for '>> ' 20 && pass "connects and reads the catalog" || { fail "connect (no statement reached the server)"; shot fail-connect; return; }
  shot 1-connected

  # 2. Open the table from the explorer: search for it, double-click the match.
  click 125 86
  for ch in s m o k e underscore i t e m s; do xdotool key --clearmodifiers "$ch"; sleep 0.08; done
  sleep 2
  dclick 90 "$ROW_Y"
  wait_for "FROM \"$SCHEMA\"\.\"smoke_items\" ORDER BY \"id\" LIMIT 200" 15 \
    && pass "opens the table in a tab and reads the first page" || { fail "open table"; shot fail-open; return; }
  sleep 1
  shot 2-table

  # 3. Stage an edit. Nothing may be sent until the user commits.
  dclick 350 191
  sleep 0.5
  xdotool key ctrl+a
  typing 777
  xdotool key Return
  sleep 1.5
  shot 3-staged
  if grep -Eq '>> UPDATE' "$TRACE"; then fail "an UPDATE was sent before Commit"; else pass "a staged edit sends nothing"; fi

  # 4. Commit with Ctrl+S: exactly the one statement, and the database has the value.
  xdotool key ctrl+s
  wait_for ">> UPDATE .*smoke_items.* SET \"qty\" = '777' WHERE \"id\" = '1'" 15 && pass "Commit sends the UPDATE" || { fail "commit"; shot fail-commit; return; }
  sleep 1.5
  [ "$($psql -c "SELECT qty FROM $SCHEMA.smoke_items WHERE id = 1")" = "777" ] && pass "the database holds the new value" || fail "the database does not hold 777"
  [ "$(grep -Ec '>> UPDATE' "$TRACE")" = "1" ] && pass "exactly one UPDATE was sent" || fail "more than one UPDATE was sent"
  shot 4-committed

  # 4b. Filter typed as SQL, then a sort from the column header: both are done by the server.
  click 485 118
  typing "qty > 20"
  xdotool key Return
  wait_for ">> SELECT .*FROM \"$SCHEMA\"\.\"smoke_items\" WHERE .*qty > 20" 15 \
    && pass "the filter is applied by the server" || { fail "filter"; shot fail-filter; return; }
  sleep 1
  click 350 167
  wait_for ">> SELECT .*FROM \"$SCHEMA\"\.\"smoke_items\" WHERE .*qty > 20.* ORDER BY \"qty\"" 15 \
    && pass "a header click sorts on the server" || { fail "sort"; shot fail-sort; return; }
  sleep 1
  shot 4b-filtered-sorted

  # 5. A second query tab; Ctrl+Enter runs the statement at the cursor, not the whole text.
  xdotool key ctrl+t
  sleep 1
  click 330 95
  sleep 0.3
  typing "select count(*) from smoke_items where qty = 777; select 2 as second_statement"
  xdotool key ctrl+Home
  sleep 0.3
  xdotool key ctrl+Return
  wait_for 'DECLARE dibi_cursor CURSOR FOR select count\(\*\) from smoke_items' 15 \
    && pass "Run sends the statement at the cursor" || { fail "run current statement"; shot fail-run; return; }
  sleep 1
  grep -q 'second_statement' "$TRACE" && fail "Run also sent the second statement" || pass "the other statement was not sent"
  shot 5-query

  # 6. Back to the table tab; the console's Structure page asks the driver for the definition.
  click 320 72
  sleep 1
  xdotool key ctrl+j
  sleep 1
  click 357 585
  wait_for 'pg_get_constraintdef|SHOW CREATE TABLE' 15 && pass "Structure reads the definition" || { fail "structure"; shot fail-structure; }
  sleep 1
  shot 6-structure
  click 294 585
  sleep 1
  shot 7-log

  # 7. PostgreSQL only (CrateDB cannot be told to drop one connection): the server drops the connection, the user
  # asks for the structure while it is down, then reconnects. The structure must load afterwards instead of
  # spinning for good, as it once did.
  if [ "$ENGINE" = postgres ]; then
    local before after
    before=$(grep -c 'pg_get_constraintdef' "$TRACE")
    $psql -c "SELECT count(pg_terminate_backend(pid)) FROM pg_stat_activity WHERE datname = '$DB' AND pid <> pg_backend_pid()" >/dev/null
    sleep 1
    click 495 95     # Reload: the first statement on a dead connection, which is how the app finds out
    sleep 2
    click 357 585    # Structure
    sleep 0.5
    click 426 617    # its Reload, so it is asked for again while the connection is down
    sleep 1.5
    shot 8-connection-lost
    click 583 41     # the banner's Reconnect
    sleep 4
    shot 9-reconnected
    after=$(grep -c 'pg_get_constraintdef' "$TRACE")
    [ "$after" -gt "$before" ] && pass "after Reconnect the structure is read again" || fail "the structure never loaded after Reconnect (stuck page)"
  fi

  kill -0 "$APP_PID" 2>/dev/null && pass "the app is still running" || fail "the app died"
  grep -q 'panicked' "$TRACE" && fail "the app panicked (see $TRACE)" || pass "no panic"
  kill "$APP_PID" 2>/dev/null
  wait "$APP_PID" 2>/dev/null
  APP_PID=""
  $psql -c "DROP TABLE $SCHEMA.smoke_items" >/dev/null 2>&1
}

want=${1:-all}
[ "$want" = all ] || [ "$want" = postgres ] && smoke postgres postgres 127.0.0.1 5434 postgres dibi public 183
[ "$want" = all ] || [ "$want" = cratedb ] && smoke cratedb cratedb localhost 5433 crate doc doc 160

echo "screenshots and traces: $OUT"
if [ "$FAILED" = 0 ]; then echo "GUI smoke test passed"; else echo "GUI smoke test FAILED"; exit 1; fi
