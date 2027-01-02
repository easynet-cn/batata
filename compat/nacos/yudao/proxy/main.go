package main

// Compatibility recording proxy.
//
// Design contract: this binary is a dumb recorder. It forwards traffic and
// writes the most raw form it can obtain to JSONL. It does NOT parse payloads,
// normalize fields, or redact secrets. All interpretation (protobuf wire
// decoding, JSON field diff, dynamic-field normalization, redaction for
// reports) lives in the offline analyzer: scripts/analyze_captures.py.
//
// Planes recorded:
//   - nacos-http  : HTTP to the registry (8848 alias)
//   - yudao-http  : HTTP to the yudao gateway (48080)
//   - sdk-grpc    : SDK gRPC to the registry (9848), full Payload bytes
// SERVER_GRPC/9849 is deliberately out of scope.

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
	"google.golang.org/grpc/resolver/dns"
	"google.golang.org/protobuf/proto"
	"google.golang.org/protobuf/reflect/protodesc"
	"google.golang.org/protobuf/reflect/protoreflect"
	"google.golang.org/protobuf/reflect/protoregistry"
	"google.golang.org/protobuf/types/descriptorpb"
	"google.golang.org/protobuf/types/dynamicpb"
)

const maxCaptureBytes = 4 << 20

var (
	seq          atomic.Uint64
	processStart = time.Now()
)

type capture struct {
	mu      sync.Mutex
	writers map[string]*os.File
}

func newCapture(dir string) (*capture, error) {
	if err := os.MkdirAll(dir, 0o755); err != nil {
		return nil, err
	}
	c := &capture{writers: map[string]*os.File{}}
	for _, plane := range []string{"yudao-http", "nacos-http", "sdk-grpc"} {
		p := filepath.Join(dir, plane+".jsonl")
		f, err := os.OpenFile(p, os.O_CREATE|os.O_APPEND|os.O_WRONLY, 0o644)
		if err != nil {
			return nil, err
		}
		c.writers[plane] = f
	}
	return c, nil
}

// write stamps every record with the same monotonic clock fields used by the
// other compat recording proxies (ts_ns / elapsed_ns). Pairing and latency
// computation stay entirely in the offline analyzer; the proxy never parses
// payloads or measures a request itself.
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

// Minimal descriptor: enough for grpc-go to decode/re-encode the Payload
// envelope. Metadata and Any.value are kept as raw bytes (unknown fields and
// Any.value are preserved byte-for-byte by proto re-encoding).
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
	}
	proxy.ModifyResponse = func(resp *http.Response) error {
		body, truncated := readBody(resp.Body)
		_ = resp.Body.Close()
		resp.Body = io.NopCloser(bytes.NewReader(body))
		rec := map[string]any{
			"direction": "S2C",
			"plane":     plane,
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
	conn        *grpc.ClientConn
	target      string
	payloadDesc protoreflect.MessageDescriptor
}

func (p *grpcProxy) getConn() *grpc.ClientConn {
	p.mu.RLock()
	defer p.mu.RUnlock()
	return p.conn
}

// resetConn replaces the upstream ClientConn so the next RPC/bidi stream
// resolves the registry address from scratch. Downstream client connections
// are untouched; only the proxy-to-registry leg is rebuilt.
func (p *grpcProxy) resetConn() {
	conn, err := grpc.NewClient(p.target, grpc.WithTransportCredentials(insecure.NewCredentials()))
	if err != nil {
		log.Printf("reset upstream grpc conn failed: %v", err)
		return
	}
	p.mu.Lock()
	old := p.conn
	p.conn = conn
	p.mu.Unlock()
	if old != nil {
		_ = old.Close()
	}
	log.Printf("upstream grpc conn reset -> %s", p.target)
}

type requestService interface {
	Request(context.Context, *dynamicpb.Message) (*dynamicpb.Message, error)
}

type biStreamService interface {
	RequestBiStream(grpc.ServerStream) error
}

// record stores the full marshaled Payload envelope as raw bytes. No field
// extraction, no JSON decoding, no redaction.
func (p *grpcProxy) record(direction, method string, msg *dynamicpb.Message) {
	raw, err := proto.Marshal(msg)
	if err != nil {
		p.capture.write("sdk-grpc", map[string]any{
			"plane": "SDK_GRPC", "direction": direction, "method": method,
			"error": "marshal: " + err.Error(),
		})
		return
	}
	p.capture.write("sdk-grpc", map[string]any{
		"plane":       "SDK_GRPC",
		"direction":   direction,
		"method":      method,
		"payload_b64": b64(raw),
		"payload_len": len(raw),
	})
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
	p.record("C2S", "/Request/request", in)
	out := p.newPayload()
	err := p.getConn().Invoke(ctx, "/Request/request", in, out)
	if isUpstreamDialError(err) {
		p.resetConn()
		retryCtx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
		defer cancel()
		out = p.newPayload()
		err = p.getConn().Invoke(retryCtx, "/Request/request", in, out)
	}
	if err != nil {
		p.capture.write("sdk-grpc", map[string]any{
			"plane": "SDK_GRPC", "direction": "ERROR", "method": "/Request/request",
			"error": err.Error(),
		})
		return nil, err
	}
	p.record("S2C", "/Request/request", out)
	return out, nil
}

func (p *grpcProxy) RequestBiStream(stream grpc.ServerStream) error {
	ctx := stream.Context()
	upstream, err := p.getConn().NewStream(ctx,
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
			p.record("C2S", method, in)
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
			p.record("S2C", method, out)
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
	gatewayHTTP := os.Getenv("UPSTREAM_GATEWAY_HTTP")
	if gatewayHTTP == "" {
		gatewayHTTP = "gateway:48080"
	}

	// Registry containers get a new address on restart. The default DNS
	// refresh minimum is too slow for a lockstep restart and leaves the proxy
	// dialling a stale pod IP; 2s keeps A/B captures complete without changing
	// client-visible traffic.
	dns.SetMinResolutionInterval(2 * time.Second)
	dns.SetResolvingTimeout(2 * time.Second)

	conn, err := grpc.NewClient(registryGRPC, grpc.WithTransportCredentials(insecure.NewCredentials()))
	if err != nil {
		log.Fatalf("create upstream grpc conn: %v", err)
	}

	fd := nacosFileDescriptor()
	p := &grpcProxy{
		capture:     c,
		conn:        conn,
		target:      registryGRPC,
		payloadDesc: fd.Messages().ByName("Payload"),
	}

	// The runner sends SIGHUP after a lockstep registry restart. Keep the
	// downstream connections alive but rebuild only the upstream gRPC conn.
	sigCh := make(chan os.Signal, 1)
	signal.Notify(sigCh, syscall.SIGHUP)
	go func() {
		for range sigCh {
			p.resetConn()
		}
	}()
	defer func() {
		signal.Stop(sigCh)
		_ = p.getConn().Close()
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
	go func() {
		if err := startHTTPProxy(":48080", gatewayHTTP, "yudao-http", c); err != nil {
			log.Fatalf("yudao http proxy: %v", err)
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
