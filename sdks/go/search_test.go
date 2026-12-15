package allsource

import (
	"context"
	"errors"
	"net/http"
	"reflect"
	"sync/atomic"
	"testing"
	"time"
)

func hybridFixtureParams() HybridSearchParams {
	return HybridSearchParams{
		Query:          "invoice overdue",
		Limit:          5,
		EventType:      "note.created",
		SemanticWeight: f64(0.7),
		KeywordWeight:  f64(0.3),
	}
}

func semanticFixtureParams() SemanticSearchParams {
	return SemanticSearchParams{
		Query:         "late payment",
		Limit:         3,
		EventType:     "note.created",
		MinSimilarity: f64(0.5),
	}
}

func f64(v float64) *float64 { return &v }

var note41 = map[string]any{"title": "Invoice 1042 overdue", "body": "Chase the client on Friday."}

// fakeClock records the search path's sleeps and moves time by each one.
type fakeClock struct {
	now    time.Time
	sleeps []time.Duration
}

func (f *fakeClock) install(c *Client) {
	f.now = time.Unix(1_800_000_000, 0)
	c.searchNow = func() time.Time { return f.now }
	c.searchSleep = func(_ context.Context, d time.Duration) error {
		f.sleeps = append(f.sleeps, d)
		f.now = f.now.Add(d)
		return nil
	}
}

func runSearchHybrid(t *testing.T, fx contractFixture) {
	c, hits := fixtureClient(t, fx)
	res, err := c.SearchHybrid(context.Background(), hybridFixtureParams())
	if err != nil {
		t.Fatalf("SearchHybrid: %v", err)
	}
	if hits.Load() != 1 {
		t.Errorf("requests %d, want 1", hits.Load())
	}
	if res.Partial || res.Mode != "keyword" {
		t.Errorf("partial %v mode %q, want false keyword", res.Partial, res.Mode)
	}
	if len(res.Hits) != 2 {
		t.Fatalf("hits %d, want 2", len(res.Hits))
	}
	h := res.Hits[0]
	if h.EventID != "0193b7a2-4c1e-7d3a-9f10-2b6c8e4a1d01" || h.EntityID != "note:41" || h.Score != 0.91 {
		t.Errorf("first hit %+v", h)
	}
	if h.SemanticScore != nil || h.KeywordScore == nil || *h.KeywordScore != 0.91 {
		t.Errorf("scores semantic %v keyword %v", h.SemanticScore, h.KeywordScore)
	}
	if !reflect.DeepEqual(h.Payload, note41) {
		t.Errorf("payload %v", h.Payload)
	}
	if res.Hits[1].EntityID != "note:17" {
		t.Errorf("second hit %+v", res.Hits[1])
	}
}

func runSearchSemantic(t *testing.T, fx contractFixture) {
	c, _ := fixtureClient(t, fx)
	res, err := c.SearchSemantic(context.Background(), semanticFixtureParams())
	if err != nil {
		t.Fatalf("SearchSemantic: %v", err)
	}
	if !res.Partial || res.Mode != "" {
		t.Errorf("partial %v mode %q, want true and empty", res.Partial, res.Mode)
	}
	if len(res.Hits) != 1 {
		t.Fatalf("hits %d, want 1", len(res.Hits))
	}
	h := res.Hits[0]
	if h.Score != 0.83 || h.EventType != "note.created" || h.Timestamp != "2026-12-01T09:30:00Z" {
		t.Errorf("hit %+v", h)
	}
	if h.SemanticScore != nil || h.KeywordScore != nil {
		t.Errorf("semantic hit carries scores %v %v", h.SemanticScore, h.KeywordScore)
	}
	if !reflect.DeepEqual(h.Payload, note41) {
		t.Errorf("payload %v", h.Payload)
	}
}

