package main

// SDK differential recording proxy (Nacos).
//
// Design contract (identical to compat/nacos/yudao/proxy): this binary is a
// dumb recorder. It forwards traffic and writes the most raw form it can
// obtain to JSONL. It does NOT parse payloads, normalize fields, or redact
// secrets. All interpretation lives in the offline analyzer scripts/analyze.py.
//
// Planes recorded:
//   - nacos-http : SDK HTTP to the registry (8848)
//   - sdk-grpc   : SDK gRPC to the registry (9848), full Payload bytes
//
// The yudao gateway plane and SERVER_GRPC/9849 are deliberately out of scope:
// this harness drives the official Nacos SDK, not a business application.

import (
	"bytes"
	"context"
	"encoding/base64"
	"encoding/json"
	"errors"
	"io"
	"log"
	"net"
	"net/http"
	"net/http/httputil"
	"net/url"
	"os"
	"os/signal"
	"path/filepath"
	"strings"
	"sync"
	"sync/atomic"
	"syscall"
	"time"

	"google.golang.org/grpc"
	"google.golang.org/grpc/credentials/insecure"
	"google.golang.org/grpc/peer"
	"google.golang.org/grpc/resolver/dns"
	"google.golang.org/protobuf/proto"
	"google.golang.org/protobuf/reflect/protodesc"
	"google.golang.org/protobuf/reflect/protoreflect"
	"google.golang.org/protobuf/reflect/protoregistry"
	"google.golang.org/protobuf/types/descriptorpb"
	"google.golang.org/protobuf/types/dynamicpb"
)

const maxCaptureBytes = 4 << 20

var seq atomic.Uint64
var streamSeq atomic.Uint64
var processStart = time.Now()

type capture struct {
	mu      sync.Mutex
	writers map[string]*os.File
}

func newCapture(dir string) (*capture, error) {
	if err := os.MkdirAll(dir, 0o755); err != nil {
		return nil, err
	}
	c := &capture{writers: map[string]*os.File{}}
	for _, plane := range []string{"nacos-http", "sdk-grpc"} {
		p := filepath.Join(dir, plane+".jsonl")
		f, err := os.OpenFile(p, os.O_CREATE|os.O_APPEND|os.O_WRONLY, 0o644)
		if err != nil {
			return nil, err
		}
		c.writers[plane] = f
	}
	return c, nil
}

func (c *capture) write(plane string, rec map[string]any) {
	now := time.Now()
	rec["seq"] = seq.Add(1)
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
	if f, ok := c.writers[plane]; ok {
		_, _ = f.Write(append(b, '\n'))
	}
}

func s(v string) *string { return &v }
func i32(v int32) *int32 { return &v }

