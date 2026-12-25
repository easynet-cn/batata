// Long-lived scale worker backed by the official Nacos Java SDK 3.3.1.
//
// It implements the same local control HTTP API as the Go agent so that the
// external controller can drive register/deregister phases without closing the
// SDK connection (upstream Nacos and batata remove gRPC-registered ephemeral
// instances on connection close). Unlike nacos-sdk-go v2.3.6, Java SDK 3.3.1
// negotiates `supportPersistentInstanceByGrpc` and uses gRPC InstanceRequest
// for both ephemeral and persistent registrations, so no HTTP compatibility
// workaround is needed on either batata or upstream Nacos 3.3.1.
package io.batata.scale;

import com.alibaba.nacos.api.PropertyKeyConst;
import com.alibaba.nacos.api.naming.NamingFactory;
import com.alibaba.nacos.api.naming.NamingService;
import com.alibaba.nacos.api.naming.listener.EventListener;
import com.alibaba.nacos.api.naming.listener.NamingEvent;
import com.alibaba.nacos.api.naming.pojo.Instance;
import com.fasterxml.jackson.databind.ObjectMapper;
import com.sun.net.httpserver.HttpExchange;
import com.sun.net.httpserver.HttpServer;

import java.io.BufferedReader;
import java.io.FileInputStream;
import java.io.IOException;
import java.io.InputStreamReader;
import java.io.OutputStream;
import java.net.InetSocketAddress;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.Collections;
import java.util.HashMap;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Locale;
import java.util.Map;
import java.util.Properties;
import java.util.concurrent.ArrayBlockingQueue;
import java.util.concurrent.BlockingQueue;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicLong;
import java.util.concurrent.locks.ReentrantLock;

public final class JavaAgent {
    private static final ObjectMapper MAPPER = new ObjectMapper();

    private static NamingService naming;
    private static int shard;
    private static String defaultManifest;
    private static final ReentrantLock OP_LOCK = new ReentrantLock();
    private static final CountDownLatch SHUTDOWN = new CountDownLatch(1);

    /** One deterministic manifest entry (same schema as the Go worker). */
    public static final class Rec {
        public int index;
        public String service;
        public String group;
        public String namespace;
        public String cluster;
        public String ip;
        public long port;
        public boolean ephemeral;
        public int worker;
    }

    @FunctionalInterface
    interface ThrowingTask {
        void run() throws Exception;
    }

    static final class Latency {
        private final List<Long> samples = new ArrayList<>();

        synchronized void add(long ms) {
            samples.add(ms);
        }

        synchronized long[] percentiles() {
            if (samples.isEmpty()) {
                return new long[]{0, 0, 0};
            }
            Collections.sort(samples);
            int n = samples.size();
            return new long[]{
                samples.get((int) ((n - 1) * 0.50)),
                samples.get((int) ((n - 1) * 0.95)),
                samples.get((int) ((n - 1) * 0.99))
            };
        }
    }

    static final class Pacer {
        private final long intervalNanos;
        private long nextNanos;

        Pacer(int rate) {
            this.intervalNanos = rate > 0 ? 1_000_000_000L / rate : 0;
            this.nextNanos = System.nanoTime();
        }

        void waitTurn() {
            if (intervalNanos <= 0) {
                return;
            }
            long sleepNanos;
            synchronized (this) {
                long now = System.nanoTime();
                if (nextNanos < now) {
                    nextNanos = now;
                }
                sleepNanos = nextNanos - now;
                nextNanos += intervalNanos;
            }
            if (sleepNanos > 0) {
                try {
                    TimeUnit.NANOSECONDS.sleep(sleepNanos);
                } catch (InterruptedException e) {
                    Thread.currentThread().interrupt();
                }
            }
        }
    }