func runSearchIndexBuilding(t *testing.T, fx contractFixture) {
	answer := loadFixture(t, "search_hybrid")
	var hits atomic.Int32
	transport := stubTransport(func(r *http.Request) (*http.Response, error) {
		n := hits.Add(1)
		if n == 1 {
			assertFixtureRequest(t, fx, r, false)
			return stubResponse(r, fx.Response), nil
		}
		assertFixtureRequest(t, answer, r, false)
		return stubResponse(r, answer.Response), nil
	})
	c := New("test-api-key", stubBaseURL,
		WithHTTPClient(&http.Client{Transport: transport, Timeout: 30 * time.Second}),
		WithCircuitBreaker(1, time.Minute))
	var clock fakeClock
	clock.install(c)
	res, err := c.SearchHybrid(context.Background(), hybridFixtureParams())
	if err != nil {
		t.Fatalf("SearchHybrid: %v", err)
	}
	if hits.Load() != 2 || len(res.Hits) != 2 {
		t.Errorf("requests %d hits %d, want 2 and 2", hits.Load(), len(res.Hits))
	}
	if !reflect.DeepEqual(clock.sleeps, []time.Duration{2 * time.Second}) {
		t.Errorf("sleeps %v, want [2s]", clock.sleeps)
	}
	if c.CircuitState() != CircuitClosed {
		t.Errorf("breaker %v after index_building", c.CircuitState())
	}
}

func runSearchCapacity(t *testing.T, fx contractFixture) {
	c, hits := fixtureClient(t, fx, fastRetry(), WithCircuitBreaker(1, time.Minute))
	_, err := c.SearchSemantic(context.Background(), semanticFixtureParams())
	if !errors.Is(err, ErrSearchCapacity) {
		t.Fatalf("expected ErrSearchCapacity, got %T: %v", err, err)
	}
	var serr *SearchError
	if !errors.As(err, &serr) || serr.Code != "search_capacity" ||
		serr.Message != "search capacity is full; no new tenant can be indexed" {
		t.Errorf("search error %+v", serr)
	}
	if hits.Load() != 1 {
		t.Errorf("requests %d, want 1 (no retry)", hits.Load())
	}
	if c.CircuitState() != CircuitClosed {
		t.Errorf("breaker %v after search_capacity", c.CircuitState())
	}
}

// searchStub answers each request with the next of answers.
func searchStub(t *testing.T, answers []*fixtureResponse, opts ...Option) (*Client, *atomic.Int32, *[]*http.Request) {
	t.Helper()
	var hits atomic.Int32
	var seen []*http.Request
	transport := stubTransport(func(r *http.Request) (*http.Response, error) {
		n := int(hits.Add(1))
		seen = append(seen, r)
		if n > len(answers) {
			t.Fatalf("unexpected request %d: %s", n, r.URL)
		}
		return stubResponse(r, answers[n-1]), nil
	})
	opts = append([]Option{WithHTTPClient(&http.Client{Transport: transport})}, opts...)
	return New("test-api-key", stubBaseURL, opts...), &hits, &seen
}

var buildingAnswer = &fixtureResponse{
	Status:  503,
	Headers: map[string]string{"Retry-After": "2"},
	Body:    []byte(`{"error":"index_building","message":"still building"}`),
}

func TestSearchIndexBuildingStopsAtSearchIndexWait(t *testing.T) {
	c, hits, _ := searchStub(t,
		[]*fixtureResponse{buildingAnswer, buildingAnswer, buildingAnswer, buildingAnswer},
		WithSearchIndexWait(6*time.Second), WithCircuitBreaker(1, time.Minute))
	var clock fakeClock
	clock.install(c)
	_, err := c.SearchHybrid(context.Background(), HybridSearchParams{Query: "x"})
	if !errors.Is(err, ErrSearchIndexBuilding) {
		t.Fatalf("expected ErrSearchIndexBuilding, got %v", err)
	}
	var serr *SearchError
	if !errors.As(err, &serr) || serr.RetryAfter != 2*time.Second || serr.Message != "still building" {
		t.Errorf("search error %+v", serr)
	}
	if hits.Load() != 4 || len(clock.sleeps) != 3 {
		t.Errorf("requests %d sleeps %v, want 4 and three of 2s", hits.Load(), clock.sleeps)
	}
	if c.CircuitState() != CircuitClosed {
		t.Errorf("breaker %v", c.CircuitState())
	}
}

