// consul-scale-worker is the worker-side Go SDK (consul/api v1.35.1) agent for
// the Consul large-scale A/B harness. It registers services/checks/KV keys,
// maintains TTL checks, drives blocking-query watchers, and hosts the HTTP/TCP
// probe endpoints targeted by active agent checks.
package main

import (
	"bufio"
	"context"
	"encoding/json"
	"fmt"
	"io"
	"net"
	"net/http"
	"os"
	"sort"
	"strconv"
	"strings"
	"sync"
	"sync/atomic"
	"time"

	"github.com/hashicorp/consul/api"
)

type record struct {
	Kind      string   `json:"kind"`
	Index     int      `json:"index"`
	Service   string   `json:"service"`
	ServiceID string   `json:"service_id"`
	Check     string   `json:"check"`
	Worker    int      `json:"worker"`
	ProbeHost string   `json:"probe_host"`
	ProbePort int      `json:"probe_port"`
	Tags      []string `json:"tags"`
	Key       string   `json:"key"`
	Value     string   `json:"value"`
	Type      string   `json:"type"`
}

type probeMode struct {
	Mode    string `json:"mode"`
	DelayMs int    `json:"delay_ms"`
}

type latencies struct {
	mu sync.Mutex
	xs []int64
}

func (l *latencies) add(ms int64) {
	l.mu.Lock()
	if len(l.xs) < 4096 {
		l.xs = append(l.xs, ms)
	}
	l.mu.Unlock()
}

func (l *latencies) reset() {
	l.mu.Lock()
	l.xs = l.xs[:0]
	l.mu.Unlock()
}

func (l *latencies) percentiles() (int64, int64, int64, int, float64) {
	l.mu.Lock()
	defer l.mu.Unlock()
	if len(l.xs) == 0 {
		return 0, 0, 0, 0, 0
	}
	xs := append([]int64(nil), l.xs...)
	sort.Slice(xs, func(i, j int) bool { return xs[i] < xs[j] })
	at := func(p float64) int64 { return xs[int(float64(len(xs)-1)*p)] }
	var sum float64
	for _, v := range xs {
		sum += float64(v)
	}
	return at(0.5), at(0.95), at(0.99), len(xs), sum / float64(len(xs))
}

type stats struct {
	Worker           int      `json:"worker"`
	ServicesOK       int64    `json:"services_ok"`
	ServicesErr      int64    `json:"services_err"`
	KVOK             int64    `json:"kv_ok"`
	KVErr            int64    `json:"kv_err"`
	TTLOK            int64    `json:"ttl_ok"`
	TTLErr           int64    `json:"ttl_err"`
	WatchEvents      int64    `json:"watch_events"`
	WatchErr         int64    `json:"watch_err"`
	IndexRegressions int64    `json:"index_regressions"`
	ActiveWatches    int64    `json:"active_watches"`
	WakeEvents       int64    `json:"wake_events"`
	ElapsedMs        int64    `json:"elapsed_ms"`
	RegisterP50Ms    int64    `json:"register_p50_ms"`
	RegisterP95Ms    int64    `json:"register_p95_ms"`
	RegisterP99Ms    int64    `json:"register_p99_ms"`
	RegisterAvgMs    float64  `json:"register_avg_ms"`
	KVP50Ms          int64    `json:"kv_p50_ms"`
	KVP99Ms          int64    `json:"kv_p99_ms"`
	WakeP50Ms        int64    `json:"wake_p50_ms"`
	WakeP95Ms        int64    `json:"wake_p95_ms"`
	WakeP99Ms        int64    `json:"wake_p99_ms"`
	WakeSamples      int      `json:"wake_samples"`
	Errors           []string `json:"errors"`
}

