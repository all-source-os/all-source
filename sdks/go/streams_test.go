package allsource

import (
	"context"
	"net/http"
	"net/http/httptest"
	"testing"
)

func TestStreamsOptionsSendTheFlagSortLimitAndOffset(t *testing.T) {
	got := StreamsOptions{WithBytes: true, Sort: StreamSortBytes, Limit: 20, Offset: 40}.params().Encode()
	if got != "limit=20&offset=40&sort=bytes&with_bytes=true" {
		t.Fatalf("params %s", got)
	}
	if len(StreamsOptions{}.params()) != 0 {
		t.Fatal("a plain listing sent params")
	}
}

func listStreams(t *testing.T, body string, opts StreamsOptions) *ListStreamsResponse {
	t.Helper()
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.URL.Path != "/api/v1/streams" {
			t.Errorf("path %s", r.URL.Path)
		}
		_, _ = w.Write([]byte(body))
	}))
	defer srv.Close()
	resp, err := New("k", srv.URL).ListStreams(context.Background(), opts)
	if err != nil {
		t.Fatal(err)
	}
	return resp
}

func TestListStreamsDecodesSizedStreams(t *testing.T) {
	resp := listStreams(t, `{"streams":[{"stream_id":"order-1","event_count":3,"last_event_at":"2026-11-01T00:00:00Z","estimated_bytes":4096,"events_last_7d":2}],"total":9,"complete":true}`,
		StreamsOptions{WithBytes: true, Sort: StreamSortBytes})
	s := resp.Streams[0]
	if resp.Total != 9 || !resp.Complete || s.StreamID != "order-1" || *s.EstimatedBytes != 4096 || *s.EventsLast7d != 2 {
		t.Fatalf("%+v", resp)
	}
}

func TestListStreamsCompleteness(t *testing.T) {
	cases := []struct {
		name string
		body string
		opts StreamsOptions
		want string
	}{
		{"interrupted scan", `{"streams":[],"total":0,"complete":false}`, StreamsOptions{WithBytes: true}, StreamsScanInterrupted},
		{"sized, no completeness", `{"streams":[{"stream_id":"a","event_count":1,"last_event_at":null}],"total":1}`, StreamsOptions{WithBytes: true}, StreamsBytesUnavailable},
		{"sized, one stream unsized", `{"streams":[{"stream_id":"a","event_count":1,"last_event_at":null,"estimated_bytes":10,"events_last_7d":1},{"stream_id":"b","event_count":1,"last_event_at":null}],"total":2,"complete":true}`, StreamsOptions{WithBytes: true}, StreamsBytesUnavailable},
		{"sized, missing seven-day count", `{"streams":[{"stream_id":"a","event_count":1,"last_event_at":null,"estimated_bytes":10}],"total":1,"complete":true}`, StreamsOptions{WithBytes: true}, StreamsBytesUnavailable},
		{"core's reason", `{"streams":[],"total":0,"complete":false,"reason":"no_tenant"}`, StreamsOptions{}, "no_tenant"},
		{"plain, no completeness", `{"streams":[],"total":0}`, StreamsOptions{}, StreamsCompletenessUnknown},
		{"plain, complete", `{"streams":[],"total":0,"complete":true}`, StreamsOptions{}, ""},
	}
	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			resp := listStreams(t, tc.body, tc.opts)
			if resp.Incomplete != tc.want || resp.Complete != (tc.want == "") {
				t.Fatalf("complete %t incomplete %q, want %q", resp.Complete, resp.Incomplete, tc.want)
			}
		})
	}
}

func TestListStreamsWithoutBytesLeavesSizesNil(t *testing.T) {
	resp := listStreams(t, `{"streams":[{"stream_id":"a","event_count":1,"last_event_at":null}],"total":1}`, StreamsOptions{})
	if resp.Streams[0].EstimatedBytes != nil || resp.Streams[0].EventsLast7d != nil {
		t.Fatalf("%+v", resp.Streams[0])
	}
}

func TestTenantStatsWithoutACensusIsAnError(t *testing.T) {
	srv, client := setupTestServer(func(w http.ResponseWriter, r *http.Request) {
		_, _ = w.Write([]byte(`{"total_events":5,"oldest_event":null,"newest_event":null}`))
	})
	defer srv.Close()

	if stats, err := client.TenantStats(context.Background()); err == nil {
		t.Fatalf("got %+v, want an error", stats)
	}
}

func TestTenantStatsDecodesCensusAndRange(t *testing.T) {
	srv, client := setupTestServer(func(w http.ResponseWriter, r *http.Request) {
		if r.URL.Path != "/api/v1/stats" {
			t.Errorf("path %s", r.URL.Path)
		}
		_, _ = w.Write([]byte(`{"total_events":5,"total_entities":2,"event_types":{"order.placed":3,"user.created":2},"oldest_event":"2026-10-01T00:00:00Z","newest_event":"2026-11-01T00:00:00Z"}`))
	})
	defer srv.Close()

	stats, err := client.TenantStats(context.Background())
	if err != nil {
		t.Fatal(err)
	}
	if stats.EventTypes["order.placed"] != 3 || stats.EventTypes["user.created"] != 2 || *stats.Oldest != "2026-10-01T00:00:00Z" || *stats.Newest != "2026-11-01T00:00:00Z" {
		t.Fatalf("%+v", stats)
	}
}
