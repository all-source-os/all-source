package allsource

import (
	"context"
	"errors"
	"net"
	"net/http"
	"net/http/httptest"
	"sync/atomic"
	"testing"
	"time"
)

func rideThroughClient(url string, window time.Duration, maxRetries int) *Client {
	return New("test-key", url,
		WithRetry(RetryConfig{MaxRetries: maxRetries, BaseDelay: time.Millisecond, BackoffFactor: 2, MaxDelay: time.Second, UnavailableWindow: window}),
		WithCircuitBreaker(2, 30*time.Second))
}

// refuseThenAnswer answers 503 with body for the first refusals requests,
// then answer.
func refuseThenAnswer(refusals int64, body, answer string) (*httptest.Server, *atomic.Int64) {
	var hits atomic.Int64
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if hits.Add(1) <= refusals {
			w.WriteHeader(http.StatusServiceUnavailable)
			_, _ = w.Write([]byte(body))
			return
		}
		_, _ = w.Write([]byte(answer))
	}))
	return srv, &hits
}

const emptyPage = `{"events":[],"count":0}`

func TestAReadWaitsOutCoreNotReadyMoreTimesThanMaxRetries(t *testing.T) {
	t.Parallel()
	srv, hits := refuseThenAnswer(5, `{"error":"not_ready"}`, emptyPage)
	defer srv.Close()
	client := rideThroughClient(srv.URL, 10*time.Second, 3)

	if _, err := client.Query(context.Background(), QueryOptions{}); err != nil {
		t.Fatal(err)
	}
	if hits.Load() != 6 {
		t.Fatalf("%d hits, want 6", hits.Load())
	}
	if client.CircuitState() != CircuitClosed {
		t.Fatal("a restart opened the breaker")
	}
}

func TestAWriteIsResentWhenTheGatewaySaysCoreIsUnavailable(t *testing.T) {
	t.Parallel()
	srv, hits := refuseThenAnswer(4, `{"error":"core_unavailable","message":"The event store is restarting; retry shortly."}`, `{"event_id":"e-1","timestamp":"2026-11-04T00:00:00Z"}`)
	defer srv.Close()
	client := rideThroughClient(srv.URL, 10*time.Second, 3)

	resp, err := client.Ingest(context.Background(), "sdk.test.created", "entity-1", map[string]any{})
	if err != nil || resp.EventID != "e-1" {
		t.Fatalf("%+v %v", resp, err)
	}
	if hits.Load() != 5 || client.CircuitState() != CircuitClosed {
		t.Fatalf("%d hits, breaker %v", hits.Load(), client.CircuitState())
	}
}

func TestTheQueryServiceRefusalShapeIsRecognised(t *testing.T) {
	t.Parallel()
	srv, hits := refuseThenAnswer(4, `{"error":{"code":"core_unavailable"}}`, emptyPage)
	defer srv.Close()

	if _, err := rideThroughClient(srv.URL, 10*time.Second, 3).Query(context.Background(), QueryOptions{}); err != nil {
		t.Fatal(err)
	}
	if hits.Load() != 5 {
		t.Fatalf("%d hits, want 5", hits.Load())
	}
}

func TestAReadWaitsOutAnUnreachableEgressLedger(t *testing.T) {
	t.Parallel()
	srv, hits := refuseThenAnswer(4, `{"error":"egress_budget_unavailable","reason":"ledger_unavailable"}`, emptyPage)
	defer srv.Close()

	if _, err := rideThroughClient(srv.URL, 10*time.Second, 3).Query(context.Background(), QueryOptions{}); err != nil {
		t.Fatal(err)
	}
	if hits.Load() != 5 {
		t.Fatalf("%d hits, want 5", hits.Load())
	}
}

func TestARestartLongerThanTheWindowFailsOnceItIsSpent(t *testing.T) {
	t.Parallel()
	srv, _ := refuseThenAnswer(1<<30, `{"error":"not_ready"}`, emptyPage)
	defer srv.Close()
	client := rideThroughClient(srv.URL, 900*time.Millisecond, 0)

	started := time.Now()
	_, err := client.Query(context.Background(), QueryOptions{})
	elapsed := time.Since(started)

	if !IsCoreRestarting(err) {
		t.Fatalf("err %v", err)
	}
	if elapsed < 700*time.Millisecond || elapsed >= 1500*time.Millisecond {
		t.Fatalf("elapsed %v", elapsed)
	}
	if client.CircuitState() != CircuitClosed {
		t.Fatal("one spent window opened the breaker")
	}
}