type workerState struct {
	id          int
	workers     int
	client      *api.Client
	watchClient *api.Client
	services    []record
	kv          []record
	watchers    []record
	ttl         []record

	mu            sync.RWMutex
	mode          probeMode
	ttlOn         atomic.Bool
	registeredTTL sync.Map
	cancel        context.CancelFunc

	st        stats
	errMu     sync.Mutex
	regLat    latencies
	kvLat     latencies
	wakeLat   latencies
	probePort []int
}

func envOr(key, fallback string) string {
	if v := strings.TrimSpace(os.Getenv(key)); v != "" {
		return v
	}
	return fallback
}

func envInt(key string, fallback int) int {
	if v := strings.TrimSpace(os.Getenv(key)); v != "" {
		if n, err := strconv.Atoi(v); err == nil {
			return n
		}
	}
	return fallback
}

func (w *workerState) appendErr(err string) {
	w.errMu.Lock()
	defer w.errMu.Unlock()
	if len(w.st.Errors) < 20 {
		w.st.Errors = append(w.st.Errors, err)
	}
}

func (w *workerState) getMode() probeMode {
	w.mu.RLock()
	defer w.mu.RUnlock()
	return w.mode
}

func (w *workerState) setMode(m probeMode) {
	w.mu.Lock()
	w.mode = m
	w.mu.Unlock()
	// Restart or close probe listeners when TCP down toggles.
	for _, p := range w.probePort {
		_ = p
	}
	select {
	case modeChange <- struct{}{}:
	default:
	}
}

var modeChange = make(chan struct{}, 1)

func (w *workerState) loadManifest(path string) error {
	f, err := os.Open(path)
	if err != nil {
		return err
	}
	defer f.Close()
	sc := bufio.NewScanner(f)
	sc.Buffer(make([]byte, 256*1024), 8*1024*1024)
	for sc.Scan() {
		line := strings.TrimSpace(sc.Text())
		if line == "" {
			continue
		}
		var r record
		if err := json.Unmarshal([]byte(line), &r); err != nil {
			return fmt.Errorf("bad manifest line: %w", err)
		}
		if r.Worker != w.id {
			continue
		}
		switch r.Kind {
		case "service":
			w.services = append(w.services, r)
			if r.Check == "ttl" {
				w.ttl = append(w.ttl, r)
			}
		case "kv":
			w.kv = append(w.kv, r)
		case "watcher":
			w.watchers = append(w.watchers, r)
		}
	}
	return sc.Err()
}

type rampReq struct {
	Kind        string `json:"kind"`
	Rate        int    `json:"rate"`
	Concurrency int    `json:"concurrency"`
	Limit       int    `json:"limit"`
}

func (w *workerState) runRamp(req rampReq) stats {
	t0 := time.Now()
	concurrency := req.Concurrency
	if concurrency < 1 {
		concurrency = 32
	}
	sem := make(chan struct{}, concurrency)
	var wg sync.WaitGroup
	kind := req.Kind
	if kind == "" {
		kind = "all"
	}
	limit := req.Limit

	submit := func(fn func()) {
		sem <- struct{}{}
		wg.Add(1)
		go func() {
			defer wg.Done()
			defer func() { <-sem }()
			fn()
		}()
	}

	if kind == "service" || kind == "all" {
		for i, r := range w.services {
			if limit > 0 && i >= limit {
				break
			}
			r := r
			submit(func() {
				start := time.Now()
				err := w.registerService(r)
				w.regLat.add(time.Since(start).Milliseconds())
				if err != nil {
					atomic.AddInt64(&w.st.ServicesErr, 1)
					w.appendErr(fmt.Sprintf("register %s: %v", r.ServiceID, err))
				} else {
					atomic.AddInt64(&w.st.ServicesOK, 1)
				}
			})
		}
	}
	if kind == "kv" || kind == "all" {
		for i, r := range w.kv {
			if limit > 0 && i >= limit {
				break
			}
			r := r
			submit(func() {
				start := time.Now()
				_, err := w.client.KV().Put(&api.KVPair{Key: r.Key, Value: []byte(r.Value)}, nil)
				w.kvLat.add(time.Since(start).Milliseconds())
				if err != nil {
					atomic.AddInt64(&w.st.KVErr, 1)
					w.appendErr(fmt.Sprintf("kv put %s: %v", r.Key, err))
				} else {
					atomic.AddInt64(&w.st.KVOK, 1)
				}
			})
		}
	}
	wg.Wait()
	atomic.StoreInt64(&w.st.ElapsedMs, time.Since(t0).Milliseconds())
	return w.snapshot()
}

