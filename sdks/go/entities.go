package allsource

import (
	"context"
	"encoding/json"
	"fmt"
	"net/http"
	"net/url"
	"strconv"
)

// ListEntitiesOptions configures ListEntities. Entities are sorted by
// last-event time, most recently active first unless Order is SortAsc, with
// ties broken by entity_id, so limit/offset paging is stable.
type ListEntitiesOptions struct {
	// EventTypePrefix keeps entities with at least one event of a matching type.
	EventTypePrefix string
	Limit           int
	Offset          int
	Order           SortOrder
}

// EntitySummary is one entity from ListEntities.
type EntitySummary struct {
	EntityID      string `json:"entity_id"`
	EventCount    int64  `json:"event_count"`
	LastEventType string `json:"last_event_type"`
	LastEventAt   string `json:"last_event_at"`
}

// ListEntitiesResponse is one page of entities. Total counts every matching
// entity before Limit and Offset.
type ListEntitiesResponse struct {
	Entities []EntitySummary `json:"entities"`
	Total    int64           `json:"total"`
	HasMore  bool            `json:"has_more"`
}

// ListEntities lists distinct entities.
func (c *Client) ListEntities(ctx context.Context, opts ListEntitiesOptions) (*ListEntitiesResponse, error) {
	params := url.Values{}
	if opts.EventTypePrefix != "" {
		params.Set("event_type_prefix", opts.EventTypePrefix)
	}
	if opts.Limit > 0 {
		params.Set("limit", strconv.Itoa(opts.Limit))
	}
	if opts.Offset > 0 {
		params.Set("offset", strconv.Itoa(opts.Offset))
	}
	if opts.Order != "" {
		params.Set("order", string(opts.Order))
	}
	var out ListEntitiesResponse
	if err := c.getDecoded(ctx, withQuery("/api/v1/entities", params), "entity list", &out); err != nil {
		return nil, err
	}
	return &out, nil
}

// DetectDuplicatesOptions configures DetectDuplicates. EventTypePrefix is
// required: Core never scans the whole store.
type DetectDuplicatesOptions struct {
	EventTypePrefix string
	// GroupBy names the payload field, or comma-separated fields, to group on.
	GroupBy string
	Limit   int
	Offset  int
}

// DuplicateGroup is a set of entities sharing the same GroupBy values.
type DuplicateGroup struct {
	Key       any      `json:"key"`
	EntityIDs []string `json:"entity_ids"`
	Count     int64    `json:"count"`
}

// DetectDuplicatesResponse lists the groups with more than one entity.
type DetectDuplicatesResponse struct {
	Duplicates []DuplicateGroup `json:"duplicates"`
	Total      int64            `json:"total"`
	HasMore    bool             `json:"has_more"`
}

// DetectDuplicates groups entities on payload field values.
func (c *Client) DetectDuplicates(ctx context.Context, opts DetectDuplicatesOptions) (*DetectDuplicatesResponse, error) {
	params := url.Values{}
	params.Set("event_type_prefix", opts.EventTypePrefix)
	params.Set("group_by", opts.GroupBy)
	if opts.Limit > 0 {
		params.Set("limit", strconv.Itoa(opts.Limit))
	}
	if opts.Offset > 0 {
		params.Set("offset", strconv.Itoa(opts.Offset))
	}
	var out DetectDuplicatesResponse
	if err := c.getDecoded(ctx, withQuery("/api/v1/entities/duplicates", params), "duplicates", &out); err != nil {
		return nil, err
	}
	return &out, nil
}

// getDecoded GETs path and decodes the body into out.
func (c *Client) getDecoded(ctx context.Context, path, what string, out any) error {
	return c.doDecoded(ctx, http.MethodGet, path, nil, what, out)
}

func (c *Client) doDecoded(ctx context.Context, method, path string, body any, what string, out any) error {
	data, _, err := c.do(ctx, method, path, body)
	if err != nil {
		return err
	}
	if err := json.Unmarshal(data, out); err != nil {
		return fmt.Errorf("decode %s: %w", what, err)
	}
	return nil
}
