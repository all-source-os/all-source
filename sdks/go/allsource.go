// Package allsource provides a Go client for the AllSource Event Store API.
package allsource

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"math"
	"net/http"
	"net/url"
	"regexp"
	"strconv"
	"sync"
	"time"
)

// RetryConfig controls exponential backoff retry behavior.
type RetryConfig struct {
	// MaxRetries is the maximum number of retry attempts (default 3).
	MaxRetries int
	// BaseDelay is the initial delay before the first retry (default 200ms).
	BaseDelay time.Duration
	// BackoffFactor is the multiplier applied to the delay after each retry (default 2.0).
	BackoffFactor float64
	// MaxDelay is the maximum delay between retries (default 10s).
	MaxDelay time.Duration
	// UnavailableWindow is how long a call keeps resending while Core is
	// restarting (IsCoreRestarting), and, for a GET, while a gateway's egress
	// ledger is unreachable (IsEgressLedgerUnavailable). These resends count
	// against neither MaxRetries nor the circuit breaker; once the window is
	// spent the ordinary retries follow. The last resend can finish up to one
	// request timeout after the window. Zero turns the ride-through off.
	// DefaultRetryConfig sets 20s, which covers a machine swap behind a
	// gateway that holds each attempt for 6s.
	UnavailableWindow time.Duration
}

// DefaultRetryConfig returns the default retry configuration.
func DefaultRetryConfig() RetryConfig {
	return RetryConfig{
		MaxRetries:        3,
		BaseDelay:         200 * time.Millisecond,
		BackoffFactor:     2.0,
		MaxDelay:          10 * time.Second,
		UnavailableWindow: 20 * time.Second,
	}
}

const (
	restartFirstDelay = 250 * time.Millisecond
	restartMaxDelay   = 2 * time.Second
)

// Option is a functional option for configuring the Client.
type Option func(*Client)

// WithRetry configures retry behavior with exponential backoff.
func WithRetry(cfg RetryConfig) Option {
	return func(c *Client) {
		c.retry = &cfg
	}
}

// WithCircuitBreaker configures a circuit breaker that opens after threshold
// consecutive failures and recovers after the given duration.
func WithCircuitBreaker(threshold int, recovery time.Duration) Option {
	return func(c *Client) {
		c.cb = NewCircuitBreaker(threshold, recovery)
	}
}

// WithHTTPClient sets a custom *http.Client for the AllSource client.
func WithHTTPClient(hc *http.Client) Option {
	return func(c *Client) {
		c.http = hc
	}
}

// WithTimeout sets the HTTP client timeout.
func WithTimeout(d time.Duration) Option {
	return func(c *Client) {
		c.http.Timeout = d
	}
}

// Client is the AllSource Event Store API client.
type Client struct {
	apiKey  string
	cred    CredentialProvider
	baseURL string
	http    *http.Client
	retry   *RetryConfig
	cb      *CircuitBreaker
	// searchIndexWait overrides DefaultSearchIndexWait; searchNow and
	// searchSleep are the search retry's test seams.
	searchIndexWait *time.Duration
	searchNow       func() time.Time
	searchSleep     func(context.Context, time.Duration) error
	// queues holds one *queueShared per queue name, so every Queue value
	// for a name shares its view check and its changes long-poll.
	queues sync.Map
}

// New creates a new AllSource client. Options are applied in order after defaults.
func New(apiKey, baseURL string, opts ...Option) *Client {
	c := &Client{
		apiKey:  apiKey,
		baseURL: baseURL,
		http: &http.Client{
			Timeout: 30 * time.Second,
		},
	}
	for _, opt := range opts {
		opt(c)
	}
	return c
}

// NewWithHTTPClient creates a new AllSource client with a custom http.Client.
// Deprecated: use New with WithHTTPClient instead.
func NewWithHTTPClient(apiKey, baseURL string, httpClient *http.Client) *Client {
	return &Client{
		apiKey:  apiKey,
		baseURL: baseURL,
		http:    httpClient,
	}
}

// retryableStatusCodes are HTTP status codes that are safe to retry.
var retryableStatusCodes = map[int]bool{
	408: true,
	429: true,
	500: true,
	502: true,
	503: true,
	504: true,
}

