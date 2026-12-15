package allsource

import (
	"compress/gzip"
	"context"
	"errors"
	"fmt"
	"net/http"
	"strconv"
	"strings"
	"sync"
	"testing"
)

// pagedEvents serves total events in pages, honouring limit and offset, and
// records each request.
type pagedEvents struct {
	mu       sync.Mutex
	total    int
	requests []*http.Request
}

func (p *pagedEvents) ServeHTTP(w http.ResponseWriter, r *http.Request) {
	p.mu.Lock()
	p.requests = append(p.requests, r)
	p.mu.Unlock()
	limit, _ := strconv.Atoi(r.URL.Query().Get("limit"))
	offset, _ := strconv.Atoi(r.URL.Query().Get("offset"))
	end := min(offset+limit, p.total)
	var events []string
	for i := offset; i < end; i++ {
		events = append(events, fmt.Sprintf(`{"id":"evt-%d","event_type":"t.created","entity_id":"e","payload":{},"timestamp":"2026-01-01T00:00:00Z","version":1}`, i))
	}
	fmt.Fprintf(w, `{"events":[%s],"count":%d,"has_more":%t}`, strings.Join(events, ","), len(events), end < p.total)
}

func (p *pagedEvents) received() []*http.Request {
	p.mu.Lock()
	defer p.mu.Unlock()
	return append([]*http.Request(nil), p.requests...)
}

func TestEventPaginatorSendsOneReadIDOnEveryPage(t *testing.T) {
	pages := &pagedEvents{total: 5}
	srv, client := setupTestServer(pages.ServeHTTP)
	defer srv.Close()

	all, err := client.QueryPaged(QueryOptions{Limit: 2}).CollectAll(context.Background())
	if err != nil {
		t.Fatal(err)
	}
	if len(all) != 5 {
		t.Fatalf("got %d events", len(all))
	}
	reqs := pages.received()
	if len(reqs) != 3 {
		t.Fatalf("%d requests, want 3", len(reqs))
	}
	id := reqs[0].Header.Get("X-Allsource-Read-Id")
	if _, err := ParseReadID(id); err != nil {
		t.Fatalf("read id %q: %v", id, err)
	}
	for i, r := range reqs {
		if got := r.Header.Get("X-Allsource-Read-Id"); got != id {
			t.Errorf("page %d read id %q, want %q", i, got, id)
		}
		if r.URL.Query().Has("read_id") {
			t.Errorf("page %d sent the read id as a query parameter", i)
		}
	}
}

func TestTwoWalksGetTwoReadIDs(t *testing.T) {
	pages := &pagedEvents{total: 1}
	srv, client := setupTestServer(pages.ServeHTTP)
	defer srv.Close()

	for range 2 {
		if _, err := client.QueryPaged(QueryOptions{}).CollectAll(context.Background()); err != nil {
			t.Fatal(err)
		}
	}
	reqs := pages.received()
	if reqs[0].Header.Get("X-Allsource-Read-Id") == reqs[1].Header.Get("X-Allsource-Read-Id") {
		t.Fatal("two walks shared a read id")
	}
}

func TestReadIDIsSixteenLowercaseHex(t *testing.T) {
	for range 20 {
		if _, err := ParseReadID(string(NewReadID())); err != nil {
			t.Fatal(err)
		}
	}
	for _, bad := range []string{"", "0123456789abcde", "0123456789ABCDEF", "0123456789abcdeg", "0123456789abcdef0"} {
		if _, err := ParseReadID(bad); !errors.Is(err, ErrInvalidReadID) {
			t.Errorf("ParseReadID(%q) = %v", bad, err)
		}
	}
}

func TestQueryMetaCarriesETagRateLimitAndBodyBytes(t *testing.T) {
	body := `{"events":[],"count":0}`
	srv, client := setupTestServer(func(w http.ResponseWriter, r *http.Request) {
		w.Header().Set("ETag", `W/"abc"`)
		w.Header().Set("RateLimit", `"default";r=99;t=60`)
		w.Header().Set("RateLimit-Policy", `"default";q=100;w=60`)
		_, _ = w.Write([]byte(body))
	})
	defer srv.Close()

	el, err := client.Query(context.Background(), QueryOptions{})
	if err != nil {
		t.Fatal(err)
	}
	want := ResponseMeta{ETag: `W/"abc"`, RateLimit: `"default";r=99;t=60`, RateLimitPolicy: `"default";q=100;w=60`, BodyBytes: int64(len(body))}
	if el.Meta != want {
		t.Fatalf("meta %+v, want %+v", el.Meta, want)
	}
	if el.ETag != want.ETag {
		t.Fatalf("ETag %q", el.ETag)
	}
}

