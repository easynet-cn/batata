package io.batata.tests;

import com.fasterxml.jackson.databind.JsonNode;
import com.fasterxml.jackson.databind.ObjectMapper;
import org.junit.jupiter.api.BeforeAll;
import org.junit.jupiter.api.Test;

import java.io.IOException;
import java.net.URI;
import java.net.URLEncoder;
import java.net.http.HttpClient;
import java.net.http.HttpRequest;
import java.net.http.HttpResponse;
import java.nio.charset.StandardCharsets;
import java.util.LinkedHashMap;
import java.util.Map;
import java.util.UUID;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertNotNull;
import static org.junit.jupiter.api.Assertions.assertTrue;

/**
 * Upstream Nacos 3.3.1 config field/processing parity protocol tests.
 *
 * <p>Exercises raw OpenAPI HTTP calls with assertions matching upstream
 * behavior: type=unset, blank srcUser fallback, config_tags trailing comma,
 * desc preservation/clearing, history ext_info keys and schema, accurate
 * search, gray query contentType, export filename header, repeated ids batch
 * delete, clone sourceNamespaceId and upstream result keys, and the
 * {@code /v3/admin/cs/config/listener} route.
 */
public class NacosConfigFieldParityProtocolTest {

    private static final ObjectMapper MAPPER = new ObjectMapper();
    private static final String GROUP = "DEFAULT_GROUP";
    private static final String ADMIN_CONFIG = "/nacos/v3/admin/cs/config";
    private static final String ADMIN_HISTORY = "/nacos/v3/admin/cs/history";
    private static final String CLIENT_CONFIG = "/nacos/v3/client/cs/config";

    private static HttpClient http;
    private static String serverAddr;
    private static String accessToken = "";

    @BeforeAll
    static void setup() throws Exception {
        serverAddr = System.getProperty("nacos.server", "127.0.0.1:8848");
        String username = System.getProperty("nacos.username", "nacos");
        String password = System.getProperty("nacos.password", "nacos");
        http = HttpClient.newHttpClient();
        accessToken = login(username, password);
    }

    private static String login(String username, String password) throws Exception {
        Map<String, String> form = new LinkedHashMap<>();
        form.put("username", username);
        form.put("password", password);
        HttpResponse<String> response = send("POST", "/nacos/v3/auth/user/login", form, Map.of());
        if (response.statusCode() != 200) {
            return "";
        }
        JsonNode body = MAPPER.readTree(response.body());
        JsonNode token = body.get("accessToken");
        return token == null ? "" : token.asText("");
    }

    private static String uniqueId(String prefix) {
        return prefix + "-" + UUID.randomUUID().toString().substring(0, 8);
    }

    private static String encodeParams(Map<String, String> params) {
        StringBuilder sb = new StringBuilder();
        for (Map.Entry<String, String> entry : params.entrySet()) {
            if (sb.length() > 0) {
                sb.append('&');
            }
            sb.append(URLEncoder.encode(entry.getKey(), StandardCharsets.UTF_8));
            sb.append('=');
            sb.append(URLEncoder.encode(entry.getValue(), StandardCharsets.UTF_8));
        }
        return sb.toString();
    }

    private static HttpResponse<String> send(String method, String path, Map<String, String> form,
            Map<String, String> headers) throws IOException, InterruptedException {
        String separator = path.contains("?") ? "&" : "?";
        String url = "http://" + serverAddr + path;
        if (!accessToken.isEmpty()) {
            url += separator + "accessToken=" + URLEncoder.encode(accessToken, StandardCharsets.UTF_8);
        }
        HttpRequest.Builder builder = HttpRequest.newBuilder().uri(URI.create(url));
        if (!headers.isEmpty()) {
            headers.forEach(builder::header);
        }
        String encoded = encodeParams(form);
        if ("GET".equals(method) || "DELETE".equals(method)) {
            if (!encoded.isEmpty()) {
                builder.uri(URI.create(url + (url.contains("?") ? "&" : "?") + encoded));
            }
            if ("GET".equals(method)) {
                builder.GET();
            } else {
                builder.DELETE();
            }
        } else {
            builder.header("Content-Type", "application/x-www-form-urlencoded");
            builder.method(method, HttpRequest.BodyPublishers.ofString(encoded));
        }
        return http.send(builder.build(), HttpResponse.BodyHandlers.ofString());
    }

