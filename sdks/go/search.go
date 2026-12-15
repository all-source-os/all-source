package allsource

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"math"
	"net/http"
	"net/url"
	"strconv"
	"strings"
	"time"
)

// DefaultSearchIndexWait is how long SearchHybrid and SearchSemantic wait out
// 503 index_building before returning ErrSearchIndexBuilding.
const DefaultSearchIndexWait = 30 * time.Second

const defaultIndexBuildingRetry = 2 * time.Second

// Sentinels matched by errors.Is on a *SearchError.
var (
	// ErrSearchIndexBuilding: the tenant's index was still being built when
	// the search index wait ran out.
	ErrSearchIndexBuilding = errors.New("allsource: search index is building")
	// ErrSearchCapacity: Core's search index is full and this tenant cannot
	// enroll. Not retried.
	ErrSearchCapacity = errors.New("allsource: search capacity reached")
	// ErrSearchUnavailable: no embedder, the index failed to start, or the
	// query embedding failed. Not retried.
	ErrSearchUnavailable = errors.New("allsource: search unavailable")
)

var searchCodes = map[string]error{
	"index_building":     ErrSearchIndexBuilding,
	"search_capacity":    ErrSearchCapacity,
	"search_unavailable": ErrSearchUnavailable,
	"invalid_input":      nil,
	"tenant_mismatch":    nil,
}

// SearchError is a search refusal carrying Core's error code. It unwraps to
// the *APIError and matches the sentinel for its code under errors.Is.
type SearchError struct {
	Code    string
	Message string
	// RetryAfter is the last Retry-After of an index_building answer.
	RetryAfter time.Duration
	API        *APIError
}

func (e *SearchError) Error() string {
	return fmt.Sprintf("allsource: search %s (status %d): %s", e.Code, e.API.StatusCode, e.Message)
}

func (e *SearchError) Unwrap() error { return e.API }

func (e *SearchError) Is(target error) bool {
	sentinel := searchCodes[e.Code]
	return sentinel != nil && target == sentinel
}

// WithSearchIndexWait sets how long search waits out 503 index_building,
// honouring Retry-After, before returning ErrSearchIndexBuilding. Zero
// returns it at once.
func WithSearchIndexWait(d time.Duration) Option {
	return func(c *Client) {
		c.searchIndexWait = &d
	}
}

// HybridSearchParams are the parameters of SearchHybrid. The tenant comes
// from the credential, never from a parameter. Zero Limit, empty strings and
// nil weights are not sent.
type HybridSearchParams struct {
	Query          string
	Limit          int
	EventType      string
	EntityID       string
	SemanticWeight *float64
	KeywordWeight  *float64
}

// SemanticSearchParams are the parameters of SearchSemantic.
type SemanticSearchParams struct {
	Query         string
	Limit         int
	EventType     string
	MinSimilarity *float64
}

// SearchHit is one result. Semantic hits carry no SemanticScore or KeywordScore.
type SearchHit struct {
	EventID       string         `json:"event_id"`
	Score         float64        `json:"score"`
	SemanticScore *float64       `json:"semantic_score,omitempty"`
	KeywordScore  *float64       `json:"keyword_score,omitempty"`
	EventType     string         `json:"event_type"`
	EntityID      string         `json:"entity_id"`
	Timestamp     string         `json:"timestamp"`
	Payload       map[string]any `json:"payload"`
}

// SearchResult is one search answer. Partial is X-Allsource-Search-Partial:
// the tenant reached its index cap and results cover what is indexed. Mode is
// X-Allsource-Search-Mode ("keyword" when Core has no embedder), empty when
// absent.
type SearchResult struct {
	Hits    []SearchHit
	Partial bool
	Mode    string
}

// SearchHybrid runs hybrid (semantic plus keyword) search over the calling
// tenant's resident events. The first search enrolls the tenant; while its
// index builds, 503 index_building is waited out for the search index wait
// (WithSearchIndexWait, default 30s). Search failures never count toward the
// circuit breaker.
func (c *Client) SearchHybrid(ctx context.Context, p HybridSearchParams) (*SearchResult, error) {
	body := map[string]any{"query": p.Query}
	if p.Limit > 0 {
		body["limit"] = p.Limit
	}
	if p.EventType != "" {
		body["event_type"] = p.EventType
	}
	if p.EntityID != "" {
		body["entity_id"] = p.EntityID
	}
	if p.SemanticWeight != nil {
		body["semantic_weight"] = *p.SemanticWeight
	}
	if p.KeywordWeight != nil {
		body["keyword_weight"] = *p.KeywordWeight
	}
	return c.search(ctx, http.MethodPost, "/api/v1/search/hybrid", body)
}

