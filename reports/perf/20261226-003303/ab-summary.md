# Large-Scale A/B Validation Summary (batata vs Nacos 3.3.1)

Generated: 20261226-003303  
Targets: upstream `docker.io/nacos/nacos-server:v3.3.1` (MySQL) vs batata `localhost/batata-scale:phase0` (embedded RocksDB/Raft); 3-node cluster, 10 SDK worker containers, default auth, no proxy layer.  
Client families: Java SDK 3.3.1 (gRPC) and Go SDK v2.3.6 (admin HTTP for persistent registration), compared only within the same family.  
Harness: `tools/scale50k/{controller.py,generate_manifest.py,cmd/nacos-scale-cli,java-agent}`.

## 1. S3 tier — 100K configs / 10K listeners / 1000 services / 100K instances / 5% churn

| Run | steady probes/s | query p99 ms | peak CPU | peak RSS | config publish p99 ms | push p50/p99 ms | listeners | CAS stale | restart checked / residue | config teardown residue |
| --- | ---: | ---: | --- | --- | ---: | ---: | ---: | ---: | --- | ---: |
| s3-java-upstream | 26259.2 | 5.74 | 93.64%, 88.96%, 89.32% | 1.849GB, 1.88GB, 1.81GB | 1553 | 79/123 | 10000 | 0 | 100000 / 0 | 0 |
| s3-java-batata | 17296.0 | 2.24 | 23.37%, 18.54%, 19.68% | 242.3MB, 235.4MB, 340MB | 156 | 26/85 | 10000 | 0 | 100000 / 0 | 0 |
| s3-go-upstream | 26746.9 | 4.49 | 188.57%, 142.79%, 148.27% | 2.023GB, 1.902GB, 1.902GB | 1448 | 40/74 | 10000 | 0 | 100000 / 0 | 0 |
| s3-go-batata | 17303.5 | 2.28 | 20.97%, 11.48%, 11.23% | 254.4MB, 236MB, 237.7MB | 81 | 11/52 | 10000 | 0 | 100000 / 0 | 0 |

### S3 service churn and teardown

| Run | fault affected | 5% churn (events / max SDK p99 / convergence) | config teardown residue |
| --- | --- | --- | --- |
| s3-java-upstream | worker=1 ports=20000-20004 affected_persistent=750 | level=5%, events=4959, p99=12ms, err=0, converged=True/5.2s | deleted=100000, residue=0 |
| s3-java-batata | worker=1 ports=20000-20004 affected_persistent=750 | level=5%, events=4959, p99=28ms, err=0, converged=True/4.7s | deleted=100000, residue=0 |
| s3-go-upstream | worker=1 ports=20000-20004 affected_persistent=750 | level=5%, events=4959, p99=10ms, err=0, converged=True/5.3s | deleted=100000, residue=0 |
| s3-go-batata | worker=1 ports=20000-20004 affected_persistent=750 | level=5%, events=4959, p99=16ms, err=0, converged=True/4.8s | deleted=100000, residue=0 |

## 2. Extended config / tenant / subscription matrix

