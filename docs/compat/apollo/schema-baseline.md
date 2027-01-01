# Apollo deployed-database structure baseline

Scope: **protocol compatibility, keep `apollo_*` table names**. Batata deploys
all plugins into one shared schema with snake_case `apollo_*` tables; upstream
Apollo 2.x+ ships two MySQL schemas (`ApolloConfigDB`, `ApolloPortalDB`) with
PascalCase names. Table structure is therefore compared through an explicit
name mapping and a small set of documented equivalence rules, not by literal
table-name equality. Consul has no SQL schema and is skipped.

## Pinned upstream DDL

`docs/compat/apollo/conf/` holds the two upstream MySQL DDL files copied from
`/Users/terry/work/github/easynet-cn/apollo` at commit
`a8eeeb618a0d598bfac17b8888b869b2793db19f`, with commit + SHA-256 recorded in
`UPSTREAM_PIN.txt`:

- `apolloconfigdb.sql` — 19 tables
- `apolloportaldb.sql` — 20 tables

Four shared tables (`App`, `AppNamespace`, `AuditLog`, `AuditLogDataInfluence`)
have identical definitions in both DBs; `ServerConfig` differs by ConfigDB's
extra `Cluster` column, so ConfigDB's definition is used for structure and both
DBs' `ServerConfig.Key` values are unioned for seed comparison. The union maps
to **34 upstream tables** (32 `apollo_*` + 2 Spring Session tables excluded from
Batata's protocol surface) vs **32 `apollo_*` tables** in Batata.

Guards: `python3 scripts/apollo_schema_diff.py --check-pinned` (static, in
`stage_check`), `--check-upstream --apollo-src <path>` (manual drift review),
`--sync --commit <rev> --apollo-src <path>` (atomic re-sync).

## Name mapping

- Table: `<PascalCase>` → `apollo_<snake_case>` (e.g. `AppNamespace` →
  `apollo_app_namespace`, `AuditLogDataInfluence` → `apollo_audit_log_data_influence`).
- Column: `<PascalCase>` / `<Camel_Case>` → `snake_case` (e.g. `AppId` →
  `app_id`, `DataChange_CreatedBy` → `data_change_created_by`).
- Index: names are canonicalized to `idx_apollo_<table>_<cols>` /
  `uk_apollo_<table>_<cols>` / `<primary>` (deterministic 8-char SHA-1 suffix
  when the full name exceeds MySQL's 64-char identifier limit); **index shapes**
  (unique flag + ordered column tokens, including prefix lengths such as
  `name(191)`) are compared unchanged, reusing `nacos_schema_diff`'s
  normalizer/comparator.

> Note: upstream capture requires a MySQL instance with
> `lower_case_table_names=0` so `information_schema` preserves PascalCase
> `AccessKey` / `AppNamespace` names. On `lower_case_table_names=1` the names
> fold to `accesskey` / `appnamespace` and cannot be mapped back reliably.

## Documented equivalence rules

**Alignment-first policy:** Batata's Apollo migrations are aligned in place to
the pinned upstream DDL (no new migrations; the Apollo plugin has no deployed
migration history). A divergence is accepted only when it is a pure type/audit
representation equivalence, or an additive Batata extension with zero upstream
wire impact and a concrete project benefit. Width widening, relaxed defaults
and soft-delete simplification were deliberately revoked after alignment.

Only these systematic differences are accepted (all are mutant-tested in
`scripts/apollo_schema_diff.py --self-test`); rationale text is printed in every
advisory report:

| Rule | Accepted difference |
|---|---|
| `id_widening` | upstream `int` / `int unsigned` (auto or not) → Batata `bigint` with matching auto flag |
| `timestamp_datetime` | upstream `timestamp(0)` → Batata `datetime(0)` |
| `bit_bool` | upstream `bit(1)` / `tinyint` for `enabled` → Batata `bool`, default `b'0'` → `0` |
| `tinyint_int` | upstream `tinyint` status/enum flags → Batata `int` |
| `additive_audit_columns` | Batata adds `data_change_*` columns where upstream lacks them |
| `prefix_index_full_column` | upstream utf8mb4 key prefixes (191/128) paired with the same index shape on full columns in Batata |
| `upstream_spring_session` | upstream `SPRING_SESSION*` tables have no Batata equivalent (servlet session storage) |
| `batata_extension_columns` | exact enumerated additive columns: audit enrichment (`apollo_audit`, `apollo_consumer_audit`), namespace metadata (`format`/`is_public`/`comment`), role scoping (`role_type`/`target_id`), `apollo_release.release_id` |
| `batata_extension_indexes` | exact enumerated additive lookup index: `apollo_authorities(username)` |

Everything else — width narrowing, missing protocol columns, changed
nullability, changed index shapes, structural redesign — is emitted as
`UNLEDGERED_ADVISORY` for human review. The advisory never blocks
`regression.sh`; a real defect found here should be filed and fixed in Batata
or recorded as a new documented rule with rationale.

Latest end-to-end deployed DB evidence:
`reports/compat/live-db/20270101-053252/report-apollo-mysql.md` — 34 upstream
mapped vs 50 total / 32 `apollo_*` Batata tables, **0 `UNLEDGERED_ADVISORY`**,
194 accepted across the 9 rules, 3 expected prefix-index introspection gaps,
and 1 `EXPECTED_BATATA_RBAC_SEED_EXTENSION` (`ROLE_user` CI-matched by
`ROLE_USER`, plus Batata's `ROLE_ADMIN`/`ROLE_SUPER_ADMIN`).

## Running a live comparison

```bash
python3 scripts/live_schema_diff.py --capture --domain apollo --dialect mysql \
  --container <upstream-mysql> --database ApolloConfigDB+ApolloPortalDB \
  --user root --password <pwd> --side upstream --out /tmp/up-apollo.json
python3 scripts/live_schema_diff.py --capture --domain apollo --dialect mysql \
  --container <batata-mysql> --database <batata_db> \
  --user root --password <pwd> --side batata --out /tmp/bt-apollo.json
python3 scripts/live_schema_diff.py --compare --domain apollo --dialect mysql \
  --upstream /tmp/up-apollo.json --batata /tmp/bt-apollo.json --out /tmp/report.md
```

Or configure a pair for `stage_check`:
`LIVE_DB_PAIRS="apollo:mysql:<up_container>:ApolloConfigDB+ApolloPortalDB:<bt_container>:<bt_db>"`.