// response is one HTTP answer. It is never nil, so a caller can read the
// status of a failed request; status is 0 when no response arrived.
type response struct {
	body   []byte
	status int
	header http.Header
}

func (c *Client) do(ctx context.Context, method, path string, body any) ([]byte, int, error) {
	resp, err := c.send(ctx, method, path, body, nil)
	if err != nil {
		return nil, resp.status, err
	}
	return resp.body, resp.status, nil
}

// rawBody is a request body sent byte for byte, without re-encoding.
type rawBody []byte

// sendOptions changes how one request goes out.
type sendOptions struct {
	// once sends the request a single time: no WithRetry attempts, and the
	// circuit breaker is neither consulted nor fed.
	once bool
	// mint is called once per attempt; its bearer replaces the client's
	// credential and its body and header replace the request's, so a retry
	// never resends a single-use proof.
	mint func(ctx context.Context) (mintedAttempt, error)
}

type mintedAttempt struct {
	bearer string
	body   any
	header http.Header
}

func (c *Client) send(ctx context.Context, method, path string, body any, header http.Header) (*response, error) {
	return c.sendWith(ctx, method, path, body, header, sendOptions{})
}

func (c *Client) sendWith(ctx context.Context, method, path string, body any, header http.Header, opts sendOptions) (*response, error) {
	if opts.once {
		if err := ctx.Err(); err != nil {
			return &response{}, err
		}
		return c.attempt(ctx, method, path, body, header, opts)
	}

	// Check circuit breaker before attempting the request.
	if c.cb != nil && !c.cb.Allow() {
		return &response{}, ErrCircuitOpen
	}
	// A half-open probe is one request: no restart ride-through behind it.
	probe := c.cb != nil && c.cb.State() == CircuitHalfOpen
	idempotent := method == http.MethodGet

	maxAttempts := 1
	var retryCfg RetryConfig
	if c.retry != nil {
		retryCfg = *c.retry
		maxAttempts = retryCfg.MaxRetries + 1
	}

	var lastErr error
	last := &response{}
	started := time.Now()
	restartDelay := restartFirstDelay

	for attempt := 0; attempt < maxAttempts; attempt++ {
		if attempt > 0 && lastErr != nil {
			delay := time.Duration(float64(retryCfg.BaseDelay) * math.Pow(retryCfg.BackoffFactor, float64(attempt-1)))
			if delay > retryCfg.MaxDelay {
				delay = retryCfg.MaxDelay
			}
			var apiErr *APIError
			if errors.As(lastErr, &apiErr) && apiErr.RetryAfter > delay {
				delay = apiErr.RetryAfter
			}
			select {
			case <-ctx.Done():
				return &response{}, ctx.Err()
			case <-time.After(delay):
			}
		}

		resp, err := c.attempt(ctx, method, path, body, header, opts)
		if err == nil {
			if c.cb != nil {
				c.cb.RecordSuccess()
			}
			return resp, nil
		}

		lastErr = err
		last = resp
		status := resp.status

		if !probe && c.retry != nil && ridesThroughRestart(err, idempotent) &&
			time.Since(started)+restartDelay <= c.retry.UnavailableWindow {
			select {
			case <-ctx.Done():
				return &response{}, ctx.Err()
			case <-time.After(restartDelay):
			}
			restartDelay = min(restartDelay*2, restartMaxDelay)
			// The resend is not a retry: this attempt is run again.
			attempt--
			lastErr = nil
			continue
		}

		// Determine if this error is retryable.
		if !c.shouldRetry(err, status) {
			if c.cb != nil {
				// Non-retryable client errors (4xx except 408/429) are not circuit breaker failures.
				if status >= 500 || status == 408 || status == 429 {
					c.cb.RecordFailure()
				}
			}
			return last, lastErr
		}

		if c.cb != nil {
			c.cb.RecordFailure()
		}
	}

	return last, lastErr
}

func ridesThroughRestart(err error, idempotent bool) bool {
	return IsCoreRestarting(err) || (idempotent && IsEgressLedgerUnavailable(err))
}

