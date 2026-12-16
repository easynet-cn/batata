# sdk-ab Java runner: the UNMODIFIED sdk-tests/nacos-java-tests suite.
# Build context is sdk-tests/nacos-java-tests (copied by build_images.sh).
# Differences from the stock Containerfile: bootstrap nacos/nacos admin before
# the suite (auth is ON), and copy Surefire XML reports to /results.
# Test sources unchanged.
FROM maven:3.9-eclipse-temurin-21 AS deps
WORKDIR /app
COPY pom.xml .
RUN mvn -q -B -DskipTests -Dmaven.repo.local=/app/.m2 dependency:go-offline || true

FROM maven:3.9-eclipse-temurin-21
WORKDIR /app
COPY --from=deps /app/.m2 /root/.m2
COPY pom.xml .
COPY src ./src
ENTRYPOINT ["sh", "-c", "mkdir -p /results; BOOT=${NACOS_BOOTSTRAP_SERVER:-nacos:8848}; code=000; for i in $(seq 1 60); do code=$(curl -s -o /dev/null -w '%{http_code}' -X POST \"http://${BOOT}/nacos/v3/auth/user/admin\" -d \"username=${NACOS_USERNAME:-nacos}&password=${NACOS_PASSWORD:-nacos}\" || true); if [ \"$code\" = 200 ] || [ \"$code\" = 409 ]; then break; fi; sleep 1; done; echo AUTH_BOOTSTRAP=$code; mvn test -Dnacos.server=${NACOS_SERVER:-compat-proxy:8848} -Dnacos.username=${NACOS_USERNAME:-nacos} -Dnacos.password=${NACOS_PASSWORD:-nacos} -Dnacos.cluster.node1=${NACOS_CLUSTER_NODE1:-compat-proxy:8848} -Dnacos.cluster.node2=${NACOS_CLUSTER_NODE2:-compat-proxy:8848} -Dnacos.cluster.node3=${NACOS_CLUSTER_NODE3:-compat-proxy:8848}; rc=$?; cp -R /app/target/surefire-reports/. /results/ 2>/dev/null; echo SUITE_RC=$rc; exit $rc"]