func TestQueryNotModifiedCarriesThe304Meta(t *testing.T) {
	srv, client := setupTestServer(func(w http.ResponseWriter, r *http.Request) {
		if r.Header.Get("If-None-Match") != `"v1"` {
			t.Errorf("If-None-Match %q", r.Header.Get("If-None-Match"))
		}
		w.Header().Set("ETag", `"v1"`)
		w.Header().Set("RateLimit", "r=5")
		w.WriteHeader(http.StatusNotModified)
	})
	defer srv.Close()

	_, err := client.Query(context.Background(), QueryOptions{IfNoneMatch: `"v1"`})
	var nm *NotModifiedError
	if !errors.As(err, &nm) || !errors.Is(err, ErrNotModified) {
		t.Fatalf("err %v", err)
	}
	if nm.Meta.ETag != `"v1"` || nm.Meta.RateLimit != "r=5" || nm.Meta.BodyBytes != 0 {
		t.Fatalf("meta %+v", nm.Meta)
	}
}

func TestQuerySendsPrefixPayloadFilterAndOrder(t *testing.T) {
	srv, client := setupTestServer(func(w http.ResponseWriter, r *http.Request) {
		q := r.URL.Query()
		if q.Get("event_type_prefix") != "order." || q.Get("order") != "desc" || q.Get("payload_filter") != `{"status":"paid"}` {
			t.Errorf("query %s", r.URL.RawQuery)
		}
		_, _ = w.Write([]byte(`{"events":[],"count":0}`))
	})
	defer srv.Close()

	_, err := client.Query(context.Background(), QueryOptions{
		EventTypePrefix: "order.", Order: SortDesc, PayloadFilter: map[string]string{"status": "paid"},
	})
	if err != nil {
		t.Fatal(err)
	}
}

func TestOrderIsOmittedUnlessSet(t *testing.T) {
	if (QueryOptions{EntityID: "e"}).params().Has("order") {
		t.Fatal("order sent by default")
	}
}

func TestGzipIsNegotiatedAndDecoded(t *testing.T) {
	body := `{"events":[{"id":"evt-1","event_type":"t","entity_id":"e","payload":{},"timestamp":"t","version":1}],"count":1}`
	srv, client := setupTestServer(func(w http.ResponseWriter, r *http.Request) {
		if !strings.Contains(r.Header.Get("Accept-Encoding"), "gzip") {
			t.Errorf("Accept-Encoding %q", r.Header.Get("Accept-Encoding"))
		}
		w.Header().Set("Content-Encoding", "gzip")
		gz := gzip.NewWriter(w)
		_, _ = gz.Write([]byte(body))
		_ = gz.Close()
	})
	defer srv.Close()

	el, err := client.Query(context.Background(), QueryOptions{})
	if err != nil {
		t.Fatal(err)
	}
	if len(el.Events) != 1 || el.Meta.BodyBytes != int64(len(body)) {
		t.Fatalf("events %d, body bytes %d", len(el.Events), el.Meta.BodyBytes)
	}
}

func TestGetEntityEventsAndGetEventsByType(t *testing.T) {
	var queries []string
	srv, client := setupTestServer(func(w http.ResponseWriter, r *http.Request) {
		queries = append(queries, r.URL.RawQuery)
		_, _ = w.Write([]byte(`{"events":[],"count":0}`))
	})
	defer srv.Close()

	if _, err := client.GetEntityEvents(context.Background(), "order-1"); err != nil {
		t.Fatal(err)
	}
	if _, err := client.GetEventsByType(context.Background(), "order.placed"); err != nil {
		t.Fatal(err)
	}
	if queries[0] != "entity_id=order-1" || queries[1] != "event_type=order.placed" {
		t.Fatalf("queries %v", queries)
	}
}
