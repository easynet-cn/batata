# 50K scale worker image — official Nacos Java SDK 3.3.1 agent + shared Go
# probe-echo/ctl binary. Build from tools/scale50k/ after:
#   GOOS=linux GOARCH=arm64 CGO_ENABLED=0 go build -o bin/nacos-scale-cli ./cmd/nacos-scale-cli
#   (cd java-agent && mvn -o -q package)
#   podman build -f Containerfile.java -t localhost/batata-scale50k-java:local .

FROM docker.io/library/eclipse-temurin:21-jre

COPY --from=localhost/batata-scale50k-cli:local /usr/local/bin/nacos-scale-cli /usr/local/bin/nacos-scale-cli
COPY java-agent/target/scale-java-agent.jar /opt/scale-java/scale-java-agent.jar
COPY nacos-scale-java-cli /usr/local/bin/nacos-scale-java-cli
RUN chmod +x /usr/local/bin/nacos-scale-java-cli

ENV NACOS_SERVER=batata-node1:8848 \
    NACOS_USERNAME=nacos \
    NACOS_PASSWORD=nacos \
    NACOS_NAMESPACE=public \
    NACOS_GRPC_TIMEOUT=15000 \
    SCALE_STATE_DIR=/tmp/scale-state

WORKDIR /data
EXPOSE 19999 20000-20099
ENTRYPOINT ["/usr/local/bin/nacos-scale-cli"]
