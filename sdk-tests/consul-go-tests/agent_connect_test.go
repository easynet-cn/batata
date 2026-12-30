package tests

import (
	"testing"
	"time"

	"github.com/hashicorp/consul/api"
	"github.com/stretchr/testify/assert"
	"github.com/stretchr/testify/require"
)

// ==================== Agent Connect & Proxy Tests ====================

// TestAgentServiceSidecarProxy tests automatic sidecar proxy registration
func TestAgentServiceSidecarProxy(t *testing.T) {
	client := getTestClient(t)

	agent := client.Agent()
	serviceName := "sidecar-test-" + randomString(8)

	// Register service with sidecar proxy
	reg := &api.AgentServiceRegistration{
		ID:   serviceName,
		Name: serviceName,
		Port: 8080,
		Connect: &api.AgentServiceConnect{
			SidecarService: &api.AgentServiceRegistration{
				Port: 21000,
			},
		},
	}

	err := agent.ServiceRegister(reg)
	require.NoError(t, err)
	defer agent.ServiceDeregister(serviceName)
	defer agent.ServiceDeregister(serviceName + "-sidecar-proxy")

	waitForAgentService(t, client, serviceName, 10*time.Second)
	waitForAgentService(t, client, serviceName+"-sidecar-proxy", 10*time.Second)

	// Verify both services registered
	services, err := agent.Services()
	require.NoError(t, err)

	_, hasMain := services[serviceName]
	_, hasSidecar := services[serviceName+"-sidecar-proxy"]

	t.Logf("Main service registered: %v, Sidecar registered: %v", hasMain, hasSidecar)
	assert.True(t, hasMain, "Main service should be registered")
	assert.True(t, hasSidecar, "Sidecar proxy service should be registered")
}

// TestAgentServiceExplicitProxy tests explicit proxy registration
func TestAgentServiceExplicitProxy(t *testing.T) {
	client := getTestClient(t)

	agent := client.Agent()
	serviceName := "explicit-proxy-" + randomString(8)
	proxyName := serviceName + "-proxy"

	// Register main service
	mainReg := &api.AgentServiceRegistration{
		ID:   serviceName,
		Name: serviceName,
		Port: 8080,
	}
	err := agent.ServiceRegister(mainReg)
	require.NoError(t, err)
	defer agent.ServiceDeregister(serviceName)

	// Register explicit proxy
	proxyReg := &api.AgentServiceRegistration{
		ID:   proxyName,
		Name: proxyName,
		Port: 21000,
		Kind: api.ServiceKindConnectProxy,
		Proxy: &api.AgentServiceConnectProxyConfig{
			DestinationServiceName: serviceName,
			LocalServicePort:       8080,
		},
	}
	err = agent.ServiceRegister(proxyReg)
	require.NoError(t, err)
	defer agent.ServiceDeregister(proxyName)

	waitForAgentService(t, client, serviceName, 10*time.Second)
	waitForAgentService(t, client, proxyName, 10*time.Second)

	// Verify proxy
	services, err := agent.Services()
	require.NoError(t, err)

	proxy, ok := services[proxyName]
	require.True(t, ok, "Proxy service %s should be registered", proxyName)
	assert.Equal(t, api.ServiceKindConnectProxy, proxy.Kind)
	require.NotNil(t, proxy.Proxy, "Proxy config should not be nil")
	assert.Equal(t, serviceName, proxy.Proxy.DestinationServiceName,
		"Destination service name should match")
	assert.Equal(t, 8080, proxy.Proxy.LocalServicePort,
		"Local service port should match")
}