// SearchSemantic runs semantic search over the calling tenant's resident
// events, with the same waiting rule as SearchHybrid.
func (c *Client) SearchSemantic(ctx context.Context, p SemanticSearchParams) (*SearchResult, error) {
	q := url.Values{}
	q.Set("query", p.Query)
	if p.Limit > 0 {
		q.Set("limit", strconv.Itoa(p.Limit))
	}
	if p.EventType != "" {
		q.Set("event_type", p.EventType)
	}
	if p.MinSimilarity != nil {
		q.Set("min_similarity", strconv.FormatFloat(*p.MinSimilarity, 'f', -1, 64))
	}
	return c.search(ctx, http.MethodGet, "/api/v1/search/semantic?"+q.Encode(), nil)
}

func (c *Client) search(ctx context.Context, method, path string, body any) (*SearchResult, error) {
	resp, err := c.searchSend(ctx, method, path, body)
	if err != nil {
		return nil, err
	}
	var out struct {
		Results []SearchHit `json:"results"`
	}
	if err := json.Unmarshal(resp.body, &out); err != nil {
		return nil, fmt.Errorf("decode search response: %w", err)
	}
	if out.Results == nil {
		out.Results = []SearchHit{}
	}
	return &SearchResult{
		Hits:    out.Results,
		Partial: strings.EqualFold(resp.header.Get("X-Allsource-Search-Partial"), "true"),
		Mode:    resp.header.Get("X-Allsource-Search-Mode"),
	}, nil
}

// searchSend replaces sendWith's retry for search: index_building is resent
// after Retry-After until the search index wait is spent, the other search
// codes return at once, other transient failures get WithRetry's resends,
// and the circuit breaker is neither consulted nor fed, so a building index
// never blocks the same client's ingest.
func (c *Client) searchSend(ctx context.Context, method, path string, body any) (*response, error) {
	wait := DefaultSearchIndexWait
	if c.searchIndexWait != nil {
		wait = *c.searchIndexWait
	}
	started := c.searchClock()
	attempt := 0
	for {
		if err := ctx.Err(); err != nil {
			return &response{}, err
		}
		resp, err := c.attempt(ctx, method, path, body, nil, sendOptions{})
		if err == nil {
			return resp, nil
		}
		var apiErr *APIError
		if errors.As(err, &apiErr) {
			if _, ok := searchCodes[apiErr.Code]; ok {
				serr := &SearchError{Code: apiErr.Code, Message: apiErr.Message, API: apiErr}
				if apiErr.Code != "index_building" {
					return resp, serr
				}
				delay := apiErr.RetryAfter
				if delay <= 0 {
					delay = defaultIndexBuildingRetry
				}
				serr.RetryAfter = delay
				if c.searchClock().Sub(started)+delay > wait {
					return resp, serr
				}
				if err := c.searchPause(ctx, delay); err != nil {
					return &response{}, err
				}
				continue
			}
		}
		if !c.shouldRetry(err, resp.status) || attempt >= c.retry.MaxRetries {
			return resp, err
		}
		attempt++
		delay := time.Duration(float64(c.retry.BaseDelay) * math.Pow(c.retry.BackoffFactor, float64(attempt-1)))
		delay = min(delay, c.retry.MaxDelay)
		if apiErr != nil && apiErr.RetryAfter > delay {
			delay = apiErr.RetryAfter
		}
		if err := c.searchPause(ctx, delay); err != nil {
			return &response{}, err
		}
	}
}

func (c *Client) searchClock() time.Time {
	if c.searchNow != nil {
		return c.searchNow()
	}
	return time.Now()
}

func (c *Client) searchPause(ctx context.Context, d time.Duration) error {
	if c.searchSleep != nil {
		return c.searchSleep(ctx, d)
	}
	t := time.NewTimer(d)
	defer t.Stop()
	select {
	case <-ctx.Done():
		return ctx.Err()
	case <-t.C:
		return nil
	}
}
