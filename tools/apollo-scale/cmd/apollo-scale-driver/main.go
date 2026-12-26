// Command apollo-scale-driver drives identical deterministic workloads against
// upstream Apollo 3.1.0 and batata's Apollo-compatible plugin over the public
// HTTP API. It isstdlib-only and runs on the controller host.
package main

import (
	"bytes"
	"encoding/json"
	"flag"
	"fmt"
	"io"
	"math/rand"
	"net/http"
	"net/url"
	"os"
	"sort"
	"sync"
	"sync/atomic"
	"time"
)

type Config struct {
	URL           string
	Token         string
	Apps          int
	NsPerApp      int
	ItemsPerNs    int
	Watchers      int
	Concurrency   int
	SteadySec     int
	ChurnCount    int
	Rounds        int
	Seed          int64
	ManifestOut   string
	ClientTimeout int
}

type Namespace struct {
	App string `json:"app"`
	Ns  string `json:"ns"`
	Key string `json:"key"` // app+default+ns
}

type WakeState struct {
	ID   int64     `json:"id"`
	Time time.Time `json:"time"`
}

type Driver struct {
	cfg         Config
	client      *http.Client
	namespaces  []Namespace
	apps        []string
	mu          sync.RWMutex
	wakes       map[string]WakeState
	watchEvents atomic.Int64
	indexReg    atomic.Int64
	watchErr    atomic.Int64
	publishCnt  atomic.Int64
	stop        chan struct{}
	wg          sync.WaitGroup
}

func main() {
	var cfg Config
	flag.StringVar(&cfg.URL, "url", "http://127.0.0.1:19310", "target base URL")
	flag.StringVar(&cfg.Token, "token", "admin", "OpenAPI Authorization token")
	flag.IntVar(&cfg.Apps, "apps", 100, "number of apps")
	flag.IntVar(&cfg.NsPerApp, "ns-per-app", 10, "namespaces per app")
	flag.IntVar(&cfg.ItemsPerNs, "items-per-ns", 10, "items per namespace")
	flag.IntVar(&cfg.Watchers, "watchers", 1000, "long-poll watchers")
	flag.IntVar(&cfg.Concurrency, "concurrency", 32, "HTTP operation concurrency")
	flag.IntVar(&cfg.SteadySec, "steady-sec", 30, "steady phase duration in seconds")
	flag.IntVar(&cfg.ChurnCount, "churn-count", 50, "number of publish churn operations")
	flag.IntVar(&cfg.Rounds, "rounds", 20, "watch-probe rounds")
	flag.Int64Var(&cfg.Seed, "seed", 20261226, "deterministic workload seed")
	flag.StringVar(&cfg.ManifestOut, "manifest-out", "", "write deterministic manifest JSON here")
	flag.IntVar(&cfg.ClientTimeout, "client-timeout", 90, "HTTP client timeout seconds")
	flag.Parse()
	phase := flag.Arg(0)
	if phase == "" {
		fmt.Fprintln(os.Stderr, "usage: apollo-scale-driver [flags] <preflight|ramp|steady|churn|watch-probe|teardown>")
		os.Exit(2)
	}

	d := &Driver{
		cfg: cfg,
		client: &http.Client{Timeout: time.Duration(cfg.ClientTimeout) * time.Second, Transport: &http.Transport{
			MaxIdleConnsPerHost: 1024,
			MaxConnsPerHost:     2048,
			IdleConnTimeout:     90 * time.Second,
		}},
		wakes: map[string]WakeState{},
		stop:  make(chan struct{}),
	}
	d.buildManifest()
	if cfg.ManifestOut != "" {
		payload, _ := json.Marshal(map[string]any{
			"seed": cfg.Seed, "apps": d.apps, "namespaces": d.namespaces,
			"items_per_ns": cfg.ItemsPerNs, "watchers": cfg.Watchers,
		})
		_ = os.WriteFile(cfg.ManifestOut, payload, 0o644)
	}

	var out any
	var err error
	switch phase {
	case "preflight":
		out, err = d.preflight()
	case "ramp":
		out, err = d.ramp()
	case "steady":
		out, err = d.steady()
	case "churn":
		out, err = d.churn()
	case "watch-probe":
		out, err = d.watchProbe()
	case "teardown":
		out, err = d.teardown()
	default:
		fmt.Fprintf(os.Stderr, "unknown phase %q\n", phase)
		os.Exit(2)
	}
	if err != nil {
		fmt.Printf("{\"ok\":false,\"error\":%q}\n", err.Error())
		os.Exit(1)
	}
	b, _ := json.Marshal(out)
	fmt.Println(string(b))
}