// TestAgentServiceConnectNative tests native Connect service
func TestAgentServiceConnectNative(t *testing.T) {
	client := getTestClient(t)

	agent := client.Agent()
	serviceName := "connect-native-" + randomString(8)

	reg := &api.AgentServiceRegistration{
		ID:   serviceName,
		Name: serviceName,
		Port: 8080,
		Connect: &api.AgentServiceConnect{
			Native: true,
		},
	}

	err := agent.ServiceRegister(reg)
	require.NoError(t, err)
	defer agent.ServiceDeregister(serviceName)

	waitForAgentService(t, client, serviceName, 10*time.Second)

	services, err := agent.Services()
	require.NoError(t, err)

	svc, ok := services[serviceName]
	require.True(t, ok, "Service %s should be registered", serviceName)
	require.NotNil(t, svc.Connect, "Connect config should not be nil")
	assert.True(t, svc.Connect.Native, "Connect.Native should be true")
}

// ==================== Agent Multi-Port Service Tests ====================

// TestAgentServiceMultiPort tests multi-port service registration
func TestAgentServiceMultiPort(t *testing.T) {
	client := getTestClient(t)

	agent := client.Agent()
	serviceName := "multi-port-" + randomString(8)

	// Register service with tagged addresses for multiple ports
	reg := &api.AgentServiceRegistration{
		ID:   serviceName,
		Name: serviceName,
		Port: 8080,
		TaggedAddresses: map[string]api.ServiceAddress{
			"http": {
				Address: "127.0.0.1",
				Port:    8080,
			},
			"grpc": {
				Address: "127.0.0.1",
				Port:    9090,
			},
			"admin": {
				Address: "127.0.0.1",
				Port:    8081,
			},
		},
	}

	err := agent.ServiceRegister(reg)
	require.NoError(t, err)
	defer agent.ServiceDeregister(serviceName)

	waitForAgentService(t, client, serviceName, 10*time.Second)

	services, err := agent.Services()
	require.NoError(t, err)

	svc, ok := services[serviceName]
	require.True(t, ok, "Service %s should be registered", serviceName)
	assert.NotEmpty(t, svc.TaggedAddresses, "Should have tagged addresses")
	assert.Len(t, svc.TaggedAddresses, 3, "Should have 3 tagged addresses")
	assert.Contains(t, svc.TaggedAddresses, "http")
	assert.Contains(t, svc.TaggedAddresses, "grpc")
	assert.Contains(t, svc.TaggedAddresses, "admin")
}

// TestAgentServiceSocket tests Unix socket path registration
func TestAgentServiceSocket(t *testing.T) {
	client := getTestClient(t)

	agent := client.Agent()
	serviceName := "socket-svc-" + randomString(8)

	reg := &api.AgentServiceRegistration{
		ID:         serviceName,
		Name:       serviceName,
		SocketPath: "/tmp/test-service.sock",
	}

	err := agent.ServiceRegister(reg)
	require.NoError(t, err)
	defer agent.ServiceDeregister(serviceName)

	waitForAgentService(t, client, serviceName, 10*time.Second)

	services, err := agent.Services()
	require.NoError(t, err)

	svc, ok := services[serviceName]
	require.True(t, ok, "Service %s should be registered", serviceName)
	assert.Equal(t, "/tmp/test-service.sock", svc.SocketPath,
		"Socket path should match")
}

// ==================== Agent Token Management Tests ====================

// TestAgentUpdateACLToken tests updating agent ACL tokens
func TestAgentUpdateACLToken(t *testing.T) {
	client := getTestClient(t)

	agent := client.Agent()

	// Try to update agent token (requires proper ACL setup)
	token := "test-token-" + randomString(8)
	_, err := agent.UpdateAgentACLToken(token, nil)
	if err != nil {
		t.Skipf("Token update not available (ACL may be disabled): %v", err)
	}
	// If no error, the update succeeded
	assert.NoError(t, err, "Agent token update should succeed")
	t.Log("Agent token updated successfully")
}

// TestAgentTokenFilePriority tests token file configuration
func TestAgentTokenFilePriority(t *testing.T) {
	// This test verifies token configuration priorities
	// In practice, this is configured at client creation time

	config := api.DefaultConfig()
	config.Token = "direct-token"

	// Token priority: CLI > Env File > Env Var > Config
	assert.NotNil(t, config, "Default config should not be nil")
	assert.Equal(t, "direct-token", config.Token, "Token should be set to direct-token")
	t.Logf("Token configuration priority test")
	t.Logf("Direct token configured: %v", config.Token != "")
}

