package clients

import (
	"encoding/json"
	"errors"
	"io"
	"net/http"
	"net/http/httptest"
	"testing"
)

func feedServer(t *testing.T, handler http.HandlerFunc) CoreFeed {
	t.Helper()
	server := httptest.NewServer(handler)
	t.Cleanup(server.Close)
	feed, ok := AsCoreFeed(NewCoreClientWithJWT(server.URL, "t"))
	if !ok {
		t.Fatal("core client does not serve the feed")
	}
	return feed
}

func TestEventFeedRequestAndDecode(t *testing.T) {
	feed := feedServer(t, func(w http.ResponseWriter, r *http.Request) {
		q := r.URL.Query()
		if r.URL.Path != "/api/v1/event-feed" || q.Get("tenant_id") != "growth" || q.Get("prefixes") != "growth.signup,growth.erased" ||
			q.Get("epoch") != "3" || q.Get("position") != "10" || q.Get("limit") != "100" {
			t.Errorf("unexpected request %s", r.URL)
		}
		//nolint:errcheck // test response
		_, _ = w.Write([]byte(`{"tenant_id":"growth","cursor":{"epoch":3,"position":14},"head":{"epoch":3,"position":20},
			"events":[{"id":"e-1","event_type":"growth.signup","entity_id":"growth-signup:t_x","payload":{"aid":"t_x"},"timestamp":"2026-12-18T10:00:00Z"}],
			"positions":[12],"caught_up":false}`))
	})
	page, err := feed.EventFeed(t.Context(), FeedRequest{
		TenantID: "growth", Prefixes: []string{"growth.signup", "growth.erased"}, From: &FeedCursor{Epoch: 3, Position: 10}, Limit: 100,
	})
	if err != nil {
		t.Fatal(err)
	}
	if page.Cursor != (FeedCursor{Epoch: 3, Position: 14}) || page.CaughtUp || len(page.Events) != 1 ||
		page.Events[0].ID != "e-1" || page.Events[0].Payload["aid"] != "t_x" || page.Positions[0] != 12 {
		t.Fatalf("page decoded wrong: %+v", page)
	}
}

func TestEventFeedFromStartOmitsCursor(t *testing.T) {
	feed := feedServer(t, func(w http.ResponseWriter, r *http.Request) {
		if r.URL.Query().Has("epoch") || r.URL.Query().Has("position") {
			t.Errorf("cursor sent for a start read: %s", r.URL)
		}
		_, _ = w.Write([]byte(`{"cursor":{"epoch":1,"position":0},"head":{"epoch":1,"position":0},"events":[],"positions":[],"caught_up":true}`)) //nolint:errcheck // test response
	})
	if _, err := feed.EventFeed(t.Context(), FeedRequest{TenantID: "growth", Limit: 10}); err != nil {
		t.Fatal(err)
	}
}

func TestEventFeedEpochConflict(t *testing.T) {
	feed := feedServer(t, func(w http.ResponseWriter, _ *http.Request) {
		w.WriteHeader(http.StatusConflict)
		_, _ = w.Write([]byte(`{"error":"version_conflict","expected_version":3,"current_version":4}`)) //nolint:errcheck // test response
	})
	_, err := feed.EventFeed(t.Context(), FeedRequest{TenantID: "growth", From: &FeedCursor{Epoch: 3}, Limit: 10})
	if !errors.Is(err, ErrFeedEpochChanged) {
		t.Fatalf("err = %v, want ErrFeedEpochChanged", err)
	}
}

func TestReadModelMissingIsEmpty(t *testing.T) {
	feed := feedServer(t, func(w http.ResponseWriter, _ *http.Request) {
		w.WriteHeader(http.StatusNotFound)
	})
	page, err := feed.ReadModel(t.Context(), "growth", "growth_forwarder")
	if err != nil || page.Revision != 0 || page.Checkpoint != nil {
		t.Fatalf("missing model: %+v %v", page, err)
	}
}

func TestReadModelDecode(t *testing.T) {
	feed := feedServer(t, func(w http.ResponseWriter, r *http.Request) {
		if r.URL.Path != "/api/v1/read-models/growth_forwarder" || r.URL.Query().Get("tenant_id") != "growth" {
			t.Errorf("unexpected request %s", r.URL)
		}
		_, _ = w.Write([]byte(`{"revision":5,"checkpoint":{"epoch":2,"position":9},"ready":true,"rows":{"cursor":{"epoch":2,"position":9}}}`)) //nolint:errcheck // test response
	})
	page, err := feed.ReadModel(t.Context(), "growth", "growth_forwarder")
	if err != nil || page.Revision != 5 || page.Checkpoint == nil || *page.Checkpoint != (FeedCursor{Epoch: 2, Position: 9}) {
		t.Fatalf("page: %+v %v", page, err)
	}
	var row FeedCursor
	if err := json.Unmarshal(page.Rows["cursor"], &row); err != nil || row.Position != 9 {
		t.Fatalf("row: %+v %v", row, err)
	}
}

func TestCommitReadModel(t *testing.T) {
	var got map[string]any
	status := http.StatusOK
	feed := feedServer(t, func(w http.ResponseWriter, r *http.Request) {
		if r.Method != http.MethodPut || r.URL.Path != "/api/v1/read-models/growth_forwarder" || r.URL.Query().Get("tenant_id") != "growth" {
			t.Errorf("unexpected request %s %s", r.Method, r.URL)
		}
		body, _ := io.ReadAll(r.Body)  //nolint:errcheck // test fake
		_ = json.Unmarshal(body, &got) //nolint:errcheck // test fake
		w.WriteHeader(status)
		_, _ = w.Write([]byte(`{"revision":6,"keys":1,"rows":1}`)) //nolint:errcheck // test response
	})
	commit := ReadModelCommit{ExpectedRevision: 5, Checkpoint: FeedCursor{Epoch: 2, Position: 12}, Ready: true, Reset: true,
		Changes: map[string]any{"cursor": FeedCursor{Epoch: 2, Position: 12}}}
	rev, err := feed.CommitReadModel(t.Context(), "growth", "growth_forwarder", commit)
	if err != nil || rev != 6 {
		t.Fatalf("commit: %d %v", rev, err)
	}
	if got["expected_revision"] != float64(5) || got["reset"] != true || got["ready"] != true {
		t.Fatalf("body: %v", got)
	}
	status = http.StatusConflict
	if _, err := feed.CommitReadModel(t.Context(), "growth", "growth_forwarder", commit); !errors.Is(err, ErrReadModelConflict) {
		t.Fatalf("409: %v", err)
	}
	status = http.StatusBadRequest
	if _, err := feed.CommitReadModel(t.Context(), "growth", "growth_forwarder", commit); !errors.Is(err, ErrReadModelRejected) {
		t.Fatalf("400: %v", err)
	}
}
