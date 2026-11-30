#!/bin/bash
# Creates the tables that `cargo run --release -p dibi-db --example bench` and scripts/measure-memory.sh use:
#   doc.bench_tall  3,000,000 rows x 12 columns (mixed types, object and array cells)
#   doc.bench_wide     20,000 rows x 901 columns
# Needs psql and a CrateDB on port 5433 (override with DIBI_PORT). Takes a couple of minutes and a few hundred MB.
set -euo pipefail
PSQL="psql -h ${DIBI_HOST:-127.0.0.1} -p ${DIBI_PORT:-5433} -U crate -d doc -q -v ON_ERROR_STOP=1 -v VERBOSITY=terse"

$PSQL <<'SQL'
DROP TABLE IF EXISTS doc.bench_tall;
CREATE TABLE doc.bench_tall (
  id BIGINT PRIMARY KEY, name TEXT, city TEXT, age INT, score DOUBLE PRECISION,
  created TIMESTAMP WITH TIME ZONE, active BOOLEAN, note TEXT, tags ARRAY(TEXT),
  meta OBJECT(DYNAMIC) AS (k TEXT, n INT), amount NUMERIC(12,2), code TEXT
) CLUSTERED INTO 4 SHARDS WITH (number_of_replicas = 0);
-- g is cast to bigint first: g * 1000 overflows INT otherwise.
INSERT INTO doc.bench_tall
SELECT g::bigint, 'name_' || g::text, 'city_' || (g % 500)::text, (g % 90)::int, random() * 1000,
       1700000000000::bigint + g::bigint * 1000, g % 2 = 0, repeat('x', (g % 50)::int), ['a','b'],
       {k='v', n=(g % 7)::int}, (g % 100000)::numeric / 100, md5(g::text)
FROM generate_series(1, 3000000) AS t(g);
REFRESH TABLE doc.bench_tall;
SQL

python3 - <<'PY' | $PSQL
cols, exprs = [], []
for i in range(900):
    cols.append(f"c{i} " + ["text", "integer", "double precision", "boolean"][i % 4])
    exprs.append([f"'v{i}_' || (g % 97)::text", "(g % 1000)::int", "g / 7.0", "g % 3 = 0"][i % 4])
print("DROP TABLE IF EXISTS doc.bench_wide;")
print("CREATE TABLE doc.bench_wide (id BIGINT PRIMARY KEY, " + ", ".join(cols) +
      ") CLUSTERED INTO 2 SHARDS WITH (number_of_replicas = 0, \"mapping.total_fields.limit\" = 2000);")
print("INSERT INTO doc.bench_wide SELECT g::bigint, " + ", ".join(exprs) + " FROM generate_series(1, 20000) AS t(g);")
print("REFRESH TABLE doc.bench_wide;")
PY
echo "done: $($PSQL -tAc 'SELECT count(*) FROM doc.bench_tall') rows in bench_tall, $($PSQL -tAc 'SELECT count(*) FROM doc.bench_wide') rows in bench_wide"