func (w *workerState) registerService(r record) error {
	reg := &api.AgentServiceRegistration{
		ID:      r.ServiceID,
		Name:    r.Service,
		Tags:    r.Tags,
		Address: r.ProbeHost,
		Port:    r.ProbePort,
	}
	switch r.Check {
	case "ttl":
		reg.Check = &api.AgentServiceCheck{
			CheckID:                        "service:" + r.ServiceID,
			TTL:                            envOr("CHECK_TTL", "30s"),
			DeregisterCriticalServiceAfter: envOr("DEREGISTER_AFTER", "2m"),
		}
	case "http":
		reg.Check = &api.AgentServiceCheck{
			CheckID:                        "service:" + r.ServiceID,
			HTTP:                           fmt.Sprintf("http://%s:%d/health", r.ProbeHost, r.ProbePort),
			Interval:                       envOr("CHECK_INTERVAL", "10s"),
			Timeout:                        envOr("CHECK_TIMEOUT", "2s"),
			DeregisterCriticalServiceAfter: envOr("DEREGISTER_AFTER", "2m"),
		}
	case "tcp":
		reg.Check = &api.AgentServiceCheck{
			CheckID:                        "service:" + r.ServiceID,
			TCP:                            fmt.Sprintf("%s:%d", r.ProbeHost, r.ProbePort),
			Interval:                       envOr("CHECK_INTERVAL", "10s"),
			Timeout:                        envOr("CHECK_TIMEOUT", "2s"),
			DeregisterCriticalServiceAfter: envOr("DEREGISTER_AFTER", "2m"),
		}
	case "none":
		// Check-less service registration (upstream Consul registers these
		// as passing in /v1/health/service?passing=true).
	default:
		return fmt.Errorf("unknown check kind %q", r.Check)
	}
	if err := w.client.Agent().ServiceRegister(reg); err != nil {
		return err
	}
	if r.Check == "ttl" {
		w.registeredTTL.Store("service:"+r.ServiceID, struct{}{})
	}
	return nil
}

func (w *workerState) ttlTick(fail bool) stats {
	t0 := time.Now()
	sem := make(chan struct{}, 64)
	var wg sync.WaitGroup
	status := api.HealthPassing
	output := "ok"
	if fail {
		status = api.HealthCritical
		output = "ttl-fail"
	}
	for _, r := range w.ttl {
		// TTL keepalive starts at process boot, while ramp registers services
		// gradually (upstream C2 takes minutes). Only beat checks whose
		// registration has actually succeeded; otherwise early ticks emit
		// thousands of spurious 404 "Unknown check ID" errors.
		if _, ok := w.registeredTTL.Load("service:" + r.ServiceID); !ok {
			continue
		}
		r := r
		sem <- struct{}{}
		wg.Add(1)
		go func() {
			defer wg.Done()
			defer func() { <-sem }()
			err := w.client.Agent().UpdateTTL("service:"+r.ServiceID, output, status)
			if err != nil {
				atomic.AddInt64(&w.st.TTLErr, 1)
				w.appendErr(fmt.Sprintf("ttl %s: %v", r.ServiceID, err))
			} else {
				atomic.AddInt64(&w.st.TTLOK, 1)
			}
		}()
	}
	wg.Wait()
	atomic.StoreInt64(&w.st.ElapsedMs, time.Since(t0).Milliseconds())
	return w.snapshot()
}