// CircuitState is the circuit breaker's current state; CircuitClosed when
// the client was built without WithCircuitBreaker.
func (c *Client) CircuitState() CircuitState {
	if c.cb == nil {
		return CircuitClosed
	}
	return c.cb.State()
}

func (c *Client) shouldRetry(err error, status int) bool {
	if c.retry == nil {
		return false
	}

	var credErr *CredentialError
	if errors.As(err, &credErr) {
		return false
	}

	// Transport errors (no status code) are retryable.
	var apiErr *APIError
	if errors.As(err, &apiErr) {
		return retryableStatusCodes[apiErr.StatusCode]
	}

	// Non-APIError means transport/network failure; retryable.
	if status == 0 {
		return true
	}

	return retryableStatusCodes[status]
}

func (c *Client) attempt(ctx context.Context, method, path string, body any, header http.Header, opts sendOptions) (*response, error) {
	if opts.mint == nil {
		return c.doOnce(ctx, method, path, body, header, "")
	}
	m, err := opts.mint(ctx)
	if err != nil {
		return &response{}, &CredentialError{Err: err}
	}
	return c.doOnce(ctx, method, path, m.body, m.header, m.bearer)
}

// doOnce sends one request. A non-empty bearer is sent instead of the
// client's own credential.
func (c *Client) doOnce(ctx context.Context, method, path string, body any, header http.Header, bearer string) (*response, error) {
	override := bearer != ""
	if c.cred != nil && !override {
		token, err := c.cred.Bearer(ctx)
		if err != nil {
			return &response{}, &CredentialError{Err: err}
		}
		if token == "" {
			return &response{}, &CredentialError{Err: ErrNoCredential}
		}
		bearer = token
	}

	var reqBody io.Reader
	if raw, ok := body.(rawBody); ok {
		reqBody = bytes.NewReader(raw)
	} else if body != nil {
		b, err := json.Marshal(body)
		if err != nil {
			return &response{}, fmt.Errorf("marshal request body: %w", err)
		}
		reqBody = bytes.NewReader(b)
	}

	req, err := http.NewRequestWithContext(ctx, method, c.baseURL+path, reqBody)
	if err != nil {
		return &response{}, fmt.Errorf("create request: %w", err)
	}
	if c.cred != nil || override {
		// The Query Service cannot verify an assertion, so it gets no X-API-Key.
		req.Header.Set("Authorization", "Bearer "+bearer)
	} else {
		// The gateway reads only Authorization; the Query Service reads X-API-Key first.
		req.Header.Set("Authorization", "Bearer "+c.apiKey)
		req.Header.Set("X-API-Key", c.apiKey)
	}
	req.Header.Set("Content-Type", "application/json")
	for name, values := range header {
		for _, v := range values {
			req.Header.Add(name, v)
		}
	}

	resp, err := c.http.Do(req)
	if err != nil {
		return &response{}, fmt.Errorf("execute request: %w", err)
	}
	defer resp.Body.Close()

	out := &response{status: resp.StatusCode, header: resp.Header}
	data, err := io.ReadAll(resp.Body)
	if err != nil {
		return out, fmt.Errorf("read response body: %w", err)
	}

	if resp.StatusCode >= 400 {
		apiErr := parseAPIError(data, resp.StatusCode)
		apiErr.RetryAfter = parseRetryAfter(resp.Header.Get("Retry-After"), time.Now())
		return out, apiErr
	}

	out.body = data
	return out, nil
}