    static final class Stats {
        final AtomicLong persistentOk = new AtomicLong();
        final AtomicLong persistentErr = new AtomicLong();
        final AtomicLong ephemeralOk = new AtomicLong();
        final AtomicLong ephemeralErr = new AtomicLong();
        final AtomicLong ephemeralBatches = new AtomicLong();
        final AtomicLong churnEvents = new AtomicLong();
        final List<String> errors = Collections.synchronizedList(new ArrayList<>());
        final Latency latency = new Latency();

        void error(String msg) {
            synchronized (errors) {
                if (errors.size() < 20) {
                    errors.add(msg);
                }
            }
        }
    }

    public static void main(String[] args) throws Exception {
        int port = 19998;
        defaultManifest = "/data/manifest.jsonl";
        for (int i = 0; i < args.length; i++) {
            switch (args[i]) {
                case "--shard" -> shard = Integer.parseInt(args[++i]);
                case "--port" -> port = Integer.parseInt(args[++i]);
                case "--manifest" -> defaultManifest = args[++i];
                default -> throw new IllegalArgumentException("unknown arg: " + args[i]);
            }
        }

        Properties props = new Properties();
        props.put(PropertyKeyConst.SERVER_ADDR, env("NACOS_SERVER", "batata-node1:8848,batata-node2:8858,batata-node3:8868"));
        props.put(PropertyKeyConst.USERNAME, env("NACOS_USERNAME", "nacos"));
        props.put(PropertyKeyConst.PASSWORD, env("NACOS_PASSWORD", "nacos"));
        props.put("namespace", env("NACOS_NAMESPACE", "public"));
        // Local podman bridge cold gRPC ServerCheck takes ~4s; SDK default is 3s.
        props.put("nacos.remote.client.grpc.timeout", env("NACOS_GRPC_TIMEOUT", "15000"));
        props.put("namingClientBeatThreadCount", "8");
        props.put("namingPollingThreadCount", "8");
        naming = NamingFactory.createNamingService(props);

        // NamingFactory returns before the gRPC connection and auth token are
        // ready. Gate the control server on one real SDK round-trip so the
        // controller's /healthz poll never races initial registration.
        long deadline = System.currentTimeMillis() + 60_000;
        while (true) {
            try {
                naming.getAllInstances("__scale_agent_probe__", "DEFAULT_GROUP");
                break;
            } catch (Exception e) {
                if (System.currentTimeMillis() >= deadline) {
                    throw e;
                }
                Thread.sleep(500);
            }
        }

        ConfigAgent.init(shard);

        HttpServer server = HttpServer.create(new InetSocketAddress("0.0.0.0", port), 128);
        server.setExecutor(Executors.newCachedThreadPool());
        server.createContext("/healthz", JavaAgent::handleHealthz);
        server.createContext("/register", JavaAgent::handleRegister);
        server.createContext("/deregister", JavaAgent::handleDeregister);
        server.createContext("/churn", JavaAgent::handleChurn);
        server.createContext("/config-publish", JavaAgent::handleConfigPublish);
        server.createContext("/config-delete", JavaAgent::handleConfigDelete);
        server.createContext("/config-listen", JavaAgent::handleConfigListen);
        server.createContext("/service-subscribe", JavaAgent::handleServiceSubscribe);
        server.createContext("/config-fanout", JavaAgent::handleConfigFanout);
        server.createContext("/config-cas-once", JavaAgent::handleConfigCasOnce);
        server.createContext("/shutdown", JavaAgent::handleShutdown);
        server.start();
        System.out.printf(Locale.ROOT, "java agent ready: shard=%d ctl=0.0.0.0:%d%n", shard, port);
        System.out.flush();

        SHUTDOWN.await();
        server.stop(0);
        ConfigAgent.shutdown();
        naming.shutDown();
    }

    static String env(String key, String fallback) {
        String v = System.getenv(key);
        return v == null || v.isBlank() ? fallback : v.trim();
    }