type churnReq struct {
	Fraction    float64 `json:"fraction"`
	KVUpdates   int     `json:"kv_updates"`
	Concurrency int     `json:"concurrency"`
}

func (w *workerState) runChurn(req churnReq) stats {
	t0 := time.Now()
	concurrency := req.Concurrency
	if concurrency < 1 {
		concurrency = 32
	}
	sem := make(chan struct{}, concurrency)
	var wg sync.WaitGroup
	frac := req.Fraction
	if frac <= 0 || frac > 1 {
		frac = 0.05
	}
	count := int(float64(len(w.services)) * frac)
	for i := 0; i < count; i++ {
		r := w.services[(i*7)%len(w.services)]
		sem <- struct{}{}
		wg.Add(1)
		go func() {
			defer wg.Done()
			defer func() { <-sem }()
			if err := w.client.Agent().ServiceDeregister(r.ServiceID); err != nil {
				atomic.AddInt64(&w.st.ServicesErr, 1)
				w.appendErr(fmt.Sprintf("churn dereg %s: %v", r.ServiceID, err))
				return
			}
			start := time.Now()
			err := w.registerService(r)
			w.regLat.add(time.Since(start).Milliseconds())
			if err != nil {
				atomic.AddInt64(&w.st.ServicesErr, 1)
				w.appendErr(fmt.Sprintf("churn reg %s: %v", r.ServiceID, err))
			} else {
				atomic.AddInt64(&w.st.ServicesOK, 1)
			}
		}()
	}
	for i := 0; i < req.KVUpdates && len(w.kv) > 0; i++ {
		r := w.kv[(i*13)%len(w.kv)]
		sem <- struct{}{}
		wg.Add(1)
		go func() {
			defer wg.Done()
			defer func() { <-sem }()
			start := time.Now()
			_, err := w.client.KV().Put(&api.KVPair{
				Key:   r.Key,
				Value: []byte(fmt.Sprintf("%s-churn-%d", r.Value, time.Now().UnixNano())),
			}, nil)
			w.kvLat.add(time.Since(start).Milliseconds())
			if err != nil {
				atomic.AddInt64(&w.st.KVErr, 1)
				w.appendErr(fmt.Sprintf("churn kv %s: %v", r.Key, err))
			} else {
				atomic.AddInt64(&w.st.KVOK, 1)
			}
		}()
	}
	wg.Wait()
	atomic.StoreInt64(&w.st.ElapsedMs, time.Since(t0).Milliseconds())
	return w.snapshot()
}

type watchReq struct {
	Limit int `json:"limit"`
}

func (w *workerState) startWatchers(req watchReq) int {
	w.stopWatchers()
	ctx, cancel := context.WithCancel(context.Background())
	w.mu.Lock()
	w.cancel = cancel
	w.mu.Unlock()

	limit := req.Limit
	started := 0
	startOne := func(r record) {
		started++
		atomic.AddInt64(&w.st.ActiveWatches, 1)
		go func() {
			defer atomic.AddInt64(&w.st.ActiveWatches, -1)
			w.watchLoop(ctx, r)
		}()
	}
	for _, r := range w.watchers {
		if limit > 0 && started >= limit {
			break
		}
		startOne(r)
	}
	// Dedicated wake-up latency watcher on the controller's probe key.
	startOne(record{Kind: "watcher", Type: "wake", Key: "scale/wake-probe"})
	return started
}

