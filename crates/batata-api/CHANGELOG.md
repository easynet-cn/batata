# Changelog

`batata-api` follows the workspace version declared in the root `Cargo.toml`.

## 1.0.1 — 2026-11-29

Wire-contract patch: adds the shared serde helpers needed by the 1.0.1 SDK
clients, and accepts the wire shapes sent by upstream Nacos.

### Added

- `serde_ext`: `string_i64` / `flex_i64` / `deserialize_nullable_string_map`.
  `string_i64` emits the string id shape upstream uses to avoid JS precision
  loss while still accepting numeric input; `flex_i64` does the inverse for
  Java `Long` fields that accept numeric strings; the map helper accepts
  `null` metadata from the official Go SDK.
- Config and naming models gain the upstream fields those helpers cover.
  No workspace-internal dependencies were added.

## 1.0.0 — 2026-11-13

Initial release.

- Shared gRPC service definitions and the HTTP request/response models used by
  the Nacos-compatible V2/V3 APIs.
- No workspace-internal dependencies: no `batata-common`, database, Raft,
  RocksDB or actix runtime. Server-only MCP/A2A (RAD) gRPC models live in
  `batata-ai::rad_model` so the published contract stays self-contained.
- Generated gRPC code is checked into the crate, so compiling consumers does not
  require `protoc` or a build script.
- `impl_request_trait!` / `impl_response_trait!` are exported so server-side
  crates can implement this crate's request/response traits for their own
  gRPC models.
- Published as a registry dependency of
  [`batata-client`](https://crates.io/crates/batata-client) and
  [`batata-maintainer-client`](https://crates.io/crates/batata-maintainer-client).

See the [README](README.md) and the
[publishing checklist](../../docs/development.md#publishing-sdk-crates).