    private static void writeJson(HttpExchange ex, int status, Object body) throws IOException {
        byte[] bytes = MAPPER.writeValueAsBytes(body);
        ex.getResponseHeaders().set("Content-Type", "application/json");
        ex.sendResponseHeaders(status, bytes.length);
        try (OutputStream out = ex.getResponseBody()) {
            out.write(bytes);
        }
    }

    private static Map<String, String> query(HttpExchange ex) {
        Map<String, String> out = new LinkedHashMap<>();
        String raw = ex.getRequestURI().getRawQuery();
        if (raw == null || raw.isEmpty()) {
            return out;
        }
        for (String part : raw.split("&")) {
            int eq = part.indexOf('=');
            if (eq < 0) {
                out.put(java.net.URLDecoder.decode(part, StandardCharsets.UTF_8), "");
            } else {
                out.put(java.net.URLDecoder.decode(part.substring(0, eq), StandardCharsets.UTF_8),
                        java.net.URLDecoder.decode(part.substring(eq + 1), StandardCharsets.UTF_8));
            }
        }
        return out;
    }

    private static int intParam(Map<String, String> q, String key, int def) {
        String v = q.get(key);
        if (v == null || v.isBlank()) {
            return def;
        }
        try {
            return Integer.parseInt(v.trim());
        } catch (NumberFormatException e) {
            return def;
        }
    }

    private static void handleHealthz(HttpExchange ex) throws IOException {
        byte[] ok = "ok".getBytes(StandardCharsets.UTF_8);
        ex.sendResponseHeaders(200, ok.length);
        try (OutputStream out = ex.getResponseBody()) {
            out.write(ok);
        }
    }

    private static void handleShutdown(HttpExchange ex) throws IOException {
        byte[] bye = "bye".getBytes(StandardCharsets.UTF_8);
        ex.sendResponseHeaders(200, bye.length);
        try (OutputStream out = ex.getResponseBody()) {
            out.write(bye);
        }
        SHUTDOWN.countDown();
    }

    private static void handleRegister(HttpExchange ex) throws IOException {
        Map<String, String> q = query(ex);
        String manifest = q.getOrDefault("manifest", defaultManifest);
        if (manifest.isBlank()) {
            manifest = defaultManifest;
        }
        OP_LOCK.lock();
        try {
            writeJson(ex, 200, doRegister(manifest, intParam(q, "concurrency", 64),
                intParam(q, "rate", 0), intParam(q, "batch-size", 100)));
        } catch (Exception e) {
            writeJson(ex, 500, Map.of("error", String.valueOf(e)));
        } finally {
            OP_LOCK.unlock();
        }
    }

    private static void handleDeregister(HttpExchange ex) throws IOException {
        Map<String, String> q = query(ex);
        String manifest = q.getOrDefault("manifest", defaultManifest);
        if (manifest.isBlank()) {
            manifest = defaultManifest;
        }
        OP_LOCK.lock();
        try {
            writeJson(ex, 200, doDeregister(manifest, intParam(q, "concurrency", 64),
                intParam(q, "rate", 0)));
        } catch (Exception e) {
            writeJson(ex, 500, Map.of("error", String.valueOf(e)));
        } finally {
            OP_LOCK.unlock();
        }
    }

    private static void handleChurn(HttpExchange ex) throws IOException {
        Map<String, String> q = query(ex);
        String manifest = q.getOrDefault("manifest", defaultManifest);
        if (manifest.isBlank()) {
            manifest = defaultManifest;
        }
        String churn = q.get("churn");
        if (churn == null || churn.isBlank()) {
            writeJson(ex, 400, Map.of("error", "missing churn event file"));
            return;
        }
        OP_LOCK.lock();
        try {
            writeJson(ex, 200, doChurn(manifest, intParam(q, "rate", 0), churn));
        } catch (Exception e) {
            writeJson(ex, 500, Map.of("error", String.valueOf(e)));
        } finally {
            OP_LOCK.unlock();
        }
    }

