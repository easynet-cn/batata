# sdk-ab Go runner: the UNMODIFIED sdk-tests/nacos-go-tests suite.
# Build context is sdk-tests/nacos-go-tests (copied by build_images.sh) plus a
# pre-populated gomodcache/ directory (host module cache, for offline builds).
# Differences from the stock Containerfile: bootstrap nacos/nacos admin before
# the suite (auth is ON), and emit go test JSON to /results for per-case
# collection. Test sources and SDK dependency are unchanged.
FROM golang:1.23-bookworm
WORKDIR /app
ENV GOPROXY=https://goproxy.cn,direct
COPY go.mod go.sum ./
COPY gomodcache/ /go/pkg/mod/
RUN go mod download
COPY . .
# gomodcache/ is a build-time seed copied to /go/pkg/mod above; it must not be
# scanned as a package subtree by `go test`.
RUN rm -rf /app/gomodcache
ENTRYPOINT ["sh", "-c", "mkdir -p /results && BOOT=${NACOS_BOOTSTRAP_SERVER:-nacos:8848}; code=000; for i in $(seq 1 60); do code=$(curl -s -o /dev/null -w '%{http_code}' -X POST \"http://${BOOT}/nacos/v3/auth/user/admin\" -d \"username=${NACOS_USERNAME:-nacos}&password=${NACOS_PASSWORD:-nacos}\" || true); if [ \"$code\" = 200 ] || [ \"$code\" = 409 ]; then break; fi; sleep 1; done; echo AUTH_BOOTSTRAP=$code; go test -json -count=1 -timeout 600s . 2>&1 | tee /results/go-test.jsonl"]