func (w *workerState) watchLoop(ctx context.Context, r record) {
	var last uint64
	for {
		select {
		case <-ctx.Done():
			return
		default:
		}
		opts := &api.QueryOptions{WaitIndex: last, WaitTime: 5 * time.Minute}
		opts = opts.WithContext(ctx)
		switch r.Type {
		case "kv", "wake":
			pair, meta, err := w.watchClient.KV().Get(r.Key, opts)
			if err != nil {
				if ctx.Err() != nil {
					return
				}
				atomic.AddInt64(&w.st.WatchErr, 1)
				w.appendErr(fmt.Sprintf("watch kv %s: %v", r.Key, err))
				select {
				case <-ctx.Done():
					return
				case <-time.After(time.Second):
				}
				continue
			}
			idx := meta.LastIndex
			if idx > 0 && last > 0 && idx < last {
				atomic.AddInt64(&w.st.IndexRegressions, 1)
			}
			if idx != last {
				last = idx
				atomic.AddInt64(&w.st.WatchEvents, 1)
			}
			if r.Type == "wake" && pair != nil {
				if ts, err := strconv.ParseInt(string(pair.Value), 10, 64); err == nil {
					lat := time.Now().UnixNano() - ts
					if lat >= 0 && lat < 60*time.Second.Nanoseconds() {
						w.wakeLat.add(lat / int64(time.Millisecond))
						atomic.AddInt64(&w.st.WakeEvents, 1)
					}
				}
			}
		case "service":
			_, meta, err := w.watchClient.Health().Service(r.Service, "", true, opts)
			if err != nil {
				if ctx.Err() != nil {
					return
				}
				atomic.AddInt64(&w.st.WatchErr, 1)
				w.appendErr(fmt.Sprintf("watch svc %s: %v", r.Service, err))
				select {
				case <-ctx.Done():
					return
				case <-time.After(time.Second):
				}
				continue
			}
			idx := meta.LastIndex
			if idx > 0 && last > 0 && idx < last {
				atomic.AddInt64(&w.st.IndexRegressions, 1)
			}
			if idx != last {
				last = idx
				atomic.AddInt64(&w.st.WatchEvents, 1)
			}
		default:
			return
		}
	}
}

func (w *workerState) stopWatchers() {
	w.mu.Lock()
	cancel := w.cancel
	w.cancel = nil
	w.mu.Unlock()
	if cancel != nil {
		cancel()
	}
}

func (w *workerState) teardown() stats {
	w.stopWatchers()
	t0 := time.Now()
	sem := make(chan struct{}, 64)
	var wg sync.WaitGroup
	for _, r := range w.services {
		r := r
		sem <- struct{}{}
		wg.Add(1)
		go func() {
			defer wg.Done()
			defer func() { <-sem }()
		if err := w.client.Agent().ServiceDeregister(r.ServiceID); err != nil {
			w.appendErr(fmt.Sprintf("teardown dereg %s: %v", r.ServiceID, err))
		}
		w.registeredTTL.Delete("service:" + r.ServiceID)
	}()
	}
	for _, r := range w.kv {
		r := r
		sem <- struct{}{}
		wg.Add(1)
		go func() {
			defer wg.Done()
			defer func() { <-sem }()
			if _, err := w.client.KV().Delete(r.Key, nil); err != nil {
				w.appendErr(fmt.Sprintf("teardown kv %s: %v", r.Key, err))
			}
		}()
	}
	_, _ = w.client.KV().Delete("scale/wake-probe", nil)
	wg.Wait()
	atomic.StoreInt64(&w.st.ElapsedMs, time.Since(t0).Milliseconds())
	return w.snapshot()
}

func (w *workerState) snapshot() stats {
	s := w.st
	p50, p95, p99, n, avg := w.regLat.percentiles()
	s.RegisterP50Ms, s.RegisterP95Ms, s.RegisterP99Ms, s.RegisterAvgMs = p50, p95, p99, avg
	_, _, kv99, _, _ := w.kvLat.percentiles()
	s.KVP99Ms = kv99
	wp50, wp95, wp99, wn, _ := w.wakeLat.percentiles()
	s.WakeP50Ms, s.WakeP95Ms, s.WakeP99Ms, s.WakeSamples = wp50, wp95, wp99, wn
	s.ActiveWatches = atomic.LoadInt64(&w.st.ActiveWatches)
	s.Errors = append([]string{}, s.Errors...)
	_ = n
	return s
}

