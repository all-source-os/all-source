package allsource

import (
	"context"
	"encoding/json"
	"errors"
	"io"
	"net/http"
	"net/http/httptest"
	"strings"
	"sync"
	"testing"
	"time"
)

type counts struct {
	ByEntity map[string]int `json:"by_entity"`
	Total    int            `json:"total"`
}

func countReducer(s *counts, ev *Event) error {
	if s.ByEntity == nil {
		s.ByEntity = map[string]int{}
	}
	if ev.EventType == "boom" {
		return errors.New("reducer refused")
	}
	s.ByEntity[ev.EntityID]++
	s.Total++
	return nil
}

type sliceSource struct{ items []StreamItem }

func (s *sliceSource) Next() (StreamItem, error) {
	if len(s.items) == 0 {
		return StreamItem{}, io.EOF
	}
	item := s.items[0]
	s.items = s.items[1:]
	return item, nil
}

func replayItem(pos int64, entity string, version int) StreamItem {
	return StreamItem{Kind: StreamItemEvent, Event: StreamedEvent{
		Position: &pos, Mode: StreamReplay,
		Event: Event{ID: "e", EntityID: entity, EventType: "asset.updated", Version: version},
	}}
}

// coreRecorder serves the consumer, feed and read-model routes a worker
// calls, and records acks and commits.
type coreRecorder struct {
	mu      sync.Mutex
	acks    []int64
	commits []ReadModelCommit
	rows    map[string]any
}

func (c *coreRecorder) ServeHTTP(w http.ResponseWriter, r *http.Request) {
	c.mu.Lock()
	defer c.mu.Unlock()
	switch {
	case r.Method == http.MethodPost && r.URL.Path == "/api/v1/consumers":
		_, _ = w.Write([]byte(`{"consumer_id":"w","event_type_filters":[],"cursor_position":null}`))
	case r.Method == http.MethodPost && strings.HasSuffix(r.URL.Path, "/ack"):
		var body struct {
			Position int64 `json:"position"`
		}
		_ = json.NewDecoder(r.Body).Decode(&body)
		c.acks = append(c.acks, body.Position)
		_, _ = w.Write([]byte(`{"status":"ok"}`))
	case r.URL.Path == "/api/v1/event-feed":
		_, _ = w.Write([]byte(`{"tenant_id":"t","cursor":{"epoch":2,"position":0},"head":{"epoch":2,"position":9},"events":[],"positions":[],"caught_up":true}`))
	case r.Method == http.MethodGet && strings.HasPrefix(r.URL.Path, "/api/v1/read-models/"):
		rows := map[string]any{}
		if p := r.URL.Query().Get("prefix"); p != "" {
			if row, ok := c.rows[p]; ok {
				rows[p] = row
			}
		}
		b, _ := json.Marshal(map[string]any{"revision": len(c.commits), "content_revision": len(c.commits), "checkpoint": map[string]any{"epoch": 1, "position": 3}, "ready": true, "unchanged": false, "rows": rows, "next": nil})
		_, _ = w.Write(b)
	case r.Method == http.MethodPut && strings.HasPrefix(r.URL.Path, "/api/v1/read-models/"):
		var commit ReadModelCommit
		_ = json.NewDecoder(r.Body).Decode(&commit)
		c.commits = append(c.commits, commit)
		if c.rows == nil {
			c.rows = map[string]any{}
		}
		for k, v := range commit.Changes {
			c.rows[k] = v
		}
		_, _ = w.Write([]byte(`{"revision":1}`))
	default:
		http.NotFound(w, r)
	}
}

func (c *coreRecorder) snapshot() ([]int64, []ReadModelCommit) {
	c.mu.Lock()
	defer c.mu.Unlock()
	return append([]int64(nil), c.acks...), append([]ReadModelCommit(nil), c.commits...)
}

