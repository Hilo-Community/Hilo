#!/usr/bin/env bash
# Always isolate migrations and test sessions from the developer's database.
set -euo pipefail
password=$(openssl rand -hex 24)
container=$(docker run --rm -d -p 127.0.0.1::5432 \
  -e POSTGRES_PASSWORD="$password" -e POSTGRES_DB=hilo_test postgres:16-alpine)
trap 'docker rm -f "$container" >/dev/null' EXIT
port=$(docker port "$container" 5432/tcp)
export DATABASE_URL="postgres://postgres:$password@${port}/hilo_test"

for ((attempt=0; attempt<60; attempt++)); do
  if docker exec "$container" pg_isready -q -h 127.0.0.1 -U postgres -d hilo_test; then
    cargo test --workspace --test lot017_publish_rollback --test lot017_sse_cursor \
      --test lot017_tenant_isolation -- --include-ignored --nocapture
    exit 0
  fi
  sleep 1
done
echo "PostgreSQL did not become ready within 60 seconds" >&2
exit 1