    private static void handleConfigPublish(HttpExchange ex) throws IOException {
        handleConfigBulk(ex, false);
    }

    private static void handleConfigDelete(HttpExchange ex) throws IOException {
        handleConfigBulk(ex, true);
    }

    private static void handleConfigBulk(HttpExchange ex, boolean del) throws IOException {
        Map<String, String> q = query(ex);
        String manifest = q.getOrDefault("manifest", defaultManifest);
        if (manifest.isBlank()) {
            manifest = defaultManifest;
        }
        OP_LOCK.lock();
        try {
            writeJson(ex, 200, ConfigAgent.doBulk(manifest, q.getOrDefault("token", ""),
                intParam(q, "concurrency", 32), intParam(q, "rate", 0), del));
        } catch (Exception e) {
            writeJson(ex, 500, Map.of("error", String.valueOf(e)));
        } finally {
            OP_LOCK.unlock();
        }
    }

    private static void handleConfigListen(HttpExchange ex) throws IOException {
        Map<String, String> q = query(ex);
        List<String> keys = new ArrayList<>();
        for (String k : q.getOrDefault("keys", "").split(",")) {
            if (!k.isBlank()) {
                keys.add(k.trim());
            }
        }
        if (keys.isEmpty()) {
            writeJson(ex, 400, Map.of("error", "missing keys"));
            return;
        }
        OP_LOCK.lock();
        try {
            writeJson(ex, 200, ConfigAgent.doListen(keys, intParam(q, "hold_ms", 10000)));
        } catch (Exception e) {
            writeJson(ex, 500, Map.of("error", String.valueOf(e)));
        } finally {
            OP_LOCK.unlock();
        }
    }

    private static void handleServiceSubscribe(HttpExchange ex) throws IOException {
        Map<String, String> q = query(ex);
        List<String> services = new ArrayList<>();
        for (String s : q.getOrDefault("services", "").split(",")) {
            if (!s.isBlank()) {
                services.add(s.trim());
            }
        }
        int holdMs = intParam(q, "hold_ms", 10000);
        int[] errors = {0};
        List<Map<String, Object>> events = Collections.synchronizedList(new ArrayList<>());
        OP_LOCK.lock();
        try {
            Map<String, EventListener> listeners = new HashMap<>();
            for (String svc : services) {
                EventListener listener = event -> {
                    NamingEvent ne = (NamingEvent) event;
                    Map<String, Object> row = new LinkedHashMap<>();
                    row.put("service", ne.getServiceName());
                    row.put("count", ne.getInstances() == null ? 0 : ne.getInstances().size());
                    row.put("ts_ms", System.currentTimeMillis());
                    events.add(row);
                };
                listeners.put(svc, listener);
                try {
                    naming.subscribe(svc, "DEFAULT_GROUP", listener);
                } catch (Exception e) {
                    errors[0]++;
                }
            }
            try {
                Thread.sleep(holdMs);
            } catch (InterruptedException ignored) {
                Thread.currentThread().interrupt();
            }
            listeners.forEach((svc, listener) -> {
                try {
                    naming.unsubscribe(svc, "DEFAULT_GROUP", listener);
                } catch (Exception ignored) {
                }
            });
            Map<String, Object> out = new LinkedHashMap<>();
            out.put("subscriptions", services.size());
            out.put("events", events.size());
            out.put("err", errors[0]);
            List<Map<String, Object>> tail = events.size() > 20
                ? new ArrayList<>(events.subList(events.size() - 20, events.size()))
                : new ArrayList<>(events);
            out.put("event_samples", tail);
            writeJson(ex, 200, out);
        } catch (Exception e) {
            writeJson(ex, 500, Map.of("error", String.valueOf(e)));
        } finally {
            OP_LOCK.unlock();
        }
    }

