package main

// Curated, deterministic Consul SDK scenario driver for the advisory
// sdk-diff persisted-state plane.
//
// Unlike consul-go-tests (which uses random names and wall-clock IDs), every
// resource written here has a fixed `sdkdiff-` / `sdkdiff/` identity so the
// terminal-state probe can compare what each server actually persisted
// field-by-field. All traffic goes through the dumb recording proxy, so the
// wire analyzer also sees these exchanges.
//
// The driver prints SCENARIO|<name>|<PASS|FAIL>|<detail> and exits non-zero if
// any scenario fails. Results are advisory: run_ab.sh records the exit code.

import (
	"fmt"
	"os"
	"strings"
	"time"

	"github.com/hashicorp/consul/api"
)

const (
	kvKey       = "sdkdiff/kv/curated"
	kvDeleted   = "sdkdiff/kv/deleted"
	sessionName = "sdkdiff-session"
	serviceName = "sdkdiff-service"
	serviceGone = "sdkdiff-service-gone"
	checkID     = "sdkdiff-check"
	policyName  = "sdkdiff-policy"
	tokenName   = "sdkdiff-token"
)

type scenario struct {
	name string
	run  func(*api.Client) error
}

func main() {
	initStart := time.Now()
	cfg := api.DefaultConfig()
	if addr := os.Getenv("CONSUL_HTTP_ADDR"); addr != "" {
		cfg.Address = addr
	}
	if token := os.Getenv("CONSUL_HTTP_TOKEN"); token != "" {
		cfg.Token = token
	}
	client, err := api.NewClient(cfg)
	if err != nil {
		fmt.Printf("SCENARIO|client-init|FAIL|%v\n", err)
		fmt.Println("SUMMARY|passed=0|failed=1")
		os.Exit(1)
	}
	fmt.Printf("TIMING|client-init|%d\n", time.Since(initStart).Milliseconds())

	scenarios := []scenario{
		{"kv-put", kvPut},
		{"kv-update", kvUpdate},
		{"kv-delete", kvDelete},
		{"session-create", sessionCreate},
		{"agent-service-register", agentServiceRegister},
		{"agent-check-register", agentCheckRegister},
		{"config-entry", configEntry},
		{"connect-intention", connectIntention},
	}
	if os.Getenv("SDKDIFF_ACL") == "acl-on" {
		scenarios = append(scenarios, scenario{"acl-policy-token", aclPolicyToken})
	}

	passed, failed := 0, 0
	for _, sc := range scenarios {
		start := time.Now()
		if err := sc.run(client); err != nil {
			failed++
			fmt.Printf("SCENARIO|%s|FAIL|%v\n", sc.name, err)
		} else {
			passed++
			fmt.Printf("SCENARIO|%s|PASS|ok\n", sc.name)
		}
		fmt.Printf("TIMING|%s|%d\n", sc.name, time.Since(start).Milliseconds())
	}
	fmt.Printf("SUMMARY|passed=%d|failed=%d\n", passed, failed)
	if failed > 0 {
		os.Exit(1)
	}
}

func kvPut(c *api.Client) error {
	want := []byte("sdkdiff-value-v1")
	if _, err := c.KV().Put(&api.KVPair{Key: kvKey, Value: want, Flags: 7}, nil); err != nil {
		return err
	}
	got, _, err := c.KV().Get(kvKey, nil)
	if err != nil {
		return err
	}
	if got == nil || string(got.Value) != string(want) || got.Flags != 7 {
		return fmt.Errorf("kv readback mismatch: %+v", got)
	}
	return nil
}

func kvUpdate(c *api.Client) error {
	want := []byte("sdkdiff-value-v2")
	if _, err := c.KV().Put(&api.KVPair{Key: kvKey, Value: want, Flags: 9}, nil); err != nil {
		return err
	}
	got, _, err := c.KV().Get(kvKey, nil)
	if err != nil {
		return err
	}
	if got == nil || string(got.Value) != string(want) || got.Flags != 9 {
		return fmt.Errorf("kv update readback mismatch: %+v", got)
	}
	return nil
}

func kvDelete(c *api.Client) error {
	if _, err := c.KV().Put(&api.KVPair{Key: kvDeleted, Value: []byte("sdkdiff-to-delete"), Flags: 3}, nil); err != nil {
		return err
	}
	if _, err := c.KV().Delete(kvDeleted, nil); err != nil {
		return err
	}
	got, _, err := c.KV().Get(kvDeleted, nil)
	if err != nil {
		return err
	}
	if got != nil {
		return fmt.Errorf("deleted kv still present: %+v", got)
	}
	return nil
}

func sessionCreate(c *api.Client) error {
	id, _, err := c.Session().Create(&api.SessionEntry{
		Name:     sessionName,
		TTL:      "30s",
		Behavior: api.SessionBehaviorDelete,
	}, nil)
	if err != nil {
		return err
	}
	got, _, err := c.Session().Info(id, nil)
	if err != nil {
		return err
	}
	if got == nil || got.Name != sessionName || got.TTL != "30s" || got.Behavior != api.SessionBehaviorDelete {
		return fmt.Errorf("session readback mismatch: %+v", got)
	}
	return nil
}

