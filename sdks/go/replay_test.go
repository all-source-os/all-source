package allsource

import (
	"context"
	"encoding/json"
	"net/http"
	"testing"
)

const replayRunJSON = `{"replay_id":"rp-1","projection_name":"orders","status":"running","started_at":"2026-12-01T00:00:00Z","updated_at":"2026-12-01T00:00:01Z","completed_at":null,"total_events":10,"processed_events":4,"failed_events":0,"progress_percentage":40.0,"events_per_second":12.5,"error_message":null}`

func TestProjectionReplayWorkflowUsesTenantScopedRoutes(t *testing.T) {
	var seen []string
	srv, client := setupTestServer(func(w http.ResponseWriter, r *http.Request) {
		seen = append(seen, r.Method+" "+r.URL.Path)
		if r.Method == http.MethodPost && (r.URL.Path == "/api/replay/preview" || r.URL.Path == "/api/replay") {
			var body map[string]any
			_ = json.NewDecoder(r.Body).Decode(&body)
			if body["projection_name"] != "orders" {
				t.Errorf("%s body %v", r.URL.Path, body)
			}
		}
		switch r.Method + " " + r.URL.Path {
		case "POST /api/replay/preview":
			_, _ = w.Write([]byte(`{"data":{"projection_name":"orders","projection_title":"Orders","projection_kind":"builtin","projection_status":"enabled","current_entity_count":3,"total_events":10,"sampled_events":10,"analysis_scope":"full","event_type_distribution":[{"event_type":"order.placed","count":10,"share":1.0}],"sampled_entity_count":3,"sampled_entities":[{"entity_id":"o-1","event_count":4}],"first_event_at":"2026-11-01T00:00:00Z","last_event_at":null,"analyzed_at":"2026-12-01T00:00:00Z","ready_to_replay":true,"checks":[{"key":"k","label":"l","status":"pass","detail":"d"}],"warnings":[]}}`))
		case "GET /api/replay":
			_, _ = w.Write([]byte(`{"data":[` + replayRunJSON + `]}`))
		default:
			_, _ = w.Write([]byte(`{"data":` + replayRunJSON + `}`))
		}
	})
	defer srv.Close()
	ctx := context.Background()

	analysis, err := client.AnalyzeProjectionReplay(ctx, "orders")
	if err != nil || !analysis.ReadyToReplay || analysis.EventTypeDistribution[0].Share != 1.0 || analysis.LastEventAt != nil {
		t.Fatalf("%+v %v", analysis, err)
	}
	run, err := client.StartProjectionReplay(ctx, "orders")
	if err != nil || run.ReplayID != "rp-1" || run.ProgressPercentage != 40 {
		t.Fatalf("%+v %v", run, err)
	}
	runs, err := client.ListProjectionReplays(ctx)
	if err != nil || len(runs) != 1 {
		t.Fatalf("%+v %v", runs, err)
	}
	if _, err := client.GetProjectionReplay(ctx, "rp-1"); err != nil {
		t.Fatal(err)
	}
	if _, err := client.CancelProjectionReplay(ctx, "rp-1"); err != nil {
		t.Fatal(err)
	}
	want := []string{"POST /api/replay/preview", "POST /api/replay", "GET /api/replay", "GET /api/replay/rp-1", "POST /api/replay/rp-1/cancel"}
	for i := range want {
		if seen[i] != want[i] {
			t.Fatalf("requests %v, want %v", seen, want)
		}
	}
}

func TestListProjectionsKeepsExtraFields(t *testing.T) {
	srv, client := setupTestServer(func(w http.ResponseWriter, r *http.Request) {
		if r.URL.Path != "/api/v1/projections" {
			t.Errorf("path %s", r.URL.Path)
		}
		_, _ = w.Write([]byte(`{"projections":[{"name":"entity_snapshots","state":{"n":1},"version":2}],"total":1}`))
	})
	defer srv.Close()

	resp, err := client.ListProjections(context.Background())
	if err != nil {
		t.Fatal(err)
	}
	p := resp.Projections[0]
	if resp.Total != 1 || p.Name != "entity_snapshots" || p.State.(map[string]any)["n"] != 1.0 || p.Extra["version"] != 2.0 {
		t.Fatalf("%+v", resp)
	}
	if _, ok := p.Extra["name"]; ok {
		t.Fatal("name leaked into Extra")
	}
}