func TestAZeroWindowKeepsTheOrdinaryRetries(t *testing.T) {
	srv, hits := refuseThenAnswer(1<<30, `{"error":"not_ready"}`, emptyPage)
	defer srv.Close()

	_, _ = New("k", srv.URL, WithRetry(RetryConfig{MaxRetries: 3, BaseDelay: time.Millisecond, BackoffFactor: 2, MaxDelay: time.Second})).
		Query(context.Background(), QueryOptions{})
	if hits.Load() != 4 {
		t.Fatalf("%d hits, want max retries 3 plus the first attempt", hits.Load())
	}
}

func TestAWriteIsNotHeldThroughAnEgressLedgerOutage(t *testing.T) {
	srv, hits := refuseThenAnswer(1<<30, `{"error":"egress_budget_unavailable","reason":"ledger_unavailable"}`, "")
	defer srv.Close()

	_, err := rideThroughClient(srv.URL, 10*time.Second, 0).Ingest(context.Background(), "sdk.test.created", "entity-3", map[string]any{})
	if !IsEgressLedgerUnavailable(err) {
		t.Fatalf("err %v", err)
	}
	if hits.Load() != 1 {
		t.Fatalf("%d hits: Core may have run the write", hits.Load())
	}
}

func TestOtherServerErrorsKeepTheRetryBudget(t *testing.T) {
	srv, hits := refuseThenAnswer(1<<30, `{"error":"overloaded"}`, emptyPage)
	defer srv.Close()

	_, err := rideThroughClient(srv.URL, 10*time.Second, 3).Query(context.Background(), QueryOptions{})
	if IsCoreRestarting(err) {
		t.Fatalf("overloaded read as a restart: %v", err)
	}
	if hits.Load() != 4 {
		t.Fatalf("%d hits, want 4", hits.Load())
	}
}

func TestARefusedConnectionIsResentUntilCoreListens(t *testing.T) {
	reserved, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatal(err)
	}
	addr := reserved.Addr().String()
	reserved.Close()
	client := rideThroughClient("http://"+addr, 10*time.Second, 3)

	go func() {
		time.Sleep(600 * time.Millisecond)
		l, err := net.Listen("tcp", addr)
		if err != nil {
			t.Error(err)
			return
		}
		srv := &httptest.Server{Listener: l, Config: &http.Server{Handler: http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
			_, _ = w.Write([]byte(`{"event_id":"e-2","timestamp":"2026-11-04T00:00:00Z"}`))
		})}}
		srv.Start()
		t.Cleanup(srv.Close)
	}()

	started := time.Now()
	resp, err := client.Ingest(context.Background(), "sdk.test.created", "entity-2", map[string]any{})
	if err != nil || resp.EventID != "e-2" {
		t.Fatalf("%+v %v", resp, err)
	}
	if time.Since(started) < 500*time.Millisecond || client.CircuitState() != CircuitClosed {
		t.Fatalf("elapsed %v, breaker %v", time.Since(started), client.CircuitState())
	}
}

func TestABadGatewayIsNotARestart(t *testing.T) {
	err := &APIError{StatusCode: 502, Code: "core_unavailable"}
	if IsCoreRestarting(err) || err.IsCoreRestarting() {
		t.Fatal("only a 503 says no handler ran")
	}
	if IsCoreRestarting(errors.New("x")) {
		t.Fatal("a plain error read as a restart")
	}
}

func TestDefaultRetryConfigRidesThroughTwentySeconds(t *testing.T) {
	if DefaultRetryConfig().UnavailableWindow != 20*time.Second {
		t.Fatal(DefaultRetryConfig().UnavailableWindow)
	}
}

func TestCircuitStateWithoutABreakerIsClosed(t *testing.T) {
	if New("k", "http://x").CircuitState() != CircuitClosed {
		t.Fatal("not closed")
	}
}
