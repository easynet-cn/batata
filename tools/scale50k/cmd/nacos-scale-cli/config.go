// Config-side worker operations for the shared scale harness.
//
// Bulk publish/delete use the v3 admin OpenAPI (shared by batata and upstream
// Nacos 3.3.1) so multi-namespace manifests work identically on both targets.
// Fanout, listeners and CAS use the official nacos-sdk-go v2.3.6 config client
// (gRPC long-poll), which is the real client path under test.
package main

import (
	"encoding/json"
	"fmt"
	"io"
	"net/http"
	"net/url"
	"os"
	"sort"
	"strconv"
	"strings"
	"sync"
	"time"

	"github.com/nacos-group/nacos-sdk-go/v2/clients"
	"github.com/nacos-group/nacos-sdk-go/v2/clients/config_client"
	"github.com/nacos-group/nacos-sdk-go/v2/common/constant"
	"github.com/nacos-group/nacos-sdk-go/v2/vo"
)

type configRecord struct {
	Index        int    `json:"index"`
	Namespace    string `json:"namespace"`
	Group        string `json:"group"`
	DataId       string `json:"dataId"`
	Content      string `json:"content"`
	Type         string `json:"type"`
	ConfigTags   string `json:"configTags"`
	PayloadBytes int    `json:"payload_bytes"`
	Worker       int    `json:"worker"`
}

type configEvent struct {
	Key     string `json:"key"`
	Content string `json:"content"`
	TsMs    int64  `json:"ts_ms"`
}

type configStats struct {
	Shard     int           `json:"shard"`
	Ok        int64         `json:"persistent_ok"`
	Err       int64         `json:"persistent_err"`
	EphOk     int64         `json:"ephemeral_ok"`
	EphErr    int64         `json:"ephemeral_err"`
	EphBatch  int64         `json:"ephemeral_batches"`
	ListenErr int64         `json:"err"`
	Listeners int           `json:"listeners"`
	Events    int           `json:"events"`
	ElapsedMs int64         `json:"elapsed_ms"`
	P50Ms     int64         `json:"p50_ms"`
	P95Ms     int64         `json:"p95_ms"`
	P99Ms     int64         `json:"p99_ms"`
	Received  []configEvent `json:"received,omitempty"`
	Versions  []configEvent `json:"versions,omitempty"`
	Won       bool          `json:"won"`
	Errors    []string      `json:"errors"`
}

type configAgent struct {
	client  config_client.IConfigClient
	servers []constant.ServerConfig
	baseURL string
	ns      string
	shard   int
	mu      sync.Mutex
	events  []configEvent
}

func loadConfigManifest(path string, shard int) ([]configRecord, error) {
	f, err := os.Open(path)
	if err != nil {
		return nil, err
	}
	defer f.Close()
	out := []configRecord{}
	dec := json.NewDecoder(f)
	for {
		var r configRecord
		if err := dec.Decode(&r); err != nil {
			if err == io.EOF {
				break
			}
			return nil, err
		}
		if shard < 0 || r.Worker == shard {
			out = append(out, r)
		}
	}
	return out, nil
}

func newConfigAgent(shard int) (*configAgent, error) {
	addr := envOr("NACOS_SERVER", "batata-node1:8848,batata-node2:8858,batata-node3:8868")
	var servers []constant.ServerConfig
	for _, part := range strings.Split(addr, ",") {
		part = strings.TrimSpace(part)
		if part == "" {
			continue
		}
		host, portStr, ok := strings.Cut(part, ":")
		if !ok {
			return nil, fmt.Errorf("invalid NACOS_SERVER entry %q", part)
		}
		port, err := strconv.Atoi(portStr)
		if err != nil {
			return nil, fmt.Errorf("invalid NACOS_SERVER port %q", part)
		}
		servers = append(servers, constant.ServerConfig{IpAddr: host, Port: uint64(port)})
	}
	if len(servers) == 0 {
		return nil, fmt.Errorf("empty NACOS_SERVER")
	}
	ns := envOr("NACOS_NAMESPACE", "public")
	if ns == "public" {
		ns = ""
	}
	clientConfig := &constant.ClientConfig{
		NamespaceId:         ns,
		TimeoutMs:           15000,
		Username:            envOr("NACOS_USERNAME", "nacos"),
		Password:            envOr("NACOS_PASSWORD", "nacos"),
		CacheDir:            fmt.Sprintf("/tmp/scale-config-cache-%d", shard),
		LogDir:              "/tmp/scale-config-log",
		NotLoadCacheAtStart: true,
		LogLevel:            "info",
	}
	client, err := clients.NewConfigClient(vo.NacosClientParam{
		ClientConfig:  clientConfig,
		ServerConfigs: servers,
	})
	if err != nil {
		return nil, err
	}
	return &configAgent{
		client:  client,
		servers: servers,
		baseURL: fmt.Sprintf("http://%s:%d/nacos", servers[0].IpAddr, servers[0].Port),
		ns:      envOr("NACOS_NAMESPACE", "public"),
		shard:   shard,
	}, nil
}