func decode(r *http.Request, dst any) error {
	if r.Body == nil {
		return nil
	}
	defer r.Body.Close()
	body, err := io.ReadAll(r.Body)
	if err != nil || len(body) == 0 {
		return err
	}
	return json.Unmarshal(body, dst)
}

func (w *workerState) handler() http.Handler {
	mux := http.NewServeMux()
	mux.HandleFunc("/health", func(rw http.ResponseWriter, r *http.Request) {
		m := w.getMode()
		switch m.Mode {
		case "sick", "500":
			http.Error(rw, "sick", 500)
		case "503":
			http.Error(rw, "unavailable", 503)
		case "slow":
			if m.DelayMs > 0 {
				time.Sleep(time.Duration(m.DelayMs) * time.Millisecond)
			}
			_, _ = rw.Write([]byte("ok"))
		default:
			_, _ = rw.Write([]byte("ok"))
		}
	})
	mux.HandleFunc("/mode", func(rw http.ResponseWriter, r *http.Request) {
		if r.Method == http.MethodPost {
			var m probeMode
			if err := decode(r, &m); err != nil {
				http.Error(rw, err.Error(), 400)
				return
			}
			if m.Mode == "" {
				m.Mode = "ok"
			}
			w.setMode(m)
		}
		_ = json.NewEncoder(rw).Encode(w.getMode())
	})
	mux.HandleFunc("/ttl-mode", func(rw http.ResponseWriter, r *http.Request) {
		var req struct {
			Mode string `json:"mode"` // pass, fail, stop
		}
		if r.Method == http.MethodPost {
			if err := decode(r, &req); err != nil {
				http.Error(rw, err.Error(), 400)
				return
			}
			switch req.Mode {
			case "pass":
				w.ttlOn.Store(true)
				_ = json.NewEncoder(rw).Encode(w.ttlTick(false))
				return
			case "fail":
				w.ttlOn.Store(false)
				_ = json.NewEncoder(rw).Encode(w.ttlTick(true))
				return
			case "stop":
				w.ttlOn.Store(false)
			}
		}
		_ = json.NewEncoder(rw).Encode(map[string]any{"ttl_keepalive": w.ttlOn.Load()})
	})
	mux.HandleFunc("/ramp", func(rw http.ResponseWriter, r *http.Request) {
		var req rampReq
		if err := decode(r, &req); err != nil {
			http.Error(rw, err.Error(), 400)
			return
		}
		if len(w.services) == 0 && len(w.kv) == 0 {
			if err := w.loadManifest(envOr("MANIFEST", "/data/manifest.jsonl")); err != nil {
				http.Error(rw, err.Error(), 500)
				return
			}
		}
		_ = json.NewEncoder(rw).Encode(w.runRamp(req))
	})
	mux.HandleFunc("/ttl-tick", func(rw http.ResponseWriter, r *http.Request) {
		var req struct {
			Fail bool `json:"fail"`
		}
		_ = decode(r, &req)
		_ = json.NewEncoder(rw).Encode(w.ttlTick(req.Fail))
	})
	mux.HandleFunc("/churn", func(rw http.ResponseWriter, r *http.Request) {
		var req churnReq
		if err := decode(r, &req); err != nil {
			http.Error(rw, err.Error(), 400)
			return
		}
		_ = json.NewEncoder(rw).Encode(w.runChurn(req))
	})
	mux.HandleFunc("/watch-start", func(rw http.ResponseWriter, r *http.Request) {
		var req watchReq
		_ = decode(r, &req)
		_ = json.NewEncoder(rw).Encode(map[string]any{"watches": w.startWatchers(req)})
	})
	mux.HandleFunc("/watch-stop", func(rw http.ResponseWriter, r *http.Request) {
		w.stopWatchers()
		_ = json.NewEncoder(rw).Encode(map[string]any{"ok": true})
	})
	mux.HandleFunc("/teardown", func(rw http.ResponseWriter, r *http.Request) {
		_ = json.NewEncoder(rw).Encode(w.teardown())
	})
	mux.HandleFunc("/stats", func(rw http.ResponseWriter, r *http.Request) {
		_ = json.NewEncoder(rw).Encode(w.snapshot())
	})
	return mux
}

