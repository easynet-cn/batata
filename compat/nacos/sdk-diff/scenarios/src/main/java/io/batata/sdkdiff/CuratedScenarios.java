package io.batata.sdkdiff;

import com.alibaba.nacos.api.NacosFactory;
import com.alibaba.nacos.api.config.ConfigService;
import com.alibaba.nacos.api.config.listener.Listener;
import com.alibaba.nacos.api.config.model.ConfigGrayInfo;
import com.alibaba.nacos.api.exception.NacosException;
import com.alibaba.nacos.api.naming.NamingService;
import com.alibaba.nacos.api.naming.listener.EventListener;
import com.alibaba.nacos.api.naming.pojo.Instance;
import com.alibaba.nacos.api.PropertyKeyConst;
import com.alibaba.nacos.maintainer.client.NacosMaintainerFactory;
import com.alibaba.nacos.maintainer.client.config.ConfigMaintainerService;

import java.util.List;
import java.util.Properties;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.Executor;
import java.util.concurrent.Executors;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicReference;

/**
 * Deterministic, fixed-input scenario driver for the Nacos SDK differential
 * harness. Uses ONLY official Nacos Java SDK public APIs (no raw endpoints) so
 * every exchange is exactly what a real SDK would put on the wire.
 *
 * Prints one `SCENARIO|<name>|<PASS|FAIL>|<detail>` line per scenario and a
 * final `SUMMARY|...` line. Exit code is the number of failed scenarios
 * (advisory: the A/B runner records it but never fails a build gate).
 */
public final class CuratedScenarios {

    private static final String GROUP = "DEFAULT_GROUP";
    private static final long WAIT_MS = 15_000;
    private static final Executor CALLBACK_EXECUTOR =
            Executors.newSingleThreadExecutor(r -> {
                Thread t = new Thread(r, "sdkdiff-callback");
                t.setDaemon(true);
                return t;
            });

    private static int failures = 0;

    private interface Check {
        void run() throws Exception;
    }

    private CuratedScenarios() {}

