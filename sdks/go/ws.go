package allsource

import (
	"bufio"
	"context"
	"crypto/rand"
	"crypto/sha1"
	"crypto/tls"
	"encoding/base64"
	"encoding/binary"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net"
	"net/http"
	"strings"
	"sync"
)

// StreamMode is the phase of an event stream.
type StreamMode int

const (
	// StreamReplay is catch-up replay: Position is authoritative.
	StreamReplay StreamMode = iota
	// StreamLive is live delivery: Position is nil.
	StreamLive
)

// StreamedEvent is one event received on the stream.
type StreamedEvent struct {
	// Position is the WAL offset during replay, nil during live delivery.
	Position *int64
	Event    Event
	Mode     StreamMode
}

// StreamItemKind says which field of a StreamItem is set.
type StreamItemKind int

const (
	// StreamItemEvent carries Event.
	StreamItemEvent StreamItemKind = iota
	// StreamItemReplayComplete ends catch-up; Replayed events were replayed
	// and what follows is live.
	StreamItemReplayComplete
	// StreamItemLagged: the server's broadcast channel overflowed and Missed
	// events were dropped. Reconnect from a known position to catch up.
	StreamItemLagged
)

// StreamItem is one item from an EventStream.
type StreamItem struct {
	Kind     StreamItemKind
	Event    StreamedEvent
	Replayed int64
	Missed   int64
}

// WebSocketError is a failure of the event-stream transport or a malformed
// frame.
type WebSocketError struct {
	Msg string
	Err error
}

func (e *WebSocketError) Error() string {
	if e.Err != nil {
		return "allsource: websocket: " + e.Msg + ": " + e.Err.Error()
	}
	return "allsource: websocket: " + e.Msg
}

func (e *WebSocketError) Unwrap() error { return e.Err }

// EventStreamClient opens subscriptions to Core's
// /api/v1/events/stream. It speaks RFC 6455 over the standard library.
type EventStreamClient struct {
	baseURL string
	apiKey  string
	cred    CredentialProvider
}

// NewEventStreamClient points at a Core base URL such as
// http://localhost:3900 and authenticates with apiKey.
func NewEventStreamClient(baseURL, apiKey string) *EventStreamClient {
	return &EventStreamClient{baseURL: baseURL, apiKey: apiKey}
}

// NewEventStreamClientWithCredentialProvider asks p for the bearer on every
// connect.
func NewEventStreamClientWithCredentialProvider(baseURL string, p CredentialProvider) *EventStreamClient {
	return &EventStreamClient{baseURL: baseURL, cred: p}
}

// EventStreamClient returns a stream client with this client's base URL and
// credential.
func (c *Client) EventStreamClient() *EventStreamClient {
	return &EventStreamClient{baseURL: c.baseURL, apiKey: c.apiKey, cred: c.cred}
}

// Connect opens a subscription for the durable consumer consumerID; Core
// replays every event since its last ack, then switches to live delivery.
// filters are event-type prefixes such as "asset.*", sent in the subscribe
// frame. ctx bounds the handshake only; Close ends the stream.
func (s *EventStreamClient) Connect(ctx context.Context, consumerID string, filters []string) (*EventStream, error) {
	target, err := buildWSURL(s.baseURL, consumerID)
	if err != nil {
		return nil, err
	}
	bearer := s.apiKey
	if s.cred != nil {
		bearer, err = s.cred.Bearer(ctx)
		if err != nil {
			return nil, &CredentialError{Err: err}
		}
		if bearer == "" {
			return nil, &CredentialError{Err: ErrNoCredential}
		}
	}
	conn, err := dialWebSocket(ctx, target, http.Header{"Authorization": {"Bearer " + bearer}})
	if err != nil {
		return nil, err
	}
	if filters == nil {
		filters = []string{}
	}
	subscribe, _ := json.Marshal(map[string]any{"type": "subscribe", "filters": filters})
	if err := conn.writeFrame(opText, subscribe); err != nil {
		conn.close()
		return nil, &WebSocketError{Msg: "subscribe send failed", Err: err}
	}
	return &EventStream{conn: conn, mode: StreamReplay}, nil
}

// EventStream is a live subscription. Next is not safe for concurrent use;
// Close may be called from any goroutine.
type EventStream struct {
	conn *wsConn
	mode StreamMode
}

// Mode is StreamReplay until a replay_complete frame, then StreamLive.
func (s *EventStream) Mode() StreamMode { return s.mode }

// Next returns the next item. It returns io.EOF when the server closes the
// stream.
func (s *EventStream) Next() (StreamItem, error) {
	for {
		payload, err := s.conn.readMessage()
		if err != nil {
			if errors.Is(err, io.EOF) {
				return StreamItem{}, io.EOF
			}
			return StreamItem{}, &WebSocketError{Msg: "read failed", Err: err}
		}
		item, ok, err := parseFrame(payload, s.mode)
		if err != nil {
			return StreamItem{}, err
		}
		if !ok {
			continue
		}
		if item.Kind == StreamItemReplayComplete {
			s.mode = StreamLive
		}
		return item, nil
	}
}