// probeServers hosts one TCP+HTTP listener per assigned probe port, toggling
// listener availability when mode switches to/from "down" (TCP connect failure).
type probeServer struct {
	port int
	addr string
	mux  http.Handler
	mu   sync.Mutex
	ln   net.Listener
	srv  *http.Server
}

func (p *probeServer) sync(down bool) {
	p.mu.Lock()
	defer p.mu.Unlock()
	if down {
		if p.ln != nil {
			_ = p.ln.Close()
			p.ln = nil
		}
		return
	}
	if p.ln != nil {
		return
	}
	ln, err := net.Listen("tcp", p.addr)
	if err != nil {
		return
	}
	p.ln = ln
	srv := &http.Server{Handler: p.mux}
	p.srv = srv
	go func() {
		_ = srv.Serve(ln)
	}()
}

func main() {
	conf := api.DefaultConfig()
	conf.Address = envOr("CONSUL_HTTP_ADDR", "127.0.0.1:8500")
	if tok := strings.TrimSpace(os.Getenv("CONSUL_HTTP_TOKEN")); tok != "" {
		conf.Token = tok
	}
	conf.HttpClient = &http.Client{Timeout: 120 * time.Second}
	client, err := api.NewClient(conf)
	if err != nil {
		panic(err)
	}
	// Blocking queries legitimately wait up to 5 minutes, so watchers use a
	// separate SDK client with no global HTTP timeout; cancellation is driven
	// by the watcher context.
	watchConf := api.DefaultConfig()
	watchConf.Address = conf.Address
	watchConf.Token = conf.Token
	watchConf.HttpClient = &http.Client{}
	watchClient, err := api.NewClient(watchConf)
	if err != nil {
		panic(err)
	}
	id := envInt("WORKER_ID", 0)
	workers := envInt("WORKERS", 10)
	base := envInt("PROBE_PORT_BASE", 21000)
	perWorker := envInt("PORTS_PER_WORKER", 100)

	w := &workerState{
		id:          id,
		workers:     workers,
		client:      client,
		watchClient: watchClient,
		st:          stats{Worker: id},
		probePort:   make([]int, 0, perWorker),
	}
	w.ttlOn.Store(true)
	if err := w.loadManifest(envOr("MANIFEST", "/data/manifest.jsonl")); err != nil {
		if !os.IsNotExist(err) {
			panic(err)
		}
	}

	handler := w.handler()
	ps := make([]*probeServer, 0, perWorker)
	for i := 0; i < perWorker; i++ {
		port := base + id*perWorker + i
		p := &probeServer{
			port: port,
			addr: fmt.Sprintf("0.0.0.0:%d", port),
			mux:  handler,
		}
		p.sync(false)
		ps = append(ps, p)
		w.probePort = append(w.probePort, port)
	}
	go func() {
		for range modeChange {
			down := w.getMode().Mode == "down"
			for _, p := range ps {
				p.sync(down)
			}
		}
	}()

	// Periodic TTL keepalive while /ttl-mode is pass.
	go func() {
		ticker := time.NewTicker(time.Duration(envInt("TTL_KEEPALIVE_SEC", 10)) * time.Second)
		for range ticker.C {
			if w.ttlOn.Load() {
				w.ttlTick(false)
			}
		}
	}()

	addr := fmt.Sprintf("0.0.0.0:%d", envInt("LISTEN_PORT", 19999))
	fmt.Printf("consul-scale-worker id=%d services=%d kv=%d watchers=%d ttl=%d control=%s\n",
		id, len(w.services), len(w.kv), len(w.watchers), len(w.ttl), addr)
	if err := http.ListenAndServe(addr, handler); err != nil {
		panic(err)
	}
}
