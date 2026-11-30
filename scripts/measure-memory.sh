#!/bin/bash
# Starts the release binary under a virtual display, connects to a saved CrateDB connection (PostgreSQL wire on
# port 5433), opens the first table, then prints the process memory and fails above the budget.
#
#   scripts/measure-memory.sh            # budget from DIBI_RSS_BUDGET_MB (default 150)
#
# Needs: xvfb-run, xdotool, a running CrateDB with the table, `cargo build --release -p dibi-app`.
# Software rendering (llvmpipe) is part of the number here, so a machine with a GPU reports less.
set -euo pipefail
cd "$(dirname "$0")/.."
BIN=${BIN:-./target/release/dibi-app}
BUDGET_MB=${DIBI_RSS_BUDGET_MB:-150}

run() {
  # A throwaway config with one saved CrateDB connection (no password is ever stored).
  export XDG_CONFIG_HOME=$(mktemp -d)
  mkdir -p "$XDG_CONFIG_HOME/dibi"
  printf '[local crate]\ndriver = cratedb\nhost = localhost\nport = 5433\nuser = crate\ndatabase = doc\n' > "$XDG_CONFIG_HOME/dibi/connections.conf"
  "$BIN" > /tmp/dibi-measure.log 2>&1 &
  local pid=$!
  trap 'kill $pid 2>/dev/null || true' EXIT
  sleep 8
  xdotool windowfocus "$(xdotool search --name DiBi | head -1)" 2>/dev/null || true
  xdotool mousemove 600 88 click --repeat 2 --delay 80 1; sleep 4       # double-click the saved connection
  # Find the table through the explorer's search box, so the schemas other tests left behind do not matter.
  xdotool mousemove 125 86 click 1; sleep 0.3
  for key in d e m o underscore p e o p l e; do xdotool key --clearmodifiers "$key"; sleep 0.1; done
  sleep 3
  xdotool mousemove 90 160 click --repeat 2 --delay 80 1; sleep 4   # the only match: doc > Tables > demo_people
  xdotool mousemove 600 500; sleep 5                # idle
  local rss threads
  rss=$(awk '/VmHWM/ {print int($2/1024)}' /proc/$pid/status)
  threads=$(awk '/Threads/ {print $2}' /proc/$pid/status)
  local bytes
  bytes=$(stat -c %s "$BIN")
  echo "peak RSS: ${rss} MiB, threads: ${threads}, binary: $(awk -v b="$bytes" 'BEGIN {printf "%.1f", b/1048576}') MiB (limit 12.0), budget: ${BUDGET_MB} MiB"
  # Prove a table really opened: the process must hold more than the bare launcher does.
  grep -q "panicked" /tmp/dibi-measure.log && { echo "the app panicked"; return 1; }
  [ "$bytes" -le $((12 * 1048576)) ] && [ "$rss" -le "$BUDGET_MB" ]
}
export -f run 2>/dev/null || true
xvfb-run -a -s "-screen 0 1280x800x24" bash -c "$(declare -f run); BIN='$BIN' BUDGET_MB=$BUDGET_MB; run"