// parseAPIError reads both error shapes: {"error":{"code","message","reason"}}
// (the Query Service) and
// {"error":"<code>", ...fields}, which is also the gateway's auth denial
// {"error","reason","message"}.
func parseAPIError(data []byte, statusCode int) *APIError {
	var errResp struct {
		Error           json.RawMessage `json:"error"`
		Message         string          `json:"message"`
		Reason          string          `json:"reason"`
		Detail          string          `json:"detail"`
		ExpectedVersion *int64          `json:"expected_version"`
		CurrentVersion  *int64          `json:"current_version"`
		Generation      *int64          `json:"generation"`
		Ready           *bool           `json:"ready"`
	}
	if err := json.Unmarshal(data, &errResp); err == nil && len(errResp.Error) > 0 {
		apiErr := &APIError{
			StatusCode:      statusCode,
			Reason:          errResp.Reason,
			Detail:          errResp.Detail,
			ExpectedVersion: errResp.ExpectedVersion,
			CurrentVersion:  errResp.CurrentVersion,
			Generation:      errResp.Generation,
			Ready:           errResp.Ready,
		}
		var nested struct {
			Code    string `json:"code"`
			Message string `json:"message"`
			Reason  string `json:"reason"`
		}
		if json.Unmarshal(errResp.Error, &nested) == nil && nested.Code != "" {
			apiErr.Code = nested.Code
			apiErr.Message = nested.Message
			if apiErr.Reason == "" {
				apiErr.Reason = nested.Reason
			}
			return apiErr
		}
		var code string
		if json.Unmarshal(errResp.Error, &code) == nil && code != "" {
			apiErr.Code = code
			apiErr.Message = errResp.Message
			if apiErr.Message == "" {
				apiErr.Message = errResp.Detail
			}
			return apiErr
		}
	}
	return &APIError{
		Code:       "api_error",
		Message:    string(data),
		StatusCode: statusCode,
	}
}

// parseRetryAfter accepts both RFC 9110 forms: delay-seconds and an HTTP date.
func parseRetryAfter(value string, now time.Time) time.Duration {
	if value == "" {
		return 0
	}
	if secs, err := strconv.Atoi(value); err == nil {
		if secs < 0 {
			return 0
		}
		return time.Duration(secs) * time.Second
	}
	if at, err := http.ParseTime(value); err == nil {
		if d := at.Sub(now); d > 0 {
			return d
		}
	}
	return 0
}

// IngestResponse is the response from ingesting a single event.
type IngestResponse struct {
	EventID    string `json:"event_id"`
	Timestamp  string `json:"timestamp"`
	ValidFrom  string `json:"valid_from,omitempty"`
	RecordedAt string `json:"recorded_at,omitempty"`
	// Version is the entity version the append produced, zero when Core
	// did not report one.
	Version int64 `json:"version,omitempty"`
}

// IngestOptions configures IngestWithOptions.
type IngestOptions struct {
	// ExpectedVersion makes the append conditional: Core appends only when
	// the entity is at this version, and otherwise answers 409 with an
	// *APIError carrying ExpectedVersion and CurrentVersion. Zero means the
	// entity must not exist yet.
	ExpectedVersion *int64
	Valid           ValidTime
	// Caller is sent as X-Allsource-Caller for this request; it must match
	// ^[a-z][a-z0-9_.]{0,63}$.
	Caller string
}

// ValidTime is the interval during which a fact held. Empty fields are omitted.
type ValidTime struct {
	From string
	To   string
}

// BatchIngestResponse is the response from batch ingesting events.
type BatchIngestResponse struct {
	Total    int              `json:"total"`
	Ingested int              `json:"ingested"`
	Events   []IngestResponse `json:"events"`
}

// Ingest sends a single event to the AllSource Event Store. The event type is
// sent through NormalizeEventType, so "UserCreated" is stored as
// "user.created".
func (c *Client) Ingest(ctx context.Context, eventType, entityID string, data map[string]any) (*IngestResponse, error) {
	return c.IngestValidTime(ctx, eventType, entityID, data, ValidTime{})
}

func (c *Client) IngestValidTime(ctx context.Context, eventType, entityID string, data map[string]any, valid ValidTime) (*IngestResponse, error) {
	return c.IngestWithOptions(ctx, eventType, entityID, data, IngestOptions{Valid: valid})
}

