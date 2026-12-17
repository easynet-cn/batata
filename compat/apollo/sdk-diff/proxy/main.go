package main

// Apollo single-entry recording proxy.
//
// The SDK suite assumes one URL serves both SDK meta (/configs, /notifications,
// /services) and OpenAPI (/openapi/v1). Upstream Apollo splits those across
// configservice and portal, so this proxy routes by path:
//
//   /openapi/*       -> portal
//   /apps/*          -> adminservice (legacy WebAPI: lock, branches, rules, releases)
//   /services/admin  -> configservice (meta-service returns admin address)
//   everything else  -> configservice
//
// Batata serves all of these on one port and is reached directly by the
// behaviour harness; the wire harness may still put this proxy in front of it
// in passthrough mode by setting only APOLLO_CONFIG_URL.
//
// The proxy is a dumb recorder: it forwards live and writes raw request and
// response bytes (base64) to JSONL. All normalization/interpretation lives in
// scripts/analyze.py. Streaming long polls are never buffered: response bytes
// are teed into a bounded capture buffer and forwarded immediately.

import (
	"bytes"
	"encoding/base64"
	"encoding/json"
	"io"
	"log"
	"net/http"
	"net/http/httputil"
	"net/url"
	"os"
	"path/filepath"
	"strings"
	"sync"
	"sync/atomic"
	"time"
)

const maxCaptureBytes = 8 << 20

var seq atomic.Uint64
var processStart = time.Now()

type capture struct {
	mu   sync.Mutex
	file *os.File
}

func newCapture(dir string) (*capture, error) {
	if strings.TrimSpace(dir) == "" {
		return nil, nil // recording disabled
	}
	if err := os.MkdirAll(dir, 0o755); err != nil {
		return nil, err
	}
	f, err := os.OpenFile(filepath.Join(dir, "apollo-http.jsonl"), os.O_CREATE|os.O_APPEND|os.O_WRONLY, 0o644)
	if err != nil {
		return nil, err
	}
	return &capture{file: f}, nil
}

func (c *capture) write(plane string, rec map[string]any) {
	if c == nil {
		return
	}
	now := time.Now()
	rec["seq"] = seq.Add(1)
	rec["plane"] = plane
	rec["ts"] = now.UTC().Format(time.RFC3339Nano)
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
		rec := make(map[string]any, len(rb.rec)+3)
		for k, v := range rb.rec {
			rec[k] = v
		}
		rec["body_b64"] = b64(rb.buf.Bytes())
		rec["body_len"] = rb.buf.Len()
		if rb.buf.Len() >= maxCaptureBytes {
			rec["truncated"] = true
		}
		rb.cap.write("apollo-http", rec)
	})
}

// Compose healthchecks use curl; the SDK uses Apache HttpClient. Excluding
// curl keeps periodic health probes out of the wire captures.
func isHealthcheck(r *http.Request) bool {
	return r != nil && strings.HasPrefix(r.Header.Get("User-Agent"), "curl/")
}

func mustURL(raw string) *url.URL {
	if !strings.Contains(raw, "://") {
		raw = "http://" + raw
	}
	u, err := url.Parse(raw)
	if err != nil {
		log.Fatalf("parse upstream %q: %v", raw, err)
	}
	return u
}

func proxyTo(u *url.URL) *httputil.ReverseProxy {
	p := httputil.NewSingleHostReverseProxy(u)
	p.Director = func(req *http.Request) {
		req.URL.Scheme = u.Scheme
		req.URL.Host = u.Host
		req.Host = u.Host
	}
	return p
}

func main() {
	configURL := mustURL(os.Getenv("APOLLO_CONFIG_URL"))
	portalURL := configURL
	if raw := os.Getenv("APOLLO_PORTAL_URL"); raw != "" {
		portalURL = mustURL(raw)
	}
	adminURL := configURL
	if raw := os.Getenv("APOLLO_ADMIN_URL"); raw != "" {
		adminURL = mustURL(raw)
	}
	c, err := newCapture(os.Getenv("CAPTURE_DIR"))
	if err != nil {
		log.Fatalf("open capture dir: %v", err)
	}

	configProxy, portalProxy, adminProxy := proxyTo(configURL), proxyTo(portalURL), proxyTo(adminURL)
	for _, p := range []*httputil.ReverseProxy{configProxy, portalProxy, adminProxy} {
		p := p
		p.ModifyResponse = func(resp *http.Response) error {
			if c == nil || isHealthcheck(resp.Request) {
				return nil
			}
			resp.Body = &recordingBody{
				reader: resp.Body,
				cap:    c,
				rec: map[string]any{
					"direction": "S2C",
					"phase":     "response_read",
					"status":    resp.StatusCode,
					"headers":   resp.Header,
				},
			}
			return nil
		}
		transport := http.DefaultTransport.(*http.Transport).Clone()
		transport.ResponseHeaderTimeout = 0
		transport.IdleConnTimeout = 90 * time.Second
		p.Transport = transport
	}

	handler := http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		target := configProxy
		switch {
		case strings.HasPrefix(r.URL.Path, "/openapi/"):
			target = portalProxy
		case strings.HasPrefix(r.URL.Path, "/apps/"):
			// Upstream exposes namespace lock / branch rules on adminservice,
			// not configservice. Batata serves both from one port.
			target = adminProxy
		}
		if c != nil && !isHealthcheck(r) {
			body, _ := io.ReadAll(io.LimitReader(r.Body, maxCaptureBytes+1))
			r.Body = io.NopCloser(bytes.NewReader(body))
			c.write("apollo-http", map[string]any{
				"direction": "C2S",
				"phase":     "request_read",
				"method":    r.Method,
				"path":      r.URL.Path,
				"query_raw": r.URL.RawQuery,
				"headers":   r.Header,
				"body_b64":  b64(body),
				"body_len":  len(body),
			})
		}
		target.ServeHTTP(w, r)
	})

	srv := &http.Server{
		Addr:              ":8080",
		Handler:           handler,
		ReadHeaderTimeout: 15 * time.Second,
	}
	log.Printf("apollo proxy listening on :8080 config=%s portal=%s admin=%s",
		configURL.Host, portalURL.Host, adminURL.Host)
	if err := srv.ListenAndServe(); err != nil {
		log.Fatalf("apollo proxy: %v", err)
	}
}
