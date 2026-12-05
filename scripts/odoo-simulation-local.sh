#!/usr/bin/env bash
# Provision one isolated Odoo simulation on a local Docker daemon.
set -euo pipefail

usage() {
    echo "Usage: bash scripts/odoo-simulation-local.sh RUN PORT SECRET_DIRECTORY" >&2
    exit 2
}
fail() {
    printf '%s\n' "$1" >&2
    exit 1
}

[[ $# -eq 3 ]] || usage
run=$1
port=$2
[[ "$run" =~ ^[a-z][a-z0-9-]{0,30}$ ]] || usage
[[ "$port" =~ ^[1-9][0-9]{3,4}$ ]] && (( port >= 1024 && port <= 65535 )) || usage
root=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)
secret_dir=$(cd "$3" && pwd -P)
case "$secret_dir/" in
    "$root/"*) fail "Keep secret files outside the MOM-MCP checkout." ;;
esac
seen=:
for name in postgres odoo-db odoo-admin odoo-master; do
    file=$secret_dir/$name
    [[ -f "$file" && -O "$file" && ! -L "$file" ]] || fail "Missing or invalid private file: $name"
    mode=$(stat -c %a "$file" 2>/dev/null || stat -f %Lp "$file")
    [[ "$mode" = 600 || "$mode" = 400 ]] || fail "Set private file permissions (0600 or 0400): $name"
    secret=$(cat "$file")
    [[ "$secret" =~ ^[a-fA-F0-9]{64}$ ]] || fail "Use 32 random bytes encoded as hex: $name"
    case "$seen" in
        *":$secret:"*) fail "Use a different secret for each role." ;;
    esac
    seen="$seen$secret:"
done
unset seen secret

if [[ -n "${DOCKER_CONTEXT:-}" || -z "${DOCKER_HOST:-}" ]]; then
    endpoint=$(docker context inspect --format '{{.Endpoints.docker.Host}}')
else
    endpoint=$DOCKER_HOST
fi
[[ "$endpoint" == unix:///* ]] || fail "Use a local Docker Unix socket."

project=mom-sw06-$run
export SW06_DATABASE=sw06_${run//-/_} SW06_PORT=$port SW06_SECRET_DIR=$secret_dir
compose=(docker compose --project-name "$project" --file "$root/scripts/odoo-simulation/compose.yml")
"${compose[@]}" up -d --no-recreate --wait --wait-timeout 90 postgres
"${compose[@]}" exec -T postgres /bin/bash /opt/sw06/postgres.sh provision

if [[ -z $("${compose[@]}" ps --status running -q odoo) ]]; then
    "${compose[@]}" run --rm --no-deps --name "$project-initialize" odoo init
fi
"${compose[@]}" up -d --no-recreate odoo
[[ $("${compose[@]}" port odoo 8069) == "127.0.0.1:$port" ]] ||
    fail "Existing run has a different published port. Keep its original port or use a new run name."

origin=http://127.0.0.1:$port
for attempt in {1..45}; do
    if curl --noproxy '*' --fail --silent --max-time 2 "$origin/web/health" >/dev/null; then
        "${compose[@]}" exec -T odoo /bin/bash /opt/sw06/odoo.sh verify
        printf 'project=%s database=%s origin=%s provenance=simulated\n' "$project" "$SW06_DATABASE" "$origin"
        exit 0
    fi
    sleep 2
done
fail "Odoo did not become ready. Inspect the container logs for this project."