func TestSearchIndexBuildingWithoutRetryAfterWaitsTwoSeconds(t *testing.T) {
	c, _, _ := searchStub(t, []*fixtureResponse{
		{Status: 503, Body: []byte(`{"error":"index_building","message":"m"}`)},
		{Status: 200, Body: []byte(`{"results":[],"count":0}`)},
	})
	var clock fakeClock
	clock.install(c)
	res, err := c.SearchSemantic(context.Background(), SemanticSearchParams{Query: "x"})
	if err != nil {
		t.Fatalf("SearchSemantic: %v", err)
	}
	if len(res.Hits) != 0 || !reflect.DeepEqual(clock.sleeps, []time.Duration{2 * time.Second}) {
		t.Errorf("hits %d sleeps %v", len(res.Hits), clock.sleeps)
	}
}

func TestSearchUnavailableIsNotRetried(t *testing.T) {
	c, hits, _ := searchStub(t, []*fixtureResponse{
		{Status: 503, Body: []byte(`{"error":"search_unavailable","message":"no embedder"}`)},
	}, fastRetry(), WithCircuitBreaker(1, time.Minute))
	_, err := c.SearchSemantic(context.Background(), SemanticSearchParams{Query: "x"})
	if !errors.Is(err, ErrSearchUnavailable) {
		t.Fatalf("expected ErrSearchUnavailable, got %v", err)
	}
	var apiErr *APIError
	if !errors.As(err, &apiErr) || apiErr.StatusCode != 503 {
		t.Errorf("SearchError does not unwrap to the *APIError: %v", err)
	}
	if hits.Load() != 1 || c.CircuitState() != CircuitClosed {
		t.Errorf("requests %d breaker %v", hits.Load(), c.CircuitState())
	}
}

func TestFailedSearchNeverOpensTheBreakerForIngest(t *testing.T) {
	c, hits, _ := searchStub(t, []*fixtureResponse{
		{Status: 502, Body: []byte(`{"error":"bad_gateway"}`)},
		{Status: 502, Body: []byte(`{"error":"bad_gateway"}`)},
		{Status: 502, Body: []byte(`{"error":"bad_gateway"}`)},
		{Status: 200, Body: []byte(`{"event_id":"e1","timestamp":"2026-12-15T00:00:00Z"}`)},
	}, fastRetry(), WithCircuitBreaker(1, time.Minute))
	if _, err := c.SearchHybrid(context.Background(), HybridSearchParams{Query: "x"}); err == nil {
		t.Fatal("expected the 502 to surface")
	}
	if c.CircuitState() != CircuitClosed {
		t.Fatalf("breaker %v after a failed search", c.CircuitState())
	}
	if _, err := c.Ingest(context.Background(), "note.created", "note:1", map[string]any{}); err != nil {
		t.Fatalf("ingest after a failed search: %v", err)
	}
	if hits.Load() != 4 {
		t.Errorf("requests %d, want 4", hits.Load())
	}
}

func TestSemanticSearchOmitsUnsetParametersAndTenant(t *testing.T) {
	c, _, seen := searchStub(t, []*fixtureResponse{{Status: 200, Body: []byte(`{"results":[],"count":0}`)}})
	if _, err := c.SearchSemantic(context.Background(), SemanticSearchParams{Query: "late payment"}); err != nil {
		t.Fatalf("SearchSemantic: %v", err)
	}
	if got := (*seen)[0].URL.RawQuery; got != "query=late+payment" {
		t.Errorf("query %q", got)
	}
}