func (d *Driver) buildManifest() {
	for a := 0; a < d.cfg.Apps; a++ {
		d.apps = append(d.apps, fmt.Sprintf("apollo-scale-a%05d", a))
	}
	for _, app := range d.apps {
		for n := 0; n < d.cfg.NsPerApp; n++ {
			ns := fmt.Sprintf("ns-%04d", n)
			d.namespaces = append(d.namespaces, Namespace{
				App: app, Ns: ns, Key: app + "+default+" + ns,
			})
		}
	}
}

func (d *Driver) request(method, path string, body any, timeout time.Duration) (int, []byte, time.Duration, error) {
	var rdr io.Reader
	if body != nil {
		b, err := json.Marshal(body)
		if err != nil {
			return 0, nil, 0, err
		}
		rdr = bytes.NewReader(b)
	}
	req, err := http.NewRequest(method, d.cfg.URL+path, rdr)
	if err != nil {
		return 0, nil, 0, err
	}
	req.Header.Set("Authorization", d.cfg.Token)
	if body != nil {
		req.Header.Set("Content-Type", "application/json")
	}
	client := d.client
	if timeout > 0 && timeout != d.client.Timeout {
		c := *d.client
		c.Timeout = timeout
		client = &c
	}
	t0 := time.Now()
	resp, err := client.Do(req)
	elapsed := time.Since(t0)
	if err != nil {
		return 0, nil, elapsed, err
	}
	defer resp.Body.Close()
	raw, _ := io.ReadAll(io.LimitReader(resp.Body, 4<<20))
	return resp.StatusCode, raw, elapsed, nil
}

func (d *Driver) requestWithRetry(method, path string, body any) (int, []byte, time.Duration, error) {
	var lastErr error
	for attempt := 0; attempt < 3; attempt++ {
		status, raw, elapsed, err := d.request(method, path, body, 30*time.Second)
		if err == nil && status < 500 {
			return status, raw, elapsed, nil
		}
		lastErr = err
		if err == nil {
			lastErr = fmt.Errorf("HTTP %d: %s", status, string(raw[:min(len(raw), 200)]))
		}
		time.Sleep(time.Duration(100*(attempt+1)) * time.Millisecond)
	}
	return 0, nil, 0, lastErr
}

func appPath(app string) string { return "/openapi/v1/apps/" + url.PathEscape(app) }

func nsPath(n Namespace) string {
	return "/openapi/v1/apps/" + url.PathEscape(n.App) + "/appnamespaces"
}

func itemPath(n Namespace) string {
	return fmt.Sprintf("/openapi/v1/envs/DEV/apps/%s/clusters/default/namespaces/%s/items",
		url.PathEscape(n.App), url.PathEscape(n.Ns))
}

func releasePath(n Namespace) string {
	return fmt.Sprintf("/openapi/v1/envs/DEV/apps/%s/clusters/default/namespaces/%s/releases",
		url.PathEscape(n.App), url.PathEscape(n.Ns))
}

func configPath(n Namespace) string {
	return fmt.Sprintf("/configs/%s/default/%s", url.PathEscape(n.App), url.PathEscape(n.Ns))
}

func notifyPath(n Namespace, id int64) string {
	notifications, _ := json.Marshal([]map[string]any{{"namespaceName": n.Ns, "notificationId": id}})
	q := url.Values{}
	q.Set("appId", n.App)
	q.Set("cluster", "default")
	q.Set("notifications", string(notifications))
	return "/notifications/v2?" + q.Encode()
}

