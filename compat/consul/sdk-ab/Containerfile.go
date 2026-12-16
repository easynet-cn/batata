# Consul SDK A/B runner: the UNMODIFIED consul-go-tests suite.
# Build context is sdk-tests/consul-go-tests (copied by build_images.sh) plus a
# pre-populated gomodcache/ directory (host module cache, for offline builds).
# go.mod now requires Go 1.26.10 (consul/api v1.35.1), so the base must be >= 1.27.
FROM golang:1.27-bookworm
WORKDIR /app
ENV GOPROXY=https://goproxy.cn,direct
COPY go.mod go.sum ./
COPY gomodcache/ /go/pkg/mod/
RUN go mod download
COPY . .
# gomodcache/ is a build-time seed copied to /go/pkg/mod above; it must not be
# scanned as a package subtree by `go test`.
RUN rm -rf /app/gomodcache
# The suite reads CONSUL_HTTP_ADDR / CONSUL_HTTP_TOKEN from the environment;
# emit go test JSON to /results for per-case collection.
ENTRYPOINT ["sh", "-c", "mkdir -p /results && go test -json -count=1 -timeout 900s . 2>&1 | tee /results/go-test.jsonl"]