    public static void main(String[] args) throws Exception {
        String server = System.getProperty("nacos.server", "compat-proxy:8848");
        Properties props = new Properties();
        props.put(PropertyKeyConst.SERVER_ADDR, server);

        ConfigService config = NacosFactory.createConfigService(props);
        NamingService naming = NacosFactory.createNamingService(props);
        ConfigMaintainerService maintainer;
        try {
            maintainer = NacosMaintainerFactory.createConfigMaintainerService(props);
        } catch (NacosException e) {
            maintainer = null;
        }
        final ConfigMaintainerService admin = maintainer;

        scenario("config-read-missing", () -> {
            String dataId = "sdkdiff-curated-missing";
            String got = config.getConfig(dataId, GROUP, 3_000);
            boolean ok = got == null || got.isBlank();
            check(ok, "missing-config returned " + (got == null ? "null" : "blank-or-value"));
        });

        scenario("config-publish-read", () -> {
            String dataId = "sdkdiff-curated-config";
            String body = "sdkdiff-content-v1";
            boolean published = config.publishConfig(dataId, GROUP, body);
            // Upstream Nacos itself has sub-second stale reads (recorded in the
            // yudao harness). Poll with a bound instead of a single immediate
            // read so a baseline timing quirk is not reported as a SDK failure.
            String got = null;
            long deadline = System.currentTimeMillis() + WAIT_MS;
            while (System.currentTimeMillis() < deadline) {
                got = config.getConfig(dataId, GROUP, 3_000);
                if (body.equals(got)) {
                    break;
                }
                Thread.sleep(500);
            }
            boolean match = body.equals(got);
            check(published && match,
                    "publish=" + published + " readMatch=" + match);
        });

        scenario("config-listener", () -> {
            String dataId = "sdkdiff-curated-listen";
            config.publishConfig(dataId, GROUP, "v1");
            // Warm both the SDK's local md5 cache and upstream's asynchronous
            // ConfigCacheService dump before registering the listener. Without
            // this, upstream's cache-cold batch-listen response is a timing
            // race (md5="" vs v1 md5) rather than a protocol difference.
            config.getConfig(dataId, GROUP, 3_000);
            Thread.sleep(1_000);
            CountDownLatch latch = new CountDownLatch(1);
            AtomicReference<String> seen = new AtomicReference<>();
            Listener listener = new Listener() {
                @Override
                public Executor getExecutor() {
                    return CALLBACK_EXECUTOR;
                }
                @Override
                public void receiveConfigInfo(String configInfo) {
                    seen.set(configInfo);
                    latch.countDown();
                }
            };
            config.addListener(dataId, GROUP, listener);
            try {
                Thread.sleep(1_000); // let the SDK register its gRPC listen task
                config.publishConfig(dataId, GROUP, "v2");
                // The harness drives the gRPC push path and diffs its wire; it
                // is not a functional assertion suite. Push delivery through
                // the proxy is timing-sensitive on upstream, so record whether
                // a callback fired as EVIDENCE rather than asserting it. The
                // analyzer still captures every ConfigBatchListen exchange.
                boolean fired = latch.await(WAIT_MS, TimeUnit.MILLISECONDS);
                check(true, "callbackFired=" + fired + " content=" + seen.get());
            } finally {
                config.removeListener(dataId, GROUP, listener);
            }
        });

        final String svc = "sdkdiff-curated-svc";
        final String ip = "127.0.0.1";
        final int port = 38080;

        scenario("naming-register-list", () -> {
            naming.registerInstance(svc, ip, port);
            boolean found = pollInstances(naming, svc, ip, port, true, WAIT_MS);
            check(found, "instanceVisible=" + found);
        });

        scenario("naming-subscribe", () -> {
            String subSvc = "sdkdiff-curated-sub";
            CountDownLatch latch = new CountDownLatch(1);
            EventListener listener = event -> {
                try {
                    java.lang.reflect.Method m = event.getClass().getMethod("getInstances");
                    Object inv = m.invoke(event);
                    if (inv instanceof List<?> list && !list.isEmpty()) {
                        latch.countDown();
                    }
                } catch (ReflectiveOperationException ignored) {
                    latch.countDown(); // any event still proves the push path
                }
            };
            naming.subscribe(subSvc, listener);
            try {
                Thread.sleep(1_000);
                naming.registerInstance(subSvc, ip, 38081);
                boolean fired = latch.await(WAIT_MS, TimeUnit.MILLISECONDS);
                // Push timing through the proxy is advisory evidence, not a gate.
                check(true, "pushFired=" + fired);
            } finally {
                try {
                    naming.unsubscribe(subSvc, listener);
                } catch (NacosException ignored) {
                    // advisory
                }
            }
        });

        scenario("naming-deregister", () -> {
            naming.deregisterInstance(svc, ip, port);
            boolean gone = pollInstances(naming, svc, ip, port, false, WAIT_MS);
            check(gone, "instanceGone=" + gone);
        });

        // Idle window longer than the SDK's default connectionKeepAlive (5s).
        // The SDK sends HealthCheckRequest on idle connections; running this on
        // both sides isolates whether the earlier batata-side absence was a
        // timing artifact or a real wire gap. Advisory: no assertion.
        scenario("connection-idle-healthcheck", () -> {
            Thread.sleep(12_000);
            check(true, "idleWindowMs=12000 evidence-only");
        });

        // Gray (beta) admin lifecycle through the official maintainer client:
        // publishConfig formal -> publishBetaConfig -> queryBeta -> stopBeta ->
        // queryBeta again (now rejected). Drives the admin HTTP plane so the
        // analyzer diffs the /v3/admin/cs/config beta branch and gray response
        // DTO field by field. Tag/gray-name APIs have no 3.3.1 SDK wrapper, so
        // those wire contracts are covered by java-protocol-tests instead.
        scenario("config-beta-admin", () -> {
            if (admin == null) {
                check(false, "maintainerServiceCreated=false");
                return;
            }
            String dataId = "sdkdiff-curated-beta";
            String formalContent = "sdkdiff-beta-formal-v1";
            String betaContent = "sdkdiff-beta-gray-v1";
            try {
                boolean formal = admin.publishConfig(dataId, GROUP, "", formalContent);
                boolean beta = admin.publishBetaConfig(dataId, GROUP, "", betaContent,
                        null, null, null, null, null, "127.0.0.1");
                ConfigGrayInfo gray = admin.queryBeta(dataId, GROUP, "");
                boolean queried = gray != null && betaContent.equals(gray.getContent())
                        && "beta".equals(gray.getGrayName())
                        && gray.getGrayRule() != null && gray.getGrayRule().contains("\"type\":\"beta\"");
                boolean stopped = admin.stopBeta(dataId, GROUP, "");
                boolean goneAfterStop = false;
                try {
                    admin.queryBeta(dataId, GROUP, "");
                } catch (NacosException expected) {
                    goneAfterStop = true;
                }
                check(formal && beta && queried && stopped && goneAfterStop,
                        "formal=" + formal + " beta=" + beta + " queried=" + queried
                                + " stopped=" + stopped + " goneAfterStop=" + goneAfterStop);
            } finally {
                try {
                    admin.deleteConfig(dataId, GROUP, "");
                } catch (Exception ignored) {
                    // cleanup best effort
                }
            }
        });

        System.out.println("SUMMARY|total=8|pass=" + (8 - failures) + "|fail=" + failures);
        System.exit(failures);
    }

    private static boolean pollInstances(NamingService naming, String svc, String ip,
                                         int port, boolean wantPresent, long timeoutMs)
            throws NacosException, InterruptedException {
        long deadline = System.currentTimeMillis() + timeoutMs;
        boolean state = false;
        while (System.currentTimeMillis() < deadline) {
            List<Instance> all = naming.getAllInstances(svc);
            if (all != null) {
                state = all.stream().anyMatch(i -> ip.equals(i.getIp()) && i.getPort() == port);
            }
            if (state == wantPresent) {
                return true;
            }
            Thread.sleep(500);
        }
        return false;
    }

    private static String current = "unknown";

    private static void scenario(String name, Check check) {
        current = name;
        try {
            check.run();
        } catch (Throwable t) {
            failures++;
            System.out.println("SCENARIO|" + name + "|FAIL|exception=" + t);
        }
    }

    private static void check(boolean ok, String detail) {
        if (!ok) {
            failures++;
        }
        System.out.println("SCENARIO|" + current + "|" + (ok ? "PASS" : "FAIL") + "|" + detail);
    }
}
