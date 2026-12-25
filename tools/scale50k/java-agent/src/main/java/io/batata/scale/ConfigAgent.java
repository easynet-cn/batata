// Config-side worker operations for the shared scale harness (Java SDK 3.3.1).
//
// Bulk publish/delete use the v3 admin OpenAPI (shared by batata and upstream
// Nacos 3.3.1) so multi-namespace manifests work identically on both targets.
// Fanout, listeners and CAS use the official Java SDK ConfigService (gRPC
// long-poll), matching the Go agent's control API.
package io.batata.scale;

import com.alibaba.nacos.api.PropertyKeyConst;
import com.alibaba.nacos.api.config.ConfigFactory;
import com.alibaba.nacos.api.config.ConfigService;
import com.alibaba.nacos.api.config.listener.Listener;
import com.fasterxml.jackson.databind.ObjectMapper;

import java.io.BufferedReader;
import java.io.InputStreamReader;
import java.net.URI;
import java.net.URLEncoder;
import java.net.http.HttpClient;
import java.net.http.HttpRequest;
import java.net.http.HttpResponse;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.time.Duration;
import java.util.ArrayList;
import java.util.Collections;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import java.util.Properties;
import java.util.concurrent.ArrayBlockingQueue;
import java.util.concurrent.BlockingQueue;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicLong;

public final class ConfigAgent {
    private static final ObjectMapper MAPPER = new ObjectMapper();
    private static final HttpClient HTTP = HttpClient.newBuilder()
        .connectTimeout(Duration.ofSeconds(10)).build();

    private static ConfigService config;
    private static String baseUrl;
    private static int shard;

    public static final class Rec {
        public int index;
        public String namespace;
        public String group;
        public String dataId;
        public String content;
        public String type;
        public String configTags;
        public int payload_bytes;
        public int worker;
    }

    public static final class Received {
        public final String key;
        public final String content;
        public final long tsMs;

        Received(String key, String content, long tsMs) {
            this.key = key;
            this.content = content;
            this.tsMs = tsMs;
        }

        public Map<String, Object> toMap() {
            Map<String, Object> m = new LinkedHashMap<>();
            m.put("key", key);
            m.put("content", content);
            m.put("ts_ms", tsMs);
            return m;
        }
    }

    private static final List<Received> EVENTS = Collections.synchronizedList(new ArrayList<>());

    static void init(int shardId) throws Exception {
        shard = shardId;
        String addr = JavaAgent.env("NACOS_SERVER",
            "batata-node1:8848,batata-node2:8858,batata-node3:8868");
        String first = addr.split(",")[0].trim();
        baseUrl = "http://" + first + "/nacos";
        Properties props = new Properties();
        props.put(PropertyKeyConst.SERVER_ADDR, addr);
        props.put(PropertyKeyConst.USERNAME, JavaAgent.env("NACOS_USERNAME", "nacos"));
        props.put(PropertyKeyConst.PASSWORD, JavaAgent.env("NACOS_PASSWORD", "nacos"));
        String ns = JavaAgent.env("NACOS_NAMESPACE", "public");
        props.put("namespace", "public".equals(ns) ? "" : ns);
        props.put("nacos.remote.client.grpc.timeout", JavaAgent.env("NACOS_GRPC_TIMEOUT", "15000"));
        config = ConfigFactory.createConfigService(props);
    }

    static void shutdown() {
        if (config != null) {
            try {
                config.shutDown();
            } catch (Exception ignored) {
            }
        }
    }

