# Runner for the UNMODIFIED sdk-tests/apollo-java-tests suite.
#
# Build from the repository root:
#   podman build -f compat/apollo/sdk-ab/Containerfile.java \
#     -t batata-sdk-ab-apollo-java:local .
#
# The runner executes the suite once, then copies Maven Surefire XML reports
# to /results so the host comparator can build a per-case A/B verdict table.
# It always exits 0: a failing suite is data, not a harness error.
FROM maven:3.9-eclipse-temurin-21 AS deps
WORKDIR /app
COPY sdk-tests/apollo-java-tests/pom.xml /app/pom.xml
RUN mvn -q -B -DskipTests -Dmaven.repo.local=/app/.m2 dependency:go-offline || true

FROM maven:3.9-eclipse-temurin-21
WORKDIR /app
COPY --from=deps /app/.m2 /root/.m2
COPY sdk-tests/apollo-java-tests/pom.xml /app/pom.xml
COPY sdk-tests/apollo-java-tests/src /app/src
RUN mkdir -p /results /captures
COPY compat/apollo/sdk-ab/scripts/run_suite.sh /usr/local/bin/run_suite.sh
RUN chmod +x /usr/local/bin/run_suite.sh
ENTRYPOINT ["/usr/local/bin/run_suite.sh"]
