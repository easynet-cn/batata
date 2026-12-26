# Apollo large-scale upstream-vs-batata A/B harness

Measures identical deterministic workloads against **upstream Apollo 3.1.0**
(`apollo-configservice` + `adminservice` + `portal` + MySQL 8.4, with the pure
path-routing proxy from `compat/apollo/sdk-ab`) and **batata** (standalone +
embedded Apollo plugin on port 8080). The driver uses only the public HTTP API;
no proxy sits in the batata data path.

This harness is advisory and does not participate in `--full`.

## Layout

- `cmd/apollo-scale-driver/main.go` — stdlib-only Go driver implementing the
  deterministic manifest and phases: `preflight`, `ramp`, `steady`, `churn`,
  `watch-probe`, `teardown`.
- `controller.py` — generates isolated compose projects (reusing the exact
  upstream SQL seeds and consumer token from `compat/apollo/sdk-ab`), invokes
  the driver, and samples server CPU/RSS during `steady`.
- `data/apollo-scale/{upstream,batata}/` — generated compose files, manifests
  and per-phase JSON results (gitignored).

Isolation: host ports `19310` (upstream) / `19311` (batata), compose projects
`apolloscale-up` / `apolloscale-bat`, separate volumes and networks.

## Build and run

```bash
cd tools/apollo-scale
go build -o bin/apollo-scale-driver ./cmd/apollo-scale-driver
BATATA_IMAGE=batata-compat:local python3 controller.py --target batata compose-up
python3 controller.py --target upstream compose-up
# Run identical phases on both sides:
for phase in preflight ramp steady churn watch-probe teardown; do
  python3 controller.py --target batata  --apps 100 --ns-per-app 10 --items-per-ns 10 --watchers 1000 "$phase"
  python3 controller.py --target upstream --apps 100 --ns-per-app 10 --items-per-ns 10 --watchers 1000 "$phase"
done
python3 controller.py --target batata compose-down
python3 controller.py --target upstream compose-down
```

## Workload and metrics

A1 tier (default): 100 apps × 10 namespaces × 10 items = 10,000 config items,
1,000 persistent long-poll watchers to `/notifications/v2` (each pulling
`/configs/{app}/default/{ns}` on wake), 32 HTTP workers, 30 s `steady`,
50 publish `churn` operations, 20 `watch-probe` rounds.

Recorded metrics:
- `ramp`: elapsed, per-operation p50/p99, errors, watchers started.
- `steady`: config GET p50/p95/p99, query errors, watch events,
  `index_regressions` (notificationId moving backwards), watch errors,
  server peak CPU and RSS.
- `churn`: publish latency and wake-up convergence p50/p95/p99, missed wakes.
- `watch-probe`: synchronous publish→notification wake p50/p95/p99.
- `teardown`: app deletion elapsed and residue count.