func (a *configAgent) adminConfig(method string, form url.Values, token string) error {
	// batata's auth middleware reads accessToken from the query string or
	// Authorization header (not the form body); upstream accepts the query form
	// as well, so use the shared query placement on both targets.
	target := a.baseURL + "/v3/admin/cs/config?accessToken=" + url.QueryEscape(token)
	var body io.Reader
	if method == http.MethodPost {
		body = strings.NewReader(form.Encode())
	} else {
		target += "&" + form.Encode()
	}
	req, err := http.NewRequest(method, target, body)
	if err != nil {
		return err
	}
	if body != nil {
		req.Header.Set("Content-Type", "application/x-www-form-urlencoded")
	}
	resp, err := (&http.Client{Timeout: 30 * time.Second}).Do(req)
	if err != nil {
		return err
	}
	defer resp.Body.Close()
	raw, _ := io.ReadAll(io.LimitReader(resp.Body, 4096))
	if resp.StatusCode != 200 {
		return fmt.Errorf("HTTP %d %s", resp.StatusCode, strings.TrimSpace(string(raw)))
	}
	if len(raw) > 0 && strings.HasPrefix(strings.TrimSpace(string(raw)), "{") {
		var parsed struct {
			Code    int    `json:"code"`
			Message string `json:"message"`
		}
		if json.Unmarshal(raw, &parsed) == nil && parsed.Code != 200 && parsed.Code != 0 {
			return fmt.Errorf("code=%d %s", parsed.Code, parsed.Message)
		}
	}
	return nil
}

func (a *configAgent) doBulk(manifest, token string, concurrency, rate int, del bool) (configStats, error) {
	recs, err := loadConfigManifest(manifest, a.shard)
	if err != nil {
		return configStats{}, err
	}
	s := configStats{Shard: a.shard}
	p := newPacer(rate)
	lat := &latency{}
	var errMu sync.Mutex
	var wg sync.WaitGroup
	sem := make(chan struct{}, max(1, concurrency))
	start := time.Now()
	for _, r := range recs {
		rec := r
		wg.Add(1)
		sem <- struct{}{}
		go func() {
			defer wg.Done()
			defer func() { <-sem }()
			p.wait()
			t0 := time.Now()
			form := url.Values{}
			form.Set("dataId", rec.DataId)
			form.Set("groupName", rec.Group)
			form.Set("namespaceId", rec.Namespace)
			method := http.MethodPost
			if del {
				method = http.MethodDelete
			} else {
				form.Set("content", rec.Content)
				form.Set("type", rec.Type)
				form.Set("configTags", rec.ConfigTags)
			}
			e := retry(8, func() error { return a.adminConfig(method, form, token) })
			lat.add(time.Since(t0).Milliseconds())
			if e != nil {
				appendErr(&s.Errors, &errMu, rec.DataId+": "+e.Error())
				errMu.Lock()
				s.Err++
				errMu.Unlock()
			} else {
				errMu.Lock()
				s.Ok++
				errMu.Unlock()
			}
		}()
	}
	wg.Wait()
	s.ElapsedMs = time.Since(start).Milliseconds()
	s.P50Ms, s.P95Ms, s.P99Ms = lat.percentiles()
	return s, nil
}