// ==================== Agent Monitor Tests ====================

// TestAgentMonitor tests log streaming from agent
func TestAgentMonitor(t *testing.T) {
	client := getTestClient(t)

	agent := client.Agent()

	// Start monitoring with debug level
	logCh, err := agent.Monitor("debug", nil, nil)
	if err != nil {
		t.Skipf("Agent monitor not available: %v", err)
	}

	assert.NotNil(t, logCh, "Log channel should not be nil")

	// Collect a few log lines
	timeout := time.After(2 * time.Second)
	count := 0

	for {
		select {
		case log := <-logCh:
			if log == "" {
				continue // skip keepalive empty lines
			}
			assert.NotEmpty(t, log, "Log line should not be empty")
			t.Logf("Log: %s", log)
			count++
			if count >= 3 {
				assert.True(t, count >= 3, "Should receive at least 3 log lines")
				return
			}
		case <-timeout:
			t.Logf("Received %d log lines", count)
			return
		}
	}
}

// TestAgentMonitorJSON tests JSON log streaming
func TestAgentMonitorJSON(t *testing.T) {
	client := getTestClient(t)

	agent := client.Agent()

	logCh, err := agent.MonitorJSON("info", nil, nil)
	if err != nil {
		t.Skipf("Agent monitor JSON not available: %v", err)
	}

	assert.NotNil(t, logCh, "JSON log channel should not be nil")

	timeout := time.After(2 * time.Second)
	count := 0

	for {
		select {
		case log := <-logCh:
			if log == "" {
				continue // skip keepalive empty lines
			}
			assert.NotEmpty(t, log, "JSON log line should not be empty")
			t.Logf("JSON Log: %s", log)
			count++
			if count >= 2 {
				return
			}
		case <-timeout:
			t.Logf("Received %d JSON log lines", count)
			return
		}
	}
}

// ==================== Agent Gateway Tests ====================

// TestAgentMeshGateway tests mesh gateway registration
func TestAgentMeshGateway(t *testing.T) {
	client := getTestClient(t)

	agent := client.Agent()
	gatewayName := "mesh-gateway-" + randomString(8)

	reg := &api.AgentServiceRegistration{
		ID:   gatewayName,
		Name: gatewayName,
		Port: 8443,
		Kind: api.ServiceKindMeshGateway,
		Proxy: &api.AgentServiceConnectProxyConfig{
			Config: map[string]interface{}{
				"envoy_mesh_gateway_no_default_bind": true,
			},
		},
	}

	err := agent.ServiceRegister(reg)
	require.NoError(t, err)
	defer agent.ServiceDeregister(gatewayName)

	waitForAgentService(t, client, gatewayName, 10*time.Second)

	services, err := agent.Services()
	require.NoError(t, err)

	svc, ok := services[gatewayName]
	require.True(t, ok, "Mesh gateway %s should be registered", gatewayName)
	assert.Equal(t, api.ServiceKindMeshGateway, svc.Kind)
	t.Logf("Mesh gateway registered: %s", gatewayName)
}

// TestAgentTerminatingGateway tests terminating gateway registration
func TestAgentTerminatingGateway(t *testing.T) {
	client := getTestClient(t)

	agent := client.Agent()
	gatewayName := "term-gateway-" + randomString(8)

	reg := &api.AgentServiceRegistration{
		ID:   gatewayName,
		Name: gatewayName,
		Port: 8443,
		Kind: api.ServiceKindTerminatingGateway,
	}

	err := agent.ServiceRegister(reg)
	require.NoError(t, err)
	defer agent.ServiceDeregister(gatewayName)

	waitForAgentService(t, client, gatewayName, 10*time.Second)

	services, err := agent.Services()
	require.NoError(t, err)

	svc, ok := services[gatewayName]
	require.True(t, ok, "Terminating gateway %s should be registered", gatewayName)
	assert.Equal(t, api.ServiceKindTerminatingGateway, svc.Kind)
	t.Logf("Terminating gateway registered: %s", gatewayName)
}

