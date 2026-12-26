# Apollo numeric-semantics A/B on final `apollo-v2` image — 2026-12-26

Same 10 relationship checks as
`reports/compat-apollo-sdk-ab/20261226-apollo-v1/apollo-numeric-ab.md`,
re-run after the `OpenAppNamespaceDTO` `public` alias fix and the
`wait_any_generation` pre-check optimization.

- Upstream: `docker.io/apolloconfig/apollo-{configservice,adminservice,portal}:3.1.0`
  + MySQL 8.4 (`127.0.0.1:19310`, fresh A1 volumes).
- Batata: `localhost/batata-compat:apollo-v2` standalone + embedded
  (`127.0.0.1:19311`).
- Raw data: `numeric-up-v2.json`, `numeric-bat-v2.json`.

Result: **10/10 checks PASS on both sides** (create/config pull/releaseKey
distinctness, no spurious wake, `notificationId == messages.details[watchKey]`
on both initial poll and publish wake, strict monotonicity, JSON content-type,
wake < 5 s).

Additional direct parity check of upstream's Spring/Jackson `public` alias:
`POST /openapi/v1/apps/{app}/appnamespaces` with `"public": false` returned
`name="private-ns"` (no `orgId.` prefix) and the subsequent env item write
returned 200 on both upstream and batata.