// IngestWithOptions sends a single event, optionally conditional on the
// entity's version and attributed to a caller.
func (c *Client) IngestWithOptions(ctx context.Context, eventType, entityID string, data map[string]any, opts IngestOptions) (*IngestResponse, error) {
	if opts.Caller != "" && !callerPattern.MatchString(opts.Caller) {
		return nil, ErrInvalidCaller
	}
	body := map[string]any{
		"event_type": NormalizeEventType(eventType),
		"entity_id":  entityID,
		"payload":    data,
	}
	if opts.Valid.From != "" {
		body["valid_from"] = opts.Valid.From
	}
	if opts.Valid.To != "" {
		body["valid_to"] = opts.Valid.To
	}
	if opts.ExpectedVersion != nil {
		body["expected_version"] = *opts.ExpectedVersion
	}
	var header http.Header
	if opts.Caller != "" {
		header = http.Header{callerHeader: []string{opts.Caller}}
	}
	resp, err := c.send(ctx, http.MethodPost, "/api/v1/events", body, header)
	if err != nil {
		return nil, err
	}

	var out IngestResponse
	if err := json.Unmarshal(resp.body, &out); err != nil {
		return nil, fmt.Errorf("decode ingest response: %w", err)
	}
	return &out, nil
}

// IngestBatch sends multiple events in a single request. Each string
// "event_type" is sent through NormalizeEventType; the caller's maps are not
// modified.
func (c *Client) IngestBatch(ctx context.Context, events []map[string]any) (*BatchIngestResponse, error) {
	sent := make([]map[string]any, len(events))
	for i, event := range events {
		eventType, ok := event["event_type"].(string)
		if !ok {
			sent[i] = event
			continue
		}
		copied := make(map[string]any, len(event))
		for k, v := range event {
			copied[k] = v
		}
		copied["event_type"] = NormalizeEventType(eventType)
		sent[i] = copied
	}
	body := map[string]any{
		"events": sent,
	}
	respData, _, err := c.do(ctx, http.MethodPost, "/api/v1/events/batch", body)
	if err != nil {
		return nil, err
	}

	var resp BatchIngestResponse
	if err := json.Unmarshal(respData, &resp); err != nil {
		return nil, fmt.Errorf("decode batch ingest response: %w", err)
	}
	return &resp, nil
}

// SortOrder orders events by (timestamp, version), or entities by last-event
// time. Empty leaves Core's default.
type SortOrder string

const (
	SortAsc  SortOrder = "asc"
	SortDesc SortOrder = "desc"
)

// QueryOptions specifies filters for querying events.
type QueryOptions struct {
	EventType string
	// EventTypePrefix matches every type starting with it ("order." matches
	// "order.placed"). Do not combine with EventType.
	EventTypePrefix string
	EntityID        string
	Start           string // ISO-8601 timestamp, maps to "since" query param
	End             string // ISO-8601 timestamp, maps to "until" query param
	AsOf            string // record-axis instant, maps to "as_of"
	AsOfValid       string // valid-axis instant, maps to "as_of_valid"
	SinceValid      string // valid-axis lower bound on valid_from, maps to "since_valid"
	UntilValid      string // valid-axis upper bound on valid_from, maps to "until_valid"
	// PayloadFilter matches top-level payload fields exactly; every entry
	// must match.
	PayloadFilter map[string]string
	// Order is SortAsc (Core's default) or SortDesc.
	Order  SortOrder
	Limit  int
	Offset int
	// IfNoneMatch is an ETag from an earlier EventList; an unchanged result
	// returns a *NotModifiedError (errors.Is(err, ErrNotModified)).
	IfNoneMatch string
	// Caller is sent as X-Allsource-Caller for this request.
	Caller string
	// ReadID is sent as X-Allsource-Read-Id. An EventPaginator sets one id
	// on every page of its walk.
	ReadID ReadID
}

func (opts QueryOptions) params() url.Values {
	params := url.Values{}
	set := func(key, value string) {
		if value != "" {
			params.Set(key, value)
		}
	}
	set("event_type", opts.EventType)
	set("event_type_prefix", opts.EventTypePrefix)
	set("entity_id", opts.EntityID)
	set("since", opts.Start)
	set("until", opts.End)
	set("as_of", opts.AsOf)
	set("as_of_valid", opts.AsOfValid)
	set("since_valid", opts.SinceValid)
	set("until_valid", opts.UntilValid)
	set("order", string(opts.Order))
	if len(opts.PayloadFilter) > 0 {
		if b, err := json.Marshal(opts.PayloadFilter); err == nil {
			params.Set("payload_filter", string(b))
		}
	}
	if opts.Limit > 0 {
		params.Set("limit", strconv.Itoa(opts.Limit))
	}
	if opts.Offset > 0 {
		params.Set("offset", strconv.Itoa(opts.Offset))
	}
	return params
}

