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
import java.util.ArrayList;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import java.util.UUID;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertNotNull;
import static org.junit.jupiter.api.Assertions.assertTrue;

/**
 * Upstream Nacos 3.3.1 config gray OpenAPI protocol tests.
 *
 * <p>Ported from upstream {@code ConfigGrayAdminApiOpenApiITCase} and
 * {@code ConfigOpenApiITCase}: exercises POST/GET/DELETE
 * {@code /v3/admin/cs/config/gray}, the beta/tag branches of
 * {@code /v3/admin/cs/config}, and the client query flags on
 * {@code /v3/client/cs/config}. Assertions match upstream status codes, error
 * codes, messages and response fields rather than only checking "success".
 */
public class NacosConfigGrayProtocolTest {

    private static final ObjectMapper MAPPER = new ObjectMapper();
    private static final String GROUP = "DEFAULT_GROUP";
    private static final String ADMIN_CONFIG = "/nacos/v3/admin/cs/config";
    private static final String ADMIN_GRAY = "/nacos/v3/admin/cs/config/gray";
    private static final String ADMIN_BETA = "/nacos/v3/admin/cs/config/beta";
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
        if ("GET".equals(method)) {
            if (!encoded.isEmpty()) {
                builder.uri(URI.create(url + (url.contains("?") ? "&" : "?") + encoded));
            }
            builder.GET();
        } else if ("DELETE".equals(method)) {
            if (!encoded.isEmpty()) {
                builder.uri(URI.create(url + (url.contains("?") ? "&" : "?") + encoded));
            }
            builder.DELETE();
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

    private static JsonNode json(HttpResponse<String> response) throws Exception {
        return MAPPER.readTree(response.body());
    }

    private static void assertError(HttpResponse<String> response, int status, int code,
            String detailPart) throws Exception {
        assertEquals(status, response.statusCode(), response.body());
        JsonNode body = json(response);
        assertEquals(code, body.path("code").asInt(-1), response.body());
        assertTrue(body.path("data").asText("").contains(detailPart),
                "expected detail containing '" + detailPart + "' but got " + response.body());
    }

    private static void publishFormal(String dataId, String content) throws Exception {
        HttpResponse<String> response = send("POST", ADMIN_CONFIG,
                form("dataId", dataId, "groupName", GROUP, "content", content), Map.of());
        assertEquals(200, response.statusCode(), response.body());
        assertEquals(0, json(response).path("code").asInt(-1), response.body());
    }

    private static void deleteGray(String dataId, String grayName) throws Exception {
        send("DELETE", ADMIN_GRAY,
                form("dataId", dataId, "groupName", GROUP, "grayName", grayName), Map.of());
    }

    @Test
    void testPublishQueryAndDeleteGrayConfig() throws Exception {
        String dataId = uniqueId("gray-proto");
        String content = "gray-content";
        String grayName = "tagv2_openapi_it_gray";
        String md5 = TestSupport.md5Hex(content);
        try {
            HttpResponse<String> publish = send("POST", ADMIN_GRAY,
                    form("dataId", dataId, "groupName", GROUP, "content", content,
                            "grayName", grayName, "grayRuleExp", "region=hz",
                            "grayVersion", "1.0.0"), Map.of());
            assertEquals(200, publish.statusCode(), publish.body());
            assertEquals(0, json(publish).path("code").asInt(-1), publish.body());
            assertTrue(json(publish).path("data").asBoolean(), publish.body());

            HttpResponse<String> query = send("GET", ADMIN_GRAY,
                    form("dataId", dataId, "groupName", GROUP, "grayName", grayName), Map.of());
            assertEquals(200, query.statusCode(), query.body());
            JsonNode body = json(query);
            assertEquals(0, body.path("code").asInt(-1), query.body());
            JsonNode gray = body.path("data");
            assertEquals(dataId, gray.path("dataId").asText());
            assertEquals(GROUP, gray.path("groupName").asText());
            assertEquals("public", gray.path("namespaceId").asText());
            assertEquals(content, gray.path("content").asText());
            assertEquals(md5, gray.path("md5").asText());
            assertEquals(grayName, gray.path("grayName").asText());
            assertFalse(gray.hasNonNull("schema"), query.body());
            assertTrue(gray.path("grayRule").asText().contains("\"type\":\"tagv2\""),
                    query.body());
            assertTrue(gray.path("grayRule").asText().contains("\"version\":\"1.0.0\""),
                    query.body());

            HttpResponse<String> delete = send("DELETE", ADMIN_GRAY,
                    form("dataId", dataId, "groupName", GROUP, "grayName", grayName), Map.of());
            assertEquals(200, delete.statusCode(), delete.body());
            assertEquals(0, json(delete).path("code").asInt(-1), delete.body());

            assertError(send("GET", ADMIN_GRAY,
                    form("dataId", dataId, "groupName", GROUP, "grayName", grayName), Map.of()),
                    404, 20004, "Config gray version not found.");
        } finally {
            deleteGray(dataId, grayName);
        }
    }

    @Test
    void testGrayNameBoundariesAndValidation() throws Exception {
        String dataId = uniqueId("gray-bounds");

        // Upstream checkGrayNameV2 allows up to 128 Java chars, but its SQL
        // his_config_info.gray_name column is varchar(50) and gray history
        // stores that name, so 50 ASCII chars / 16 CJK chars are the backend-
        // neutral valid boundaries (embedded stores accept up to 128 chars).
        // BMP CJK letters are accepted by ParamUtils.isValid.
        String ascii50 = "k".repeat(50);
        String cjk16 = "\u6c49".repeat(16);
        for (String grayName : new String[] {ascii50, cjk16}) {
            try {
                HttpResponse<String> publish = send("POST", ADMIN_GRAY,
                        form("dataId", dataId, "groupName", GROUP, "content", "boundary",
                                "grayName", grayName, "grayRuleExp", "region=hz",
                                "grayVersion", "1.0.0"), Map.of());
                assertEquals(200, publish.statusCode(), publish.body());
                assertEquals(0, json(publish).path("code").asInt(-1), publish.body());
                HttpResponse<String> query = send("GET", ADMIN_GRAY,
                        form("dataId", dataId, "groupName", GROUP, "grayName", grayName),
                        Map.of());
                assertEquals(200, query.statusCode(), query.body());
                assertEquals(grayName, json(query).path("data").path("grayName").asText());
            } finally {
                deleteGray(dataId, grayName);
            }
        }

        for (String invalid : new String[] {"invalid name", "..", "."}) {
            assertError(send("POST", ADMIN_GRAY,
                    form("dataId", dataId, "groupName", GROUP, "content", "x",
                            "grayName", invalid, "grayRuleExp", "region=hz",
                            "grayVersion", "1.0.0"), Map.of()),
                    400, 20002, "invalid grayName");
        }
        assertError(send("POST", ADMIN_GRAY,
                form("dataId", dataId, "groupName", GROUP, "content", "x",
                        "grayName", "k".repeat(129), "grayRuleExp", "region=hz",
                        "grayVersion", "1.0.0"), Map.of()),
                400, 20002, "too long grayName, over 128");

        // Required parameter order: groupName, dataId, content, grayName, grayRuleExp, grayVersion.
        assertError(send("POST", ADMIN_GRAY,
                form("dataId", dataId, "content", "x", "grayName", "g1",
                        "grayRuleExp", "region=hz", "grayVersion", "1.0.0"), Map.of()),
                400, 10000, "groupName");
        assertError(send("POST", ADMIN_GRAY,
                form("groupName", GROUP, "content", "x", "grayName", "g1",
                        "grayRuleExp", "region=hz", "grayVersion", "1.0.0"), Map.of()),
                400, 10000, "dataId");
        assertError(send("POST", ADMIN_GRAY,
                form("dataId", dataId, "groupName", GROUP, "content", "x",
                        "grayRuleExp", "region=hz", "grayVersion", "1.0.0"), Map.of()),
                400, 10000, "grayName");
        assertError(send("POST", ADMIN_GRAY,
                form("dataId", dataId, "groupName", GROUP, "content", "x",
                        "grayName", "g1", "grayVersion", "1.0.0"), Map.of()),
                400, 10000, "grayRuleExp");
        assertError(send("POST", ADMIN_GRAY,
                form("dataId", dataId, "groupName", GROUP, "content", "x",
                        "grayName", "g1", "grayRuleExp", "region=hz"), Map.of()),
                400, 10000, "grayVersion");
        assertError(send("GET", ADMIN_GRAY,
                form("dataId", dataId, "groupName", GROUP, "grayName", "absent"), Map.of()),
                404, 20004, "Config gray version not found.");
        assertError(send("DELETE", ADMIN_GRAY,
                form("dataId", dataId, "groupName", GROUP), Map.of()),
                400, 10000, "grayName");
    }

    @Test
    void testGrayRuleValidationAndOverride() throws Exception {
        String dataId = uniqueId("gray-rule");
        String grayName = "rule_gray";
        try {
            assertError(send("POST", ADMIN_GRAY,
                    form("dataId", dataId, "groupName", GROUP, "content", "x",
                            "grayName", grayName, "grayRuleExp", "region=hz",
                            "grayVersion", "9.9.9"), Map.of()),
                    400, 20012, "config gray rule version invalid");
            assertError(send("POST", ADMIN_GRAY,
                    form("dataId", dataId, "groupName", GROUP, "content", "x",
                            "grayName", grayName, "grayRuleExp", "bad-expression",
                            "grayVersion", "1.0.0"), Map.of()),
                    400, 20011, "config gray rule format invalid");

            // Default grayType is tagv2; grayMatchRuleExp overrides grayRuleExp.
            HttpResponse<String> publish = send("POST", ADMIN_GRAY,
                    form("dataId", dataId, "groupName", GROUP, "content", "override",
                            "grayName", grayName, "grayRuleExp", "bad-expression",
                            "grayVersion", "1.0.0", "grayMatchRuleExp", "env=prod"),
                    Map.of());
            assertEquals(200, publish.statusCode(), publish.body());
            assertEquals(0, json(publish).path("code").asInt(-1), publish.body());
            HttpResponse<String> query = send("GET", ADMIN_GRAY,
                    form("dataId", dataId, "groupName", GROUP, "grayName", grayName), Map.of());
            assertEquals(200, query.statusCode(), query.body());
            JsonNode gray = json(query).path("data");
            assertTrue(gray.path("grayRule").asText().contains("\"type\":\"tagv2\""),
                    query.body());
            assertTrue(gray.path("grayRule").asText().contains("env=prod"), query.body());
        } finally {
            deleteGray(dataId, grayName);
        }
    }

    @Test
    void testCasAndMaxGrayVersionCount() throws Exception {
        String dataId = uniqueId("gray-cas");
        String grayName = "cas_gray";
        try {
            // Insert on a missing row succeeds even with a stale casMd5.
            HttpResponse<String> first = send("POST", ADMIN_GRAY,
                    form("dataId", dataId, "groupName", GROUP, "content", "v1",
                            "grayName", grayName, "grayRuleExp", "region=hz",
                            "grayVersion", "1.0.0"), Map.of("casMd5", "stale-md5"));
            assertEquals(200, first.statusCode(), first.body());
            assertEquals(0, json(first).path("code").asInt(-1), first.body());

            // Updating an existing row with a wrong casMd5 is a 500 RESOURCE_CONFLICT.
            assertError(send("POST", ADMIN_GRAY,
                    form("dataId", dataId, "groupName", GROUP, "content", "v2",
                            "grayName", grayName, "grayRuleExp", "region=hz",
                            "grayVersion", "1.0.0"), Map.of("casMd5", "stale-md5")),
                    500, 20005, "Cas publish gray config fail, server md5 may have changed.");

            String currentMd5 = json(send("GET", ADMIN_GRAY,
                    form("dataId", dataId, "groupName", GROUP, "grayName", grayName), Map.of()))
                    .path("data").path("md5").asText();
            HttpResponse<String> updated = send("POST", ADMIN_GRAY,
                    form("dataId", dataId, "groupName", GROUP, "content", "v2",
                            "grayName", grayName, "grayRuleExp", "region=hz",
                            "grayVersion", "1.0.0"), Map.of("casMd5", currentMd5));
            assertEquals(200, updated.statusCode(), updated.body());
            assertEquals(0, json(updated).path("code").asInt(-1), updated.body());
        } finally {
            deleteGray(dataId, grayName);
        }

        String maxDataId = uniqueId("gray-max");
        List<String> grays = new ArrayList<>();
        try {
            for (int i = 0; i < 10; i++) {
                String name = "max_gray_" + i;
                HttpResponse<String> publish = send("POST", ADMIN_GRAY,
                        form("dataId", maxDataId, "groupName", GROUP, "content", "v" + i,
                                "grayName", name, "grayRuleExp", "region=hz",
                                "grayVersion", "1.0.0"), Map.of());
                assertEquals(200, publish.statusCode(), publish.body());
                assertEquals(0, json(publish).path("code").asInt(-1), publish.body());
                grays.add(name);
            }
            assertError(send("POST", ADMIN_GRAY,
                    form("dataId", maxDataId, "groupName", GROUP, "content", "over",
                            "grayName", "max_gray_over", "grayRuleExp", "region=hz",
                            "grayVersion", "1.0.0"), Map.of()),
                    400, 20010, "gray config version is over max count");
            // Updating an existing gray version is allowed at the limit.
            HttpResponse<String> updateExisting = send("POST", ADMIN_GRAY,
                    form("dataId", maxDataId, "groupName", GROUP, "content", "updated",
                            "grayName", "max_gray_0", "grayRuleExp", "region=hz",
                            "grayVersion", "1.0.0"), Map.of());
            assertEquals(200, updateExisting.statusCode(), updateExisting.body());
            assertEquals(0, json(updateExisting).path("code").asInt(-1), updateExisting.body());
        } finally {
            for (String name : grays) {
                deleteGray(maxDataId, name);
            }
            deleteGray(maxDataId, "max_gray_over");
        }
    }

    @Test
    void testBetaAndTagAdminBranchesAndClientFlags() throws Exception {
        String dataId = uniqueId("gray-branch");
        String formal = "formal=1";
        String beta = "beta=1";
        String tagContent = "tag=1";
        try {
            // Publish formal with a non-default type so that contentType on
            // gray matches can be verified against upstream's CacheItem.type.
            HttpResponse<String> formalPublish = send("POST", ADMIN_CONFIG,
                    form("dataId", dataId, "groupName", GROUP, "content", formal,
                            "type", "json"), Map.of());
            assertEquals(200, formalPublish.statusCode(), formalPublish.body());
            assertEquals(0, json(formalPublish).path("code").asInt(-1), formalPublish.body());

            // Beta publish via POST /config with betaIps header.
            HttpResponse<String> betaPublish = send("POST", ADMIN_CONFIG,
                    form("dataId", dataId, "groupName", GROUP, "content", beta),
                    Map.of("betaIps", "127.0.0.1"));
            assertEquals(200, betaPublish.statusCode(), betaPublish.body());
            assertEquals(0, json(betaPublish).path("code").asInt(-1), betaPublish.body());

            HttpResponse<String> betaQuery = send("GET", ADMIN_BETA,
                    form("dataId", dataId, "groupName", GROUP), Map.of());
            assertEquals(200, betaQuery.statusCode(), betaQuery.body());
            JsonNode betaInfo = json(betaQuery).path("data");
            assertEquals(beta, betaInfo.path("content").asText());
            assertEquals("beta", betaInfo.path("grayName").asText());
            assertTrue(betaInfo.path("grayRule").asText().contains("\"type\":\"beta\""),
                    betaQuery.body());

            // Client OpenAPI query with source IP 127.0.0.1 matches beta and sets beta=true.
            HttpResponse<String> clientBeta = send("GET", CLIENT_CONFIG,
                    form("dataId", dataId, "groupName", GROUP), Map.of());
            assertEquals(200, clientBeta.statusCode(), clientBeta.body());
            JsonNode betaClientBody = json(clientBeta);
            assertEquals(0, betaClientBody.path("code").asInt(-1), clientBeta.body());
            assertEquals(beta, betaClientBody.path("data").path("content").asText());
            assertEquals("json", betaClientBody.path("data").path("contentType").asText(),
                    clientBeta.body());
            assertTrue(betaClientBody.path("data").path("beta").asBoolean(),
                    clientBeta.body());

            // Formal admin query is unaffected by beta.
            HttpResponse<String> formalQuery = send("GET", ADMIN_CONFIG,
                    form("dataId", dataId, "groupName", GROUP), Map.of());
            assertEquals(formal, json(formalQuery).path("data").path("content").asText());

            // Stop beta; client falls back to the formal content.
            HttpResponse<String> stopBeta = send("DELETE", ADMIN_BETA,
                    form("dataId", dataId, "groupName", GROUP), Map.of());
            assertEquals(200, stopBeta.statusCode(), stopBeta.body());
            HttpResponse<String> clientFormal = send("GET", CLIENT_CONFIG,
                    form("dataId", dataId, "groupName", GROUP), Map.of());
            assertEquals(formal, json(clientFormal).path("data").path("content").asText());
            assertEquals("json", json(clientFormal).path("data").path("contentType").asText(),
                    clientFormal.body());
            assertFalse(json(clientFormal).path("data").path("beta").asBoolean(false),
                    clientFormal.body());

            // Tag publish via POST /config form field `tag` creates grayName tag_<tag>.
            HttpResponse<String> tagPublish = send("POST", ADMIN_CONFIG,
                    form("dataId", dataId, "groupName", GROUP, "content", tagContent,
                            "tag", "canary"), Map.of());
            assertEquals(200, tagPublish.statusCode(), tagPublish.body());
            assertEquals(0, json(tagPublish).path("code").asInt(-1), tagPublish.body());

            HttpResponse<String> tagQuery = send("GET", ADMIN_GRAY,
                    form("dataId", dataId, "groupName", GROUP, "grayName", "tag_canary"),
                    Map.of());
            assertEquals(200, tagQuery.statusCode(), tagQuery.body());
            JsonNode tagInfo = json(tagQuery).path("data");
            assertEquals(tagContent, tagInfo.path("content").asText());
            assertEquals("tag_canary", tagInfo.path("grayName").asText());
            assertTrue(tagInfo.path("grayRule").asText().contains("\"type\":\"tag\""),
                    tagQuery.body());
            assertTrue(tagInfo.path("grayRule").asText().contains("\"expr\":\"canary\""),
                    tagQuery.body());

            // Client query without a Vipserver-Tag stays on the formal config.
            HttpResponse<String> clientTag = send("GET", CLIENT_CONFIG,
                    form("dataId", dataId, "groupName", GROUP), Map.of());
            assertEquals(formal, json(clientTag).path("data").path("content").asText());

            // DELETE /config passes `tag` as grayName (upstream deleteConfig).
            HttpResponse<String> deleteTag = send("DELETE", ADMIN_CONFIG,
                    form("dataId", dataId, "groupName", GROUP, "tag", "tag_canary"),
                    Map.of());
            assertEquals(200, deleteTag.statusCode(), deleteTag.body());
            assertError(send("GET", ADMIN_GRAY,
                    form("dataId", dataId, "groupName", GROUP, "grayName", "tag_canary"),
                    Map.of()), 404, 20004, "Config gray version not found.");
        } finally {
            deleteGray(dataId, "tag_canary");
            send("DELETE", ADMIN_BETA, form("dataId", dataId, "groupName", GROUP), Map.of());
            send("DELETE", ADMIN_CONFIG, form("dataId", dataId, "groupName", GROUP), Map.of());
        }
    }

    @Test
    void testClientConfigValidationAndAbsentResponse() throws Exception {
        String dataId = uniqueId("gray-client");
        JsonNode absent = json(send("GET", CLIENT_CONFIG,
                form("dataId", dataId, "groupName", GROUP), Map.of()));
        assertNotNull(absent);
        assertEquals(20004, absent.path("code").asInt(-1), absent.toString());

        assertError(send("GET", CLIENT_CONFIG, form("groupName", GROUP), Map.of()),
                400, 10000, "dataId");
        assertError(send("GET", CLIENT_CONFIG, form("dataId", dataId), Map.of()),
                400, 10000, "groupName");
        assertError(send("GET", CLIENT_CONFIG,
                form("dataId", "bad data id", "groupName", GROUP), Map.of()),
                400, 20002, "invalid dataId");
    }
}
