#!/bin/sh
set -eu

deploy_dir=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)
project="guardrail-upgrade-$(date +%s)-$$"
unset SURREAL_EXPERIMENTAL_UPGRADE_FROM_3X

compose() {
    docker compose --env-file /dev/null -p "$project" \
        -f "$deploy_dir/docker-compose.surrealdb-upgrade.yml" "$@"
}

cleanup() {
    status=$?
    if [ "$status" -ne 0 ]; then
        compose logs source surrealdb >&2 || true
    fi
    compose down --volumes --rmi local >&2 || true
}

sql() {
    result=$(compose run --rm --no-deps -T sql "http://$1:8000/sql") || return
    printf '%s\n' "$result" | jq -e \
        'if length > 0 and all(.[]; .status == "OK") then . else error(tostring) end'
}

verify_data() {
    response=$(sql "$1" <<'SQL'
SELECT VALUE name FROM products:rehearsal;
SELECT meta::id(id) AS id, created_at FROM crashes WHERE product_id = products:rehearsal
    ORDER BY created_at DESC, id ASC LIMIT 1 START 1;
SELECT count() AS total FROM __entity GROUP ALL;
SQL
    )
    printf '%s\n' "$response" | jq -e '
        .[0].result == ["Upgrade rehearsal"] and
        (.[1].result | map(.id)) == ["second"] and
        .[2].result[0].total > 0
    ' >/dev/null
}

command -v jq >/dev/null
docker info --format '{{.ServerVersion}}' >/dev/null
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

compose up -d --wait --wait-timeout 120 source
compose run --build --rm --no-deps schema-v3 sh -ec 'surrealkit setup && surrealkit sync --fail-fast'
sql source >/dev/null <<'SQL'
CREATE products:rehearsal SET name = 'Upgrade rehearsal', slug = 'upgrade-rehearsal', product_token = 'fixture';
CREATE crashes:second SET product_id = products:rehearsal, created_at = d'2026-01-01T00:00:00Z';
CREATE crashes:first SET product_id = products:rehearsal, created_at = d'2026-01-01T00:00:00Z';
SQL
verify_data source
compose stop source
compose run --rm --no-deps copy-data

SURREAL_EXPERIMENTAL_UPGRADE_FROM_3X=true compose up -d --wait --wait-timeout 120 surrealdb
verify_data surrealdb
compose up -d --wait --wait-timeout 120 --force-recreate surrealdb
verify_data surrealdb

printf '%s\n' 'REBUILD INDEX idx_crash_groups_last_seen ON crash_groups;' | sql surrealdb >/dev/null
compose run --build --rm --no-deps schema-v4 sh -ec 'surrealkit setup && surrealkit sync --fail-fast && surrealkit rollout status'
verify_data surrealdb
compose up -d --wait --wait-timeout 120 source
verify_data source

printf '%s\n' 'SurrealDB 4.1 migration, restart, schema sync, and source recovery passed.'
