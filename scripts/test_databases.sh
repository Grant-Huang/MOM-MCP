#!/usr/bin/env bash
# Start (or remove) the throwaway databases that the ODBC tests of the database connector use.
# They listen on this machine only and hold generated data. The passwords are not secrets.
# SQL_SERVER_VERSION chooses another release of SQL Server: 2017, 2019 or 2022.
# Starting SQL Server accepts its Developer edition licence, which excludes production use.
set -euo pipefail

case "${1:-}" in
start)
    docker run -d --name mom-test-postgresql -p 127.0.0.1:15432:5432 \
        -e POSTGRES_PASSWORD=Local-Test-0nly postgres:16 >/dev/null
    docker run -d --name mom-test-sql-server --memory 4g -p 127.0.0.1:11433:1433 \
        -e ACCEPT_EULA=Y -e MSSQL_PID=Developer -e MSSQL_SA_PASSWORD=Local-Test-0nly \
        "mcr.microsoft.com/mssql/server:${SQL_SERVER_VERSION:-2022}-latest" >/dev/null
    for _ in $(seq 60); do
        if docker exec mom-test-postgresql pg_isready -q -h 127.0.0.1 -U postgres &&
            docker exec mom-test-sql-server bash -c \
                '/opt/mssql-tools*/bin/sqlcmd -C -b -S localhost -U sa -P Local-Test-0nly -Q "SELECT 1"' \
                >/dev/null 2>&1; then
            echo "Both databases answer."
            exit 0
        fi
        sleep 2
    done
    docker logs --tail 20 mom-test-postgresql
    docker logs --tail 20 mom-test-sql-server
    exit 1
    ;;
stop)
    docker rm -f -v mom-test-postgresql mom-test-sql-server >/dev/null
    ;;
*)
    echo "Usage: bash scripts/test_databases.sh start|stop" >&2
    exit 2
    ;;
esac