func agentServiceRegister(c *api.Client) error {
	reg := &api.AgentServiceRegistration{
		ID:      serviceName,
		Name:    serviceName,
		Address: "127.0.0.1",
		Port:    18080,
		Tags:    []string{"sdkdiff", "v1"},
		Meta:    map[string]string{"owner": "sdkdiff"},
	}
	if err := c.Agent().ServiceRegister(reg); err != nil {
		return err
	}
	if err := c.Agent().ServiceRegister(&api.AgentServiceRegistration{
		ID: serviceGone, Name: serviceGone, Address: "127.0.0.1", Port: 18081,
	}); err != nil {
		return err
	}
	if err := c.Agent().ServiceDeregister(serviceGone); err != nil {
		return err
	}
	services, err := c.Agent().Services()
	if err != nil {
		return err
	}
	got, ok := services[serviceName]
	if !ok || got.Port != 18080 || got.Address != "127.0.0.1" || got.Meta["owner"] != "sdkdiff" {
		return fmt.Errorf("agent service readback mismatch: %+v", got)
	}
	if _, still := services[serviceGone]; still {
		return fmt.Errorf("deregistered agent service still present")
	}
	return nil
}

func agentCheckRegister(c *api.Client) error {
	reg := &api.AgentCheckRegistration{
		ID:        checkID,
		Name:      checkID,
		ServiceID: serviceName,
		AgentServiceCheck: api.AgentServiceCheck{
			HTTP:     "http://127.0.0.1:18080/health",
			Interval: "30s",
			Status:   api.HealthPassing,
		},
	}
	if err := c.Agent().CheckRegister(reg); err != nil {
		return err
	}
	checks, err := c.Agent().Checks()
	if err != nil {
		return err
	}
	got, ok := checks[checkID]
	if !ok || got.ServiceID != serviceName || got.Status != api.HealthPassing {
		return fmt.Errorf("agent check readback mismatch: %+v", got)
	}
	return nil
}

func configEntry(c *api.Client) error {
	entry := &api.ServiceConfigEntry{
		Kind:     api.ServiceDefaults,
		Name:     serviceName,
		Protocol: "http",
		Meta:     map[string]string{"owner": "sdkdiff"},
	}
	if _, _, err := c.ConfigEntries().Set(entry, nil); err != nil {
		return err
	}
	got, _, err := c.ConfigEntries().Get(api.ServiceDefaults, serviceName, nil)
	if err != nil {
		return err
	}
	svc, ok := got.(*api.ServiceConfigEntry)
	if !ok || svc.Protocol != "http" || svc.Meta["owner"] != "sdkdiff" {
		return fmt.Errorf("config entry readback mismatch: %+v", got)
	}
	return nil
}

func connectIntention(c *api.Client) error {
	want := &api.Intention{
		SourceName:      "sdkdiff-client",
		DestinationName: serviceName,
		Action:          api.IntentionActionAllow,
	}
	if _, err := c.Connect().IntentionUpsert(want, nil); err != nil {
		return err
	}
	list, _, err := c.Connect().Intentions(nil)
	if err != nil {
		return err
	}
	for _, got := range list {
		if got.SourceName == want.SourceName && got.DestinationName == want.DestinationName {
			if got.Action != api.IntentionActionAllow {
				return fmt.Errorf("intention action mismatch: %s", got.Action)
			}
			return nil
		}
	}
	return fmt.Errorf("intention not found for %s -> %s", want.SourceName, want.DestinationName)
}

func aclPolicyToken(c *api.Client) error {
	rules := `key "sdkdiff/" { policy = "read" }`
	policy, _, err := c.ACL().PolicyCreate(&api.ACLPolicy{
		Name:  policyName,
		Rules: rules,
	}, nil)
	if err != nil {
		return err
	}
	token, _, err := c.ACL().TokenCreate(&api.ACLToken{
		Name:        tokenName,
		Description: tokenName,
		Policies:    []*api.ACLTokenPolicyLink{{Name: policy.Name}},
	}, nil)
	if err != nil {
		return err
	}
	if token == nil || token.Name != tokenName || token.Description != tokenName ||
		!strings.Contains(strings.Join(policyLinks(token), ","), policyName) {
		return fmt.Errorf("acl token readback mismatch: %+v", token)
	}
	readBack, _, err := c.ACL().TokenRead(token.AccessorID, nil)
	if err != nil {
		return err
	}
	if readBack == nil || readBack.Name != tokenName || readBack.Description != tokenName ||
		!strings.Contains(strings.Join(policyLinks(readBack), ","), policyName) {
		return fmt.Errorf("acl token read-after-write mismatch: %+v", readBack)
	}
	return nil
}

func policyLinks(token *api.ACLToken) []string {
	out := make([]string, 0, len(token.Policies))
	for _, link := range token.Policies {
		out = append(out, link.Name)
	}
	return out
}