func TestNewProjectionWorkerRequiresNameAndReducer(t *testing.T) {
	c := New("k", "http://x")
	if _, err := NewProjectionWorker(c, ProjectionWorkerConfig[counts]{Reducer: countReducer}); err == nil {
		t.Fatal("no name accepted")
	}
	if _, err := NewProjectionWorker(c, ProjectionWorkerConfig[counts]{Name: "w"}); err == nil {
		t.Fatal("no reducer accepted")
	}
}

func TestRunWithStreamDedupsCheckpointsAndFlushes(t *testing.T) {
	core := &coreRecorder{}
	srv := httptest.NewServer(core)
	defer srv.Close()
	w, err := NewProjectionWorker(New("k", srv.URL), ProjectionWorkerConfig[counts]{
		Name: "w", Reducer: countReducer, CheckpointInterval: 2,
		StateFlush: func(s *counts) []StateEntry {
			var out []StateEntry
			for id, n := range s.ByEntity {
				out = append(out, StateEntry{EntityID: id, State: map[string]any{"n": n}})
			}
			return out
		},
	})
	if err != nil {
		t.Fatal(err)
	}
	src := &sliceSource{items: []StreamItem{
		replayItem(1, "a", 1),
		replayItem(2, "a", 2),
		replayItem(3, "a", 2), // duplicate version: skipped
		replayItem(4, "b", 1),
		{Kind: StreamItemReplayComplete, Replayed: 4},
		{Kind: StreamItemLagged, Missed: 3},
		{Kind: StreamItemEvent, Event: StreamedEvent{Mode: StreamLive, Event: Event{EntityID: "b", Version: 2}}},
	}}
	if err := w.RunWithStream(context.Background(), src); err != nil {
		t.Fatal(err)
	}

	w.ReadState(func(s *counts) {
		if s.Total != 4 || s.ByEntity["a"] != 2 || s.ByEntity["b"] != 2 {
			t.Fatalf("state %+v", s)
		}
	})
	acks, commits := core.snapshot()
	// Interval 2 acks at position 2; replay_complete acks the last replay position, 4.
	if len(acks) != 2 || acks[0] != 2 || acks[1] != 4 {
		t.Fatalf("acks %v", acks)
	}
	if len(commits) != 2 {
		t.Fatalf("%d commits, want replay_complete and end-of-stream flushes", len(commits))
	}
	first := commits[0]
	if first.Checkpoint != (FeedCursor{Epoch: 2, Position: 9}) || !first.Reset || !first.Ready || len(first.Changes) != 2 {
		t.Fatalf("commit %+v: want the feed head, a reset from epoch 1, both rows", first)
	}
}

func TestRunWithStreamReturnsTheReducerError(t *testing.T) {
	w, _ := NewProjectionWorker(New("k", "http://127.0.0.1:1"), ProjectionWorkerConfig[counts]{Name: "w", Reducer: countReducer})
	src := &sliceSource{items: []StreamItem{{Kind: StreamItemEvent, Event: StreamedEvent{Mode: StreamLive, Event: Event{EventType: "boom"}}}}}
	if err := w.RunWithStream(context.Background(), src); err == nil || err.Error() != "reducer refused" {
		t.Fatalf("err %v", err)
	}
}

func TestCommitChunksSplitAtFiveHundredChanges(t *testing.T) {
	entries := make([]StateEntry, 1201)
	for i := range entries {
		entries[i] = StateEntry{EntityID: "k", State: 1}
	}
	chunks := commitChunks(entries)
	if len(chunks) != 3 || len(chunks[0]) != 500 || len(chunks[2]) != 201 {
		t.Fatalf("chunks of %d, %d, %d", len(chunks[0]), len(chunks[1]), len(chunks[2]))
	}
	big := strings.Repeat("x", 100*1024)
	if got := commitChunks([]StateEntry{{"a", big}, {"b", big}}); len(got) != 2 {
		t.Fatalf("%d chunks for two 100 KiB rows", len(got))
	}
}