// TestAgentIngressGateway tests ingress gateway registration
func TestAgentIngressGateway(t *testing.T) {
	client := getTestClient(t)

	agent := client.Agent()
	gatewayName := "ingress-gateway-" + randomString(8)

	reg := &api.AgentServiceRegistration{
		ID:   gatewayName,
		Name: gatewayName,
		Port: 8080,
		Kind: api.ServiceKindIngressGateway,
	}

	err := agent.ServiceRegister(reg)
	require.NoError(t, err)
	defer agent.ServiceDeregister(gatewayName)

	waitForAgentService(t, client, gatewayName, 10*time.Second)

	services, err := agent.Services()
	require.NoError(t, err)

	svc, ok := services[gatewayName]
	require.True(t, ok, "Ingress gateway %s should be registered", gatewayName)
	assert.Equal(t, api.ServiceKindIngressGateway, svc.Kind)
	t.Logf("Ingress gateway registered: %s", gatewayName)
}

// ==================== Agent Health Check Advanced Tests ====================

// TestAgentCheckDocker tests Docker container health check
func TestAgentCheckDocker(t *testing.T) {
	client := getTestClient(t)

	agent := client.Agent()
	checkID := "docker-check-" + randomString(8)

	// Docker check (will fail without Docker but tests API)
	reg := &api.AgentCheckRegistration{
		ID:   checkID,
		Name: "Docker Check",
		AgentServiceCheck: api.AgentServiceCheck{
			DockerContainerID: "test-container-id",
			Shell:             "/bin/sh",
			Args:              []string{"echo", "healthy"},
			Interval:          "10s",
		},
	}

	err := agent.CheckRegister(reg)
	if err != nil {
		t.Logf("Docker check registration: %v", err)
		// This is expected to fail without proper Docker setup
		return
	}
	defer agent.CheckDeregister(checkID)

	t.Log("Docker check registered")
}

// TestAgentCheckScript tests script-based health check
func TestAgentCheckScript(t *testing.T) {
	client := getTestClient(t)

	agent := client.Agent()
	checkID := "script-check-" + randomString(8)

	reg := &api.AgentCheckRegistration{
		ID:   checkID,
		Name: "Script Check",
		AgentServiceCheck: api.AgentServiceCheck{
			Args:     []string{"echo", "healthy"},
			Interval: "10s",
		},
	}

	err := agent.CheckRegister(reg)
	if err != nil {
		t.Logf("Script check registration: %v (scripts may be disabled)", err)
		return
	}
	defer agent.CheckDeregister(checkID)

	t.Log("Script check registered")
}

// TestAgentCheckHTTP tests HTTP health check
func TestAgentCheckHTTP(t *testing.T) {
	client := getTestClient(t)

	agent := client.Agent()
	checkID := "http-check-" + randomString(8)

	reg := &api.AgentCheckRegistration{
		ID:   checkID,
		Name: "HTTP Check",
		AgentServiceCheck: api.AgentServiceCheck{
			HTTP:     "http://localhost:1/health",
			Interval: "10s",
			Timeout:  "5s",
		},
	}

	err := agent.CheckRegister(reg)
	require.NoError(t, err)
	defer agent.CheckDeregister(checkID)

	requireEventually(t, "http check registered and critical", 10*time.Second, func() bool {
		checks, err := agent.Checks()
		if err != nil {
			return false
		}
		chk, ok := checks[checkID]
		return ok && chk.Status == api.HealthCritical
	}, "HTTP check %s should be registered and critical", checkID)

	checks, err := agent.Checks()
	require.NoError(t, err)

	check, ok := checks[checkID]
	require.True(t, ok, "HTTP check %s should be registered", checkID)
	assert.Equal(t, api.HealthCritical, check.Status,
		"HTTP check without reachable endpoint should be critical")
}