func nacosFileDescriptor() protoreflect.FileDescriptor {
	optional := descriptorpb.FieldDescriptorProto_LABEL_OPTIONAL
	tmessage := descriptorpb.FieldDescriptorProto_TYPE_MESSAGE

	metadata := &descriptorpb.DescriptorProto{Name: s("Metadata")}
	payload := &descriptorpb.DescriptorProto{
		Name: s("Payload"),
		Field: []*descriptorpb.FieldDescriptorProto{
			{
				Name: s("metadata"), Number: i32(2), Label: optional.Enum(),
				Type: tmessage.Enum(), TypeName: s(".Metadata"), JsonName: s("metadata"),
			},
			{
				Name: s("body"), Number: i32(3), Label: optional.Enum(),
				Type: tmessage.Enum(), TypeName: s(".google.protobuf.Any"), JsonName: s("body"),
			},
		},
	}
	method := func(name string) *descriptorpb.MethodDescriptorProto {
		return &descriptorpb.MethodDescriptorProto{
			Name: s(name), InputType: s(".Payload"), OutputType: s(".Payload"),
		}
	}
	fdProto := &descriptorpb.FileDescriptorProto{
		Name:        s("nacos_grpc_service.proto"),
		Syntax:      s("proto3"),
		Dependency:  []string{"google/protobuf/any.proto"},
		MessageType: []*descriptorpb.DescriptorProto{metadata, payload},
		Service: []*descriptorpb.ServiceDescriptorProto{
			{Name: s("Request"), Method: []*descriptorpb.MethodDescriptorProto{method("request")}},
			{Name: s("BiRequestStream"), Method: []*descriptorpb.MethodDescriptorProto{method("requestBiStream")}},
		},
	}
	fd, err := protodesc.NewFile(fdProto, protoregistry.GlobalFiles)
	if err != nil {
		log.Fatalf("build nacos descriptor: %v", err)
	}
	return fd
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

func b64(b []byte) string { return base64.StdEncoding.EncodeToString(b) }

func startHTTPProxy(addr, upstream, plane string, c *capture) error {
	u, err := url.Parse("http://" + upstream)
	if err != nil {
		return err
	}
	proxy := httputil.NewSingleHostReverseProxy(u)
	proxy.Director = func(req *http.Request) {
		req.URL.Scheme = u.Scheme
		req.URL.Host = u.Host
		req.Host = u.Host
		// ReverseProxy injects X-Forwarded-For with its own peer IP by default.
		// Upstream WebUtils.getRemoteIp prefers X-Forwarded-For over X-Real-IP,
		// so that injection would overwrite the scenario's X-Real-IP and mask
		// real srcIp differences. A nil map entry disables injection only when
		// the client sent no X-Forwarded-For; otherwise the existing value is
		// kept (its first segment survives the append) so this stays a dumb
		// recorder.
		if len(req.Header["X-Forwarded-For"]) == 0 {
			req.Header["X-Forwarded-For"] = nil
		}
	}
	proxy.ModifyResponse = func(resp *http.Response) error {
		body, truncated := readBody(resp.Body)
		_ = resp.Body.Close()
		resp.Body = io.NopCloser(bytes.NewReader(body))
		rec := map[string]any{
			"direction": "S2C",
			"plane":     plane,
			"phase":     "response_read",
			"status":    resp.StatusCode,
			"headers":   resp.Header,
			"body_b64":  b64(body),
			"body_len":  len(body),
		}
		if truncated {
			rec["truncated"] = true
		}
		c.write(plane, rec)
		return nil
	}
	h := http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		body, truncated := readBody(r.Body)
		r.Body = io.NopCloser(bytes.NewReader(body))
		rec := map[string]any{
			"direction": "C2S",
			"plane":     plane,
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
		c.write(plane, rec)
		proxy.ServeHTTP(w, r)
	})
	srv := &http.Server{Addr: addr, Handler: h, ReadHeaderTimeout: 10 * time.Second}
	log.Printf("HTTP proxy %s listening on %s -> %s", plane, addr, upstream)
	return srv.ListenAndServe()
}

type grpcProxy struct {
	capture     *capture
	mu          sync.RWMutex
	clientConns map[string]*grpc.ClientConn
	target      string
	payloadDesc protoreflect.MessageDescriptor
}

// clientKey identifies the inbound SDK TCP connection. Nacos SDKs open one
// gRPC channel (and therefore one remote ip:port) per RpcClient: naming and
// config are distinct channels. A single shared upstream *grpc.ClientConn
// multiplexes all of them onto one TCP connection to the registry, collapsing
// distinct logical connections into one server-side connection id and
// mis-routing config pushes to the naming bi-stream (where the Java SDK has
// no ConfigChangeNotifyRequest handler). Keep one upstream connection per
// inbound client address so the dumb recorder stays transport-transparent.
func clientKey(ctx context.Context) string {
	if p, ok := peer.FromContext(ctx); ok && p.Addr != nil {
		return p.Addr.String()
	}
	return "unknown"
}

func (p *grpcProxy) connForClient(client string) *grpc.ClientConn {
	p.mu.RLock()
	conn := p.clientConns[client]
	p.mu.RUnlock()
	if conn != nil {
		return conn
	}
	p.mu.Lock()
	defer p.mu.Unlock()
	if conn = p.clientConns[client]; conn != nil {
		return conn
	}
	conn, err := grpc.NewClient(p.target, grpc.WithTransportCredentials(insecure.NewCredentials()))
	if err != nil {
		log.Printf("create upstream grpc conn failed for %s: %v", client, err)
		return nil
	}
	p.clientConns[client] = conn
	return conn
}