// Close sends a close frame and closes the connection.
func (s *EventStream) Close() error {
	return s.conn.close()
}

func buildWSURL(baseURL, consumerID string) (string, error) {
	trimmed := strings.TrimRight(baseURL, "/")
	scheme, host, ok := strings.Cut(trimmed, "://")
	if !ok {
		return "", &WebSocketError{Msg: "invalid base URL (missing scheme): " + baseURL}
	}
	switch scheme {
	case "http":
		scheme = "ws"
	case "https":
		scheme = "wss"
	case "ws", "wss":
	default:
		return "", &WebSocketError{Msg: fmt.Sprintf("unsupported scheme %q (expected http, https, ws or wss)", scheme)}
	}
	return scheme + "://" + host + "/api/v1/events/stream?consumer_id=" + pathSegment(consumerID), nil
}

// parseFrame decodes one text frame. ok is false for a frame to skip: the
// echo of our subscribe, or a type this SDK does not know.
func parseFrame(text []byte, mode StreamMode) (StreamItem, bool, error) {
	var tagged struct {
		Type     *string         `json:"type"`
		Position *int64          `json:"position"`
		Event    json.RawMessage `json:"event"`
		Replayed int64           `json:"replayed"`
		Missed   int64           `json:"missed"`
	}
	if err := json.Unmarshal(text, &tagged); err != nil {
		return StreamItem{}, false, &WebSocketError{Msg: "invalid JSON frame", Err: err}
	}
	if tagged.Type == nil {
		var ev Event
		if err := json.Unmarshal(text, &ev); err != nil {
			return StreamItem{}, false, &WebSocketError{Msg: "invalid event frame", Err: err}
		}
		return StreamItem{Kind: StreamItemEvent, Event: StreamedEvent{Event: ev, Mode: mode}}, true, nil
	}
	switch *tagged.Type {
	case "replay":
		if tagged.Position == nil {
			return StreamItem{}, false, &WebSocketError{Msg: "replay frame missing position"}
		}
		if len(tagged.Event) == 0 {
			return StreamItem{}, false, &WebSocketError{Msg: "replay frame missing event"}
		}
		var ev Event
		if err := json.Unmarshal(tagged.Event, &ev); err != nil {
			return StreamItem{}, false, &WebSocketError{Msg: "invalid replay event", Err: err}
		}
		return StreamItem{Kind: StreamItemEvent, Event: StreamedEvent{Position: tagged.Position, Event: ev, Mode: StreamReplay}}, true, nil
	case "replay_complete":
		return StreamItem{Kind: StreamItemReplayComplete, Replayed: tagged.Replayed}, true, nil
	case "lagged":
		return StreamItem{Kind: StreamItemLagged, Missed: tagged.Missed}, true, nil
	default:
		return StreamItem{}, false, nil
	}
}

// RFC 6455 client: masked writes, unmasked reads, fragments reassembled,
// pings answered.

const (
	opContinuation = 0x0
	opText         = 0x1
	opBinary       = 0x2
	opClose        = 0x8
	opPing         = 0x9
	opPong         = 0xA

	wsGUID = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11"
	// maxMessageBytes bounds one reassembled message, so a broken server
	// cannot make the client allocate without limit.
	maxMessageBytes = 64 << 20
)

type wsConn struct {
	conn    net.Conn
	br      *bufio.Reader
	writeMu sync.Mutex
	closed  sync.Once
}

func dialWebSocket(ctx context.Context, target string, header http.Header) (*wsConn, error) {
	scheme, rest, _ := strings.Cut(target, "://")
	hostPort, _, _ := strings.Cut(rest, "/")
	host := hostPort
	if _, _, err := net.SplitHostPort(hostPort); err != nil {
		if scheme == "wss" {
			hostPort += ":443"
		} else {
			hostPort += ":80"
		}
	} else {
		host, _, _ = net.SplitHostPort(hostPort)
	}

	var conn net.Conn
	var err error
	if scheme == "wss" {
		d := &tls.Dialer{Config: &tls.Config{ServerName: host, MinVersion: tls.VersionTLS12}}
		conn, err = d.DialContext(ctx, "tcp", hostPort)
	} else {
		var d net.Dialer
		conn, err = d.DialContext(ctx, "tcp", hostPort)
	}
	if err != nil {
		return nil, &WebSocketError{Msg: "connect failed", Err: err}
	}
	stop := context.AfterFunc(ctx, func() { conn.Close() })
	defer stop()

	var key [16]byte
	if _, err := rand.Read(key[:]); err != nil {
		conn.Close()
		return nil, &WebSocketError{Msg: "handshake key", Err: err}
	}
	secKey := base64.StdEncoding.EncodeToString(key[:])
	req, err := http.NewRequest(http.MethodGet, "http"+strings.TrimPrefix(target, "ws"), nil)
	if err != nil {
		conn.Close()
		return nil, &WebSocketError{Msg: "build request", Err: err}
	}
	for name, values := range header {
		req.Header[name] = values
	}
	req.Header.Set("Upgrade", "websocket")
	req.Header.Set("Connection", "Upgrade")
	req.Header.Set("Sec-WebSocket-Key", secKey)
	req.Header.Set("Sec-WebSocket-Version", "13")
	if err := req.Write(conn); err != nil {
		conn.Close()
		return nil, &WebSocketError{Msg: "connect failed", Err: err}
	}
	br := bufio.NewReader(conn)
	resp, err := http.ReadResponse(br, req)
	if err != nil {
		conn.Close()
		return nil, &WebSocketError{Msg: "connect failed", Err: err}
	}
	if resp.StatusCode != http.StatusSwitchingProtocols {
		body, _ := io.ReadAll(io.LimitReader(resp.Body, 4096))
		resp.Body.Close()
		conn.Close()
		apiErr := parseAPIError(body, resp.StatusCode)
		return nil, &WebSocketError{Msg: fmt.Sprintf("handshake answered %d", resp.StatusCode), Err: apiErr}
	}
	if resp.Header.Get("Sec-WebSocket-Accept") != acceptKey(secKey) {
		conn.Close()
		return nil, &WebSocketError{Msg: "handshake: bad Sec-WebSocket-Accept"}
	}
	if ctx.Err() != nil {
		conn.Close()
		return nil, &WebSocketError{Msg: "connect failed", Err: ctx.Err()}
	}
	return &wsConn{conn: conn, br: br}, nil
}

