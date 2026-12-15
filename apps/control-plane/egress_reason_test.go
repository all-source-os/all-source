package main

import (
	"errors"
	"net/http"
	"net/http/httptest"
	"testing"

	"github.com/gin-gonic/gin"
	"github.com/go-resty/resty/v2"
	"github.com/prometheus/client_golang/prometheus/testutil"

	"github.com/allsource/control-plane/internal/domain/entities"
)

func TestExchangeEgressCarriesCoresDenialReason(t *testing.T) {
	core := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
		w.Header().Set("Content-Type", "application/json")
		w.Header().Set("Retry-After", "30")
		w.WriteHeader(http.StatusTooManyRequests)
		if _, err := w.Write([]byte(`{"error":"egress_admission_denied","reason":"busy"}`)); err != nil {
			t.Error(err)
		}
	}))
	t.Cleanup(core.Close)
	delegation, err := newDelegationClient(core.URL, core.URL, core.URL,
		func(_, _ string, _ entities.Role) (string, error) { return "tok", nil }, http.DefaultClient)
	if err != nil {
		t.Fatal(err)
	}
	cp := &ControlPlane{delegation: delegation, client: resty.New()}

	_, err = cp.exchangeEgress(t.Context(), "acme", egressCommand{Operation: "reserve", ID: "op-1"})
	var refusal egressError
	if !errors.As(err, &refusal) || refusal.status != http.StatusTooManyRequests || refusal.reason != "busy" {
		t.Fatalf("got %#v", err)
	}
}

func TestRejectEgressCountsTheRefusalByStatusAndReason(t *testing.T) {
	gin.SetMode(gin.TestMode)
	unavailable := egressRefusals.WithLabelValues("503", egressReasonUnavailable)
	busy := egressRefusals.WithLabelValues("429", "busy")
	beforeUnavailable, beforeBusy := testutil.ToFloat64(unavailable), testutil.ToFloat64(busy)

	for _, err := range []error{
		errors.New("core unreachable"),
		egressError{status: http.StatusTooManyRequests, reason: "busy"},
	} {
		c, _ := gin.CreateTestContext(httptest.NewRecorder())
		c.Request = httptest.NewRequestWithContext(t.Context(), http.MethodGet, "/api/v1/events/query", http.NoBody)
		rejectEgress(c, err)
	}

	if got := testutil.ToFloat64(unavailable) - beforeUnavailable; got != 1 {
		t.Fatalf("ledger_unavailable refusals = %v, want 1", got)
	}
	if got := testutil.ToFloat64(busy) - beforeBusy; got != 1 {
		t.Fatalf("busy refusals = %v, want 1", got)
	}
}