func (p *grpcProxy) resetConn() {
	p.mu.Lock()
	old := p.clientConns
	p.clientConns = make(map[string]*grpc.ClientConn)
	p.mu.Unlock()
	for _, conn := range old {
		_ = conn.Close()
	}
	log.Printf("upstream grpc conns reset (%d) -> %s", len(old), p.target)
}

type requestService interface {
	Request(context.Context, *dynamicpb.Message) (*dynamicpb.Message, error)
}

type biStreamService interface {
	RequestBiStream(grpc.ServerStream) error
}

func (p *grpcProxy) record(direction, method string, msg *dynamicpb.Message) {
	p.recordWith(direction, method, msg, 0, "")
}

func (p *grpcProxy) recordWith(direction, method string, msg *dynamicpb.Message, streamID uint64, phase string) {
	raw, err := proto.Marshal(msg)
	if err != nil {
		p.capture.write("sdk-grpc", map[string]any{
			"plane": "SDK_GRPC", "direction": direction, "method": method,
			"error": "marshal: " + err.Error(),
		})
		return
	}
	rec := map[string]any{
		"plane":       "SDK_GRPC",
		"direction":   direction,
		"method":      method,
		"payload_b64": b64(raw),
		"payload_len": len(raw),
	}
	if streamID > 0 {
		rec["stream_id"] = streamID
	}
	if phase != "" {
		rec["phase"] = phase
	}
	p.capture.write("sdk-grpc", rec)
}

func (p *grpcProxy) newPayload() *dynamicpb.Message {
	return dynamicpb.NewMessage(p.payloadDesc)
}

func isUpstreamDialError(err error) bool {
	if err == nil {
		return false
	}
	msg := strings.ToLower(err.Error())
	return strings.Contains(msg, "unavailable") || strings.Contains(msg, "i/o timeout") ||
		strings.Contains(msg, "dial tcp")
}

func (p *grpcProxy) Request(ctx context.Context, in *dynamicpb.Message) (*dynamicpb.Message, error) {
	p.recordWith("C2S", "/Request/request", in, 0, "unary_request")
	client := clientKey(ctx)
	conn := p.connForClient(client)
	out := p.newPayload()
	err := conn.Invoke(ctx, "/Request/request", in, out)
	if isUpstreamDialError(err) {
		p.resetConn()
		retryCtx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
		defer cancel()
		conn = p.connForClient(client)
		out = p.newPayload()
		err = conn.Invoke(retryCtx, "/Request/request", in, out)
	}
	if err != nil {
		p.capture.write("sdk-grpc", map[string]any{
			"plane": "SDK_GRPC", "direction": "ERROR", "method": "/Request/request",
			"error": err.Error(),
		})
		return nil, err
	}
	p.recordWith("S2C", "/Request/request", out, 0, "unary_response")
	return out, nil
}

func (p *grpcProxy) RequestBiStream(stream grpc.ServerStream) error {
	ctx := stream.Context()
	streamID := streamSeq.Add(1)
	conn := p.connForClient(clientKey(ctx))
	upstream, err := conn.NewStream(ctx,
		&grpc.StreamDesc{ServerStreams: true, ClientStreams: true},
		"/BiRequestStream/requestBiStream")
	if err != nil {
		return err
	}
	const method = "/BiRequestStream/requestBiStream"
	errCh := make(chan error, 2)
	go func() {
		for {
			in := p.newPayload()
			err := stream.RecvMsg(in)
			if errors.Is(err, io.EOF) {
				_ = upstream.CloseSend()
				errCh <- nil
				return
			}
			if err != nil {
				errCh <- err
				return
			}
			p.recordWith("C2S", method, in, streamID, "stream_request")
			if err := upstream.SendMsg(in); err != nil {
				errCh <- err
				return
			}
		}
	}()
	go func() {
		for {
			out := p.newPayload()
			err := upstream.RecvMsg(out)
			if errors.Is(err, io.EOF) {
				errCh <- nil
				return
			}
			if err != nil {
				if isUpstreamDialError(err) {
					p.resetConn()
				}
				errCh <- err
				return
			}
			p.recordWith("S2C", method, out, streamID, "stream_response")
			if err := stream.SendMsg(out); err != nil {
				errCh <- err
				return
			}
		}
	}()
	for n := 0; n < 2; n++ {
		if err := <-errCh; err != nil {
			return err
		}
	}
	return nil
}

