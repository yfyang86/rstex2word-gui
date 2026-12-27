#!/usr/bin/env bash
# Perf probe for the file CRUD + preview loop (Sprints/S1).
#
# Boots twserver against a throwaway copy of a seed DB (default: the arXiv
# probe project), then times, over HTTP exactly as the SPA would:
#   1) 100 unchanged full previews   — the dominant per-keystroke cost today
#   2) 100 alternating-content PUTs  — the save path
# and prints mean/p95 for each. Usage:
#   ./scripts/perf_probe.sh [seed-db] [label]
# The seed DB is copied, never modified.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
SEED="${1:-/tmp/dmgtest2/tex2word.db}"
LABEL="${2:-run}"
PORT="${PERF_PORT:-8413}"
WORK="$(mktemp -d /tmp/tw-perf.XXXXXX)"

if [[ ! -f "$SEED" ]]; then
  echo "seed db not found: $SEED (copy a project db there or pass a path)" >&2
  exit 1
fi
# seed may be WAL-mode: copy the sidecars too, then let the copy checkpoint
cp "$SEED" "$WORK/tex2word.db"
[[ -f "$SEED-wal" ]] && cp "$SEED-wal" "$WORK/tex2word.db-wal"
[[ -f "$SEED-shm" ]] && cp "$SEED-shm" "$WORK/tex2word.db-shm"

echo "-- building twserver"
(cd "$ROOT" && cargo build -q -p twserver)

"$ROOT/target/debug/twserver" --db "$WORK/tex2word.db" --static "$ROOT/ui" --port "$PORT" >"$WORK/server.log" 2>&1 &
SRV=$!
trap 'kill $SRV 2>/dev/null || true; rm -rf "$WORK"' EXIT
for _ in $(seq 1 50); do curl -sf "http://127.0.0.1:$PORT/healthz" >/dev/null && break; sleep 0.2; done

PID=$(curl -s "http://127.0.0.1:$PORT/api/projects" | python3 -c 'import json,sys; print(json.load(sys.stdin)[0]["id"])')
MAIN=$(curl -s "http://127.0.0.1:$PORT/api/projects/$PID" | python3 -c 'import json,sys; print(json.load(sys.stdin)["main_path"])')
ORIG=$(python3 - "$PID" "$MAIN" "$PORT" <<'EOF'
import json, sys, urllib.request
pid, main, port = sys.argv[1], sys.argv[2], sys.argv[3]
d = json.load(urllib.request.urlopen(f"http://127.0.0.1:{port}/api/projects/{pid}"))
f = next(x for x in d["files"] if x["path"] == main)
sys.stdout.write(f["content"])
EOF
)
echo "-- project $PID main=$MAIN (${#ORIG} bytes)"

python3 - "$PORT" "$PID" "$MAIN" "$LABEL" "$WORK" <<'EOF'
import json, sys, time, urllib.request

port, pid, main, label, work = sys.argv[1:6]
base = f"http://127.0.0.1:{port}"

def call(method, path, body=None):
    data = json.dumps(body).encode() if body is not None else None
    req = urllib.request.Request(base + path, data=data, method=method,
                                 headers={"Content-Type": "application/json"})
    with urllib.request.urlopen(req) as r:
        return r.read()

# warm-up (loads project, builds session)
call("POST", f"/api/projects/{pid}/preview", {"mode": "full"})

prev = []
for i in range(100):
    t0 = time.perf_counter()
    call("POST", f"/api/projects/{pid}/preview", {"mode": "full"})
    prev.append((time.perf_counter() - t0) * 1000)

orig = call("GET", f"/api/projects/{pid}")
content = next(f["content"] for f in json.loads(orig)["files"] if f["path"] == main)
puts = []
for i in range(100):
    c = content + ("\n% perf probe A\n" if i % 2 == 0 else "\n% perf probe B\n")
    t0 = time.perf_counter()
    call("PUT", f"/api/projects/{pid}/files/{main}", {"content": c})
    puts.append((time.perf_counter() - t0) * 1000)

# typing loop: tiny edit + quick preview carrying base_rev — what the SPA
# does per keystroke debounce while editing
typing = []
c = content + "% tick 0\n"
call("PUT", f"/api/projects/{pid}/files/{main}", {"content": c})
d = json.loads(call("POST", f"/api/projects/{pid}/preview", {"mode": "full"}))
rev = d.get("rev")
for i in range(1, 51):
    c = c.replace(f"% tick {i-1}\n", f"% tick {i}\n")
    call("PUT", f"/api/projects/{pid}/files/{main}", {"content": c})
    t0 = time.perf_counter()
    d = json.loads(call("POST", f"/api/projects/{pid}/preview",
                        {"mode": "quick", "base_rev": rev}))
    typing.append((time.perf_counter() - t0) * 1000)
    rev = d.get("rev", rev)
# restore
call("PUT", f"/api/projects/{pid}/files/{main}", {"content": content})

def stats(xs):
    xs = sorted(xs)
    return f"mean {sum(xs)/len(xs):7.1f} ms   p50 {xs[len(xs)//2]:7.1f} ms   p95 {xs[int(len(xs)*0.95)]:7.1f} ms"

line = f"{label}: preview(100x unchanged) {stats(prev)} | put(100x) {stats(puts)} | typing(50x put+quick) {stats(typing)}"
print(line)
open(f"{work}/result.txt", "w").write(line + "\n")
EOF
