// nacos-scale-cli is the worker-side command-line client for the 50K static
// scale harness. It uses the official nacos-sdk-go v2.3.6 against batata (or
// upstream Nacos) with default auth enabled, and doubles as the TCP/HTTP probe
// echo listener for persistent active health checks.
package main

import (
	"bufio"
	"encoding/json"
	"flag"
	"fmt"
	"io"
	"net"
	"net/http"
	"net/url"
	"os"
	"os/signal"
	"sort"
	"strconv"
	"strings"
	"sync"
	"sync/atomic"
	"syscall"
	"time"

	"github.com/nacos-group/nacos-sdk-go/v2/clients"
	"github.com/nacos-group/nacos-sdk-go/v2/clients/naming_client"
	"github.com/nacos-group/nacos-sdk-go/v2/common/constant"
	"github.com/nacos-group/nacos-sdk-go/v2/model"
	"github.com/nacos-group/nacos-sdk-go/v2/vo"
)

type record struct {
	Index     int    `json:"index"`
	Service   string `json:"service"`
	Group     string `json:"group"`
	Namespace string `json:"namespace"`
	Cluster   string `json:"cluster"`
	IP        string `json:"ip"`
	Port      uint64 `json:"port"`
	Ephemeral bool   `json:"ephemeral"`
	Worker    int    `json:"worker"`
}

type summary struct {
	Shard          int      `json:"shard"`
	PersistentOK   int64    `json:"persistent_ok"`
	PersistentErr  int64    `json:"persistent_err"`
	EphemeralOK    int64    `json:"ephemeral_ok"`
	EphemeralErr   int64    `json:"ephemeral_err"`
	EphemeralBatch int64    `json:"ephemeral_batches"`
	ChurnEvents    int64    `json:"churn_events"`
	ElapsedMs      int64    `json:"elapsed_ms"`
	P50Ms          int64    `json:"p50_ms"`
	P95Ms          int64    `json:"p95_ms"`
	P99Ms          int64    `json:"p99_ms"`
	Errors         []string `json:"errors"`
}

type latency struct {
	mu sync.Mutex
	xs []int64
}

func (l *latency) add(ms int64) {
	l.mu.Lock()
	l.xs = append(l.xs, ms)
	l.mu.Unlock()
}

func (l *latency) percentiles() (int64, int64, int64) {
	l.mu.Lock()
	defer l.mu.Unlock()
	if len(l.xs) == 0 {
		return 0, 0, 0
	}
	sort.Slice(l.xs, func(i, j int) bool { return l.xs[i] < l.xs[j] })
	at := func(p float64) int64 {
		idx := int(float64(len(l.xs)-1) * p)
		return l.xs[idx]
	}
	return at(0.50), at(0.95), at(0.99)
}

func envOr(key, fallback string) string {
	if v := strings.TrimSpace(os.Getenv(key)); v != "" {
		return v
	}
	return fallback
}

func splitPorts(spec string) ([]int, error) {
	var out []int
	for _, part := range strings.Split(spec, ",") {
		part = strings.TrimSpace(part)
		if part == "" {
			continue
		}
		lo, hi := 0, 0
		if strings.Contains(part, "-") {
			bounds := strings.SplitN(part, "-", 2)
			a, err := strconv.Atoi(strings.TrimSpace(bounds[0]))
			if err != nil {
				return nil, err
			}
			b, err := strconv.Atoi(strings.TrimSpace(bounds[1]))
			if err != nil {
				return nil, err
			}
			lo, hi = a, b
		} else {
			p, err := strconv.Atoi(part)
			if err != nil {
				return nil, err
			}
			lo, hi = p, p
		}
		for p := lo; p <= hi; p++ {
			out = append(out, p)
		}
	}
	return out, nil
}

func loadManifest(path string, shard int) ([]record, error) {
	f, err := os.Open(path)
	if err != nil {
		return nil, err
	}
	defer f.Close()
	var out []record
	br := bufio.NewScanner(f)
	br.Buffer(make([]byte, 65536), 1024*1024)
	for br.Scan() {
		line := strings.TrimSpace(br.Text())
		if line == "" {
			continue
		}
		var r record
		if err := json.Unmarshal([]byte(line), &r); err != nil {
			return nil, fmt.Errorf("bad manifest line: %w", err)
		}
		if shard < 0 || r.Worker == shard {
			out = append(out, r)
		}
	}
	return out, br.Err()
}

func newNamingClient() (naming_client.INamingClient, error) {
	var servers []constant.ServerConfig
	for _, entry := range strings.Split(envOr("NACOS_SERVER", "batata-node1:8848"), ",") {
		host, portText, err := net.SplitHostPort(strings.TrimSpace(entry))
		if err != nil {
			return nil, fmt.Errorf("bad NACOS_SERVER %q: %w", entry, err)
		}
		port, err := strconv.ParseUint(portText, 10, 64)
		if err != nil {
			return nil, err
		}
		servers = append(servers, constant.ServerConfig{
			IpAddr:      host,
			Port:        port,
			GrpcPort:    port + uint64(constant.RpcPortOffset),
			Scheme:      "http",
			ContextPath: "/nacos",
		})
	}
	cfg := constant.ClientConfig{
		TimeoutMs:           10000,
		NamespaceId:         envOr("NACOS_NAMESPACE", "public"),
		Username:            envOr("NACOS_USERNAME", "nacos"),
		Password:            envOr("NACOS_PASSWORD", "nacos"),
		NotLoadCacheAtStart: true,
		DisableUseSnapShot:  true,
		CacheDir:            envOr("SCALE_STATE_DIR", "/tmp/scale-state") + "/cache",
		LogDir:              envOr("SCALE_STATE_DIR", "/tmp/scale-state") + "/log",
		LogLevel:            envOr("NACOS_LOG_LEVEL", "error"),
	}
	return clients.NewNamingClient(vo.NacosClientParam{
		ClientConfig:  &cfg,
		ServerConfigs: servers,
	})
}

