package allsource

import (
	"context"
	"encoding/json"
	"net/http"
	"testing"
)

func TestNormalizeEventType(t *testing.T) {
	cases := map[string]string{
		"VerificationCreated":       "verification.created",
		"UserCreated":               "user.created",
		"TwoFactorCreated":          "two.factor.created",
		"ApiKeyDeleted":             "api.key.deleted",
		"userCreated":               "user.created",
		"user_created":              "user.created",
		"USER_CREATED":              "user.created",
		"user-created":              "user.created",
		"user.created":              "user.created",
		"auth.verification.created": "auth.verification.created",
		"Auth.User.Created":         "auth.user.created",
		"APIKeyCreated":             "api.key.created",
		"HTTPRequestSent":           "http.request.sent",
		"Created":                   "created",
		"created":                   "created",
	}
	for in, want := range cases {
		if got := NormalizeEventType(in); got != want {
			t.Errorf("NormalizeEventType(%q) = %q, want %q", in, got, want)
		}
	}
}

func TestIngestNormalizesTheEventType(t *testing.T) {
	var sent map[string]any
	srv, client := setupTestServer(func(w http.ResponseWriter, r *http.Request) {
		_ = json.NewDecoder(r.Body).Decode(&sent)
		_, _ = w.Write([]byte(`{"event_id":"e","timestamp":"t"}`))
	})
	defer srv.Close()

	if _, err := client.Ingest(context.Background(), "VerificationCreated", "v-1", map[string]any{}); err != nil {
		t.Fatal(err)
	}
	if sent["event_type"] != "verification.created" {
		t.Fatalf("sent event_type %v", sent["event_type"])
	}
}

func TestIngestBatchNormalizesEachTypeWithoutTouchingTheCallersMaps(t *testing.T) {
	var sent struct {
		Events []map[string]any `json:"events"`
	}
	srv, client := setupTestServer(func(w http.ResponseWriter, r *http.Request) {
		_ = json.NewDecoder(r.Body).Decode(&sent)
		_, _ = w.Write([]byte(`{"total":2,"ingested":2,"events":[]}`))
	})
	defer srv.Close()

	events := []map[string]any{
		{"event_type": "UserCreated", "entity_id": "u-1", "payload": map[string]any{}},
		{"event_type": "order_placed", "entity_id": "o-1", "payload": map[string]any{}},
	}
	if _, err := client.IngestBatch(context.Background(), events); err != nil {
		t.Fatal(err)
	}
	if sent.Events[0]["event_type"] != "user.created" || sent.Events[1]["event_type"] != "order.placed" {
		t.Fatalf("sent %v", sent.Events)
	}
	if events[0]["event_type"] != "UserCreated" {
		t.Fatalf("caller's map changed: %v", events[0])
	}
}
