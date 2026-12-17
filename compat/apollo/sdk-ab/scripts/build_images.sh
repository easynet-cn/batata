#!/usr/bin/env bash
# Build the Apollo A/B runner and shared routing proxy images.
# Always exits 0 so an advisory harness never breaks a caller.
set -uo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../../../.." && pwd)"
cd "$ROOT" || exit 0

echo "== build apollo routing proxy =="
podman build -f compat/apollo/sdk-diff/proxy/Containerfile \
  -t batata-apollo-ab-proxy:local compat/apollo/sdk-diff/proxy || exit 0

echo "== build apollo java suite runner =="
# The repo .containerignore excludes sdk-tests/, so build from a small
# filtered context that contains only the suite and the runner entrypoint.
CTX="$(mktemp -d)"
mkdir -p "$CTX/sdk-tests/apollo-java-tests" "$CTX/compat/apollo/sdk-ab/scripts"
cp sdk-tests/apollo-java-tests/pom.xml "$CTX/sdk-tests/apollo-java-tests/"
cp -r sdk-tests/apollo-java-tests/src "$CTX/sdk-tests/apollo-java-tests/"
cp compat/apollo/sdk-ab/Containerfile.java "$CTX/"
cp compat/apollo/sdk-ab/scripts/run_suite.sh "$CTX/compat/apollo/sdk-ab/scripts/"
cat > "$CTX/.containerignore" <<'EOF'
*
!Containerfile.java
!sdk-tests/
!sdk-tests/apollo-java-tests/
!sdk-tests/apollo-java-tests/pom.xml
!sdk-tests/apollo-java-tests/src/
!sdk-tests/apollo-java-tests/src/**
!compat/
!compat/apollo/
!compat/apollo/sdk-ab/
!compat/apollo/sdk-ab/scripts/
!compat/apollo/sdk-ab/scripts/run_suite.sh
EOF
podman build -f "$CTX/Containerfile.java" \
  -t batata-sdk-ab-apollo-java:local "$CTX" || exit 0
rm -rf "$CTX"

echo "DONE"
exit 0