func retry(attempts int, fn func() error) error {
	var err error
	for i := 0; i < attempts; i++ {
		if err = fn(); err == nil {
			return nil
		}
		time.Sleep(time.Duration(200*(i+1)) * time.Millisecond)
	}
	return err
}

// persistentHTTP covers the v2 HTTP naming API for persistent instances.
// nacos-sdk-go v2.3.6 sends ephemeral=false via legacy /v1/ns/instance, which
// Nacos 3.x (and batata) no longer serve; /v2/ns/instance is the supported
// wire API on both batata and upstream Nacos 3.3.1.
type persistentHTTP struct {
	endpoint string
	token    string
	client   *http.Client
}

func serverEntries() []string {
	raw := envOr("NACOS_SERVER", "batata-node1:8848")
	parts := strings.Split(raw, ",")
	out := make([]string, 0, len(parts))
	for _, p := range parts {
		if p = strings.TrimSpace(p); p != "" {
			out = append(out, p)
		}
	}
	return out
}

func newPersistentHTTP() (*persistentHTTP, error) {
	cl := &http.Client{Timeout: 10 * time.Second}
	form := url.Values{
		"username": {envOr("NACOS_USERNAME", "nacos")},
		"password": {envOr("NACOS_PASSWORD", "nacos")},
	}
	var lastErr error
	for _, host := range serverEntries() {
		req, err := http.NewRequest("POST", "http://"+host+"/nacos/v1/auth/users/login",
			strings.NewReader(form.Encode()))
		if err != nil {
			return nil, err
		}
		req.Header.Set("Content-Type", "application/x-www-form-urlencoded")
		resp, err := cl.Do(req)
		if err != nil {
			lastErr = err
			continue
		}
		body, _ := io.ReadAll(resp.Body)
		resp.Body.Close()
		if resp.StatusCode != 200 {
			lastErr = fmt.Errorf("login on %s returned %d: %s", host, resp.StatusCode, strings.TrimSpace(string(body)))
			continue
		}
		var out struct {
			AccessToken string `json:"accessToken"`
		}
		if err := json.Unmarshal(body, &out); err != nil || out.AccessToken == "" {
			lastErr = fmt.Errorf("login on %s returned no accessToken", host)
			continue
		}
		return &persistentHTTP{endpoint: "http://" + host, token: out.AccessToken, client: cl}, nil
	}
	if lastErr == nil {
		lastErr = fmt.Errorf("no servers configured")
	}
	return nil, lastErr
}

func (c *persistentHTTP) instance(method string, r record) error {
	form := url.Values{
		"namespaceId": {r.Namespace},
		"groupName":   {r.Group},
		"serviceName": {r.Service},
		"clusterName": {r.Cluster},
		"ip":          {r.IP},
		"port":        {strconv.FormatUint(r.Port, 10)},
		"ephemeral":   {"false"},
	}
	if method == "POST" {
		form.Set("healthy", "true")
		form.Set("enabled", "true")
		form.Set("weight", "1")
	}
	// Both batata and upstream Nacos 3.3.1 serve /v3/admin/ns/instance for
	// persistent registration (upstream 3.3.1 does not serve /v2/ns/instance).
	// Auth reads accessToken from the query string or header, not the POST body.
	target := c.endpoint + "/nacos/v3/admin/ns/instance?accessToken=" + url.QueryEscape(c.token)
	if method == "POST" {
		req, err := http.NewRequest("POST", target, strings.NewReader(form.Encode()))
		if err != nil {
			return err
		}
		req.Header.Set("Content-Type", "application/x-www-form-urlencoded")
		resp, err := c.client.Do(req)
		if err != nil {
			return err
		}
		body, _ := io.ReadAll(resp.Body)
		resp.Body.Close()
		if resp.StatusCode != 200 {
			return fmt.Errorf("v2 register %s:%d returned %d: %s", r.IP, r.Port, resp.StatusCode, strings.TrimSpace(string(body)))
		}
		var out struct {
			Code int `json:"code"`
		}
		if err := json.Unmarshal(body, &out); err != nil || out.Code != 0 {
			return fmt.Errorf("v2 register %s:%d rejected: %s", r.IP, r.Port, strings.TrimSpace(string(body)))
		}
		return nil
	}
	req, err := http.NewRequest("DELETE", target+"&"+form.Encode(), nil)
	if err != nil {
		return err
	}
	resp, err := c.client.Do(req)
	if err != nil {
		return err
	}
	body, _ := io.ReadAll(resp.Body)
	resp.Body.Close()
	if resp.StatusCode != 200 {
		return fmt.Errorf("v2 deregister %s:%d returned %d: %s", r.IP, r.Port, resp.StatusCode, strings.TrimSpace(string(body)))
	}
	var out struct {
		Code int `json:"code"`
	}
	if err := json.Unmarshal(body, &out); err != nil || out.Code != 0 {
		return fmt.Errorf("v2 deregister %s:%d rejected: %s", r.IP, r.Port, strings.TrimSpace(string(body)))
	}
	return nil
}