// Query retrieves events matching the given filters. EventList.Meta carries
// the response headers. With IfNoneMatch set, a 304 returns a
// *NotModifiedError whose Meta holds the 304's headers.
func (c *Client) Query(ctx context.Context, opts QueryOptions) (*EventList, error) {
	el, _, err := c.query(ctx, opts)
	return el, err
}

// query also reports whether the body carried has_more, which EventList's
// bool cannot tell apart from false.
func (c *Client) query(ctx context.Context, opts QueryOptions) (*EventList, *bool, error) {
	header := http.Header{}
	if opts.Caller != "" {
		header.Set(callerHeader, opts.Caller)
	}
	if opts.ReadID != "" {
		header.Set(readIDHeader, string(opts.ReadID))
	}
	if opts.IfNoneMatch != "" {
		header.Set("If-None-Match", opts.IfNoneMatch)
	}
	resp, err := c.send(ctx, http.MethodGet, withQuery("/api/v1/events/query", opts.params()), nil, header)
	if err != nil {
		return nil, nil, err
	}
	meta := responseMetaFrom(resp.header)
	if resp.status == http.StatusNotModified {
		return nil, nil, &NotModifiedError{ETag: meta.ETag, Meta: meta}
	}
	var el EventList
	if err := json.Unmarshal(resp.body, &el); err != nil {
		return nil, nil, fmt.Errorf("decode event list: %w", err)
	}
	var more struct {
		HasMore *bool `json:"has_more"`
	}
	_ = json.Unmarshal(resp.body, &more)
	meta.BodyBytes = int64(len(resp.body))
	el.ETag = meta.ETag
	el.Meta = meta
	return &el, more.HasMore, nil
}

// GetEntityEvents returns every event of one entity.
func (c *Client) GetEntityEvents(ctx context.Context, entityID string) (*EventList, error) {
	return c.Query(ctx, QueryOptions{EntityID: entityID})
}

// GetEventsByType returns every event of one exact type.
func (c *Client) GetEventsByType(ctx context.Context, eventType string) (*EventList, error) {
	return c.Query(ctx, QueryOptions{EventType: eventType})
}

const (
	callerHeader = "X-Allsource-Caller"
	readIDHeader = "X-Allsource-Read-Id"
)

var callerPattern = regexp.MustCompile(`^[a-z][a-z0-9_.]{0,63}$`)

// ErrInvalidCaller is returned when IngestOptions.Caller does not match
// ^[a-z][a-z0-9_.]{0,63}$; nothing is sent.
var ErrInvalidCaller = errors.New("allsource: caller must match ^[a-z][a-z0-9_.]{0,63}$")

// getJSON performs a conditional GET. A 304 returns a *NotModifiedError
// carrying the ETag; any other success decodes into out.
func (c *Client) getJSON(ctx context.Context, path, ifNoneMatch, what string, out any) (string, error) {
	return c.getJSONWith(ctx, path, ifNoneMatch, what, out, http.Header{})
}

func (c *Client) getJSONWith(ctx context.Context, path, ifNoneMatch, what string, out any, header http.Header) (string, error) {
	if ifNoneMatch != "" {
		header.Set("If-None-Match", ifNoneMatch)
	}
	resp, err := c.send(ctx, http.MethodGet, path, nil, header)
	if err != nil {
		return "", err
	}
	etag := resp.header.Get("ETag")
	if resp.status == http.StatusNotModified {
		return etag, &NotModifiedError{ETag: etag}
	}
	if err := json.Unmarshal(resp.body, out); err != nil {
		return etag, fmt.Errorf("decode %s: %w", what, err)
	}
	return etag, nil
}

func withQuery(path string, params url.Values) string {
	if len(params) == 0 {
		return path
	}
	return path + "?" + params.Encode()
}

// PrimeProjection describes a Prime projection definition: the entity type and
// the per-field merge policies that govern how observations fold into fields.
type PrimeProjection struct {
	EntityType    string            `json:"entity_type"`
	FieldPolicies map[string]string `json:"field_policies"`
}