func TestStartReplaysCheckpointsAndStopsCleanly(t *testing.T) {
	core := &coreRecorder{}
	connects := make(chan struct{}, 4)
	srv := serveWS(t, func(p *wsPeer) {
		connects <- struct{}{}
		if p.req.Header.Get("Authorization") != "Bearer k" {
			t.Errorf("Authorization %q", p.req.Header.Get("Authorization"))
		}
		_, _, _ = p.recv()
		p.text(`{"type":"replay","position":7,"event":` + sampleEventJSON(1) + `}`)
		p.text(`{"type":"replay_complete","replayed":1}`)
		// Hold the connection open until the client closes it.
		for {
			if _, _, err := p.recv(); err != nil {
				return
			}
		}
	}, core)

	w, err := NewProjectionWorker(New("k", srv.URL), ProjectionWorkerConfig[counts]{
		Name: "w", Reducer: countReducer,
		StateFlush: func(s *counts) []StateEntry {
			return []StateEntry{{EntityID: "BTC", State: map[string]any{"n": s.ByEntity["BTC"]}}}
		},
	})
	if err != nil {
		t.Fatal(err)
	}
	h, err := w.Start(context.Background())
	if err != nil {
		t.Fatal(err)
	}
	deadline := time.Now().Add(5 * time.Second)
	for !h.IsCaughtUp() {
		if time.Now().After(deadline) {
			t.Fatal("never caught up")
		}
		time.Sleep(10 * time.Millisecond)
	}
	if h.CurrentPosition() != 7 {
		t.Fatalf("position %d", h.CurrentPosition())
	}
	var row struct {
		N int `json:"n"`
	}
	found, err := h.GetState(context.Background(), "BTC", &row)
	if err != nil || !found || row.N != 1 {
		t.Fatalf("GetState %+v %t %v", row, found, err)
	}

	ctx, cancel := context.WithTimeout(context.Background(), 5*time.Second)
	defer cancel()
	if err := h.Stop(ctx); err != nil {
		t.Fatal(err)
	}
	if h.Err() != nil {
		t.Fatal(h.Err())
	}
	acks, _ := core.snapshot()
	if len(acks) < 2 || acks[len(acks)-1] != 7 {
		t.Fatalf("acks %v: want replay_complete's and the final checkpoint at 7", acks)
	}
	if len(connects) != 1 {
		t.Fatalf("%d connects", len(connects))
	}
}

func TestStartReconnectsAfterTheServerClosesTheStream(t *testing.T) {
	core := &coreRecorder{}
	connects := make(chan struct{}, 8)
	srv := serveWS(t, func(p *wsPeer) {
		connects <- struct{}{}
		_, _, _ = p.recv()
		p.text(`{"type":"replay_complete","replayed":0}`)
		p.send(opClose, true, nil)
	}, core)

	w, _ := NewProjectionWorker(New("k", srv.URL), ProjectionWorkerConfig[counts]{Name: "w", Reducer: countReducer})
	h, err := w.Start(context.Background())
	if err != nil {
		t.Fatal(err)
	}
	defer h.Stop(context.Background())
	for range 2 {
		select {
		case <-connects:
		case <-time.After(5 * time.Second):
			t.Fatal("worker did not reconnect")
		}
	}
}

func TestStartStopsOnAReducerError(t *testing.T) {
	core := &coreRecorder{}
	srv := serveWS(t, func(p *wsPeer) {
		_, _, _ = p.recv()
		p.text(`{"id":"x","event_type":"boom","entity_id":"e","payload":{},"timestamp":"t","version":1}`)
		for {
			if _, _, err := p.recv(); err != nil {
				return
			}
		}
	}, core)

	w, _ := NewProjectionWorker(New("k", srv.URL), ProjectionWorkerConfig[counts]{Name: "w", Reducer: countReducer})
	h, err := w.Start(context.Background())
	if err != nil {
		t.Fatal(err)
	}
	select {
	case <-h.Done():
	case <-time.After(5 * time.Second):
		t.Fatal("worker kept running after a reducer error")
	}
	if h.Err() == nil || h.Err().Error() != "reducer refused" {
		t.Fatalf("Err %v", h.Err())
	}
}