// ---------------------------------------------------------------------------
// probe-echo: 100 TCP/HTTP listener ports + local HTTP control endpoint
// ---------------------------------------------------------------------------

func runProbeEcho(args []string) error {
	fs := flag.NewFlagSet("probe-echo", flag.ExitOnError)
	portsSpec := fs.String("ports", "20000-20099", "comma-separated ports or start-end ranges")
	initial := fs.String("state", "healthy", "healthy or sick")
	ctlPort := fs.Int("ctl-port", 19999, "local HTTP control port")
	_ = fs.Parse(args)

	ports, err := splitPorts(*portsSpec)
	if err != nil {
		return err
	}
	var sick sync.Map
	var modes sync.Map
	var listeners sync.Map
	var accepts, httpOK, httpSick, tcpChecks atomic.Int64
	var slowDelayMs atomic.Int64
	slowDelayMs.Store(3000)

	// Closing the listener on --sick produces real connection-refused failures
	// for TCP probes (upstream `TcpHealthCheckProcessor` fails immediately on
	// ECONNREFUSED), and 503 for HTTP probes. --heal reopens the listener.
	stopListener := func(p int) {
		if v, ok := listeners.LoadAndDelete(p); ok {
			_ = v.(net.Listener).Close()
		}
	}
	startListener := func(p int) error {
		ln, err := net.Listen("tcp", fmt.Sprintf("0.0.0.0:%d", p))
		if err != nil {
			return fmt.Errorf("listen :%d: %w", p, err)
		}
		listeners.Store(p, ln)
		go func(ln net.Listener, port int) {
			for {
				c, err := ln.Accept()
				if err != nil {
					return
				}
				accepts.Add(1)
				go func(c net.Conn, port int) {
					defer c.Close()
					c.SetReadDeadline(time.Now().Add(500 * time.Millisecond))
					buf := make([]byte, 4096)
					n, _ := c.Read(buf)
					line := ""
					if n > 0 {
						line = strings.SplitN(strings.TrimSpace(string(buf[:n])), "\n", 2)[0]
					}
					if !strings.HasPrefix(line, "GET ") {
						tcpChecks.Add(1)
						return
					}
					modeAny, _ := modes.Load(port)
					mode, _ := modeAny.(string)
					if mode == "" {
						isSickAny, _ := sick.Load(port)
						isSick, _ := isSickAny.(bool)
						if isSick {
							mode = "down"
						}
					}
					switch {
					case mode == "503" || strings.Contains(line, " /sick"):
						httpSick.Add(1)
						c.Write([]byte("HTTP/1.1 503 Service Unavailable\r\nContent-Length: 2\r\nConnection: close\r\n\r\nno"))
					case mode == "500":
						httpSick.Add(1)
						c.Write([]byte("HTTP/1.1 500 Internal Server Error\r\nContent-Length: 2\r\nConnection: close\r\n\r\nno"))
					case mode == "slow":
						time.Sleep(time.Duration(slowDelayMs.Load()) * time.Millisecond)
						httpOK.Add(1)
						c.Write([]byte("HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok"))
					default:
						httpOK.Add(1)
						c.Write([]byte("HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok"))
					}
				}(c, port)
			}
		}(ln, p)
		return nil
	}

	apply := func(spec string, value bool) (int, error) {
		ps, err := splitPorts(spec)
		if err != nil {
			return 0, err
		}
		for _, p := range ps {
			if _, ok := sick.Load(p); !ok {
				continue
			}
			sick.Store(p, value)
			if value {
				modes.Store(p, "down")
				stopListener(p)
			} else {
				modes.Store(p, "ok")
				if err := startListener(p); err != nil {
					return 0, err
				}
			}
		}
		return len(ps), nil
	}
	applyMode := func(spec, mode string, delayMs int64) (int, error) {
		switch mode {
		case "ok", "503", "500", "slow", "down":
		default:
			return 0, fmt.Errorf("unknown mode %q", mode)
		}
		if delayMs > 0 {
			slowDelayMs.Store(delayMs)
		}
		ps, err := splitPorts(spec)
		if err != nil {
			return 0, err
		}
		applied := 0
		for _, p := range ps {
			if _, ok := sick.Load(p); !ok {
				continue
			}
			modes.Store(p, mode)
			if mode == "down" {
				sick.Store(p, true)
				stopListener(p)
			} else {
				sick.Store(p, false)
				stopListener(p)
				if err := startListener(p); err != nil {
					return 0, err
				}
			}
			applied++
		}
		return applied, nil
	}

	mux := http.NewServeMux()
	mux.HandleFunc("/healthz", func(w http.ResponseWriter, r *http.Request) {
		w.Write([]byte("ok"))
	})
	mux.HandleFunc("/sick", func(w http.ResponseWriter, r *http.Request) {
		n, err := apply(r.URL.Query().Get("ports"), true)
		if err != nil {
			http.Error(w, err.Error(), 400)
			return
		}
		fmt.Fprintf(w, "sick=%d\n", n)
	})
	mux.HandleFunc("/heal", func(w http.ResponseWriter, r *http.Request) {
		n, err := apply(r.URL.Query().Get("ports"), false)
		if err != nil {
			http.Error(w, err.Error(), 400)
			return
		}
		fmt.Fprintf(w, "heal=%d\n", n)
	})
	mux.HandleFunc("/mode", func(w http.ResponseWriter, r *http.Request) {
		q := r.URL.Query()
		delay := int64(3000)
		if v := q.Get("delay_ms"); v != "" {
			if parsed, err := strconv.ParseInt(v, 10, 64); err == nil && parsed > 0 {
				delay = parsed
			}
		}
		n, err := applyMode(q.Get("ports"), q.Get("mode"), delay)
		if err != nil {
			http.Error(w, err.Error(), 400)
			return
		}
		fmt.Fprintf(w, "mode=%s ports=%d\n", q.Get("mode"), n)
	})
	mux.HandleFunc("/stats", func(w http.ResponseWriter, r *http.Request) {
		json.NewEncoder(w).Encode(map[string]any{
			"ports": len(ports), "accepts": accepts.Load(),
			"http_ok": httpOK.Load(), "http_sick": httpSick.Load(),
			"tcp_checks": tcpChecks.Load(),
		})
	})
	ctl, err := net.Listen("tcp", fmt.Sprintf("127.0.0.1:%d", *ctlPort))
	if err != nil {
		return err
	}
	go http.Serve(ctl, mux)

	for _, p := range ports {
		isSick := *initial == "sick"
		sick.Store(p, isSick)
		if !isSick {
			if err := startListener(p); err != nil {
				return err
			}
		}
	}
	fmt.Printf("probe-echo ready: %d ports, ctl=127.0.0.1:%d\n", len(ports), *ctlPort)
	sig := make(chan os.Signal, 1)
	signal.Notify(sig, syscall.SIGINT, syscall.SIGTERM)
	<-sig
	ctl.Close()
	listeners.Range(func(_, v any) bool {
		_ = v.(net.Listener).Close()
		return true
	})
	return nil
}