    private static void handleConfigFanout(HttpExchange ex) throws IOException {
        Map<String, String> q = query(ex);
        OP_LOCK.lock();
        try {
            writeJson(ex, 200, ConfigAgent.doFanout(q.getOrDefault("group", "DEFAULT_GROUP"),
                q.getOrDefault("dataId", "scale-hot.properties"),
                q.getOrDefault("payload", "scale-hot"),
                intParam(q, "updates", 5), intParam(q, "interval_ms", 1000)));
        } catch (Exception e) {
            writeJson(ex, 500, Map.of("error", String.valueOf(e)));
        } finally {
            OP_LOCK.unlock();
        }
    }

    private static void handleConfigCasOnce(HttpExchange ex) throws IOException {
        Map<String, String> q = query(ex);
        OP_LOCK.lock();
        try {
            writeJson(ex, 200, ConfigAgent.doCasOnce(q.getOrDefault("group", "DEFAULT_GROUP"),
                q.getOrDefault("dataId", "scale-cas.properties"),
                q.getOrDefault("content", ""), q.getOrDefault("casMd5", "")));
        } catch (Exception e) {
            writeJson(ex, 500, Map.of("error", String.valueOf(e)));
        } finally {
            OP_LOCK.unlock();
        }
    }

    private static List<Rec> loadManifest(String path, int shardId) throws IOException {
        List<Rec> out = new ArrayList<>();
        try (BufferedReader br = new BufferedReader(new InputStreamReader(
                new java.io.FileInputStream(path), StandardCharsets.UTF_8), 65536)) {
            String line;
            while ((line = br.readLine()) != null) {
                line = line.trim();
                if (line.isEmpty()) {
                    continue;
                }
                Rec r = MAPPER.readValue(line, Rec.class);
                if (shardId < 0 || r.worker == shardId) {
                    out.add(r);
                }
            }
        }
        return out;
    }

    private static Instance toInstance(Rec r) {
        Instance inst = new Instance();
        inst.setIp(r.ip);
        inst.setPort((int) r.port);
        inst.setServiceName(r.service);
        inst.setClusterName(r.cluster);
        inst.setWeight(1.0);
        inst.setEnabled(true);
        inst.setHealthy(true);
        inst.setEphemeral(r.ephemeral);
        return inst;
    }

    static void retry(int attempts, ThrowingTask fn) throws Exception {
        Exception last = null;
        for (int i = 0; i < attempts; i++) {
            try {
                fn.run();
                return;
            } catch (Exception e) {
                last = e;
                Thread.sleep(200L * (i + 1));
            }
        }
        throw last;
    }

    private static final Runnable POISON = () -> {
    };

    static void runPool(int concurrency, java.util.function.Consumer<BlockingQueue<Runnable>> produce)
            throws InterruptedException {
        int n = Math.max(1, concurrency);
        BlockingQueue<Runnable> q = new ArrayBlockingQueue<>(n * 4);
        ExecutorService pool = Executors.newFixedThreadPool(n);
        for (int i = 0; i < n; i++) {
            pool.execute(() -> {
                try {
                    while (true) {
                        Runnable task = q.take();
                        if (task == POISON) {
                            return;
                        }
                        task.run();
                    }
                } catch (InterruptedException e) {
                    Thread.currentThread().interrupt();
                }
            });
        }
        try {
            produce.accept(q);
            for (int i = 0; i < n; i++) {
                q.put(POISON);
            }
        } finally {
            pool.shutdown();
            pool.awaitTermination(30, TimeUnit.MINUTES);
        }
    }

    static Map<String, Object> summary(Stats s, long elapsedMs) {
        long[] p = s.latency.percentiles();
        Map<String, Object> out = new LinkedHashMap<>();
        out.put("shard", shard);
        out.put("persistent_ok", s.persistentOk.get());
        out.put("persistent_err", s.persistentErr.get());
        out.put("ephemeral_ok", s.ephemeralOk.get());
        out.put("ephemeral_err", s.ephemeralErr.get());
        out.put("ephemeral_batches", s.ephemeralBatches.get());
        out.put("churn_events", s.churnEvents.get());
        out.put("elapsed_ms", elapsedMs);
        out.put("p50_ms", p[0]);
        out.put("p95_ms", p[1]);
        out.put("p99_ms", p[2]);
        out.put("errors", new ArrayList<>(s.errors));
        return out;
    }