| Run | C5 beta/gray/tags | C6 history | C7 tenant/403 | C9 import/export/delete | N4 subscriptions | N7 list/checker |
| --- | --- | --- | --- | --- | --- | --- |
| ext-java-upstream | PASS `{"beta_isolated":true,"tag_index":1,"rollback":"stable-v1"}` | PASS `{"published_versions":12,"totalCount":12,"pagesAvailable":3,"fuzzy_matches":2,"wire_keys":["appName","configTags","createTime","dataId","desc","groupName","id","md5","modifyTime","namespaceId","opType","publishType","srcIp","srcUser","type"]}` | PASS `{"tenant":"scale-tenant-1798215128","cross_tenant_read_status":403,"tenant_rw":"ok"}` | PASS `{"batch":50,"export_bytes":412,"residue":0,"unrelated_unchanged":true}` | PASS `{"subscriptions_per_worker":10,"total_events":366,"err":0,"per_worker_events":[38,36,34,34,39,34,38,35,39,39]}` | PASS `{"service_pages":[100,100],"instances_on_first_service":100,"checker_refresh_service":"svc-0030"}` |
| ext-java-batata | PASS `{"beta_isolated":true,"tag_index":1,"rollback":"stable-v1"}` | PASS `{"published_versions":12,"totalCount":12,"pagesAvailable":3,"fuzzy_matches":1,"wire_keys":["appName","configTags","createTime","dataId","desc","groupName","id","md5","modifyTime","namespaceId","opType","publishType","srcIp","srcUser","type"]}` | PASS `{"tenant":"scale-tenant-1798215240","cross_tenant_read_status":403,"tenant_rw":"ok"}` | PASS `{"batch":50,"export_bytes":6115,"residue":0,"unrelated_unchanged":true}` | PASS `{"subscriptions_per_worker":10,"total_events":314,"err":0,"per_worker_events":[32,32,30,32,32,32,30,30,32,32]}` | PASS `{"service_pages":[100,100],"instances_on_first_service":100,"checker_refresh_service":"svc-0030"}` |
| ext-go-upstream | PASS `{"beta_isolated":true,"tag_index":1,"rollback":"stable-v1"}` | PASS `{"published_versions":12,"totalCount":12,"pagesAvailable":3,"fuzzy_matches":2,"wire_keys":["appName","configTags","createTime","dataId","desc","groupName","id","md5","modifyTime","namespaceId","opType","publishType","srcIp","srcUser","type"]}` | PASS `{"tenant":"scale-tenant-1798214862","cross_tenant_read_status":403,"tenant_rw":"ok"}` | PASS `{"batch":50,"export_bytes":412,"residue":0,"unrelated_unchanged":true}` | PASS `{"subscriptions_per_worker":10,"total_events":389,"err":0,"per_worker_events":[39,40,38,39,40,39,40,34,40,40]}` | PASS `{"service_pages":[100,100],"instances_on_first_service":100,"checker_refresh_service":"svc-0030"}` |
| ext-go-batata | PASS `{"beta_isolated":true,"tag_index":1,"rollback":"stable-v1"}` | PASS `{"published_versions":12,"totalCount":12,"pagesAvailable":3,"fuzzy_matches":1,"wire_keys":["appName","configTags","createTime","dataId","desc","groupName","id","md5","modifyTime","namespaceId","opType","publishType","srcIp","srcUser","type"]}` | PASS `{"tenant":"scale-tenant-1798214997","cross_tenant_read_status":403,"tenant_rw":"ok"}` | PASS `{"batch":50,"export_bytes":6098,"residue":0,"unrelated_unchanged":true}` | PASS `{"subscriptions_per_worker":10,"total_events":349,"err":0,"per_worker_events":[37,37,37,30,37,37,37,30,37,30]}` | PASS `{"service_pages":[100,100],"instances_on_first_service":100,"checker_refresh_service":"svc-0030"}` |

## 3. N5 probe failure matrix and N6 membership changes