func runCtl(args []string) error {
	fs := flag.NewFlagSet("ctl", flag.ExitOnError)
	sickSpec := fs.String("sick", "", "ports to mark sick")
	healSpec := fs.String("heal", "", "ports to mark healthy")
	modeSpec := fs.String("mode", "", "probe echo mode: ok|503|500|slow|down")
	portsSpec := fs.String("ports", "", "ports for --mode")
	delayMs := fs.Int("delay-ms", 3000, "response delay for --mode slow")
	ctlPort := fs.Int("ctl-port", 19999, "local HTTP control port")
	_ = fs.Parse(args)
	base := fmt.Sprintf("http://127.0.0.1:%d", *ctlPort)
	client := &http.Client{Timeout: 15 * time.Second}
	if *sickSpec != "" {
		resp, err := client.Post(base+"/sick?ports="+*sickSpec, "", nil)
		if err != nil {
			return err
		}
		defer resp.Body.Close()
		body, _ := io.ReadAll(resp.Body)
		fmt.Print(string(body))
	}
	if *modeSpec != "" {
		resp, err := client.Post(fmt.Sprintf("%s/mode?ports=%s&mode=%s&delay_ms=%d",
			base, *portsSpec, *modeSpec, *delayMs), "", nil)
		if err != nil {
			return err
		}
		defer resp.Body.Close()
		body, _ := io.ReadAll(resp.Body)
		fmt.Print(string(body))
	}
	if *healSpec != "" {
		resp, err := client.Post(base+"/heal?ports="+*healSpec, "", nil)
		if err != nil {
			return err
		}
		defer resp.Body.Close()
		body, _ := io.ReadAll(resp.Body)
		fmt.Print(string(body))
	}
	resp, err := client.Get(base + "/stats")
	if err != nil {
		return err
	}
	defer resp.Body.Close()
	io.Copy(os.Stdout, resp.Body)
	return nil
}

// ---------------------------------------------------------------------------
// register / deregister
// ---------------------------------------------------------------------------

type pacer struct {
	interval time.Duration
	mu       sync.Mutex
	next     time.Time
}

func newPacer(rate int) *pacer {
	if rate <= 0 {
		return &pacer{}
	}
	return &pacer{interval: time.Second / time.Duration(rate), next: time.Now()}
}

func (p *pacer) wait() {
	if p.interval <= 0 {
		return
	}
	p.mu.Lock()
	now := time.Now()
	if p.next.Before(now) {
		p.next = now
	}
	t := p.next
	p.next = p.next.Add(p.interval)
	p.mu.Unlock()
	if d := time.Until(t); d > 0 {
		time.Sleep(d)
	}
}

func appendErr(errs *[]string, mu *sync.Mutex, msg string) {
	mu.Lock()
	if len(*errs) < 20 {
		*errs = append(*errs, msg)
	}
	mu.Unlock()
}

