package main

// Consul SDK differential recording proxy (HTTP/8500 only).
//
// Design contract matches compat/nacos/sdk-diff/proxy: this binary is a dumb
// recorder. It forwards traffic and writes the most raw form it can obtain to
// JSONL. It does NOT parse payloads, normalize fields, or redact secrets; all
// interpretation lives in the offline analyzer (scripts/analyze.py).
//
// Consul's SDK plane is plain HTTP on 8500. There is no Nacos-style Payload
// gRPC plane, so this proxy has a single `consul-http` plane. Blocking queries
// (?index=&wait=) are forwarded verbatim with generous timeouts; the proxy
// never truncates a long poll.
//
// Record shape mirrors the Nacos HTTP plane so the analyzer can be adapted
// with a Consul-specific normalization profile rather than a new format.

import (
	"bytes"
	"context"
	"encoding/base64"
	"encoding/json"
	"io"
	"log"
	"net"
	"net/http"
	"net/http/httputil"
	"net/url"
	"os"
	"path/filepath"
	"sync"
	"sync/atomic"
	"time"
)

const maxCaptureBytes = 8 << 20

var seq atomic.Uint64
var reqSeq atomic.Uint64
var processStart = time.Now()

type reqIDKeyType struct{}

var reqIDKey = reqIDKeyType{}

type capture struct {
	mu   sync.Mutex
	file *os.File
}

func newCapture(dir string) (*capture, error) {
	if err := os.MkdirAll(dir, 0o755); err != nil {
		return nil, err
	}
	f, err := os.OpenFile(filepath.Join(dir, "consul-http.jsonl"), os.O_CREATE|os.O_APPEND|os.O_WRONLY, 0o644)
	if err != nil {
		return nil, err
	}
	return &capture{file: f}, nil
}

func (c *capture) write(plane string, rec map[string]any) {
	now := time.Now()
	rec["seq"] = seq.Add(1)
	rec["plane"] = plane
	if rec["ts"] == nil || rec["ts"] == "" {
		rec["ts"] = now.UTC().Format(time.RFC3339Nano)
	}
	rec["ts_ns"] = now.UnixNano()
	rec["elapsed_ns"] = now.Sub(processStart).Nanoseconds()
	b, err := json.Marshal(rec)
	if err != nil {
		return
	}
	c.mu.Lock()
	defer c.mu.Unlock()
	_, _ = c.file.Write(append(b, '\n'))
}

func b64(b []byte) string { return base64.StdEncoding.EncodeToString(b) }

// recordingBody forwards bytes to the client live while teeing them into a
// bounded capture buffer. The S2C record is emitted exactly once, on the first
// EOF or Close, so streaming and blocking responses never stall the SDK.
type recordingBody struct {
	reader io.ReadCloser
	cap    *capture
	rec    map[string]any
	buf    bytes.Buffer
	once   sync.Once
}

func (rb *recordingBody) Read(p []byte) (int, error) {
	n, err := rb.reader.Read(p)
	if n > 0 {
		remaining := maxCaptureBytes - rb.buf.Len()
		if remaining > 0 {
			if n <= remaining {
				_, _ = rb.buf.Write(p[:n])
			} else {
				_, _ = rb.buf.Write(p[:remaining])
			}
		}
	}
	if err == io.EOF {
		rb.emit()
	}
	return n, err
}

func (rb *recordingBody) Close() error {
	rb.emit()
	return rb.reader.Close()
}

func (rb *recordingBody) emit() {
	rb.once.Do(func() {
		body := rb.buf.Bytes()
		rec := make(map[string]any, len(rb.rec)+3)
		for k, v := range rb.rec {
			rec[k] = v
		}
		rec["body_b64"] = b64(body)
		rec["body_len"] = len(body)
		if len(body) >= maxCaptureBytes {
			rec["truncated"] = true
		}
		rb.cap.write("consul-http", rec)
	})
}