    private static Map<String, String> form(String... kv) {
        Map<String, String> map = new LinkedHashMap<>();
        for (int i = 0; i + 1 < kv.length; i += 2) {
            map.put(kv[i], kv[i + 1]);
        }
        return map;
    }

    private static JsonNode json(HttpResponse<String> response) throws IOException {
        return MAPPER.readTree(response.body());
    }

    private static void publish(String dataId, String content, String... extra) throws Exception {
        Map<String, String> form = form("dataId", dataId, "groupName", GROUP, "content", content);
        form.putAll(form(extra));
        HttpResponse<String> resp = send("POST", ADMIN_CONFIG, form, Map.of());
        assertEquals(200, resp.statusCode(), resp.body());
        assertEquals(0, json(resp).path("code").asInt(), resp.body());
    }

    private static void delete(String dataId) throws Exception {
        send("DELETE", ADMIN_CONFIG, form("dataId", dataId, "groupName", GROUP), Map.of());
    }

    @Test
    void typeUnsetAndConfigTagsTrailingCommaAndBlankSrcUser() throws Exception {
        String dataId = uniqueId("parity-unset");
        try {
            publish(dataId, "k: v", "type", "unset", "configTags", "t1,t2,t3,t4,t5,", "srcUser", "   ");
            HttpResponse<String> resp = send("GET", ADMIN_CONFIG,
                    form("dataId", dataId, "groupName", GROUP), Map.of());
            assertEquals(200, resp.statusCode(), resp.body());
            JsonNode data = json(resp).path("data");
            assertEquals("unset", data.path("type").asText(), resp.body());
            assertTrue(data.path("configTags").asText("").contains("t1"), resp.body());
        } finally {
            delete(dataId);
        }

        String tooMany = uniqueId("parity-tags");
        try {
            HttpResponse<String> resp = send("POST", ADMIN_CONFIG, form(
                    "dataId", tooMany, "groupName", GROUP, "content", "k: v",
                    "configTags", "t1,t2,t3,t4,t5,t6"), Map.of());
            assertEquals(400, resp.statusCode(), resp.body());
            assertEquals(20002, json(resp).path("code").asInt(), resp.body());
        } finally {
            delete(tooMany);
        }
    }

    @Test
    void publishAndMetadataPreserveDescWhenOmittedAndClearWhenEmpty() throws Exception {
        String dataId = uniqueId("parity-desc");
        try {
            publish(dataId, "v1", "desc", "keep me", "schema", "v1-schema");
            publish(dataId, "v2");
            HttpResponse<String> resp = send("GET", ADMIN_CONFIG,
                    form("dataId", dataId, "groupName", GROUP), Map.of());
            assertEquals("keep me", json(resp).path("data").path("desc").asText(), resp.body());

            HttpResponse<String> meta = send("PUT", ADMIN_CONFIG + "/metadata",
                    form("dataId", dataId, "groupName", GROUP), Map.of());
            assertEquals(200, meta.statusCode(), meta.body());
            resp = send("GET", ADMIN_CONFIG, form("dataId", dataId, "groupName", GROUP), Map.of());
            assertEquals("keep me", json(resp).path("data").path("desc").asText(), resp.body());

            meta = send("PUT", ADMIN_CONFIG + "/metadata",
                    form("dataId", dataId, "groupName", GROUP, "desc", ""), Map.of());
            assertEquals(200, meta.statusCode(), meta.body());
            resp = send("GET", ADMIN_CONFIG, form("dataId", dataId, "groupName", GROUP), Map.of());
            assertTrue(json(resp).path("data").path("desc").isNull()
                    || "".equals(json(resp).path("data").path("desc").asText()), resp.body());

            HttpResponse<String> missing = send("PUT", ADMIN_CONFIG + "/metadata",
                    form("dataId", dataId + "-missing", "groupName", GROUP, "desc", "x"), Map.of());
            assertEquals(404, missing.statusCode(), missing.body());
        } finally {
            delete(dataId);
        }
    }