func (a *configAgent) doListen(keys []string, holdMs int) (configStats, error) {
	s := configStats{Shard: a.shard, Listeners: len(keys)}
	var errMu sync.Mutex
	a.mu.Lock()
	a.events = nil
	a.mu.Unlock()
	for _, k := range keys {
		parts := strings.Split(k, "|")
		if len(parts) != 3 {
			return s, fmt.Errorf("invalid key %q, want namespace|group|dataId", k)
		}
		ns, group, dataId := parts[0], parts[1], parts[2]
		_ = a.client.CancelListenConfig(vo.ConfigParam{Group: group, DataId: dataId})
		key := ns + "|" + group + "|" + dataId
		err := a.client.ListenConfig(vo.ConfigParam{
			Group: group, DataId: dataId,
			OnChange: func(_, _, _ string, content string) {
				a.mu.Lock()
				a.events = append(a.events, configEvent{Key: key, Content: content, TsMs: time.Now().UnixMilli()})
				a.mu.Unlock()
			},
		})
		if err != nil {
			s.ListenErr++
			appendErr(&s.Errors, &errMu, key+": "+err.Error())
		}
	}
	time.Sleep(time.Duration(holdMs) * time.Millisecond)
	for _, k := range keys {
		parts := strings.Split(k, "|")
		_ = a.client.CancelListenConfig(vo.ConfigParam{Group: parts[1], DataId: parts[2]})
	}
	a.mu.Lock()
	s.Received = append([]configEvent{}, a.events...)
	s.Events = len(s.Received)
	a.mu.Unlock()
	return s, nil
}

func (a *configAgent) doFanout(ns, group, dataId, payload string, updates, intervalMs int) (configStats, error) {
	if ns == "" {
		ns = a.ns
	}
	s := configStats{Shard: a.shard}
	var errMu sync.Mutex
	lat := &latency{}
	for i := 1; i <= updates; i++ {
		content := fmt.Sprintf("%s-v%d", payload, i)
		p := vo.ConfigParam{Group: group, DataId: dataId, Content: content, Type: "text"}
		t0 := time.Now()
		ok, err := retryBool(8, func() (bool, error) { return a.client.PublishConfig(p) })
		lat.add(time.Since(t0).Milliseconds())
		if err != nil || !ok {
			s.Err++
			appendErr(&s.Errors, &errMu, fmt.Sprintf("v%d: %v ok=%v", i, err, ok))
		} else {
			s.Ok++
			s.Versions = append(s.Versions, configEvent{
				Key: ns + "|" + group + "|" + dataId, Content: content, TsMs: t0.UnixMilli(),
			})
		}
		if intervalMs > 0 && i < updates {
			time.Sleep(time.Duration(intervalMs) * time.Millisecond)
		}
	}
	s.P50Ms, s.P95Ms, s.P99Ms = lat.percentiles()
	return s, nil
}

func (a *configAgent) doCasOnce(ns, group, dataId, content, casMd5 string) (configStats, error) {
	p := vo.ConfigParam{Group: group, DataId: dataId, Content: content, CasMd5: casMd5, Type: "text"}
	won, err := retryBool(8, func() (bool, error) { return a.client.PublishConfig(p) })
	if err != nil {
		return configStats{Shard: a.shard, Won: false, Errors: []string{err.Error()}}, nil
	}
	return configStats{Shard: a.shard, Won: won}, nil
}

func retryBool(attempts int, fn func() (bool, error)) (bool, error) {
	var last error
	for i := 0; i < attempts; i++ {
		ok, err := fn()
		if err == nil {
			return ok, nil
		}
		last = err
		time.Sleep(time.Duration(200*(i+1)) * time.Millisecond)
	}
	return false, last
}

func intQuery(q url.Values, key string, def int) int {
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

func queryList(q url.Values, key string) []string {
	var out []string
	for _, v := range strings.Split(q.Get(key), ",") {
		v = strings.TrimSpace(v)
		if v != "" {
			out = append(out, v)
		}
	}
	sort.Strings(out)
	return out
}
