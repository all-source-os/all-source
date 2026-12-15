package allsource

import (
	"bufio"
	"context"
	"encoding/binary"
	"encoding/json"
	"errors"
	"io"
	"net"
	"net/http"
	"net/http/httptest"
	"testing"
	"time"
)

// wsPeer is the server side of one test WebSocket connection.
type wsPeer struct {
	conn net.Conn
	rw   *bufio.ReadWriter
	req  *http.Request
}

// serveWS starts a server that upgrades every request on
// /api/v1/events/stream and hands the connection to handle.
func serveWS(t *testing.T, handle func(p *wsPeer), fallback http.Handler) *httptest.Server {
	t.Helper()
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.URL.Path != "/api/v1/events/stream" {
			if fallback == nil {
				http.NotFound(w, r)
				return
			}
			fallback.ServeHTTP(w, r)
			return
		}
		conn, rw, err := http.NewResponseController(w).Hijack()
		if err != nil {
			t.Error(err)
			return
		}
		defer conn.Close()
		_, _ = rw.WriteString("HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: " +
			acceptKey(r.Header.Get("Sec-WebSocket-Key")) + "\r\n\r\n")
		_ = rw.Flush()
		handle(&wsPeer{conn: conn, rw: rw, req: r})
	}))
	t.Cleanup(srv.Close)
	return srv
}

// send writes one unmasked server frame.
func (p *wsPeer) send(opcode byte, fin bool, payload []byte) {
	b := byte(opcode)
	if fin {
		b |= 0x80
	}
	frame := []byte{b}
	switch n := len(payload); {
	case n < 126:
		frame = append(frame, byte(n))
	case n <= 0xFFFF:
		frame = append(frame, 126)
		frame = binary.BigEndian.AppendUint16(frame, uint16(n))
	default:
		frame = append(frame, 127)
		frame = binary.BigEndian.AppendUint64(frame, uint64(n))
	}
	_, _ = p.rw.Write(append(frame, payload...))
	_ = p.rw.Flush()
}

func (p *wsPeer) text(s string) { p.send(opText, true, []byte(s)) }

// recv reads one masked client frame.
func (p *wsPeer) recv() (byte, []byte, error) {
	c := &wsConn{conn: p.conn, br: p.rw.Reader}
	_, op, payload, err := c.readFrame()
	return op, payload, err
}

func sampleEventJSON(version int) string {
	b, _ := json.Marshal(map[string]any{
		"id": "evt-1", "event_type": "asset.registered", "entity_id": "BTC",
		"payload": map[string]any{"symbol": "BTC"}, "metadata": map[string]any{},
		"timestamp": "2026-04-17T00:00:00Z", "version": version,
	})
	return string(b)
}

func TestParseReplayFrame(t *testing.T) {
	item, ok, err := parseFrame([]byte(`{"type":"replay","position":42,"event":`+sampleEventJSON(1)+`}`), StreamReplay)
	if err != nil || !ok || item.Kind != StreamItemEvent || *item.Event.Position != 42 || item.Event.Mode != StreamReplay || item.Event.Event.EventType != "asset.registered" {
		t.Fatalf("%+v %t %v", item, ok, err)
	}
}

func TestParseControlFrames(t *testing.T) {
	item, ok, _ := parseFrame([]byte(`{"type":"replay_complete","replayed":17}`), StreamReplay)
	if !ok || item.Kind != StreamItemReplayComplete || item.Replayed != 17 {
		t.Fatalf("%+v", item)
	}
	item, ok, _ = parseFrame([]byte(`{"type":"lagged","missed":99}`), StreamLive)
	if !ok || item.Kind != StreamItemLagged || item.Missed != 99 {
		t.Fatalf("%+v", item)
	}
	for _, skipped := range []string{`{"type":"heartbeat"}`, `{"type":"subscribe","filters":[]}`} {
		if _, ok, err := parseFrame([]byte(skipped), StreamLive); ok || err != nil {
			t.Fatalf("%s: ok %t err %v", skipped, ok, err)
		}
	}
}

func TestParseBareEventIsLive(t *testing.T) {
	item, ok, err := parseFrame([]byte(sampleEventJSON(1)), StreamLive)
	if err != nil || !ok || item.Event.Position != nil || item.Event.Mode != StreamLive || item.Event.Event.EntityID != "BTC" {
		t.Fatalf("%+v %v", item, err)
	}
}

func TestParseBadFrames(t *testing.T) {
	var wsErr *WebSocketError
	if _, _, err := parseFrame([]byte("not json"), StreamLive); !errors.As(err, &wsErr) {
		t.Fatalf("invalid JSON: %v", err)
	}
	if _, _, err := parseFrame([]byte(`{"type":"replay","event":{}}`), StreamReplay); !errors.As(err, &wsErr) {
		t.Fatalf("replay without position: %v", err)
	}
}