func doRegister(client naming_client.INamingClient, pHttp *persistentHTTP,
	manifest string, shard, concurrency, rate, batchSize int) (summary, error) {
	recs, err := loadManifest(manifest, shard)
	if err != nil {
		return summary{}, err
	}

	var persistent []record
	ephemeralByService := map[string][]record{}
	for _, r := range recs {
		if r.Ephemeral {
			k := r.Namespace + "|" + r.Group + "|" + r.Service
			ephemeralByService[k] = append(ephemeralByService[k], r)
		} else {
			persistent = append(persistent, r)
		}
	}
	type batch struct {
		service, group, namespace string
		items                     []record
	}
	var batches []batch
	for _, rs := range ephemeralByService {
		for start := 0; start < len(rs); start += batchSize {
			end := start + batchSize
			if end > len(rs) {
				end = len(rs)
			}
			batches = append(batches, batch{
				service: rs[start].Service, group: rs[start].Group,
				namespace: rs[start].Namespace, items: rs[start:end],
			})
		}
	}

	s := summary{Shard: shard}
	var errMu sync.Mutex
	var lat latency
	p := newPacer(rate)
	start := time.Now()

	type job struct {
		persistent bool
		count      int
		fn         func() error
	}
	doTask := func(t job) {
		p.wait()
		t0 := time.Now()
		err := retry(8, t.fn)
		lat.add(time.Since(t0).Milliseconds())
		if err != nil {
			appendErr(&s.Errors, &errMu, err.Error())
			if t.persistent {
				atomic.AddInt64(&s.PersistentErr, int64(t.count))
			} else {
				atomic.AddInt64(&s.EphemeralErr, int64(t.count))
			}
			return
		}
		if t.persistent {
			atomic.AddInt64(&s.PersistentOK, int64(t.count))
		} else {
			atomic.AddInt64(&s.EphemeralOK, int64(t.count))
			atomic.AddInt64(&s.EphemeralBatch, 1)
		}
	}

	runPool := func(n int, produce func(ch chan<- job)) {
		ch := make(chan job, n*4)
		var wg sync.WaitGroup
		for i := 0; i < n; i++ {
			wg.Add(1)
			go func() {
				defer wg.Done()
				for t := range ch {
					doTask(t)
				}
			}()
		}
		produce(ch)
		close(ch)
		wg.Wait()
	}

	runPool(concurrency, func(ch chan<- job) {
		for _, r := range persistent {
			r := r
			ch <- job{persistent: true, count: 1, fn: func() error {
				return pHttp.instance("POST", r)
			}}
		}
		for _, b := range batches {
			b := b
			ch <- job{count: len(b.items), fn: func() error {
				items := make([]vo.RegisterInstanceParam, 0, len(b.items))
				for _, r := range b.items {
					items = append(items, vo.RegisterInstanceParam{
						Ip: r.IP, Port: r.Port, ServiceName: r.Service,
						GroupName: r.Group, ClusterName: r.Cluster,
						Weight: 1.0, Enable: true, Healthy: true,
						Ephemeral: true,
					})
				}
				ok, err := client.BatchRegisterInstance(vo.BatchRegisterInstanceParam{
					ServiceName: b.service, GroupName: b.group, Instances: items,
				})
				if err == nil && !ok {
					err = fmt.Errorf("batch register returned ok=false for %s", b.service)
				}
				return err
			}}
		}
	})
	s.ElapsedMs = time.Since(start).Milliseconds()
	s.P50Ms, s.P95Ms, s.P99Ms = lat.percentiles()
	return s, nil
}

// runRegister is the one-shot CLI mode: it creates a client, performs the
// registrations and closes the client on exit. Ephemeral instances published
// through gRPC are removed on disconnect (upstream Nacos behavior), so this
// mode is only suitable for persistent-only runs. Use `agent` for mixed runs.
func runRegister(args []string) error {
	fs := flag.NewFlagSet("register", flag.ExitOnError)
	manifest := fs.String("manifest", "/data/manifest.jsonl", "manifest path")
	shard := fs.Int("shard", -1, "worker shard id (-1 = all)")
	concurrency := fs.Int("concurrency", 64, "worker goroutines")
	rate := fs.Int("rate", 0, "aggregate ops/sec (0 = unlimited)")
	batchSize := fs.Int("batch-size", 100, "ephemeral batch size")
	_ = fs.Parse(args)

	client, err := newNamingClient()
	if err != nil {
		return err
	}
	defer client.CloseClient()
	pHttp, err := newPersistentHTTP()
	if err != nil {
		return err
	}
	s, err := doRegister(client, pHttp, *manifest, *shard, *concurrency, *rate, *batchSize)
	if err != nil {
		return err
	}
	return json.NewEncoder(os.Stdout).Encode(s)
}

func doDeregister(client naming_client.INamingClient, pHttp *persistentHTTP,
	manifest string, shard, concurrency, rate int) (summary, error) {
	recs, err := loadManifest(manifest, shard)
	if err != nil {
		return summary{}, err
	}

	s := summary{Shard: shard}
	var errMu sync.Mutex
	var lat latency
	p := newPacer(rate)
	start := time.Now()
	ch := make(chan record, concurrency*4)
	var wg sync.WaitGroup
	for i := 0; i < concurrency; i++ {
		wg.Add(1)
		go func() {
			defer wg.Done()
			for r := range ch {
				p.wait()
				t0 := time.Now()
				err := retry(8, func() error {
					if !r.Ephemeral {
						return pHttp.instance("DELETE", r)
					}
					ok, err := client.DeregisterInstance(vo.DeregisterInstanceParam{
						Ip: r.IP, Port: r.Port, ServiceName: r.Service,
						GroupName: r.Group, Cluster: r.Cluster, Ephemeral: true,
					})
					if err == nil && !ok {
						err = fmt.Errorf("deregister returned ok=false for %s:%d", r.IP, r.Port)
					}
					return err
				})
				lat.add(time.Since(t0).Milliseconds())
				if err != nil {
					appendErr(&s.Errors, &errMu, err.Error())
					if r.Ephemeral {
						atomic.AddInt64(&s.EphemeralErr, 1)
					} else {
						atomic.AddInt64(&s.PersistentErr, 1)
					}
				} else if r.Ephemeral {
					atomic.AddInt64(&s.EphemeralOK, 1)
				} else {
					atomic.AddInt64(&s.PersistentOK, 1)
				}
			}
		}()
	}
	for _, r := range recs {
		ch <- r
	}
	close(ch)
	wg.Wait()
	s.ElapsedMs = time.Since(start).Milliseconds()
	s.P50Ms, s.P95Ms, s.P99Ms = lat.percentiles()
	return s, nil
}