func percentiles(samples []float64) (float64, float64, float64) {
	if len(samples) == 0 {
		return 0, 0, 0
	}
	sort.Float64s(samples)
	p := func(q float64) float64 {
		idx := int(float64(len(samples)-1) * q)
		return samples[idx]
	}
	return p(0.5), p(0.95), p(0.99)
}

func (d *Driver) preflight() (any, error) {
	status, _, _, err := d.request("GET", "/services/config", nil, 5*time.Second)
	if err != nil || status != 200 {
		// Upstream Apollo has no /services/config; check OpenAPI app list instead.
		status, _, _, err = d.request("GET", "/openapi/v1/apps", nil, 5*time.Second)
	}
	if err != nil {
		return nil, err
	}
	return map[string]any{"ok": status == 200, "status": status}, nil
}

func (d *Driver) parallel(total int, fn func(i int) error) (int, []error) {
	sem := make(chan struct{}, max(1, d.cfg.Concurrency))
	var wg sync.WaitGroup
	var mu sync.Mutex
	var errs []error
	for i := 0; i < total; i++ {
		wg.Add(1)
		sem <- struct{}{}
		go func(i int) {
			defer wg.Done()
			defer func() { <-sem }()
			if err := fn(i); err != nil {
				mu.Lock()
				errs = append(errs, err)
				mu.Unlock()
			}
		}(i)
	}
	wg.Wait()
	return total, errs
}

func (d *Driver) startWatchers() {
	for i := 0; i < d.cfg.Watchers; i++ {
		n := d.namespaces[i%len(d.namespaces)]
		d.wg.Add(1)
		go func(n Namespace) {
			defer d.wg.Done()
			var lastID int64 = -1
			for {
				select {
				case <-d.stop:
					return
				default:
				}
				status, raw, _, err := d.request("GET", notifyPath(n, lastID), nil,
					time.Duration(d.cfg.ClientTimeout+10)*time.Second)
				if err != nil {
					d.watchErr.Add(1)
					select {
					case <-d.stop:
						return
					case <-time.After(200 * time.Millisecond):
					}
					continue
				}
				if status == 200 {
					var list []struct {
						NamespaceName  string         `json:"namespaceName"`
						NotificationID int64          `json:"notificationId"`
						Messages       map[string]any `json:"messages"`
					}
					if err := json.Unmarshal(raw, &list); err == nil && len(list) > 0 {
						id := list[0].NotificationID
						if lastID > 0 && id < lastID {
							d.indexReg.Add(1)
						}
						if id > lastID {
							lastID = id
						}
						d.watchEvents.Add(1)
						d.mu.Lock()
						if prev, ok := d.wakes[n.Key]; !ok || id >= prev.ID {
							d.wakes[n.Key] = WakeState{ID: id, Time: time.Now()}
						}
						d.mu.Unlock()
						// Official client pulls config after a notification.
						_, _, _, _ = d.request("GET", configPath(n), nil, 15*time.Second)
						continue
					}
				}
				// 304 / timeout: re-register immediately, matching client behaviour.
			}
		}(n)
	}
}

func (d *Driver) stopWatchers() {
	close(d.stop)
	done := make(chan struct{})
	go func() { d.wg.Wait(); close(done) }()
	select {
	case <-done:
	case <-time.After(3 * time.Second):
	}
}

