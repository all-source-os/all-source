package allsource

import (
	"context"
	"encoding/json"
	"fmt"
	"net/http"
)

// Projection is one projection from ListProjections. Extra holds every field
// other than name and state.
type Projection struct {
	Name  string         `json:"name"`
	State any            `json:"state"`
	Extra map[string]any `json:"-"`
}

// UnmarshalJSON keeps the fields Core adds beyond name and state in Extra.
func (p *Projection) UnmarshalJSON(data []byte) error {
	var all map[string]any
	if err := json.Unmarshal(data, &all); err != nil {
		return err
	}
	type plain Projection
	var known plain
	if err := json.Unmarshal(data, &known); err != nil {
		return err
	}
	*p = Projection(known)
	delete(all, "name")
	delete(all, "state")
	p.Extra = all
	return nil
}

// ProjectionsResponse is the projection list.
type ProjectionsResponse struct {
	Projections []Projection `json:"projections"`
	Total       int64        `json:"total"`
}

// ListProjections lists projections.
func (c *Client) ListProjections(ctx context.Context) (*ProjectionsResponse, error) {
	var out ProjectionsResponse
	if err := c.getDecoded(ctx, "/api/v1/projections", "projections", &out); err != nil {
		return nil, err
	}
	return &out, nil
}

// ProjectionReplayEventType is one event-type bucket of a replay analysis.
type ProjectionReplayEventType struct {
	EventType string  `json:"event_type"`
	Count     int64   `json:"count"`
	Share     float64 `json:"share"`
}

// ProjectionReplayEntity is a frequently affected entity in the analysis sample.
type ProjectionReplayEntity struct {
	EntityID   string `json:"entity_id"`
	EventCount int64  `json:"event_count"`
}

// ProjectionReplayCheck is a safety invariant the server asserted.
type ProjectionReplayCheck struct {
	Key    string `json:"key"`
	Label  string `json:"label"`
	Status string `json:"status"`
	Detail string `json:"detail"`
}

// ProjectionReplayAnalysis is the read-only impact analysis of a replay.
type ProjectionReplayAnalysis struct {
	ProjectionName        string                      `json:"projection_name"`
	ProjectionTitle       string                      `json:"projection_title"`
	ProjectionKind        string                      `json:"projection_kind"`
	ProjectionStatus      string                      `json:"projection_status"`
	CurrentEntityCount    int64                       `json:"current_entity_count"`
	TotalEvents           int64                       `json:"total_events"`
	SampledEvents         int64                       `json:"sampled_events"`
	AnalysisScope         string                      `json:"analysis_scope"`
	EventTypeDistribution []ProjectionReplayEventType `json:"event_type_distribution"`
	SampledEntityCount    int64                       `json:"sampled_entity_count"`
	SampledEntities       []ProjectionReplayEntity    `json:"sampled_entities"`
	FirstEventAt          *string                     `json:"first_event_at"`
	LastEventAt           *string                     `json:"last_event_at"`
	AnalyzedAt            string                      `json:"analyzed_at"`
	ReadyToReplay         bool                        `json:"ready_to_replay"`
	Checks                []ProjectionReplayCheck     `json:"checks"`
	Warnings              []string                    `json:"warnings"`
}

// ProjectionReplayRun is one tenant-scoped replay run.
type ProjectionReplayRun struct {
	ReplayID           string  `json:"replay_id"`
	ProjectionName     string  `json:"projection_name"`
	Status             string  `json:"status"`
	StartedAt          string  `json:"started_at"`
	UpdatedAt          string  `json:"updated_at"`
	CompletedAt        *string `json:"completed_at"`
	TotalEvents        int64   `json:"total_events"`
	ProcessedEvents    int64   `json:"processed_events"`
	FailedEvents       int64   `json:"failed_events"`
	ProgressPercentage float64 `json:"progress_percentage"`
	EventsPerSecond    float64 `json:"events_per_second"`
	ErrorMessage       *string `json:"error_message"`
}

// AnalyzeProjectionReplay analyzes a replay of one enabled tenant projection
// without changing events or state.
func (c *Client) AnalyzeProjectionReplay(ctx context.Context, projectionName string) (*ProjectionReplayAnalysis, error) {
	var out ProjectionReplayAnalysis
	err := c.dataEnvelope(ctx, http.MethodPost, "/api/replay/preview", map[string]any{"projection_name": projectionName}, "replay analysis", &out)
	if err != nil {
		return nil, err
	}
	return &out, nil
}

// StartProjectionReplay starts an atomic rebuild of one enabled tenant projection.
func (c *Client) StartProjectionReplay(ctx context.Context, projectionName string) (*ProjectionReplayRun, error) {
	var out ProjectionReplayRun
	err := c.dataEnvelope(ctx, http.MethodPost, "/api/replay", map[string]any{"projection_name": projectionName}, "replay run", &out)
	if err != nil {
		return nil, err
	}
	return &out, nil
}

// ListProjectionReplays lists the authenticated tenant's replay runs.
func (c *Client) ListProjectionReplays(ctx context.Context) ([]ProjectionReplayRun, error) {
	var out []ProjectionReplayRun
	if err := c.dataEnvelope(ctx, http.MethodGet, "/api/replay", nil, "replay runs", &out); err != nil {
		return nil, err
	}
	return out, nil
}

// GetProjectionReplay reads one replay run.
func (c *Client) GetProjectionReplay(ctx context.Context, replayID string) (*ProjectionReplayRun, error) {
	var out ProjectionReplayRun
	if err := c.dataEnvelope(ctx, http.MethodGet, "/api/replay/"+pathSegment(replayID), nil, "replay run", &out); err != nil {
		return nil, err
	}
	return &out, nil
}

// CancelProjectionReplay cancels a running rebuild without publishing its
// partial generation.
func (c *Client) CancelProjectionReplay(ctx context.Context, replayID string) (*ProjectionReplayRun, error) {
	var out ProjectionReplayRun
	err := c.dataEnvelope(ctx, http.MethodPost, "/api/replay/"+pathSegment(replayID)+"/cancel", map[string]any{}, "replay run", &out)
	if err != nil {
		return nil, err
	}
	return &out, nil
}

// dataEnvelope sends one request and decodes the gateway's {"data": ...}.
func (c *Client) dataEnvelope(ctx context.Context, method, path string, body any, what string, out any) error {
	var env struct {
		Data json.RawMessage `json:"data"`
	}
	if err := c.doDecoded(ctx, method, path, body, what, &env); err != nil {
		return err
	}
	if err := json.Unmarshal(env.Data, out); err != nil {
		return fmt.Errorf("decode %s: %w", what, err)
	}
	return nil
}

// pathSegment percent-encodes every byte outside [A-Za-z0-9-._~].
func pathSegment(s string) string {
	const hexDigits = "0123456789ABCDEF"
	out := make([]byte, 0, len(s))
	for i := 0; i < len(s); i++ {
		b := s[i]
		switch {
		case 'A' <= b && b <= 'Z', 'a' <= b && b <= 'z', '0' <= b && b <= '9', b == '-', b == '_', b == '.', b == '~':
			out = append(out, b)
		default:
			out = append(out, '%', hexDigits[b>>4], hexDigits[b&15])
		}
	}
	return string(out)
}