    private static List<Rec> loadManifest(String path, int shardId) throws Exception {
        List<Rec> out = new ArrayList<>();
        try (BufferedReader br = new BufferedReader(new InputStreamReader(
                Files.newInputStream(Path.of(path)), StandardCharsets.UTF_8), 65536)) {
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

    private static String enc(String s) throws Exception {
        return URLEncoder.encode(s, StandardCharsets.UTF_8);
    }

    private static void adminConfig(String method, Rec r, boolean del, String token) throws Exception {
        StringBuilder form = new StringBuilder();
        form.append("dataId=").append(enc(r.dataId))
            .append("&groupName=").append(enc(r.group))
            .append("&namespaceId=").append(enc(r.namespace));
        if (!del) {
            form.append("&content=").append(enc(r.content))
                .append("&type=").append(enc(r.type == null ? "text" : r.type))
                .append("&configTags=").append(enc(r.configTags == null ? "" : r.configTags));
        }
        // batata's auth middleware reads accessToken from the query string or
        // Authorization header (not the form body); upstream accepts the query
        // form as well, so use the shared query placement on both targets.
        String url = baseUrl + "/v3/admin/cs/config?accessToken=" + enc(token);
        HttpRequest.Builder b;
        if ("POST".equals(method)) {
            b = HttpRequest.newBuilder(URI.create(url))
                .header("Content-Type", "application/x-www-form-urlencoded")
                .POST(HttpRequest.BodyPublishers.ofString(form.toString()));
        } else {
            b = HttpRequest.newBuilder(URI.create(url + "&" + form))
                .DELETE();
        }
        HttpResponse<String> resp = HTTP.send(
            b.timeout(Duration.ofSeconds(30)).build(), HttpResponse.BodyHandlers.ofString());
        String body = resp.body() == null ? "" : resp.body().trim();
        if (resp.statusCode() != 200 || body.startsWith("{\"code\":")) {
            if (resp.statusCode() != 200 || (!body.contains("\"code\":200") && !body.contains("\"code\":0"))) {
                throw new IllegalStateException("HTTP " + resp.statusCode() + " " + body.substring(0, Math.min(body.length(), 300)));
            }
        }
    }

    static Map<String, Object> doBulk(String manifest, String token, int concurrency, int rate, boolean del)
            throws Exception {
        List<Rec> recs = loadManifest(manifest, shard);
        JavaAgent.Stats s = new JavaAgent.Stats();
        JavaAgent.Pacer pacer = new JavaAgent.Pacer(rate);
        long start = System.currentTimeMillis();
        JavaAgent.runPool(concurrency, q -> {
            for (Rec r : recs) {
                Rec rec = r;
                JavaAgent.put(q, () -> JavaAgent.execute(s, pacer,
                    () -> adminConfig(del ? "DELETE" : "POST", rec, del, token),
                    s.persistentOk::incrementAndGet,
                    s.persistentErr::incrementAndGet));
            }
        });
        return JavaAgent.summary(s, System.currentTimeMillis() - start);
    }

    static Map<String, Object> doListen(List<String> keys, int holdMs) throws Exception {
        EVENTS.clear();
        List<Listener> listeners = new ArrayList<>();
        int errors = 0;
        for (String k : keys) {
            String[] parts = k.split("\\|", -1);
            if (parts.length != 3) {
                throw new IllegalArgumentException("invalid key " + k + ", want namespace|group|dataId");
            }
            String group = parts[1];
            String dataId = parts[2];
            String key = k;
            Listener listener = new Listener() {
                @Override
                public java.util.concurrent.Executor getExecutor() {
                    return Runnable::run;
                }

                @Override
                public void receiveConfigInfo(String content) {
                    EVENTS.add(new Received(key, content, System.currentTimeMillis()));
                }
            };
            try {
                config.addListener(dataId, group, listener);
                listeners.add(listener);
            } catch (Exception e) {
                errors++;
                sError(e.toString());
            }
        }
        Thread.sleep(Math.max(0, holdMs));
        for (int i = 0; i < keys.size(); i++) {
            String[] parts = keys.get(i).split("\\|", -1);
            try {
                config.removeListener(parts[2], parts[1], listeners.get(i));
            } catch (Exception ignored) {
            }
        }
        List<Map<String, Object>> received = new ArrayList<>();
        synchronized (EVENTS) {
            for (Received r : EVENTS) {
                received.add(r.toMap());
            }
        }
        Map<String, Object> out = new LinkedHashMap<>();
        out.put("shard", shard);
        out.put("listeners", keys.size() - errors);
        out.put("err", errors);
        out.put("events", received.size());
        out.put("received", received);
        return out;
    }

    private static final List<String> ERRORS = Collections.synchronizedList(new ArrayList<>());

    private static void sError(String msg) {
        synchronized (ERRORS) {
            if (ERRORS.size() < 20) {
                ERRORS.add(msg);
            }
        }
    }

    static Map<String, Object> doFanout(String group, String dataId, String payload,
                                        int updates, int intervalMs) throws Exception {
        JavaAgent.Stats s = new JavaAgent.Stats();
        List<Map<String, Object>> versions = Collections.synchronizedList(new ArrayList<>());
        for (int i = 1; i <= updates; i++) {
            String content = payload + "-v" + i;
            long t0 = System.currentTimeMillis();
            try {
                JavaAgent.retry(8, () -> {
                    if (!config.publishConfig(dataId, group, content)) {
                        throw new IllegalStateException("publishConfig returned false");
                    }
                });
                s.persistentOk.incrementAndGet();
                Map<String, Object> v = new LinkedHashMap<>();
                v.put("content", content);
                v.put("ts_ms", t0);
                versions.add(v);
                s.latency.add(System.currentTimeMillis() - t0);
            } catch (Exception e) {
                s.persistentErr.incrementAndGet();
                s.error(e.toString());
            }
            if (intervalMs > 0 && i < updates) {
                Thread.sleep(intervalMs);
            }
        }
        Map<String, Object> out = JavaAgent.summary(s, 0);
        out.put("versions", versions);
        return out;
    }

    static Map<String, Object> doCasOnce(String group, String dataId, String content, String casMd5)
            throws Exception {
        boolean[] won = new boolean[]{false};
        JavaAgent.retry(8, () -> won[0] = config.publishConfigCas(dataId, group, content, casMd5));
        Map<String, Object> out = new LinkedHashMap<>();
        out.put("shard", shard);
        out.put("won", won[0]);
        return out;
    }
}