func unaryHandler(srv interface{}, ctx context.Context, dec func(interface{}) error, interceptor grpc.UnaryServerInterceptor) (interface{}, error) {
	in := srv.(*grpcProxy).newPayload()
	if err := dec(in); err != nil {
		return nil, err
	}
	if interceptor == nil {
		return srv.(requestService).Request(ctx, in)
	}
	info := &grpc.UnaryServerInfo{Server: srv, FullMethod: "/Request/request"}
	handler := func(ctx context.Context, req interface{}) (interface{}, error) {
		return srv.(requestService).Request(ctx, req.(*dynamicpb.Message))
	}
	return interceptor(ctx, in, info, handler)
}

func streamHandler(srv interface{}, stream grpc.ServerStream) error {
	return srv.(biStreamService).RequestBiStream(stream)
}

func healthcheck() {
	conn, err := net.DialTimeout("tcp", "127.0.0.1:8848", 2*time.Second)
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
	registryHTTP := os.Getenv("UPSTREAM_REGISTRY_HTTP")
	if registryHTTP == "" {
		registryHTTP = "nacos-upstream:8848"
	}
	registryGRPC := os.Getenv("UPSTREAM_REGISTRY_GRPC")
	if registryGRPC == "" {
		registryGRPC = "nacos-upstream:9848"
	}

	// The registry container gets a new address on restart; keep DNS refresh
	// short so the proxy never dwells on a stale pod IP.
	dns.SetMinResolutionInterval(2 * time.Second)
	dns.SetResolvingTimeout(2 * time.Second)

	fd := nacosFileDescriptor()
	p := &grpcProxy{
		capture:     c,
		clientConns: make(map[string]*grpc.ClientConn),
		target:      registryGRPC,
		payloadDesc: fd.Messages().ByName("Payload"),
	}

	sigCh := make(chan os.Signal, 1)
	signal.Notify(sigCh, syscall.SIGHUP)
	go func() {
		for range sigCh {
			p.resetConn()
		}
	}()
	defer func() {
		signal.Stop(sigCh)
		p.resetConn()
	}()

	grpcServer := grpc.NewServer()
	grpcServer.RegisterService(&grpc.ServiceDesc{
		ServiceName: "Request",
		HandlerType: (*requestService)(nil),
		Methods: []grpc.MethodDesc{{
			MethodName: "request",
			Handler:    unaryHandler,
		}},
	}, p)
	grpcServer.RegisterService(&grpc.ServiceDesc{
		ServiceName: "BiRequestStream",
		HandlerType: (*biStreamService)(nil),
		Streams: []grpc.StreamDesc{{
			StreamName:    "requestBiStream",
			Handler:       streamHandler,
			ServerStreams: true,
			ClientStreams: true,
		}},
	}, p)

	go func() {
		if err := startHTTPProxy(":8848", registryHTTP, "nacos-http", c); err != nil {
			log.Fatalf("registry http proxy: %v", err)
		}
	}()
	lis, err := net.Listen("tcp", ":9848")
	if err != nil {
		log.Fatalf("grpc proxy listen: %v", err)
	}
	log.Printf("SDK gRPC proxy listening on :9848 -> %s", registryGRPC)
	if err := grpcServer.Serve(lis); err != nil {
		log.Fatalf("grpc proxy serve: %v", err)
	}
}
