#!/usr/bin/env bash
set -euo pipefail

if [[ "${1:-}" == provision ]]; then
    exec env PGOPTIONS="-c log_min_error_statement=panic" gosu postgres psql --no-psqlrc --set ON_ERROR_STOP=1 --set "database=$SW06_DATABASE" --username "$POSTGRES_USER" --dbname postgres <<'SQL'
\set app_password `cat /run/sw06/odoo-db`
SELECT pg_advisory_lock(606);
SELECT format('CREATE ROLE sw06_app LOGIN PASSWORD %L NOSUPERUSER NOCREATEDB NOCREATEROLE', :'app_password')
WHERE NOT EXISTS (SELECT FROM pg_roles WHERE rolname = 'sw06_app')
\gexec
SELECT format('CREATE DATABASE %I OWNER sw06_app', :'database')
WHERE NOT EXISTS (SELECT FROM pg_database WHERE datname = :'database')
\gexec
SQL
fi

install -d -m 0700 -o postgres -g postgres /run/sw06
for name in postgres odoo-db; do
    install -m 0400 -o postgres -g postgres "/run/local-secrets/$name" "/run/sw06/$name"
done
export POSTGRES_PASSWORD_FILE=/run/sw06/postgres
exec /usr/local/bin/docker-entrypoint.sh postgres