func acceptKey(key string) string {
	sum := sha1.Sum([]byte(key + wsGUID))
	return base64.StdEncoding.EncodeToString(sum[:])
}

func (c *wsConn) writeFrame(opcode byte, payload []byte) error {
	header := make([]byte, 0, 14)
	header = append(header, 0x80|opcode)
	n := len(payload)
	switch {
	case n < 126:
		header = append(header, 0x80|byte(n))
	case n <= 0xFFFF:
		header = append(header, 0x80|126)
		header = binary.BigEndian.AppendUint16(header, uint16(n))
	default:
		header = append(header, 0x80|127)
		header = binary.BigEndian.AppendUint64(header, uint64(n))
	}
	var mask [4]byte
	if _, err := rand.Read(mask[:]); err != nil {
		return err
	}
	header = append(header, mask[:]...)
	masked := make([]byte, n)
	for i := range payload {
		masked[i] = payload[i] ^ mask[i%4]
	}
	c.writeMu.Lock()
	defer c.writeMu.Unlock()
	_, err := c.conn.Write(append(header, masked...))
	return err
}

// readMessage returns the next text or binary message. A close frame, or the
// connection ending, is io.EOF.
func (c *wsConn) readMessage() ([]byte, error) {
	var message []byte
	var started bool
	for {
		fin, opcode, payload, err := c.readFrame()
		if err != nil {
			if errors.Is(err, io.EOF) || errors.Is(err, io.ErrUnexpectedEOF) || errors.Is(err, net.ErrClosed) {
				return nil, io.EOF
			}
			return nil, err
		}
		switch opcode {
		case opPing:
			if err := c.writeFrame(opPong, payload); err != nil {
				return nil, err
			}
			continue
		case opPong:
			continue
		case opClose:
			_ = c.writeFrame(opClose, nil)
			return nil, io.EOF
		case opText, opBinary:
			if started {
				return nil, errors.New("new message inside a fragmented one")
			}
			started = true
			message = payload
		case opContinuation:
			if !started {
				return nil, errors.New("continuation frame without a message")
			}
			message = append(message, payload...)
		default:
			return nil, fmt.Errorf("unknown opcode %#x", opcode)
		}
		if len(message) > maxMessageBytes {
			return nil, fmt.Errorf("message over %d bytes", maxMessageBytes)
		}
		if fin {
			return message, nil
		}
	}
}

func (c *wsConn) readFrame() (fin bool, opcode byte, payload []byte, err error) {
	var head [2]byte
	if _, err = io.ReadFull(c.br, head[:]); err != nil {
		return
	}
	fin = head[0]&0x80 != 0
	opcode = head[0] & 0x0F
	masked := head[1]&0x80 != 0
	n := uint64(head[1] & 0x7F)
	switch n {
	case 126:
		var ext [2]byte
		if _, err = io.ReadFull(c.br, ext[:]); err != nil {
			return
		}
		n = uint64(binary.BigEndian.Uint16(ext[:]))
	case 127:
		var ext [8]byte
		if _, err = io.ReadFull(c.br, ext[:]); err != nil {
			return
		}
		n = binary.BigEndian.Uint64(ext[:])
	}
	if n > maxMessageBytes {
		err = fmt.Errorf("frame of %d bytes", n)
		return
	}
	var mask [4]byte
	if masked {
		if _, err = io.ReadFull(c.br, mask[:]); err != nil {
			return
		}
	}
	payload = make([]byte, n)
	if _, err = io.ReadFull(c.br, payload); err != nil {
		return
	}
	if masked {
		for i := range payload {
			payload[i] ^= mask[i%4]
		}
	}
	return
}

func (c *wsConn) close() error {
	var err error
	c.closed.Do(func() {
		_ = c.writeFrame(opClose, []byte{0x03, 0xE8})
		err = c.conn.Close()
	})
	return err
}
