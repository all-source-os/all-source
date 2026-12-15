package allsource

import (
	"context"
	"encoding/json"
	"errors"
	"net/http"
	"testing"
)

func TestPathSegmentEscapesEverythingOutsideTheUnreservedSet(t *testing.T) {
	for in, want := range map[string]string{"skill:abc": "skill%3Aabc", "a-b_c.d~e": "a-b_c.d~e", "a/b c": "a%2Fb%20c"} {
		if got := pathSegment(in); got != want {
			t.Errorf("pathSegment(%q) = %q, want %q", in, got, want)
		}
	}
}

func TestPollConsumerEventsDecodesFlattenedEvents(t *testing.T) {
	srv, client := setupTestServer(func(w http.ResponseWriter, r *http.Request) {
		if r.URL.Path != "/api/v1/consumers/w1/events" || r.URL.Query().Get("limit") != "2" {
			t.Errorf("%s?%s", r.URL.Path, r.URL.RawQuery)
		}
		_, _ = w.Write([]byte(`{"events":[{"position":1,"id":"11111111-1111-4111-8111-111111111111","event_type":"user.created","entity_id":"user-1","tenant_id":"default","payload":{"name":"Ada"},"metadata":null,"timestamp":"2026-01-01T00:00:00Z","version":1}],"count":1}`))
	})
	defer srv.Close()

	events, err := client.PollConsumerEvents(context.Background(), "w1", 2)
	if err != nil {
		t.Fatal(err)
	}
	if len(events) != 1 || events[0].Position != 1 || events[0].EventType != "user.created" || events[0].Event.EntityID != "user-1" {
		t.Fatalf("%+v", events)
	}
}

func TestPollConsumerEventsOmitsLimitWhenZero(t *testing.T) {
	srv, client := setupTestServer(func(w http.ResponseWriter, r *http.Request) {
		if r.URL.Query().Has("limit") {
			t.Errorf("limit sent: %s", r.URL.RawQuery)
		}
		_, _ = w.Write([]byte(`{"events":[],"count":0}`))
	})
	defer srv.Close()

	events, err := client.PollConsumerEvents(context.Background(), "w1", 0)
	if err != nil || len(events) != 0 {
		t.Fatalf("%v %v", events, err)
	}
}

func TestRegisterConsumerReturnsState(t *testing.T) {
	srv, client := setupTestServer(func(w http.ResponseWriter, r *http.Request) {
		var body map[string]any
		_ = json.NewDecoder(r.Body).Decode(&body)
		if r.Method != http.MethodPost || r.URL.Path != "/api/v1/consumers" || body["consumer_id"] != "w1" {
			t.Errorf("%s %s %v", r.Method, r.URL.Path, body)
		}
		_, _ = w.Write([]byte(`{"consumer_id":"w1","event_type_filters":["asset.*"],"cursor_position":null}`))
	})
	defer srv.Close()

	state, err := client.RegisterConsumer(context.Background(), "w1", []string{"asset.*"})
	if err != nil || state.ConsumerID != "w1" || state.CursorPosition != nil {
		t.Fatalf("%+v %v", state, err)
	}
}

func TestSaveCheckpointIsAnAckAndLoadCheckpointReadsTheCursor(t *testing.T) {
	var acked any
	srv, client := setupTestServer(func(w http.ResponseWriter, r *http.Request) {
		switch r.Method + " " + r.URL.Path {
		case "POST /api/v1/consumers/w1/ack":
			var body map[string]any
			_ = json.NewDecoder(r.Body).Decode(&body)
			acked = body["position"]
			_, _ = w.Write([]byte(`{"status":"ok"}`))
		case "GET /api/v1/consumers/w1":
			_, _ = w.Write([]byte(`{"consumer_id":"w1","event_type_filters":[],"cursor_position":57}`))
		default:
			t.Errorf("unexpected %s %s", r.Method, r.URL.Path)
		}
	})
	defer srv.Close()
	ctx := context.Background()

	if err := client.SaveCheckpoint(ctx, "w1", 100); err != nil || acked != 100.0 {
		t.Fatalf("acked %v, err %v", acked, err)
	}
	pos, err := client.LoadCheckpoint(ctx, "w1")
	if err != nil || pos == nil || *pos != 57 {
		t.Fatalf("%v %v", pos, err)
	}
}

func TestConsumerServerErrorPropagates(t *testing.T) {
	srv, client := setupTestServer(func(w http.ResponseWriter, r *http.Request) {
		w.WriteHeader(http.StatusInternalServerError)
		_, _ = w.Write([]byte(`{"error":"internal"}`))
	})
	defer srv.Close()

	_, err := client.RegisterConsumer(context.Background(), "w1", nil)
	var apiErr *APIError
	if !errors.As(err, &apiErr) || apiErr.StatusCode != 500 {
		t.Fatalf("err %v", err)
	}
}