func TestBuildWSURL(t *testing.T) {
	cases := map[[2]string]string{
		{"http://localhost:3900", "my-worker"}:      "ws://localhost:3900/api/v1/events/stream?consumer_id=my-worker",
		{"https://core.example.com/", "w1"}:         "wss://core.example.com/api/v1/events/stream?consumer_id=w1",
		{"ws://localhost:3900", "w"}:                "ws://localhost:3900/api/v1/events/stream?consumer_id=w",
		{"http://localhost:3900", "worker with sp"}: "ws://localhost:3900/api/v1/events/stream?consumer_id=worker%20with%20sp",
	}
	for in, want := range cases {
		got, err := buildWSURL(in[0], in[1])
		if err != nil || got != want {
			t.Errorf("buildWSURL(%q, %q) = %q, %v; want %q", in[0], in[1], got, err, want)
		}
	}
	for _, bad := range []string{"localhost:3900", "ftp://x"} {
		var wsErr *WebSocketError
		if _, err := buildWSURL(bad, "w"); !errors.As(err, &wsErr) {
			t.Errorf("buildWSURL(%q) = %v", bad, err)
		}
	}
}

func TestStreamYieldsReplayThenLiveSequence(t *testing.T) {
	subscribed := make(chan map[string]any, 1)
	srv := serveWS(t, func(p *wsPeer) {
		if got := p.req.Header.Get("Authorization"); got != "Bearer test-key" {
			t.Errorf("Authorization %q", got)
		}
		if got := p.req.URL.Query().Get("consumer_id"); got != "test-worker" {
			t.Errorf("consumer_id %q", got)
		}
		_, payload, err := p.recv()
		if err != nil {
			t.Error(err)
			return
		}
		var sub map[string]any
		_ = json.Unmarshal(payload, &sub)
		subscribed <- sub
		p.text(`{"type":"replay","position":1,"event":` + sampleEventJSON(1) + `}`)
		p.send(opPing, true, []byte("hi"))
		// A fragmented replay frame.
		frame := `{"type":"replay","position":2,"event":` + sampleEventJSON(2) + `}`
		p.send(opText, false, []byte(frame[:10]))
		p.send(opContinuation, true, []byte(frame[10:]))
		p.text(`{"type":"replay_complete","replayed":2}`)
		p.text(sampleEventJSON(3))
		if op, payload, err := p.recv(); err != nil || op != opPong || string(payload) != "hi" {
			t.Errorf("pong: op %#x %q %v", op, payload, err)
		}
		p.send(opClose, true, []byte{0x03, 0xE8})
	}, nil)

	stream, err := NewEventStreamClient(srv.URL, "test-key").Connect(context.Background(), "test-worker", []string{"asset.*"})
	if err != nil {
		t.Fatal(err)
	}
	defer stream.Close()
	sub := <-subscribed
	if sub["type"] != "subscribe" || sub["filters"].([]any)[0] != "asset.*" {
		t.Fatalf("subscribe frame %v", sub)
	}

	item, err := stream.Next()
	if err != nil || *item.Event.Position != 1 || item.Event.Mode != StreamReplay {
		t.Fatalf("%+v %v", item, err)
	}
	item, err = stream.Next()
	if err != nil || *item.Event.Position != 2 || item.Event.Event.Version != 2 {
		t.Fatalf("%+v %v", item, err)
	}
	item, err = stream.Next()
	if err != nil || item.Kind != StreamItemReplayComplete || item.Replayed != 2 || stream.Mode() != StreamLive {
		t.Fatalf("%+v %v mode %v", item, err, stream.Mode())
	}
	item, err = stream.Next()
	if err != nil || item.Event.Position != nil || item.Event.Mode != StreamLive {
		t.Fatalf("%+v %v", item, err)
	}
	if _, err := stream.Next(); !errors.Is(err, io.EOF) {
		t.Fatalf("after close: %v", err)
	}
}

func TestConnectUsesTheCredentialProvider(t *testing.T) {
	srv := serveWS(t, func(p *wsPeer) {
		if got := p.req.Header.Get("Authorization"); got != "Bearer minted" {
			t.Errorf("Authorization %q", got)
		}
		_, _, _ = p.recv()
	}, nil)
	client := New("", srv.URL, WithCredentialProvider(CredentialProviderFunc(func(context.Context) (string, error) { return "minted", nil })))
	stream, err := client.EventStreamClient().Connect(context.Background(), "w", nil)
	if err != nil {
		t.Fatal(err)
	}
	stream.Close()
}

func TestConnectRefusedHandshakeCarriesTheAPIError(t *testing.T) {
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		w.WriteHeader(http.StatusUnauthorized)
		_, _ = w.Write([]byte(`{"error":"unauthorized","message":"bad key"}`))
	}))
	defer srv.Close()

	_, err := NewEventStreamClient(srv.URL, "k").Connect(context.Background(), "w", nil)
	var apiErr *APIError
	if !errors.As(err, &apiErr) || !apiErr.IsUnauthorized() {
		t.Fatalf("err %v", err)
	}
}

func TestCloseUnblocksNext(t *testing.T) {
	release := make(chan struct{})
	srv := serveWS(t, func(p *wsPeer) {
		_, _, _ = p.recv()
		<-release
	}, nil)
	defer close(release)
	stream, err := NewEventStreamClient(srv.URL, "k").Connect(context.Background(), "w", nil)
	if err != nil {
		t.Fatal(err)
	}
	done := make(chan error, 1)
	go func() {
		_, err := stream.Next()
		done <- err
	}()
	time.Sleep(50 * time.Millisecond)
	stream.Close()
	select {
	case err := <-done:
		if err == nil {
			t.Fatal("Next returned an item after Close")
		}
	case <-time.After(5 * time.Second):
		t.Fatal("Next still blocked after Close")
	}
}