func readBody(r io.Reader) ([]byte, bool) {
	if r == nil {
		return nil, false
	}
	b, err := io.ReadAll(io.LimitReader(r, maxCaptureBytes+1))
	if err != nil {
		return b, false
	}
	return b, len(b) > maxCaptureBytes
}

func healthcheck() {
	conn, err := net.DialTimeout("tcp", "127.0.0.1:8500", 2*time.Second)
	if err != nil {
		os.Exit(1)
	}
	_ = conn.Close()
}

func main() {
	if len(os.Args) > 1 && os.Args[1] == "-healthcheck" {
		healthcheck()
		return
	}
	captureDir := os.Getenv("CAPTURE_DIR")
	if captureDir == "" {
		captureDir = "/captures"
	}
	c, err := newCapture(captureDir)
	if err != nil {
		log.Fatalf("open capture dir: %v", err)
	}
	upstream := os.Getenv("UPSTREAM_CONSUL_HTTP")
	if upstream == "" {
		upstream = "consul-upstream:8500"
	}
	u, err := url.Parse("http://" + upstream)
	if err != nil {
		log.Fatalf("parse upstream: %v", err)
	}

	proxy := httputil.NewSingleHostReverseProxy(u)
	proxy.Director = func(req *http.Request) {
		req.URL.Scheme = u.Scheme
		req.URL.Host = u.Host
		req.Host = u.Host
	}
	// Do NOT buffer the whole response: Consul has streaming endpoints
	// (/v1/agent/metrics/stream) and blocking queries whose clients need the
	// first byte promptly. A recording ReadCloser tees bytes into a bounded
	// capture buffer while forwarding them live, and emits the S2C record on
	// EOF/Close. Normal request/response bodies are captured in full; streams
	// capture up to maxCaptureBytes with `truncated=true`.
	proxy.ModifyResponse = func(resp *http.Response) error {
		var reqID uint64
		if resp.Request != nil {
			if v, ok := resp.Request.Context().Value(reqIDKey).(uint64); ok {
				reqID = v
			}
		}
		resp.Body = &recordingBody{
			reader: resp.Body,
			cap:    c,
			rec: map[string]any{
				"direction": "S2C",
				"req_id":    reqID,
				"phase":     "response_read",
				"status":    resp.StatusCode,
				"headers":   resp.Header,
			},
		}
		return nil
	}
	// Blocking queries can legitimately hold a connection for the full ?wait=
	// duration; never let the proxy become the timeout.
	transport := http.DefaultTransport.(*http.Transport).Clone()
	transport.ResponseHeaderTimeout = 0
	transport.IdleConnTimeout = 90 * time.Second
	proxy.Transport = transport

	handler := http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		// Give each HTTP exchange an explicit pairing ID. ReverseProxy clones
		// the request context, so ModifyResponse can attach the same req_id to
		// the S2C record even when concurrent connections interleave.
		reqID := reqSeq.Add(1)
		r = r.WithContext(context.WithValue(r.Context(), reqIDKey, reqID))
		body, truncated := readBody(r.Body)
		r.Body = io.NopCloser(bytes.NewReader(body))
		rec := map[string]any{
			"direction": "C2S",
			"req_id":    reqID,
			"phase":     "request_read",
			"method":    r.Method,
			"path":      r.URL.Path,
			"query_raw": r.URL.RawQuery,
			"headers":   r.Header,
			"body_b64":  b64(body),
			"body_len":  len(body),
		}
		if truncated {
			rec["truncated"] = true
		}
		c.write("consul-http", rec)
		proxy.ServeHTTP(w, r)
	})

	srv := &http.Server{
		Addr:              ":8500",
		Handler:           handler,
		ReadHeaderTimeout: 15 * time.Second,
	}
	log.Printf("consul-http proxy listening on :8500 -> %s", upstream)
	if err := srv.ListenAndServe(); err != nil {
		log.Fatalf("consul http proxy: %v", err)
	}
}