func (d *Driver) ramp() (any, error) {
	t0 := time.Now()
	var appLat, nsLat, itemLat, relLat []float64
	var errs []error
	var mu sync.Mutex

	_, e := d.parallel(len(d.apps), func(i int) error {
		body := map[string]any{
			"app": map[string]any{
				"appId": d.apps[i], "name": "Scale " + d.apps[i], "orgId": "TEST_ORG",
				"orgName": "Test Organization", "ownerName": "Test Owner",
				"ownerEmail": "test@example.com", "dataChangeCreatedBy": "test",
			},
			"admins": []string{"test"}, "assignAppRoleToSelf": true,
		}
		st, _, elapsed, err := d.request("POST", "/openapi/v1/apps", body, 30*time.Second)
		if err != nil {
			return err
		}
		if st != 200 {
			return fmt.Errorf("create app %s: HTTP %d", d.apps[i], st)
		}
		mu.Lock()
		appLat = append(appLat, elapsed.Seconds()*1000)
		mu.Unlock()
		return nil
	})
	errs = append(errs, e...)

	_, e = d.parallel(len(d.namespaces), func(i int) error {
		n := d.namespaces[i]
		body := map[string]any{
			"appId": n.App, "name": n.Ns, "format": "properties",
			"isPublic": false, "appendNamespacePrefix": true, "dataChangeCreatedBy": "test",
		}
		st, _, elapsed, err := d.request("POST", nsPath(n), body, 30*time.Second)
		if err != nil {
			return err
		}
		if st != 200 {
			return fmt.Errorf("create ns %s/%s: HTTP %d", n.App, n.Ns, st)
		}
		mu.Lock()
		nsLat = append(nsLat, elapsed.Seconds()*1000)
		mu.Unlock()
		return nil
	})
	errs = append(errs, e...)

	totalItems := len(d.namespaces) * d.cfg.ItemsPerNs
	_, e = d.parallel(totalItems, func(i int) error {
		n := d.namespaces[i/d.cfg.ItemsPerNs]
		k := i % d.cfg.ItemsPerNs
		body := map[string]any{
			"key": fmt.Sprintf("k%03d", k), "value": "v0", "comment": "scale",
			"dataChangeCreatedBy": "test",
		}
		st, _, elapsed, err := d.request("POST", itemPath(n), body, 30*time.Second)
		if err != nil {
			return err
		}
		if st != 200 {
			return fmt.Errorf("create item %s/%s/k%03d: HTTP %d", n.App, n.Ns, k, st)
		}
		mu.Lock()
		itemLat = append(itemLat, elapsed.Seconds()*1000)
		mu.Unlock()
		return nil
	})
	errs = append(errs, e...)

	_, e = d.parallel(len(d.namespaces), func(i int) error {
		n := d.namespaces[i]
		body := map[string]any{
			"releaseTitle": "initial", "releaseComment": "", "releasedBy": "test",
			"emergencyPublish": false,
		}
		st, _, elapsed, err := d.request("POST", releasePath(n), body, 30*time.Second)
		if err != nil {
			return err
		}
		if st != 200 {
			return fmt.Errorf("publish %s/%s: HTTP %d", n.App, n.Ns, st)
		}
		mu.Lock()
		relLat = append(relLat, elapsed.Seconds()*1000)
		mu.Unlock()
		return nil
	})
	errs = append(errs, e...)

	d.startWatchers()
	// Let watchers complete their first notification/config cycle before measuring.
	time.Sleep(500 * time.Millisecond)
	a50, _, a99 := percentiles(appLat)
	n50, _, n99 := percentiles(nsLat)
	i50, _, i99 := percentiles(itemLat)
	r50, _, r99 := percentiles(relLat)
	return map[string]any{
		"ok": len(errs) == 0, "elapsed_s": round(time.Since(t0).Seconds()),
		"apps": len(d.apps), "namespaces": len(d.namespaces), "items": totalItems,
		"watchers_started": d.cfg.Watchers,
		"app_p50_ms":       round(a50), "app_p99_ms": round(a99),
		"ns_p50_ms": round(n50), "ns_p99_ms": round(n99),
		"item_p50_ms": round(i50), "item_p99_ms": round(i99),
		"release_p50_ms": round(r50), "release_p99_ms": round(r99),
		"errors": errSample(errs), "error_count": len(errs),
	}, nil
}