| Run | N6 stop/rejoin | N5 failure matrix |
| --- | --- | --- |
| ext-java-upstream | PASS `{"stopped":"nacos-node2","before":{"8848":{"total":20000,"healthy":20000,"unhealthy":0},"8858":{"total":20000,"healthy":20000,"unhealthy":0},"8868":{"total":20000,"healthy":20000,"unhealthy":0}},"during":{"surviving_nodes":[8848,8868],"counts":{"8848":{"total":20000,"healthy":20000,"unhealthy":0},"8868":{"total":20000,` | PASS `{"tcp_down":{"targets":240,"unhealthy_s":{"8848":1.3,"8858":1.4,"8868":1.4},"recovered_s":{"8848":8.4,"8858":8.5,"8868":8.5}},"http_503":{"targets":240,"unhealthy_s":{"8848":0.1,"8858":0.1,"8868":0.2},"recovered_s":{"8848":0.1,"8858":0.1,"8868":0.2}},"http_500":{"targets":240,"unhealthy_s":{"8848":0.0,"8858":0.1,"8868":0.2},"recovered_s":{"8848":0.1,"8858":0.1,"8868":0.2}},"http_slow":{"targets":240,"unhealthy_s":{"8848":0.1,"8858":0.1,"8868":0.2},"recovered_s":{"8848":0.1,"8858":0.1,"8868":0.2}},"ephemeral_disconnect":{"before":1400,"after_all_nodes":[0,0,0]}}` |
| ext-java-batata | PASS `{"stopped":"batata-node2","before":{"8848":{"total":20000,"healthy":20000,"unhealthy":0},"8858":{"total":20000,"healthy":20000,"unhealthy":0},"8868":{"total":20000,"healthy":20000,"unhealthy":0}},"during":{"surviving_nodes":[8848,8868],"counts":{"8848":{"total":20000,"healthy":20000,"unhealthy":0},"8868":{"total":20000` | PASS `{"tcp_down":{"targets":240,"unhealthy_s":{"8848":0.0,"8858":0.0,"8868":0.1},"recovered_s":{"8848":0.0,"8858":0.0,"8868":0.1}},"http_503":{"targets":240,"unhealthy_s":{"8848":0.0,"8858":0.1,"8868":0.1},"recovered_s":{"8848":0.0,"8858":0.1,"8868":0.1}},"http_500":{"targets":240,"unhealthy_s":{"8848":0.0,"8858":0.1,"8868":0.1},"recovered_s":{"8848":0.0,"8858":0.1,"8868":0.1}},"http_slow":{"targets":240,"unhealthy_s":{"8848":0.0,"8858":0.1,"8868":0.1},"recovered_s":{"8848":0.0,"8858":0.1,"8868":0.1}},"ephemeral_disconnect":{"before":1400,"after_all_nodes":[0,0,0]}}` |
| ext-go-upstream | PASS `{"stopped":"nacos-node2","before":{"8848":{"total":20000,"healthy":20000,"unhealthy":0},"8858":{"total":20000,"healthy":20000,"unhealthy":0},"8868":{"total":20000,"healthy":20000,"unhealthy":0}},"during":{"surviving_nodes":[8848,8868],"counts":{"8848":{"total":20000,"healthy":20000,"unhealthy":0},"8868":{"total":20000,` | PASS `{"tcp_down":{"targets":240,"unhealthy_s":{"8848":1.4,"8858":1.5,"8868":1.6},"recovered_s":{"8848":10.7,"8858":10.8,"8868":10.8}},"http_503":{"targets":240,"unhealthy_s":{"8848":7.1,"8858":7.2,"8868":7.2},"recovered_s":{"8848":8.3,"8858":8.3,"8868":8.4}},"http_500":{"targets":240,"unhealthy_s":{"8848":0.0,"8858":0.1,"8868":0.1},"recovered_s":{"8848":0.0,"8858":0.1,"8868":0.2}},"http_slow":{"targets":240,"unhealthy_s":{"8848":0.0,"8858":0.1,"8868":0.1},"recovered_s":{"8848":0.1,"8858":0.1,"8868":0.2}},"ephemeral_disconnect":{"before":1400,"after_all_nodes":[0,0,0]}}` |
| ext-go-batata | PASS `{"stopped":"batata-node2","before":{"8848":{"total":20000,"healthy":20000,"unhealthy":0},"8858":{"total":20000,"healthy":20000,"unhealthy":0},"8868":{"total":20000,"healthy":20000,"unhealthy":0}},"during":{"surviving_nodes":[8848,8868],"counts":{"8848":{"total":20000,"healthy":20000,"unhealthy":0},"8868":{"total":20000` | PASS `{"tcp_down":{"targets":240,"unhealthy_s":{"8868":0.1,"8848":1.1,"8858":1.1},"recovered_s":{"8848":4.4,"8858":4.4,"8868":4.5}},"http_503":{"targets":240,"unhealthy_s":{"8848":0.0,"8858":0.1,"8868":0.1},"recovered_s":{"8848":0.0,"8858":0.1,"8868":0.1}},"http_500":{"targets":240,"unhealthy_s":{"8848":0.0,"8858":0.1,"8868":0.1},"recovered_s":{"8848":0.0,"8858":0.1,"8868":0.1}},"http_slow":{"targets":240,"unhealthy_s":{"8848":0.0,"8858":0.1,"8868":0.1},"recovered_s":{"8848":0.0,"8858":0.1,"8868":0.1}},"ephemeral_disconnect":{"before":1400,"after_all_nodes":[0,0,0]}}` |

## 4. N2 — 50K all-persistent active-probe capacity (Phase 0)

| Run | ramp | probes/s | query p99 ms | peak CPU | peak RSS | cap/slow-commit/OOM warnings | fault (4000 persistent) | teardown |
| --- | --- | ---: | ---: | --- | --- | --- | --- | --- |
| n2-java-upstream | PASS | 38658.7 | 13.7 | 175.36%, 134.45%, 149.04% | 1.89GB, 1.841GB, 1.861GB | 0 | worker=1 ports=20002-20009 affected_persistent=4000 | PASS |
| n2-java-batata | PASS | 57444.0 | 2.37 | 40.24%, 29.19%, 29.57% | 287.7MB, 276.3MB, 276.2MB | 0 | worker=1 ports=20002-20009 affected_persistent=4000 | PASS |
| n2-go-upstream | PASS | 39913.5 | 13.46 | 218.63%, 150.24%, 153.96% | 2.041GB, 1.864GB, 1.849GB | 0 | worker=1 ports=20002-20009 affected_persistent=4000 | PASS |
| n2-go-batata | PASS | 57453.4 | 2.42 | 38.91%, 22.64%, 22.74% | 299.2MB, 274.3MB, 274.8MB | 0 | worker=1 ports=20002-20009 affected_persistent=4000 | PASS |

