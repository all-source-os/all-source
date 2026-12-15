package allsource

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"net/http"
	"net/url"
	"strconv"
)

// StreamSort orders ListStreams when sizing with WithBytes.
type StreamSort string

const (
	StreamSortEvents StreamSort = "events"
	StreamSortBytes  StreamSort = "bytes"
)

// StreamsOptions configures ListStreams.
type StreamsOptions struct {
	// WithBytes sizes each stream's events in bytes; Core walks every event
	// of the tenant.
	WithBytes bool
	// Sort is empty for Core's default, event count.
	Sort   StreamSort
	Limit  int
	Offset int
}

func (o StreamsOptions) params() url.Values {
	params := url.Values{}
	if o.WithBytes {
		params.Set("with_bytes", "true")
	}
	if o.Sort != "" {
		params.Set("sort", string(o.Sort))
	}
	if o.Limit > 0 {
		params.Set("limit", strconv.Itoa(o.Limit))
	}
	if o.Offset > 0 {
		params.Set("offset", strconv.Itoa(o.Offset))
	}
	return params
}

// StreamInfo is one stream. EstimatedBytes and EventsLast7d are set only
// with WithBytes.
type StreamInfo struct {
	StreamID   string `json:"stream_id"`
	EventCount int64  `json:"event_count"`
	// LastEventAt is RFC 3339.
	LastEventAt    *string `json:"last_event_at"`
	EstimatedBytes *int64  `json:"estimated_bytes"`
	EventsLast7d   *int64  `json:"events_last_7d"`
}

// Reasons ListStreamsResponse.Incomplete can carry besides Core's own.
const (
	// StreamsBytesUnavailable: WithBytes was asked and Core sent no complete
	// flag, or a stream lacks a size; a Core older than 0.30 ignores
	// with_bytes this way.
	StreamsBytesUnavailable = "bytes_unavailable"
	// StreamsCompletenessUnknown: a plain listing without complete, which a
	// Core older than 0.30 sends.
	StreamsCompletenessUnknown = "completeness_unknown"
	// StreamsScanInterrupted: Core saw events removed during its scan and retry.
	StreamsScanInterrupted = "scan_interrupted"
)

// ListStreamsResponse is the tenant's streams. Total counts them before
// Offset and Limit. Complete is false when the listing may skip or repeat
// events, and Incomplete then says why: one of the Streams* reasons, or
// Core's own reason such as no_tenant.
type ListStreamsResponse struct {
	Streams    []StreamInfo
	Total      int64
	Complete   bool
	Incomplete string
}

// ListStreams lists the calling tenant's streams.
func (c *Client) ListStreams(ctx context.Context, opts StreamsOptions) (*ListStreamsResponse, error) {
	var raw struct {
		Streams  []StreamInfo `json:"streams"`
		Total    int64        `json:"total"`
		Complete *bool        `json:"complete"`
		Reason   string       `json:"reason"`
	}
	if err := c.getDecoded(ctx, withQuery("/api/v1/streams", opts.params()), "stream list", &raw); err != nil {
		return nil, err
	}
	sized := true
	for _, s := range raw.Streams {
		if s.EstimatedBytes == nil || s.EventsLast7d == nil {
			sized = false
			break
		}
	}
	var incomplete string
	switch {
	case opts.WithBytes && (raw.Complete == nil || !sized):
		incomplete = StreamsBytesUnavailable
	case raw.Complete == nil:
		incomplete = StreamsCompletenessUnknown
	case !*raw.Complete && raw.Reason != "":
		incomplete = raw.Reason
	case !*raw.Complete:
		incomplete = StreamsScanInterrupted
	}
	return &ListStreamsResponse{
		Streams:    raw.Streams,
		Total:      raw.Total,
		Complete:   incomplete == "",
		Incomplete: incomplete,
	}, nil
}

// TenantStats is the calling tenant's event census. Oldest and Newest are
// RFC 3339.
type TenantStats struct {
	EventTypes map[string]int64 `json:"event_types"`
	Oldest     *string          `json:"oldest_event"`
	Newest     *string          `json:"newest_event"`
}

// errNoCensus: a stats reply without event_types is an error, never an empty
// census.
var errNoCensus = errors.New("missing event_types")

// TenantStats returns per-event-type counts and the time range of the
// calling tenant's events.
func (c *Client) TenantStats(ctx context.Context) (*TenantStats, error) {
	data, _, err := c.do(ctx, http.MethodGet, "/api/v1/stats", nil)
	if err != nil {
		return nil, err
	}
	var out TenantStats
	if err := json.Unmarshal(data, &out); err != nil {
		return nil, fmt.Errorf("decode tenant stats: %w", err)
	}
	if out.EventTypes == nil {
		return nil, fmt.Errorf("decode tenant stats: %w", errNoCensus)
	}
	return &out, nil
}