func runDeregister(args []string) error {
	fs := flag.NewFlagSet("deregister", flag.ExitOnError)
	manifest := fs.String("manifest", "/data/manifest.jsonl", "manifest path")
	shard := fs.Int("shard", -1, "worker shard id (-1 = all)")
	concurrency := fs.Int("concurrency", 64, "worker goroutines")
	rate := fs.Int("rate", 0, "aggregate ops/sec (0 = unlimited)")
	_ = fs.Parse(args)

	client, err := newNamingClient()
	if err != nil {
		return err
	}
	defer client.CloseClient()
	pHttp, err := newPersistentHTTP()
	if err != nil {
		return err
	}
	s, err := doDeregister(client, pHttp, *manifest, *shard, *concurrency, *rate)
	if err != nil {
		return err
	}
	return json.NewEncoder(os.Stdout).Encode(s)
}

// churnEvent is one deterministic event from the external controller's
// N3 dynamic-churn stream. Indices refer to global manifest record indices;
// the controller emits a per-worker file so every index belongs to this shard.
type churnEvent struct {
	Op      string `json:"op"`
	Index   int    `json:"index"`
	Service string `json:"service"`
	Group   string `json:"group"`
	Indices []int  `json:"indices"`
}

func registerRecord(client naming_client.INamingClient, pHttp *persistentHTTP, r record) error {
	if !r.Ephemeral {
		return pHttp.instance("POST", r)
	}
	ok, err := client.RegisterInstance(vo.RegisterInstanceParam{
		Ip: r.IP, Port: r.Port, ServiceName: r.Service,
		GroupName: r.Group, ClusterName: r.Cluster,
		Weight: 1.0, Enable: true, Healthy: true, Ephemeral: true,
	})
	if err == nil && !ok {
		err = fmt.Errorf("register returned ok=false for %s:%d", r.IP, r.Port)
	}
	return err
}

func deregisterRecord(client naming_client.INamingClient, pHttp *persistentHTTP, r record) error {
	if !r.Ephemeral {
		return pHttp.instance("DELETE", r)
	}
	ok, err := client.DeregisterInstance(vo.DeregisterInstanceParam{
		Ip: r.IP, Port: r.Port, ServiceName: r.Service,
		GroupName: r.Group, Cluster: r.Cluster, Ephemeral: true,
	})
	if err == nil && !ok {
		err = fmt.Errorf("deregister returned ok=false for %s:%d", r.IP, r.Port)
	}
	return err
}

// doChurn executes a per-worker deterministic event stream in order so that
// overlapping batch replacements and single-instance flips stay causally
// consistent with the controller's expected-instance model.
func doChurn(client naming_client.INamingClient, pHttp *persistentHTTP,
	manifest string, shard, rate int, churnPath string) (summary, error) {
	recs, err := loadManifest(manifest, shard)
	if err != nil {
		return summary{}, err
	}
	byIndex := make(map[int]record, len(recs))
	for _, r := range recs {
		byIndex[r.Index] = r
	}
	f, err := os.Open(churnPath)
	if err != nil {
		return summary{}, err
	}
	defer f.Close()

	s := summary{Shard: shard}
	var errMu sync.Mutex
	var lat latency
	p := newPacer(rate)
	start := time.Now()
	scanner := bufio.NewScanner(f)
	scanner.Buffer(make([]byte, 65536), 4*1024*1024)
	for scanner.Scan() {
		line := strings.TrimSpace(scanner.Text())
		if line == "" {
			continue
		}
		var ev churnEvent
		if err := json.Unmarshal([]byte(line), &ev); err != nil {
			return s, fmt.Errorf("bad churn event: %w", err)
		}
		s.ChurnEvents++
		var count int64
		var ephemeral bool
		p.wait()
		t0 := time.Now()
		err := retry(8, func() error {
			switch ev.Op {
			case "reg", "dereg":
				r, ok := byIndex[ev.Index]
				if !ok {
					return fmt.Errorf("%s index %d not in shard %d", ev.Op, ev.Index, shard)
				}
				ephemeral = r.Ephemeral
				count = 1
				if ev.Op == "reg" {
					return registerRecord(client, pHttp, r)
				}
				return deregisterRecord(client, pHttp, r)
			case "batch-replace":
				ephemeral = true
				items := make([]vo.RegisterInstanceParam, 0, len(ev.Indices))
				for _, idx := range ev.Indices {
					r, ok := byIndex[idx]
					if !ok {
						return fmt.Errorf("batch-replace index %d not in shard %d", idx, shard)
					}
					items = append(items, vo.RegisterInstanceParam{
						Ip: r.IP, Port: r.Port, ServiceName: r.Service,
						GroupName: r.Group, ClusterName: r.Cluster,
						Weight: 1.0, Enable: true, Healthy: true, Ephemeral: true,
					})
				}
				if len(items) == 0 {
					return fmt.Errorf("batch-replace has empty target set")
				}
				ok, err := client.BatchRegisterInstance(vo.BatchRegisterInstanceParam{
					ServiceName: ev.Service, GroupName: ev.Group, Instances: items,
				})
				if err == nil && !ok {
					err = fmt.Errorf("batch-replace returned ok=false for %s", ev.Service)
				}
				count = int64(len(items))
				return err
			default:
				return fmt.Errorf("unknown churn op %q", ev.Op)
			}
		})
		lat.add(time.Since(t0).Milliseconds())
		if err != nil {
			appendErr(&s.Errors, &errMu, err.Error())
			if ephemeral {
				atomic.AddInt64(&s.EphemeralErr, count)
			} else {
				atomic.AddInt64(&s.PersistentErr, count)
			}
		} else if ephemeral {
			atomic.AddInt64(&s.EphemeralOK, count)
			if ev.Op == "batch-replace" {
				atomic.AddInt64(&s.EphemeralBatch, 1)
			}
		} else {
			atomic.AddInt64(&s.PersistentOK, count)
		}
	}
	if err := scanner.Err(); err != nil {
		return s, err
	}
	s.ElapsedMs = time.Since(start).Milliseconds()
	s.P50Ms, s.P95Ms, s.P99Ms = lat.percentiles()
	return s, nil
}