## 5. Compatibility notes and upstream anchors

- Beta/gray GET when absent: upstream Nacos 3.3.1 returns HTTP 404 `RESOURCE_NOT_FOUND`; batata `gray_query_response()` in `crates/batata-config/src/api/v3/admin/config.rs` now matches (covered by unit tests + mutant check).
- Upstream `HttpServletRequest.getParameter()` concatenates query and form values for the same key; the harness sends form-only on upstream and echoes resource fields into the query string on batata whose `ConfigHttpResourceParser` is query-only.
- Upstream v3 admin common API paths used for parity: `/v3/admin/cs/history/list`, `/v3/admin/core/namespace`, `/v3/admin/ns/service/list`; upstream `/v3/admin/cs/config/list` rejects `*` in `dataId` while batata also supports fuzzy matching.
- Permission resource format: `namespace:group:config/name` with `*` wildcard.
- Upstream MySQL is shared with other workloads; the drivers purge only `scale-%` / poisoned comma-joined namespace rows before each upstream stack start so `dump all executor` cannot be poisoned by prior harness runs.

## 6. Raw logs

- `/tmp/scale50k/s3-go-batata.log`
- `/tmp/scale50k/s3-go-upstream.log`
- `/tmp/scale50k/s3-java-batata.log`
- `/tmp/scale50k/s3-java-upstream.log`
- `/tmp/scale50k/ext-go-batata-c5-beta.log`
- `/tmp/scale50k/ext-go-batata-c6-history.log`
- `/tmp/scale50k/ext-go-batata-c7-tenant.log`
- `/tmp/scale50k/ext-go-batata-c9-import-export.log`
- `/tmp/scale50k/ext-go-batata-n4-subscribe.log`
- `/tmp/scale50k/ext-go-batata-n5-matrix.log`
- `/tmp/scale50k/ext-go-batata-n6-membership.log`
- `/tmp/scale50k/ext-go-batata-n7-queries.log`
- `/tmp/scale50k/ext-go-upstream-c5-beta.log`
- `/tmp/scale50k/ext-go-upstream-c6-history.log`
- `/tmp/scale50k/ext-go-upstream-c7-tenant.log`
- `/tmp/scale50k/ext-go-upstream-c9-import-export.log`
- `/tmp/scale50k/ext-go-upstream-n4-subscribe.log`
- `/tmp/scale50k/ext-go-upstream-n5-matrix.log`
- `/tmp/scale50k/ext-go-upstream-n6-membership.log`
- `/tmp/scale50k/ext-go-upstream-n7-queries.log`
- `/tmp/scale50k/ext-java-batata-c5-beta.log`
- `/tmp/scale50k/ext-java-batata-c6-history.log`
- `/tmp/scale50k/ext-java-batata-c7-tenant.log`
- `/tmp/scale50k/ext-java-batata-c9-import-export.log`
- `/tmp/scale50k/ext-java-batata-n4-subscribe.log`
- `/tmp/scale50k/ext-java-batata-n5-matrix.log`
- `/tmp/scale50k/ext-java-batata-n6-membership.log`
- `/tmp/scale50k/ext-java-batata-n7-queries.log`
- `/tmp/scale50k/ext-java-upstream-c5-beta.log`
- `/tmp/scale50k/ext-java-upstream-c6-history.log`
- `/tmp/scale50k/ext-java-upstream-c7-tenant.log`
- `/tmp/scale50k/ext-java-upstream-c9-import-export.log`
- `/tmp/scale50k/ext-java-upstream-n4-subscribe.log`
- `/tmp/scale50k/ext-java-upstream-n5-matrix.log`
- `/tmp/scale50k/ext-java-upstream-n6-membership.log`
- `/tmp/scale50k/ext-java-upstream-n7-queries.log`
- `/tmp/scale50k/n2-go-batata.log`
- `/tmp/scale50k/n2-go-upstream.log`
- `/tmp/scale50k/n2-java-batata.log`
- `/tmp/scale50k/n2-java-upstream.log`