// PrimeProjectionAck is the acknowledgement returned when a Prime projection is
// defined.
type PrimeProjectionAck struct {
	EntityType string `json:"entity_type"`
	Persisted  bool   `json:"persisted"`
}

// PrimeSnapshot is the materialized field view of a Prime node, produced by
// folding its observations through the entity type's merge policies.
type PrimeSnapshot struct {
	EntityType       string         `json:"entity_type"`
	Fields           map[string]any `json:"fields"`
	ObservationCount int            `json:"observation_count"`
}

// PrimeProvenance describes which source event supplied a node field's current
// value and the merge policy that selected it.
type PrimeProvenance struct {
	Field              string `json:"field"`
	Value              any    `json:"value"`
	SourceEventID      string `json:"source_event_id"`
	SourceEventAt      string `json:"source_event_at"`
	MergePolicyApplied string `json:"merge_policy_applied"`
}

// GetPrimeProjections returns all Prime projection definitions.
func (c *Client) GetPrimeProjections(ctx context.Context) ([]PrimeProjection, error) {
	respData, _, err := c.do(ctx, http.MethodGet, "/api/v1/prime/projections", nil)
	if err != nil {
		return nil, err
	}

	var w struct {
		Data []PrimeProjection `json:"data"`
	}
	if err := json.Unmarshal(respData, &w); err != nil {
		return nil, fmt.Errorf("decode prime projections: %w", err)
	}
	return w.Data, nil
}

// DefinePrimeProjection defines (or updates) a Prime projection for an entity
// type with the given per-field merge policies (e.g. last_write,
// highest_priority, most_specific, merge_array).
func (c *Client) DefinePrimeProjection(ctx context.Context, entityType string, fieldPolicies map[string]string) (*PrimeProjectionAck, error) {
	body := map[string]any{
		"entity_type":    entityType,
		"field_policies": fieldPolicies,
	}
	respData, _, err := c.do(ctx, http.MethodPost, "/api/v1/prime/projections", body)
	if err != nil {
		return nil, err
	}

	var w struct {
		Data PrimeProjectionAck `json:"data"`
	}
	if err := json.Unmarshal(respData, &w); err != nil {
		return nil, fmt.Errorf("decode prime projection ack: %w", err)
	}
	return &w.Data, nil
}

// ProjectNode materializes the current field snapshot for a Prime node by
// folding its observations through the entity type's merge policies.
func (c *Client) ProjectNode(ctx context.Context, nodeID string) (*PrimeSnapshot, error) {
	path := fmt.Sprintf("/api/v1/prime/nodes/%s/project", nodeID)
	respData, _, err := c.do(ctx, http.MethodPost, path, nil)
	if err != nil {
		return nil, err
	}

	var w struct {
		Data PrimeSnapshot `json:"data"`
	}
	if err := json.Unmarshal(respData, &w); err != nil {
		return nil, fmt.Errorf("decode prime snapshot: %w", err)
	}
	return &w.Data, nil
}

// NodeFieldProvenance returns the provenance for a single field of a Prime node:
// which source event supplied the current value and the merge policy applied.
// A 404 propagates as an *APIError; callers can check apiErr.IsNotFound().
func (c *Client) NodeFieldProvenance(ctx context.Context, nodeID, field string) (*PrimeProvenance, error) {
	path := fmt.Sprintf("/api/v1/prime/nodes/%s/fields/%s/provenance", nodeID, field)
	respData, _, err := c.do(ctx, http.MethodGet, path, nil)
	if err != nil {
		return nil, err
	}

	var w struct {
		Data PrimeProvenance `json:"data"`
	}
	if err := json.Unmarshal(respData, &w); err != nil {
		return nil, fmt.Errorf("decode prime provenance: %w", err)
	}
	return &w.Data, nil
}

// Health checks the API health endpoint.
func (c *Client) Health(ctx context.Context) (map[string]any, error) {
	respData, _, err := c.do(ctx, http.MethodGet, "/health", nil)
	if err != nil {
		return nil, err
	}

	var result map[string]any
	if err := json.Unmarshal(respData, &result); err != nil {
		return nil, fmt.Errorf("decode health response: %w", err)
	}
	return result, nil
}