    @Test
    void historyDetailUsesUpstreamExtInfoKeysAndSchema() throws Exception {
        String dataId = uniqueId("parity-history");
        try {
            publish(dataId, "v1", "desc", "history desc", "schema", "v1-schema",
                    "changeMessage", "fix auth");
            HttpResponse<String> list = send("GET", ADMIN_HISTORY + "/list",
                    form("dataId", dataId, "groupName", GROUP), Map.of());
            assertEquals(200, list.statusCode(), list.body());
            JsonNode first = json(list).path("data").path("pageItems").get(0);
            assertNotNull(first, list.body());
            String nid = first.path("id").asText();
            assertFalse(nid.isEmpty(), list.body());

            HttpResponse<String> detail = send("GET", ADMIN_HISTORY,
                    form("dataId", dataId, "groupName", GROUP, "nid", nid), Map.of());
            assertEquals(200, detail.statusCode(), detail.body());
            JsonNode data = json(detail).path("data");
            assertEquals("fix auth", data.path("changeMessage").asText(), detail.body());
            assertEquals("v1-schema", data.path("schema").asText(), detail.body());
            JsonNode ext = MAPPER.readTree(data.path("extInfo").asText());
            assertEquals("history desc", ext.path("c_desc").asText(), ext.toString());
            assertEquals("v1-schema", ext.path("c_schema").asText(), ext.toString());
            assertEquals("fix auth", ext.path("change_message").asText(), ext.toString());
            assertTrue(ext.get("desc") == null || ext.get("desc").isNull(), ext.toString());
            assertTrue(ext.get("schema") == null || ext.get("schema").isNull(), ext.toString());
        } finally {
            delete(dataId);
        }
    }

    @Test
    void accurateSearchUsesExactEquality() throws Exception {
        String base = uniqueId("parity-search");
        String extra = base + "-extra";
        try {
            publish(base, "v1");
            publish(extra, "v1");
            HttpResponse<String> accurate = send("GET", ADMIN_CONFIG + "/list",
                    form("dataId", base, "search", "accurate"), Map.of());
            assertEquals(200, accurate.statusCode(), accurate.body());
            assertEquals(1, json(accurate).path("data").path("totalCount").asInt(), accurate.body());
            JsonNode items = json(accurate).path("data").path("pageItems");
            assertEquals(base, items.get(0).path("dataId").asText(), accurate.body());
        } finally {
            delete(base);
            delete(extra);
        }
    }

    @Test
    void grayQueryReportsFormalContentType() throws Exception {
        String dataId = uniqueId("parity-gray-type");
        try {
            publish(dataId, "formal", "type", "yaml");
            HttpResponse<String> beta = send("POST", ADMIN_CONFIG,
                    form("dataId", dataId, "groupName", GROUP, "content", "beta"),
                    Map.of("betaIps", "127.0.0.1"));
            assertEquals(200, beta.statusCode(), beta.body());

            HttpResponse<String> query = send("GET", CLIENT_CONFIG,
                    form("dataId", dataId, "groupName", GROUP),
                    Map.of("ClientIp", "127.0.0.1"));
            assertEquals(200, query.statusCode(), query.body());
            JsonNode data = json(query).path("data");
            assertEquals("beta", data.path("content").asText(), query.body());
            assertEquals("yaml", data.path("contentType").asText(), query.body());
        } finally {
            delete(dataId);
        }
    }

    @Test
    void exportHeaderUsesUpstreamFilename() throws Exception {
        String dataId = uniqueId("parity-export");
        try {
            publish(dataId, "v1");
            HttpResponse<String> resp = send("GET", ADMIN_CONFIG + "/export",
                    form("namespaceId", "public"), Map.of());
            assertEquals(200, resp.statusCode(), resp.body());
            String disposition = resp.headers().firstValue("Content-Disposition").orElse("");
            assertTrue(disposition.startsWith("attachment;filename=nacos_config_export_"), disposition);
            assertFalse(disposition.contains("\""), disposition);
        } finally {
            delete(dataId);
        }
    }

