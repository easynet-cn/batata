# Nacos config gray release contract (upstream 3.3.1)

This directory is the exported, machine-readable contract for the Nacos config
gray-release surface implemented by Batata. It is pinned to the local upstream
checkout of `nacos` `develop` at revision `6ba5e325f` (version `3.3.1`) and is
consumed by unit tests in `crates/batata-config`:

- `model/gray_rule.rs` loads `goldenVectors` and `invalidVectors` and asserts
  matching / error classification for each rule.
- `api/v3/admin/config.rs` asserts the error codes, messages and validation
  order recorded in `errorCodes`, `validation` and `routes`.

The contract exists so interface parity is checked by code, not prose:

1. **HTTP admin/client surface**: routes, methods, required parameters,
   defaults, validation order, status codes, error codes/messages and response
   shapes must match upstream.
2. **Observable behavior**: matched gray version, gray query flags
   (`beta` / URL-encoded `tag`), special-tag not-found behavior, history
   semantics, CAS result, max-count behavior and notifications must match
   upstream even though Batata's storage/implementation differs.

## Upstream files used as source of truth

| Area | Upstream file |
|---|---|
| Admin routes | `config/.../controller/v3/ConfigControllerV3.java` |
| Client query route | `config/.../controller/v3/ConfigOpenApiController.java`, `ConfigServletInner.java` |
| Publish/gray service | `config/.../service/ConfigOperationService.java` |
| Forms / validation order | `config/.../model/form/ConfigForm.java`, `ConfigFormV3.java` |
| Param rules | `config/.../utils/ParamUtils.java` |
| Gray rule matching | `config/.../model/gray/**` (`BetaGrayRule`, `TagGrayRule`, `singletag`, `multitag`) |
| Gray persistence/history | `config/.../repository/extrnal/ExternalConfigInfoGrayPersistServiceImpl.java` |
| Query chain / flags | `config/.../service/query/handler/GrayRuleMatchHandler.java`, `SpecialTagNotFoundHandler.java` |
| gRPC handlers | `config/.../remote/ConfigPublishRequestHandler.java`, `ConfigQueryRequestHandler.java`, `ConfigRemoveRequestHandler.java`, `ConfigChangeBatchListenRequestHandler.java` |
| OpenAPI contract tests | `test/openapi-test/.../ConfigGrayAdminApiOpenApiITCase.java`, `ConfigOpenApiITCase.java` |

## Upstream vs Batata: interface strictness and extension allow-list

Upstream routes and payloads are implemented exactly as recorded in
`routes` / `errorCodes` / `validation`. Batata extensions are kept only in
non-conflicting paths or non-conflicting fields and are listed in
`batataExtensionAllowList` in `contract.json`:

- `POST /v3/admin/cs/config/beta` (extension; upstream publishes beta through
  `POST /v3/admin/cs/config` with the `betaIps` header).
- `GET /v3/admin/cs/config/beta/versions`, `GET /v3/admin/cs/config/beta/list`
  and `GET /v3/admin/cs/config/gray/info`.
- Extension fields (`betaIps`, `tag`, `percentage`, `ipRange`) on
  `POST /v3/admin/cs/config/gray`, accepted **only** when no upstream gray
  field (`grayName`, `grayRuleExp`, `grayMatchRuleExp`, `grayVersion`,
  `grayType`) is supplied.
- Gray rule types `percentage` and `ip_range`.

## How parity is verified

- **Unit tests**: `crates/batata-config` (rule golden vectors, validation
  messages, DTO shape, gRPC publish/query/remove/batch-listen parameter
  validation incl. `Vipserver-Tag`), `crates/batata-common`
  (`ParamUtils.isValid` dot-directory / Java letter-digit semantics),
  `crates/batata-persistence` (gray CRUD/CAS/history incl. `ext_info`
  `gray_rule` serialization and `publish_type=gray`), `crates/batata-consistency`
  (Raft apply/CAS/history).
- **Baseline / OpenAPI scenarios**: ported upstream `ConfigGrayAdminApiOpenApiITCase`
  and `ConfigOpenApiITCase` scenarios in
  `sdk-tests/java-protocol-tests/.../NacosConfigGrayProtocolTest.java`
  (publish/query/delete gray, backend-neutral grayName boundaries and 129-char rejection,
  validation errors and order, rule version/format/override, CAS and
  max-count, beta/tag admin branches, client `beta`/`tag` flags, absent 404,
  validation 400s).
- **SDK client tests**: `sdk-tests/nacos-java-tests` (official maintainer
  client `publishBetaConfig`/`queryBeta`/`stopBeta` and `publishConfig` tag
  flows), `sdk-tests/nacos-go-tests` (`ConfigParam.Tag`/`BetaIps` wire tests),
  `sdk-tests/batata-maintainer-tests` (batata-client gray wrapper tests).
- **SDK diff harness**: `compat/nacos/sdk-diff/` scenario 8
  `config-beta-admin` drives the beta admin lifecycle through
  `nacos-maintainer-client` so the analyzer field-diffs `ConfigGrayInfo`
  against upstream. Nacos 3.3.1 exposes no official SDK wrapper for
  grayName/tag admin APIs, so that part of the surface is pinned by the raw
  HTTP protocol tests above rather than the SDK harness.