    // Count only the final outcome after retries, mirroring the Go agent.
    static void execute(Stats s, Pacer pacer, RunnableWithError task,
                                Runnable onSuccess, Runnable onFailure) {
        pacer.waitTurn();
        long t0 = System.nanoTime();
        try {
            retry(8, task);
            onSuccess.run();
        } catch (Exception e) {
            s.error(e.toString());
            onFailure.run();
        }
        s.latency.add(TimeUnit.NANOSECONDS.toMillis(System.nanoTime() - t0));
    }

    @FunctionalInterface
    interface RunnableWithError extends ThrowingTask {
    }

    private static Map<String, Object> doRegister(String manifest, int concurrency, int rate, int batchSize)
            throws Exception {
        List<Rec> recs = loadManifest(manifest, shard);
        List<Rec> persistent = new ArrayList<>();
        Map<String, List<Rec>> ephemeralByService = new LinkedHashMap<>();
        for (Rec r : recs) {
            if (r.ephemeral) {
                ephemeralByService.computeIfAbsent(r.namespace + "|" + r.group + "|" + r.service,
                    k -> new ArrayList<>()).add(r);
            } else {
                persistent.add(r);
            }
        }
        record Batch(String service, String group, String namespace, List<Rec> items) {
        }
        List<Batch> batches = new ArrayList<>();
        for (List<Rec> rs : ephemeralByService.values()) {
            for (int start = 0; start < rs.size(); start += batchSize) {
                int end = Math.min(start + batchSize, rs.size());
                Rec first = rs.get(start);
                batches.add(new Batch(first.service, first.group, first.namespace, rs.subList(start, end)));
            }
        }

        Stats s = new Stats();
        Pacer pacer = new Pacer(rate);
        long start = System.currentTimeMillis();
        runPool(concurrency, q -> {
            for (Rec r : persistent) {
                Rec rec = r;
                put(q, () -> execute(s, pacer,
                    () -> naming.registerInstance(rec.service, rec.group, toInstance(rec)),
                    s.persistentOk::incrementAndGet,
                    s.persistentErr::incrementAndGet));
            }
            for (Batch b : batches) {
                Batch batch = b;
                put(q, () -> execute(s, pacer, () -> {
                    List<Instance> items = new ArrayList<>(batch.items.size());
                    for (Rec r : batch.items) {
                        items.add(toInstance(r));
                    }
                    naming.batchRegisterInstance(batch.service, batch.group, items);
                }, () -> {
                    s.ephemeralOk.addAndGet(batch.items.size());
                    s.ephemeralBatches.incrementAndGet();
                }, () -> s.ephemeralErr.addAndGet(batch.items.size())));
            }
        });
        return summary(s, System.currentTimeMillis() - start);
    }

    private static Map<String, Object> doDeregister(String manifest, int concurrency, int rate)
            throws Exception {
        List<Rec> recs = loadManifest(manifest, shard);
        Stats s = new Stats();
        Pacer pacer = new Pacer(rate);
        long start = System.currentTimeMillis();
        runPool(concurrency, q -> {
            for (Rec r : recs) {
                Rec rec = r;
                put(q, () -> execute(s, pacer,
                    () -> naming.deregisterInstance(rec.service, rec.group, toInstance(rec)),
                    rec.ephemeral ? s.ephemeralOk::incrementAndGet : s.persistentOk::incrementAndGet,
                    rec.ephemeral ? s.ephemeralErr::incrementAndGet : s.persistentErr::incrementAndGet));
            }
        });
        return summary(s, System.currentTimeMillis() - start);
    }