func (d *Driver) steady() (any, error) {
	deadline := time.Now().Add(time.Duration(d.cfg.SteadySec) * time.Second)
	var lat []float64
	var errCount int64
	var mu sync.Mutex
	var wg sync.WaitGroup
	for w := 0; w < max(4, d.cfg.Concurrency); w++ {
		wg.Add(1)
		go func(worker int) {
			defer wg.Done()
			rng := rand.New(rand.NewSource(d.cfg.Seed + int64(worker)*131 + 7))
			for time.Now().Before(deadline) {
				n := d.namespaces[rng.Intn(len(d.namespaces))]
				_, _, elapsed, err := d.request("GET", configPath(n), nil, 5*time.Second)
				if err != nil || elapsed > 4*time.Second {
					atomic.AddInt64(&errCount, 1)
					continue
				}
				mu.Lock()
				lat = append(lat, elapsed.Seconds()*1000)
				mu.Unlock()
			}
		}(w)
	}
	wg.Wait()
	p50, p95, p99 := percentiles(lat)
	return map[string]any{
		"ok":         errCount == 0 && d.indexReg.Load() == 0,
		"duration_s": d.cfg.SteadySec, "queries": len(lat),
		"query_p50_ms": round(p50), "query_p95_ms": round(p95), "query_p99_ms": round(p99),
		"query_err": errCount, "watch_events": d.watchEvents.Load(),
		"index_regressions": d.indexReg.Load(), "watch_err": d.watchErr.Load(),
	}, nil
}

func (d *Driver) publishOnce(n Namespace, seq int) float64 {
	body := map[string]any{
		"key": "k000", "value": fmt.Sprintf("churn-%d", seq),
		"comment": "churn", "dataChangeLastModifiedBy": "test",
	}
	_, _, _, err := d.requestWithRetry("PUT", itemPath(n)+"/k000", body)
	if err != nil {
		return -1
	}
	rel := map[string]any{
		"releaseTitle": fmt.Sprintf("churn-%d", seq), "releaseComment": "",
		"releasedBy": "test", "emergencyPublish": false,
	}
	_, _, elapsed, err := d.requestWithRetry("POST", releasePath(n), rel)
	if err != nil {
		return -1
	}
	d.publishCnt.Add(1)
	return elapsed.Seconds() * 1000
}

func (d *Driver) churn() (any, error) {
	t0 := time.Now()
	count := min(d.cfg.ChurnCount, len(d.namespaces))
	rng := rand.New(rand.NewSource(d.cfg.Seed + 99))
	perm := rng.Perm(len(d.namespaces))[:count]
	var pubLat, wakeLat []float64
	var missed int64
	for i, idx := range perm {
		n := d.namespaces[idx]
		status, raw, _, err := d.request("GET", notifyPath(n, -1), nil, 10*time.Second)
		if err != nil {
			missed++
			continue
		}
		var cur []struct {
			NotificationID int64 `json:"notificationId"`
		}
		if status == 200 {
			_ = json.Unmarshal(raw, &cur)
		}
		var before int64 = -1
		if len(cur) > 0 {
			before = cur[0].NotificationID
		}
		type result struct{ ok bool }
		ch := make(chan result, 1)
		go func() {
			st, raw, _, err := d.request("GET", notifyPath(n, before), nil, 10*time.Second)
			if err == nil && st == 200 {
				var list []struct {
					NotificationID int64 `json:"notificationId"`
				}
				if json.Unmarshal(raw, &list) == nil && len(list) > 0 && list[0].NotificationID > before {
					ch <- result{ok: true}
					return
				}
			}
			ch <- result{ok: false}
		}()
		time.Sleep(50 * time.Millisecond)
		tPub := time.Now()
		pub := d.publishOnce(n, i+1)
		if pub < 0 {
			missed++
			<-ch
			continue
		}
		pubLat = append(pubLat, pub)
		select {
		case r := <-ch:
			if r.ok {
				wakeLat = append(wakeLat, time.Since(tPub).Seconds()*1000)
			} else {
				missed++
			}
		case <-time.After(10 * time.Second):
			missed++
		}
	}
	p50, p95, p99 := percentiles(wakeLat)
	pub50, _, pub99 := percentiles(pubLat)
	return map[string]any{
		"ok":        missed == 0 && d.indexReg.Load() == 0,
		"elapsed_s": round(time.Since(t0).Seconds()), "publishes": count,
		"publish_p50_ms": round(pub50), "publish_p99_ms": round(pub99),
		"wake_p50_ms": round(p50), "wake_p95_ms": round(p95), "wake_p99_ms": round(p99),
		"missed_wakes": missed, "watch_events": d.watchEvents.Load(),
		"index_regressions": d.indexReg.Load(), "watch_err": d.watchErr.Load(),
	}, nil
}