// runAgent keeps one long-lived Nacos client per worker container. The external
// controller drives register/deregister over a local control HTTP port, so
// gRPC connections and client heartbeats stay alive across phases. Upstream
// Nacos (and batata) remove gRPC-registered ephemeral instances as soon as the
// owning connection closes, so one-shot CLI registrations cannot represent a
// steady-state 50K deployment.
func runAgent(args []string) error {
	fs := flag.NewFlagSet("agent", flag.ExitOnError)
	shard := fs.Int("shard", 0, "worker shard id")
	port := fs.Int("port", 19998, "local agent control port")
	defaultManifest := fs.String("manifest", "/data/manifest.jsonl", "default manifest path")
	_ = fs.Parse(args)

	client, err := newNamingClient()
	if err != nil {
		return err
	}
	pHttp, err := newPersistentHTTP()
	if err != nil {
		client.CloseClient()
		return err
	}
	cfg, err := newConfigAgent(*shard)
	if err != nil {
		client.CloseClient()
		return err
	}

	var opMu sync.Mutex
	mux := http.NewServeMux()
	intParam := func(q url.Values, key string, def int) int {
		v := strings.TrimSpace(q.Get(key))
		if v == "" {
			return def
		}
		n, err := strconv.Atoi(v)
		if err != nil {
			return def
		}
		return n
	}
	mux.HandleFunc("/healthz", func(w http.ResponseWriter, r *http.Request) {
		w.Write([]byte("ok"))
	})
	mux.HandleFunc("/register", func(w http.ResponseWriter, r *http.Request) {
		q := r.URL.Query()
		manifest := q.Get("manifest")
		if manifest == "" {
			manifest = *defaultManifest
		}
		opMu.Lock()
		s, err := doRegister(client, pHttp, manifest, *shard,
			intParam(q, "concurrency", 64), intParam(q, "rate", 0), intParam(q, "batch-size", 100))
		opMu.Unlock()
		if err != nil {
			http.Error(w, err.Error(), 500)
			return
		}
		json.NewEncoder(w).Encode(s)
	})
	mux.HandleFunc("/deregister", func(w http.ResponseWriter, r *http.Request) {
		q := r.URL.Query()
		manifest := q.Get("manifest")
		if manifest == "" {
			manifest = *defaultManifest
		}
		opMu.Lock()
		s, err := doDeregister(client, pHttp, manifest, *shard,
			intParam(q, "concurrency", 64), intParam(q, "rate", 0))
		opMu.Unlock()
		if err != nil {
			http.Error(w, err.Error(), 500)
			return
		}
		json.NewEncoder(w).Encode(s)
	})
	mux.HandleFunc("/churn", func(w http.ResponseWriter, r *http.Request) {
		q := r.URL.Query()
		manifest := q.Get("manifest")
		if manifest == "" {
			manifest = *defaultManifest
		}
		opMu.Lock()
		s, err := doChurn(client, pHttp, manifest, *shard,
			intParam(q, "rate", 0), r.URL.Query().Get("churn"))
		opMu.Unlock()
		if err != nil {
			http.Error(w, err.Error(), 500)
			return
		}
		json.NewEncoder(w).Encode(s)
	})
	mux.HandleFunc("/config-publish", func(w http.ResponseWriter, r *http.Request) {
		q := r.URL.Query()
		manifest := q.Get("manifest")
		if manifest == "" {
			manifest = *defaultManifest
		}
		opMu.Lock()
		s, err := cfg.doBulk(manifest, q.Get("token"), intQuery(q, "concurrency", 32), intQuery(q, "rate", 0), false)
		opMu.Unlock()
		if err != nil {
			http.Error(w, err.Error(), 500)
			return
		}
		json.NewEncoder(w).Encode(s)
	})
	mux.HandleFunc("/config-delete", func(w http.ResponseWriter, r *http.Request) {
		q := r.URL.Query()
		manifest := q.Get("manifest")
		if manifest == "" {
			manifest = *defaultManifest
		}
		opMu.Lock()
		s, err := cfg.doBulk(manifest, q.Get("token"), intQuery(q, "concurrency", 32), 0, true)
		opMu.Unlock()
		if err != nil {
			http.Error(w, err.Error(), 500)
			return
		}
		json.NewEncoder(w).Encode(s)
	})
	mux.HandleFunc("/config-listen", func(w http.ResponseWriter, r *http.Request) {
		q := r.URL.Query()
		keys := queryList(q, "keys")
		if len(keys) == 0 {
			http.Error(w, "missing keys", 400)
			return
		}
		opMu.Lock()
		s, err := cfg.doListen(keys, intQuery(q, "hold_ms", 10000))
		opMu.Unlock()
		if err != nil {
			http.Error(w, err.Error(), 500)
			return
		}
		json.NewEncoder(w).Encode(s)
	})
	mux.HandleFunc("/config-fanout", func(w http.ResponseWriter, r *http.Request) {
		q := r.URL.Query()
		opMu.Lock()
		s, err := cfg.doFanout(q.Get("namespace"), q.Get("group"), q.Get("dataId"), q.Get("payload"),
			intQuery(q, "updates", 5), intQuery(q, "interval_ms", 1000))
		opMu.Unlock()
		if err != nil {
			http.Error(w, err.Error(), 500)
			return
		}
		json.NewEncoder(w).Encode(s)
	})
	mux.HandleFunc("/config-cas-once", func(w http.ResponseWriter, r *http.Request) {
		q := r.URL.Query()
		opMu.Lock()
		s, err := cfg.doCasOnce(q.Get("namespace"), q.Get("group"), q.Get("dataId"),
			q.Get("content"), q.Get("casMd5"))
		opMu.Unlock()
		if err != nil {
			http.Error(w, err.Error(), 500)
			return
		}
		json.NewEncoder(w).Encode(s)
	})
	mux.HandleFunc("/service-subscribe", func(w http.ResponseWriter, r *http.Request) {
		q := r.URL.Query()
		svcs := queryList(q, "services")
		hold := intQuery(q, "hold_ms", 10000)
		var mu sync.Mutex
		events := []map[string]any{}
		errs := 0
		opMu.Lock()
		for _, svc := range svcs {
			s := svc
			if err := client.Subscribe(&vo.SubscribeParam{
				ServiceName: s,
				GroupName:   "DEFAULT_GROUP",
				SubscribeCallback: func(instances []model.Instance, err error) {
					mu.Lock()
					defer mu.Unlock()
					if err != nil {
						errs++
						return
					}
					events = append(events, map[string]any{
						"service": s, "count": len(instances), "ts_ms": time.Now().UnixMilli(),
					})
				},
			}); err != nil {
				errs++
			}
		}
		time.Sleep(time.Duration(hold) * time.Millisecond)
		for _, svc := range svcs {
			_ = client.Unsubscribe(&vo.SubscribeParam{
				ServiceName: svc, GroupName: "DEFAULT_GROUP",
			})
		}
		opMu.Unlock()
		mu.Lock()
		defer mu.Unlock()
		samples := events
		if len(samples) > 20 {
			samples = samples[len(samples)-20:]
		}
		json.NewEncoder(w).Encode(map[string]any{
			"subscriptions": len(svcs), "events": len(events),
			"err": errs, "event_samples": samples,
		})
	})
	shutdown := make(chan struct{}, 1)
	mux.HandleFunc("/shutdown", func(w http.ResponseWriter, r *http.Request) {
		w.Write([]byte("bye"))
		shutdown <- struct{}{}
	})

	// Bind all interfaces so rootless podman's host port forwarding (which
	// delivers to the container's eth0 address) can reach the control server.
	ln, err := net.Listen("tcp", fmt.Sprintf("0.0.0.0:%d", *port))
	if err != nil {
		client.CloseClient()
		return err
	}
	srv := &http.Server{Handler: mux}
	go srv.Serve(ln)
	fmt.Printf("agent ready: shard=%d ctl=0.0.0.0:%d\n", *shard, *port)

	sig := make(chan os.Signal, 1)
	signal.Notify(sig, syscall.SIGINT, syscall.SIGTERM)
	select {
	case <-sig:
	case <-shutdown:
	}
	srv.Close()
	client.CloseClient()
	return nil
}

func usage() {
	fmt.Fprintln(os.Stderr, "usage: nacos-scale-cli <probe-echo|ctl|register|deregister|agent> [flags]")
}

func main() {
	if len(os.Args) < 2 {
		usage()
		os.Exit(2)
	}
	var err error
	switch os.Args[1] {
	case "probe-echo":
		err = runProbeEcho(os.Args[2:])
	case "ctl":
		err = runCtl(os.Args[2:])
	case "register":
		err = runRegister(os.Args[2:])
	case "deregister":
		err = runDeregister(os.Args[2:])
	case "agent":
		err = runAgent(os.Args[2:])
	default:
		usage()
		os.Exit(2)
	}
	if err != nil {
		fmt.Fprintln(os.Stderr, "error:", err)
		os.Exit(1)
	}
}
