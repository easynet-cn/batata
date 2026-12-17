# Apollo SDK wire A/B (advisory)

Runs the **unmodified** `sdk-tests/apollo-java-tests` suite through the same
dumb recording proxy against upstream Apollo 3.1.0 and batata, then diffs the
captured HTTP wire offline. The proxy never interprets traffic; all
normalization and verdicts live in `scripts/analyze.py`.

## Layout

- `proxy/` — Go HTTP proxy: routes `/openapi/*` to portal, `/apps/*` to
  adminservice, everything else to configservice; records raw C2S/S2C bytes
  into `apollo-http.jsonl` when `CAPTURE_DIR` is set. Long polls stream through
  without buffering.
- `scripts/gen_compose.py` — baseline (MySQL + config/admin/portal + proxy) and
  batata (single-port plugin + proxy) projects. Batata's service registry URI
  is pointed at the proxy so `/configs` traffic is captured too.
- `scripts/run_ab.sh <run-id>` — fresh project/port/data dir per side, always
  exits 0, writes `reports/compat-apollo-sdk-diff/<run-id>/`.
- `scripts/analyze.py` — Apollo-specific normalization of generated IDs,
  release keys, timestamps, volatile headers and long-poll exchanges.

## Run

```bash
bash compat/apollo/sdk-diff/scripts/build_images.sh
bash compat/apollo/sdk-diff/scripts/run_ab.sh <run-id>
cat reports/compat-apollo-sdk-diff/<run-id>/summary.txt
```

Output: `auth-off/{baseline,batata}/captures/apollo-http.jsonl`,
`auth-off/batata/response-diff.tsv`, `latency-summary.tsv`,
`response-diff-summary.txt` and the aggregate `summary.txt`.

## Method and caveats

- `REGRESSION`-style gating does not apply here; this is a report-only wire
  comparison. `RAW_EQUAL` / `SEMANTIC_EQUAL` are normalized matches;
  `MISMATCH` compares equal field shapes with different values;
  `BASELINE_ONLY` / `COMBO_ONLY` are shape-only differences.
- Random app/namespace IDs, release keys and timestamps are normalized; config
  keys/values, HTTP status and semantic error messages are preserved.
- Long polls are tagged by `notificationId` / `messages` query keys so their
  cardinality does not pollute plain exchanges.
- The suite was authored against batata semantics, so `COMBO_ONLY` is not proof
  of upstream compatibility. Use the behaviour A/B verdicts in
  `reports/compat-apollo-sdk-ab/` for per-case semantics.
- Requires `batata-compat:local` rebuilt from the HEAD under test and the
  shared `batata-apollo-ab-proxy:local` / `batata-sdk-ab-apollo-java:local`
  images. See `../sdk-ab/README.md` for the Podman/DNS requirements.
