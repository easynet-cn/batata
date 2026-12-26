# Apollo numeric-semantics A/B vs upstream 3.1.0 (2026-12-26)

Scope: direct HTTP comparison of the fields that drive the official Apollo Java
client's long-poll / config-pull lifecycle, mirroring the `X-Consul-Index`
numeric-semantics check done for Consul 2.1.1.

- Upstream: `docker.io/apolloconfig/apollo-{configservice,adminservice,portal}:3.1.0`
  + MySQL 8.4 via a pure path-routing proxy (`127.0.0.1:19240`).
- Batata: `batata-compat:local` built from HEAD source (`644ebd28` runtime code,
  equivalent to `87708768`), standalone + embedded Apollo plugin (`127.0.0.1:19241`).
- Requests use the same OpenAPI payloads as
  `sdk-tests/apollo-java-tests/ApolloTestBase.java` (Gson serialization).
- Raw data: `numeric-up.json`, `numeric-bat.json`.

## Relationship checks (10/10 PASS on both sides)

| Check | upstream 3.1.0 | batata |
|---|---|---|
| app / namespace / item / release create+update | 200 | 200 |
| long-poll with no release present | timeout (no spurious wake) | timeout (no spurious wake) |
| `GET /configs` v1 → v2 with distinct `releaseKey` | PASS | PASS |
| `poll(-1)` returns `notificationId == messages.details[watchKey]` | `3 == 3` | `11 == 11` |
| polling with current `notificationId` does not wake | timeout | timeout |
| publish wakes long-poll with strictly greater `notificationId` | `3 → 4` (1021 ms) | `11 → 14` (612 ms) |
| wake `notificationId == messages.details[watchKey]` | `4 == 4` | `14 == 14` |
| `poll(current notificationId)` after second release | timeout | timeout |
| notification `Content-Type: application/json` | PASS | PASS |
| wake latency < 5000 ms | PASS | PASS |

`notificationId` is the persisted `ReleaseMessage.id` (a global monotonic
sequence separate from `Release.id`), matching upstream's
`NotificationControllerV2` / `DatabaseMessageSender`. Batata's embedded store
shares its id sequence with other tables, so absolute values differ from
upstream's fresh MySQL auto-increment, but the client-visible invariants
(strict monotonicity, equality with `messages.details[watchKey]`, no spurious
wake on matching id, wake on publish) are identical.

## Gap found during direct A/B

Upstream `OpenAppNamespaceDTO` accepts both `isPublic` (Gson field name sent by
the official Java OpenAPI client) and `public` (Spring/Jackson bean property).
Batata's `OpenAppNamespaceDTO` only accepts `isPublic`; sending `"public": false`
silently falls back to `is_public = true` (`default_is_public`), producing an
`orgId.`-prefixed public namespace and a `400 Namespace not found` on the
subsequent env item write. Tracked for alignment in the product-fix phase.
