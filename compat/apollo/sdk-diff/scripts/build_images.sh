#!/usr/bin/env bash
# Wire harness uses the shared proxy and Java runner built by sdk-ab.
set -uo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../../../.." && pwd)"
bash "$ROOT/compat/apollo/sdk-ab/scripts/build_images.sh"
