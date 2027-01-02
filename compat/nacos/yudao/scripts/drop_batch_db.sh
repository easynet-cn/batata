#!/usr/bin/env bash
# Optional cleanup of a batch's external databases (batata_<batch> / nacos_<batch>).
# Collection keeps DBs by default; the owner decides when to delete them.
#
# Usage: drop_batch_db.sh <compose.yml> <compose.env> <service> <dialect> <db_name> --yes
#        drop_batch_db.sh <compose.yml> <compose.env> <service> <dialect> <db_name>   # dry run
set -euo pipefail
[ "$#" -ge 5 ] || { echo "usage: $0 <compose.yml> <compose.env> <service> <dialect> <db_name> [--yes]" >&2; exit 2; }
COMPOSE_FILE="$1"; COMPOSE_ENV="$2"; SERVICE="$3"; DIALECT="$4"; DB_NAME="$5"; CONFIRM="${6:-}"

case "$DB_NAME" in
  batata_*|nacos_*) ;;
  *) echo "REFUSING: db_name must start with batata_ or nacos_ (got: $DB_NAME)" >&2; exit 2 ;;
esac
case "$DIALECT" in
  mysql|postgres) ;;
  *) echo "unsupported dialect: $DIALECT" >&2; exit 2 ;;
esac

if [ "$CONFIRM" != "--yes" ]; then
  echo "DRY RUN: would drop ${DIALECT} database ${DB_NAME} in compose service ${SERVICE}"
  echo "Re-run with --yes to execute, or delete the DB yourself."
  exit 0
fi

EX=(podman compose --env-file "$COMPOSE_ENV" -f "$COMPOSE_FILE" exec -T "$SERVICE")
if [ "$DIALECT" = "mysql" ]; then
  "${EX[@]}" mysql -u root -p"${MYSQL_ROOT_PASSWORD:-devterry}" -e "DROP DATABASE IF EXISTS \`${DB_NAME}\`;"
else
  if [[ "$DB_NAME" == nacos_* ]]; then U=nacos; else U=batata; fi
  "${EX[@]}" psql -U "$U" -d postgres -c "DROP DATABASE IF EXISTS \"${DB_NAME}\";"
fi
echo "DROPPED ${DIALECT} database ${DB_NAME}"