    /** One deterministic event from the external controller's N3 churn stream. */
    public static final class ChurnEvent {
        public String op;
        public int index;
        public String service;
        public String group;
        public List<Integer> indices;
    }

    private static void registerRecord(Rec r) throws Exception {
        naming.registerInstance(r.service, r.group, toInstance(r));
    }

    private static void deregisterRecord(Rec r) throws Exception {
        naming.deregisterInstance(r.service, r.group, toInstance(r));
    }

    // Executes a per-worker event stream in order so overlapping batch
    // replacements and single-instance flips stay consistent with the
    // controller's expected-instance model.
    private static Map<String, Object> doChurn(String manifest, int rate, String churnPath) throws Exception {
        Map<Integer, Rec> byIndex = new HashMap<>();
        for (Rec r : loadManifest(manifest, shard)) {
            byIndex.put(r.index, r);
        }
        Stats s = new Stats();
        Pacer pacer = new Pacer(rate);
        long start = System.currentTimeMillis();
        try (BufferedReader br = new BufferedReader(new InputStreamReader(
                new FileInputStream(churnPath), StandardCharsets.UTF_8), 65536)) {
            String line;
            while ((line = br.readLine()) != null) {
                line = line.trim();
                if (line.isEmpty()) {
                    continue;
                }
                ChurnEvent ev = MAPPER.readValue(line, ChurnEvent.class);
                s.churnEvents.incrementAndGet();
                pacer.waitTurn();
                long t0 = System.nanoTime();
                int[] count = new int[]{1};
                boolean[] ephemeral = new boolean[]{true};
                try {
                    retry(8, () -> {
                        switch (ev.op) {
                            case "reg", "dereg" -> {
                                Rec r = byIndex.get(ev.index);
                                if (r == null) {
                                    throw new IllegalStateException(ev.op + " index " + ev.index + " not in shard " + shard);
                                }
                                ephemeral[0] = r.ephemeral;
                                count[0] = 1;
                                if ("reg".equals(ev.op)) {
                                    registerRecord(r);
                                } else {
                                    deregisterRecord(r);
                                }
                            }
                            case "batch-replace" -> {
                                ephemeral[0] = true;
                                if (ev.indices == null || ev.indices.isEmpty()) {
                                    throw new IllegalStateException("batch-replace has empty target set");
                                }
                                List<Instance> items = new ArrayList<>(ev.indices.size());
                                for (int idx : ev.indices) {
                                    Rec r = byIndex.get(idx);
                                    if (r == null) {
                                        throw new IllegalStateException("batch-replace index " + idx + " not in shard " + shard);
                                    }
                                    items.add(toInstance(r));
                                }
                                count[0] = items.size();
                                naming.batchRegisterInstance(ev.service,
                                    ev.group == null || ev.group.isBlank() ? "DEFAULT_GROUP" : ev.group, items);
                            }
                            default -> throw new IllegalArgumentException("unknown churn op: " + ev.op);
                        }
                    });
                    if (ephemeral[0]) {
                        s.ephemeralOk.addAndGet(count[0]);
                        if ("batch-replace".equals(ev.op)) {
                            s.ephemeralBatches.incrementAndGet();
                        }
                    } else {
                        s.persistentOk.addAndGet(count[0]);
                    }
                } catch (Exception e) {
                    s.error(e.toString());
                    if (ephemeral[0]) {
                        s.ephemeralErr.addAndGet(count[0]);
                    } else {
                        s.persistentErr.addAndGet(count[0]);
                    }
                }
                s.latency.add(TimeUnit.NANOSECONDS.toMillis(System.nanoTime() - t0));
            }
        }
        return summary(s, System.currentTimeMillis() - start);
    }

    static void put(BlockingQueue<Runnable> q, Runnable r) {
        try {
            q.put(r);
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
            throw new RuntimeException(e);
        }
    }
}