func (d *Driver) watchProbe() (any, error) {
	// Dedicated watch-probe polls synchronously with a short client timeout so
	// wake latency is measured directly against the publish timestamp.
	var lat []float64
	var missed int64
	rng := rand.New(rand.NewSource(d.cfg.Seed + 2026))
	for round := 0; round < d.cfg.Rounds; round++ {
		n := d.namespaces[rng.Intn(len(d.namespaces))]
		// Discover current notificationId.
		status, raw, _, err := d.request("GET", notifyPath(n, -1), nil, 10*time.Second)
		if err != nil {
			missed++
			continue
		}
		var cur []struct {
			NotificationID int64 `json:"notificationId"`
		}
		if status == 200 {
			_ = json.Unmarshal(raw, &cur)
		}
		var before int64 = -1
		if len(cur) > 0 {
			before = cur[0].NotificationID
		}
		type result struct {
			lat   float64
			ok    bool
			newID int64
		}
		ch := make(chan result, 1)
		go func() {
			st, raw, _, err := d.request("GET", notifyPath(n, before), nil, 10*time.Second)
			if err != nil {
				ch <- result{ok: false}
				return
			}
			var list []struct {
				NotificationID int64 `json:"notificationId"`
			}
			if st == 200 && json.Unmarshal(raw, &list) == nil && len(list) > 0 && list[0].NotificationID > before {
				ch <- result{ok: true, newID: list[0].NotificationID}
				return
			}
			ch <- result{ok: false}
		}()
		time.Sleep(100 * time.Millisecond)
		tPub := time.Now()
		if d.publishOnce(n, 10000+round) < 0 {
			missed++
			<-ch
			continue
		}
		select {
		case r := <-ch:
			if r.ok {
				lat = append(lat, time.Since(tPub).Seconds()*1000)
			} else {
				missed++
			}
		case <-time.After(10 * time.Second):
			missed++
		}
	}
	p50, p95, p99 := percentiles(lat)
	return map[string]any{
		"ok":     missed == 0 && d.indexReg.Load() == 0,
		"rounds": d.cfg.Rounds, "wake_p50_ms": round(p50),
		"wake_p95_ms": round(p95), "wake_p99_ms": round(p99),
		"missed": missed, "index_regressions": d.indexReg.Load(),
	}, nil
}

func (d *Driver) teardown() (any, error) {
	t0 := time.Now()
	var residue, forbidden int64
	_, errs := d.parallel(len(d.apps), func(i int) error {
		app := d.apps[i]
		status, _, _, err := d.requestWithRetry("DELETE", appPath(app)+"?operator=test", nil)
		if err != nil {
			return err
		}
		if status == 403 {
			// Upstream's seeded OpenAPI consumer lacks DeleteApplication permission;
			// upstream cleanup is performed by `compose-down -v` on fresh volumes.
			atomic.AddInt64(&forbidden, 1)
			return nil
		}
		st, _, _, err := d.request("GET", appPath(app), nil, 10*time.Second)
		if err == nil && st == 200 {
			atomic.AddInt64(&residue, 1)
		}
		return nil
	})
	d.stopWatchers()
	return map[string]any{
		"ok":        len(errs) == 0 && residue == 0,
		"elapsed_s": round(time.Since(t0).Seconds()), "apps": len(d.apps),
		"residue": residue, "delete_forbidden": forbidden,
		"cleanup":     "fresh compose volumes when delete_forbidden > 0",
		"error_count": len(errs), "errors": errSample(errs),
	}, nil
}

func errSample(errs []error) []string {
	var out []string
	for i, e := range errs {
		if i >= 5 {
			break
		}
		out = append(out, e.Error())
	}
	return out
}

func round(v float64) float64 {
	return float64(int(v*1000+0.5)) / 1000
}

func min(a, b int) int {
	if a < b {
		return a
	}
	return b
}

func max(a, b int) int {
	if a > b {
		return a
	}
	return b
}
