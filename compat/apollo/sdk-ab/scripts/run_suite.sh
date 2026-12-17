#!/bin/sh
# Run the unmodified Apollo Java suite once and stage Surefire XML to /results.
# Always exits 0 so a failing suite is captured as data rather than a harness error.
set +e

META="${APOLLO_META:-http://127.0.0.1:18080}"
OPENAPI="${APOLLO_OPENAPI_URL:-$META}"
TOKEN="${APOLLO_OPENAPI_TOKEN:-admin}"

cd /app || exit 0
FILTER_ARG=""
if [ -n "${SUITE_TEST_FILTER:-}" ]; then
  FILTER_ARG="-Dtest=$SUITE_TEST_FILTER"
fi
EXTRA_ARGS="${SUITE_EXTRA_ARGS:-}"
mvn -q -B test \
  -Dapollo.meta="$META" \
  -Dapollo.openapi.url="$OPENAPI" \
  -Dapollo.openapi.token="$TOKEN" \
  -Dmaven.repo.local=/root/.m2 \
  $FILTER_ARG $EXTRA_ARGS \
  > /results/suite.log 2>&1
rc=$?
echo "$rc" > /results/suite.rc

mkdir -p /results/surefire
cp -f /app/target/surefire-reports/TEST-*.xml /results/surefire/ 2>/dev/null
cp -f /app/target/surefire-reports/*.txt /results/surefire/ 2>/dev/null

echo "suite rc=$rc xml=$(ls /results/surefire/TEST-*.xml 2>/dev/null | wc -l | tr -d ' ')"
exit 0