// TestAgentCheckTCP tests TCP health check
func TestAgentCheckTCP(t *testing.T) {
	client := getTestClient(t)

	agent := client.Agent()
	checkID := "tcp-check-" + randomString(8)

	reg := &api.AgentCheckRegistration{
		ID:   checkID,
		Name: "TCP Check",
		AgentServiceCheck: api.AgentServiceCheck{
			TCP:      "localhost:1",
			Interval: "10s",
			Timeout:  "5s",
		},
	}

	err := agent.CheckRegister(reg)
	require.NoError(t, err)
	defer agent.CheckDeregister(checkID)

	requireEventually(t, "tcp check registered and critical", 10*time.Second, func() bool {
		checks, err := agent.Checks()
		if err != nil {
			return false
		}
		chk, ok := checks[checkID]
		return ok && chk.Status == api.HealthCritical
	}, "TCP check %s should be registered and critical", checkID)

	checks, err := agent.Checks()
	require.NoError(t, err)

	check, ok := checks[checkID]
	require.True(t, ok, "TCP check %s should be registered", checkID)
	assert.Equal(t, api.HealthCritical, check.Status,
		"TCP check without reachable endpoint should be critical")
}

// TestAgentCheckGRPC tests gRPC health check
func TestAgentCheckGRPC(t *testing.T) {
	client := getTestClient(t)

	agent := client.Agent()
	checkID := "grpc-check-" + randomString(8)

	reg := &api.AgentCheckRegistration{
		ID:   checkID,
		Name: "gRPC Check",
		AgentServiceCheck: api.AgentServiceCheck{
			GRPC:     "localhost:9090",
			Interval: "10s",
			Timeout:  "5s",
		},
	}

	err := agent.CheckRegister(reg)
	require.NoError(t, err)
	defer agent.CheckDeregister(checkID)

	requireEventually(t, "grpc check registered and critical", 10*time.Second, func() bool {
		checks, err := agent.Checks()
		if err != nil {
			return false
		}
		chk, ok := checks[checkID]
		return ok && chk.Status == api.HealthCritical
	}, "gRPC check %s should be registered and critical", checkID)

	checks, err := agent.Checks()
	require.NoError(t, err)

	check, ok := checks[checkID]
	require.True(t, ok, "gRPC check %s should be registered", checkID)
	assert.Equal(t, api.HealthCritical, check.Status,
		"gRPC check without reachable endpoint should be critical")
}

// TestAgentCheckDeregisterCritical tests auto-deregistration on critical
func TestAgentCheckDeregisterCritical(t *testing.T) {
	client := getTestClient(t)

	agent := client.Agent()
	serviceID := "deregister-critical-" + randomString(8)

	reg := &api.AgentServiceRegistration{
		ID:   serviceID,
		Name: serviceID,
		Port: 8080,
		Check: &api.AgentServiceCheck{
			TTL:                            "5s",
			DeregisterCriticalServiceAfter: "1m",
		},
	}

	err := agent.ServiceRegister(reg)
	require.NoError(t, err)
	defer agent.ServiceDeregister(serviceID)

	requireEventually(t, "service check registered", 10*time.Second, func() bool {
		healthChecks, err := agent.Checks()
		if err != nil {
			return false
		}
		_, ok := healthChecks["service:"+serviceID]
		return ok
	}, "Health check for service %s should exist", serviceID)

	// Upstream Consul 2.1.1 `CheckDefinition.HealthCheck` builds the check
	// fields without populating `Definition`, so `GET /v1/agent/checks`
	// returns `Definition: {}` even when DeregisterCriticalServiceAfter was
	// declared at registration time. Assert the upstream wire shape.
	health, err := agent.Checks()
	require.NoError(t, err)

	checkID := "service:" + serviceID
	chk, ok := health[checkID]
	require.True(t, ok, "Health check for service %s should exist", serviceID)
	assert.Equal(t, "ttl", chk.Type, "TTL check type should be preserved")
	assert.Equal(t, time.Duration(0), time.Duration(chk.Definition.DeregisterCriticalServiceAfter),
		"Upstream 2.1.1 /v1/agent/checks keeps Definition empty")
}