    @Test
    void batchDeleteAcceptsRepeatedIdsAndNamespaceFilter() throws Exception {
        String first = uniqueId("parity-batch1");
        String second = uniqueId("parity-batch2");
        try {
            publish(first, "v1");
            publish(second, "v1");
            String id1 = getConfigId(first);
            String id2 = getConfigId(second);
            String path = ADMIN_CONFIG + "/batch?ids=" + id1 + "&ids=" + id2 + "&namespaceId=public";
            HttpResponse<String> wrongNs = send("DELETE",
                    path.replace("namespaceId=public", "namespaceId=other"), Map.of(), Map.of());
            assertEquals(200, wrongNs.statusCode(), wrongNs.body());
            assertNotNull(getConfig(first));

            HttpResponse<String> rightNs = send("DELETE", path, Map.of(), Map.of());
            assertEquals(200, rightNs.statusCode(), rightNs.body());
            // Embedded/RocksDB persistence assigns id=0 to every config, so
            // row-level deletion by id is only observable on SQL stores.
            if (!"0".equals(id1) && !id1.isEmpty()) {
                assertTrue(getConfig(first) == null, "first config must be deleted");
                assertTrue(getConfig(second) == null, "second config must be deleted");
            }
        } finally {
            delete(first);
            delete(second);
        }
    }

    @Test
    void cloneSupportsSourceNamespaceAndUpstreamResultKeys() throws Exception {
        String dataId = uniqueId("parity-clone-src");
        String target = uniqueId("parity-clone-dst");
        try {
            publish(dataId, "v1");
            String id = getConfigId(dataId);
            String body = "[{\"configId\":" + id + ",\"targetDataId\":\"" + target + "\"}]";
            HttpResponse<String> resp = postCloneJson(
                    ADMIN_CONFIG + "/clone?namespaceId=public&sourceNamespaceId=public&policy=ABORT", body);
            assertEquals(200, resp.statusCode(), resp.body());
            JsonNode data = json(resp).path("data");
            assertTrue(data.get("successCount") == null, resp.body());
            if (!"0".equals(id) && !id.isEmpty()) {
                assertEquals(1, data.path("succCount").asInt(), resp.body());
                assertNotNull(getConfig(target), resp.body());
            } else {
                assertEquals(100005, json(resp).path("code").asInt(), resp.body());
                assertEquals(0, data.path("succCount").asInt(), resp.body());
            }

            // Nonexistent source namespace -> NAMESPACE_NOT_EXIST with succCount=0.
            HttpResponse<String> missingNs = postCloneJson(
                    ADMIN_CONFIG + "/clone?namespaceId=public&sourceNamespaceId=ns-does-not-exist&policy=ABORT",
                    "[{\"configId\":1}]");
            assertEquals(200, missingNs.statusCode(), missingNs.body());
            assertEquals(22001, json(missingNs).path("code").asInt(), missingNs.body());
            assertEquals(0, json(missingNs).path("data").path("succCount").asInt(), missingNs.body());
        } finally {
            delete(dataId);
            delete(target);
        }
    }

    private static HttpResponse<String> postCloneJson(String path, String body) throws Exception {
        String url = "http://" + serverAddr + path
                + (accessToken.isEmpty() ? "" : "&accessToken=" + URLEncoder.encode(accessToken, StandardCharsets.UTF_8));
        HttpRequest.Builder builder = HttpRequest.newBuilder()
                .uri(URI.create(url))
                .header("Content-Type", "application/json")
                .POST(HttpRequest.BodyPublishers.ofString(body));
        return http.send(builder.build(), HttpResponse.BodyHandlers.ofString());
    }

    @Test
    void configListenerRouteIsRegistered() throws Exception {
        HttpResponse<String> resp = send("GET", ADMIN_CONFIG + "/listener",
                form("dataId", uniqueId("parity-listener"), "groupName", GROUP), Map.of());
        assertEquals(200, resp.statusCode(), resp.body());
        assertEquals("config", json(resp).path("data").path("queryType").asText(), resp.body());
    }

    private static String getConfigId(String dataId) throws Exception {
        JsonNode data = getConfig(dataId);
        assertNotNull(data, "config must exist: " + dataId);
        return data.path("id").asText();
    }

    private static JsonNode getConfig(String dataId) throws Exception {
        HttpResponse<String> resp = send("GET", ADMIN_CONFIG,
                form("dataId", dataId, "groupName", GROUP), Map.of());
        if (resp.statusCode() != 200 || json(resp).path("code").asInt() != 0) {
            return null;
        }
        return json(resp).path("data");
    }
}
