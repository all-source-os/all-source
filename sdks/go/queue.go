package allsource

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"log/slog"
	"math"
	"net/http"
	"net/url"
	"reflect"
	"regexp"
	"strconv"
	"strings"
	"sync"
	"time"
	"unicode/utf8"
)

// Queue limits from the SDK work queue design; all four SDKs share them.
const (
	queuePayloadLimit   = 4096
	queueReasonLimit    = 1024
	queueRefLimit       = 256
	queueDefaultRank    = 500_000_000
	queueMaxRank        = 999_999_999
	queueProgressWindow = 60 * time.Second
	queueMaxRetryAfter  = 60 * time.Second
	queueMaxSends       = 3
	queueChangesLimit   = 100
	queueChangesGrace   = 10 * time.Second
	queueListLimit      = 50
	queueMaxPageLimit   = 500
	queueConfirmLimit   = 5
	queueRecoverLimit   = 3
)

var (
	queueNamePattern   = regexp.MustCompile(`^[a-z][a-z0-9_]{0,41}$`)
	queueLanePattern   = regexp.MustCompile(`^[a-z0-9_]{1,32}$`)
	queueWorkerPattern = regexp.MustCompile(`^[A-Za-z0-9_.-]{1,64}$`)
	queueRankPattern   = regexp.MustCompile(`^[0-9]{9}$`)
)

const (
	stateEnqueued       = "enqueued"
	stateClaimed        = "claimed"
	stateReleased       = "released"
	stateCompleted      = "completed"
	stateRetryScheduled = "retry_scheduled"
	stateDeadLettered   = "dead_lettered"
	stateExpired        = "expired"
	stateDismissed      = "dismissed"
)

var queueTerminal = map[string]bool{
	stateCompleted:    true,
	stateDeadLettered: true,
	stateExpired:      true,
	stateDismissed:    true,
}

var queueStates = map[string]bool{
	stateEnqueued: true, stateClaimed: true, stateReleased: true, stateCompleted: true,
	stateRetryScheduled: true, stateDeadLettered: true, stateExpired: true, stateDismissed: true,
}

// QueueOptions configures Client.Queue. Zero values take the defaults.
type QueueOptions struct {
	// Lanes are served in order; default ["default"].
	Lanes []string
	// Lease is how long a claim holds an item; default 5 minutes.
	Lease time.Duration
	// MaxAge is stamped into each item's expires_at at enqueue; default 14 days.
	MaxAge time.Duration
	// MaxAttempts claims an item may take before it is dead-lettered; default 5.
	MaxAttempts int
	// RetryBackoff is the base retry delay, doubled per attempt and capped at
	// Lease; default 30 seconds.
	RetryBackoff time.Duration
	// ClockSkew is the margin added to a lease before another worker takes
	// it over; default 5 seconds.
	ClockSkew time.Duration
	// NoDefineView stops the queue from creating its view when it is
	// missing, for worker keys without projections:write.
	NoDefineView bool
	// PageLimit is the rows per Work page, default 20; MaxPagesPerScan the
	// pages read per lane per scan, default 5.
	PageLimit       int
	MaxPagesPerScan int

	// Test seams; each defaults to the real thing.
	Clock       func() time.Time
	Sleep       func(context.Context, time.Duration) error
	NewID       func() string
	StartOffset func(n int) int
	Random      func() float64
}

// Queue is a work queue built on Core events and a declarative view.
// Delivery is at least once.
type Queue struct {
	c               *Client
	name            string
	view            string
	caller          string
	lanes           []string
	lease           time.Duration
	maxAge          time.Duration
	maxAttempts     int
	retryBackoff    time.Duration
	clockSkew       time.Duration
	defineView      bool
	pageLimit       int
	maxPagesPerScan int
	clock           func() time.Time
	sleep           func(context.Context, time.Duration) error
	newID           func() string
	startOffset     func(int) int
	random          func() float64
	definition      []byte
	shared          *queueShared
	extendTick      time.Duration
}

// queueShared is the state of one queue name on one client.
type queueShared struct {
	viewMu      sync.Mutex
	viewChecked bool

	pollMu sync.Mutex
	poll   *changesPoll
}

// Queue opens the work queue name. The name must match ^[a-z][a-z0-9_]{0,41}$.
func (c *Client) Queue(name string, opts QueueOptions) (*Queue, error) {
	if !queueNamePattern.MatchString(name) {
		return nil, &InvalidQueueInputError{Field: "name"}
	}
	lanes := opts.Lanes
	if len(lanes) == 0 {
		lanes = []string{"default"}
	}
	seen := map[string]bool{}
	for _, lane := range lanes {
		if !queueLanePattern.MatchString(lane) || seen[lane] {
			return nil, &InvalidQueueInputError{Field: "lanes"}
		}
		seen[lane] = true
	}
	for field, d := range map[string]time.Duration{"lease": opts.Lease, "maxAge": opts.MaxAge, "retryBackoff": opts.RetryBackoff, "clockSkew": opts.ClockSkew} {
		if d < 0 {
			return nil, &InvalidQueueInputError{Field: field}
		}
	}
	if opts.MaxAttempts < 0 || opts.PageLimit < 0 || opts.PageLimit > queueMaxPageLimit || opts.MaxPagesPerScan < 0 {
		return nil, &InvalidQueueInputError{Field: "options"}
	}

	q := &Queue{
		c:               c,
		name:            name,
		view:            "queue_" + name,
		caller:          "queue." + name,
		lanes:           append([]string(nil), lanes...),
		lease:           orDuration(opts.Lease, 5*time.Minute),
		maxAge:          orDuration(opts.MaxAge, 14*24*time.Hour),
		maxAttempts:     orInt(opts.MaxAttempts, 5),
		retryBackoff:    orDuration(opts.RetryBackoff, 30*time.Second),
		clockSkew:       orDuration(opts.ClockSkew, 5*time.Second),
		defineView:      !opts.NoDefineView,
		pageLimit:       orInt(opts.PageLimit, 20),
		maxPagesPerScan: orInt(opts.MaxPagesPerScan, 5),
		clock:           opts.Clock,
		sleep:           opts.Sleep,
		newID:           opts.NewID,
		startOffset:     opts.StartOffset,
		random:          opts.Random,
		extendTick:      time.Second,
	}
	if q.clock == nil {
		q.clock = func() time.Time { return time.Now().UTC() }
	}
	if q.sleep == nil {
		q.sleep = sleepContext
	}
	if q.random == nil {
		q.random = cryptoFloat
	}
	if q.newID == nil {
		src := &ulidSource{clock: q.clock}
		q.newID = src.next
	}
	if q.startOffset == nil {
		q.startOffset = func(n int) int { return int(math.Floor(q.random() * float64(min(n, 4)))) }
	}
	def, err := encodeJSON(queueDefinition(name))
	if err != nil {
		return nil, err
	}
	q.definition = def
	shared, _ := c.queues.LoadOrStore(name, &queueShared{})
	q.shared = shared.(*queueShared)
	return q, nil
}

func orDuration(d, def time.Duration) time.Duration {
	if d == 0 {
		return def
	}
	return d
}

func orInt(n, def int) int {
	if n == 0 {
		return def
	}
	return n
}

// queueDefinition is the view the queue folds into: open items only, keyed
// by lane, padded rank and entity id.
func queueDefinition(name string) map[string]any {
	prefix := "queue." + name + ".item."
	on := func(state string) string { return prefix + state }
	return map[string]any{
		"source": map[string]any{"prefixes": []any{prefix}},
		"key":    "{payload.lane}:{payload.rank}:{entity_id}",
		"ops": []any{
			map[string]any{"on": prefix, "status": map[string]any{
				"field": "status", "from": "suffix",
				"initial": []any{stateEnqueued}, "on_reject": "skip_event",
				"transitions": map[string]any{
					stateEnqueued:       []any{stateClaimed, stateExpired, stateDismissed},
					stateClaimed:        []any{stateReleased, stateCompleted, stateRetryScheduled, stateDeadLettered, stateExpired, stateDismissed},
					stateReleased:       []any{stateClaimed, stateExpired, stateDismissed},
					stateRetryScheduled: []any{stateClaimed, stateExpired, stateDismissed},
				},
			}},
			map[string]any{"on": prefix, "set": map[string]any{"seq": "payload.seq", "updated_at": "timestamp"}},
			map[string]any{"on": on(stateEnqueued), "set": map[string]any{
				"lane": "payload.lane", "rank": "payload.rank", "ref": "payload.ref",
				"enqueued_at": "timestamp", "expires_at": "payload.expires_at", "attempts": map[string]any{"literal": 0},
			}},
			map[string]any{"on": on(stateClaimed), "set": map[string]any{
				"worker": "payload.worker", "lease_until": "payload.lease_until", "attempts": "payload.attempt",
			}},
			map[string]any{"on": on(stateReleased), "unset": []any{"worker", "lease_until"}},
			map[string]any{"on": on(stateRetryScheduled), "set": map[string]any{"not_before": "payload.not_before", "last_error": "payload.reason"}},
			map[string]any{"on": on(stateRetryScheduled), "unset": []any{"worker", "lease_until"}},
			map[string]any{"on": on(stateCompleted), "delete": true},
			map[string]any{"on": on(stateDeadLettered), "delete": true},
			map[string]any{"on": on(stateExpired), "delete": true},
			map[string]any{"on": on(stateDismissed), "delete": true},
		},
	}
}

// encodeJSON is the queue's one serialization: compact, UTF-8, no HTML
// escaping. Payload sizes are measured on these bytes and the same bytes are
// sent.
func encodeJSON(v any) ([]byte, error) {
	var buf bytes.Buffer
	enc := json.NewEncoder(&buf)
	enc.SetEscapeHTML(false)
	if err := enc.Encode(v); err != nil {
		return nil, err
	}
	return unescapeLineSeparators(bytes.TrimSuffix(buf.Bytes(), []byte("\n"))), nil
}

const (
	lineSeparator      = "\xe2\x80\xa8"
	paragraphSeparator = "\xe2\x80\xa9"
)

// unescapeLineSeparators turns the U+2028 and U+2029 escapes Go's encoder
// always writes back into raw UTF-8, so the measured bytes match the other
// SDKs. An escape counts only when an odd run of backslashes precedes the u;
// an even run is an escaped backslash followed by literal text.
func unescapeLineSeparators(b []byte) []byte {
	if !bytes.Contains(b, []byte(`\u202`)) {
		return b
	}
	out := make([]byte, 0, len(b))
	for i := 0; i < len(b); i++ {
		if b[i] != '\\' {
			out = append(out, b[i])
			continue
		}
		run := i
		for run < len(b) && b[run] == '\\' {
			run++
		}
		out = append(out, b[i:run]...)
		odd := (run-i)%2 == 1
		i = run - 1
		if !odd || run+5 > len(b) || string(b[run:run+4]) != "u202" {
			continue
		}
		switch b[run+4] {
		case '8':
			out = append(out[:len(out)-1], lineSeparator...)
		case '9':
			out = append(out[:len(out)-1], paragraphSeparator...)
		default:
			continue
		}
		i = run + 4
	}
	return out
}

func queueTime(t time.Time) string {
	return t.UTC().Format("2006-01-02T15:04:05.000Z")
}

func queueRank(rank int) string {
	return fmt.Sprintf("%09d", rank)
}

func (q *Queue) entityID(id string) string {
	return "queue:" + q.name + ":item:" + id
}

func (q *Queue) eventType(state string) string {
	return "queue." + q.name + ".item." + state
}

// queueState returns the state of an event type in this queue's item
// vocabulary.
func (q *Queue) queueState(eventType string) (string, bool) {
	state, ok := strings.CutPrefix(eventType, "queue."+q.name+".item.")
	if !ok || !queueStates[state] {
		return "", false
	}
	return state, true
}

func (q *Queue) hasLane(lane string) bool {
	for _, l := range q.lanes {
		if l == lane {
			return true
		}
	}
	return false
}

// truncateReason cuts s to the longest prefix of whole UTF-8 characters
// that fits in queueReasonLimit bytes.
func truncateReason(s string) string {
	if len(s) <= queueReasonLimit {
		return s
	}
	end := 0
	for end < len(s) {
		_, size := utf8.DecodeRuneInString(s[end:])
		if end+size > queueReasonLimit {
			break
		}
		end += size
	}
	return s[:end]
}

func (q *Queue) do(ctx context.Context, method, path string, body []byte, extra http.Header) (*response, error) {
	header := http.Header{}
	header.Set(callerHeader, q.caller)
	for name, values := range extra {
		for _, v := range values {
			header.Add(name, v)
		}
	}
	var b any
	if body != nil {
		b = rawBody(body)
	}
	return q.c.sendWith(ctx, method, path, b, header, sendOptions{once: true})
}

func quotaError(err error) error {
	var apiErr *APIError
	if !errors.As(err, &apiErr) {
		return nil
	}
	if apiErr.StatusCode == http.StatusPaymentRequired ||
		(apiErr.StatusCode == http.StatusTooManyRequests && apiErr.Code == "quota_exceeded") {
		return &QuotaExceededError{Status: apiErr.StatusCode, API: apiErr}
	}
	return nil
}

// isNamedRefusal reports an answer given before anything was appended.
func isNamedRefusal(apiErr *APIError) bool {
	switch apiErr.StatusCode {
	case http.StatusServiceUnavailable:
		switch apiErr.Code {
		case "archive_index_incomplete", "archive_hydration_refused", "archive_budget_exceeded", "not_ready":
			return true
		}
	case http.StatusTooManyRequests:
		return apiErr.Code != "quota_exceeded"
	}
	return false
}

// retriableRead reports a read failure the wait loop backs off and repeats.
func retriableRead(err error) bool {
	var credErr *CredentialError
	if errors.As(err, &credErr) {
		return false
	}
	var apiErr *APIError
	if !errors.As(err, &apiErr) {
		return true
	}
	return apiErr.StatusCode == http.StatusTooManyRequests || apiErr.StatusCode >= 500
}

// retryAfter parses Retry-After for queue use: integer seconds or an HTTP
// date against the clock seam, capped at 60 s; anything else is ignored.
func (q *Queue) retryAfter(resp *response) time.Duration {
	if resp == nil {
		return 0
	}
	value := strings.TrimSpace(resp.header.Get("Retry-After"))
	if value == "" {
		return 0
	}
	var d time.Duration
	if secs, err := strconv.Atoi(value); err == nil {
		if secs < 0 {
			return 0
		}
		d = time.Duration(secs) * time.Second
	} else if at, err := http.ParseTime(value); err == nil {
		d = at.Sub(q.clock())
		if d <= 0 {
			return 0
		}
	} else {
		return 0
	}
	return min(d, queueMaxRetryAfter)
}

// backoff is full jitter: floor(random * min(20 s, 250 ms * 2^n)).
func (q *Queue) backoff(n int) time.Duration {
	ceiling := 20 * time.Second
	if n < 7 {
		ceiling = min(ceiling, 250*time.Millisecond<<n)
	}
	return time.Duration(math.Floor(q.random()*float64(ceiling.Milliseconds()))) * time.Millisecond
}

// pause waits Retry-After when the answer carried one, else the n-th backoff.
func (q *Queue) pause(ctx context.Context, resp *response, n int) error {
	d := q.retryAfter(resp)
	if d == 0 {
		d = q.backoff(n)
	}
	if d <= 0 {
		return ctx.Err()
	}
	return q.sleep(ctx, d)
}

// read sends one GET. Inside Work, refusals and failures are backed off and
// repeated; outside it they are returned.
func (q *Queue) read(ctx context.Context, inWork bool, path string, header http.Header) (*response, error) {
	for n := 0; ; n++ {
		resp, err := q.do(ctx, http.MethodGet, path, nil, header)
		if err == nil {
			return resp, nil
		}
		if ctxErr := ctx.Err(); ctxErr != nil {
			return resp, ctxErr
		}
		if qe := quotaError(err); qe != nil {
			return resp, qe
		}
		if !inWork || !retriableRead(err) {
			return resp, err
		}
		if err := q.pause(ctx, resp, n); err != nil {
			return resp, err
		}
	}
}

type queueViewInfo struct {
	Definition json.RawMessage `json:"definition"`
	Generation int64           `json:"generation"`
}

func (q *Queue) viewInfo(ctx context.Context) (*queueViewInfo, error) {
	resp, err := q.read(ctx, false, viewPath(q.view), nil)
	if err != nil {
		if apiErr, ok := apiErrorWith(err, http.StatusNotFound, "views_disabled"); ok {
			return nil, &ViewsDisabledError{View: q.view, API: apiErr}
		}
		return nil, err
	}
	var info queueViewInfo
	if err := json.Unmarshal(resp.body, &info); err != nil {
		return nil, fmt.Errorf("decode view info: %w", err)
	}
	return &info, nil
}

func (q *Queue) putView(ctx context.Context) (*View, error) {
	resp, err := q.do(ctx, http.MethodPut, viewPath(q.view), q.definition, nil)
	if err != nil {
		if qe := quotaError(err); qe != nil {
			return nil, qe
		}
		if apiErr, ok := apiErrorWith(err, http.StatusBadRequest, "invalid_view"); ok {
			return nil, &InvalidViewError{Detail: apiErr.Detail, API: apiErr}
		}
		return nil, err
	}
	return decodeView(resp.body)
}

func (q *Queue) sameDefinition(stored json.RawMessage) bool {
	var got, want any
	if json.Unmarshal(stored, &got) != nil || json.Unmarshal(q.definition, &want) != nil {
		return false
	}
	return reflect.DeepEqual(got, want)
}

// EnsureView checks that the queue's view exists with this SDK's
// definition, defining it on a 404 unless QueueOptions.NoDefineView is set. It never
// replaces a stored definition: a different one returns
// *QueueDefinitionMismatchError, and a missing one that may not be defined
// returns *ViewNotDefinedError. The first success is cached per client and
// queue name; Enqueue and Work run the same check.
func (q *Queue) EnsureView(ctx context.Context) error {
	return q.ensureView(ctx)
}

// ensureView checks the queue's view once per client, defining it when it
// is missing and refusing a stored definition that differs.
func (q *Queue) ensureView(ctx context.Context) error {
	s := q.shared
	s.viewMu.Lock()
	defer s.viewMu.Unlock()
	if s.viewChecked {
		return nil
	}
	info, err := q.viewInfo(ctx)
	if err != nil {
		apiErr, missing := apiErrorWith(err, http.StatusNotFound, "view_not_found")
		if !missing {
			return err
		}
		if !q.defineView {
			return &ViewNotDefinedError{View: q.view, API: apiErr}
		}
		if _, err := q.putView(ctx); err != nil {
			return err
		}
		s.viewChecked = true
		return nil
	}
	if !q.sameDefinition(info.Definition) {
		return &QueueDefinitionMismatchError{View: q.view, StoredGeneration: info.Generation}
	}
	s.viewChecked = true
	return nil
}

// MigrateView replaces the stored view with this SDK's definition, only
// while the stored generation is still expectedGeneration. Every PUT
// rebuilds the view's rows.
func (q *Queue) MigrateView(ctx context.Context, expectedGeneration int64) (*View, error) {
	info, err := q.viewInfo(ctx)
	if err != nil {
		return nil, err
	}
	if info.Generation != expectedGeneration {
		return nil, &QueueDefinitionMismatchError{View: q.view, StoredGeneration: info.Generation}
	}
	view, err := q.putView(ctx)
	if err != nil {
		return nil, err
	}
	q.shared.viewMu.Lock()
	q.shared.viewChecked = true
	q.shared.viewMu.Unlock()
	return view, nil
}

type enqueuedPayload struct {
	Lane      string         `json:"lane"`
	Rank      string         `json:"rank"`
	Seq       int64          `json:"seq"`
	ExpiresAt string         `json:"expires_at"`
	Ref       string         `json:"ref,omitempty"`
	Data      map[string]any `json:"data,omitempty"`
}

type claimedPayload struct {
	Lane       string `json:"lane"`
	Rank       string `json:"rank"`
	Seq        int64  `json:"seq"`
	Worker     string `json:"worker"`
	LeaseUntil string `json:"lease_until"`
	Attempt    int    `json:"attempt"`
}

type releasedPayload struct {
	Lane string `json:"lane"`
	Rank string `json:"rank"`
	Seq  int64  `json:"seq"`
}

type completedPayload struct {
	Lane string         `json:"lane"`
	Rank string         `json:"rank"`
	Seq  int64          `json:"seq"`
	Ref  string         `json:"ref,omitempty"`
	Data map[string]any `json:"data,omitempty"`
}

type retryPayload struct {
	Lane      string `json:"lane"`
	Rank      string `json:"rank"`
	Seq       int64  `json:"seq"`
	NotBefore string `json:"not_before"`
	Reason    string `json:"reason"`
}

type reasonPayload struct {
	Lane   string `json:"lane"`
	Rank   string `json:"rank"`
	Seq    int64  `json:"seq"`
	Reason string `json:"reason,omitempty"`
}

type progressPayload struct {
	Item        string         `json:"item"`
	SeqAtReport int64          `json:"seq_at_report"`
	Data        map[string]any `json:"data"`
}

type appendEnvelope struct {
	EventType       string          `json:"event_type"`
	EntityID        string          `json:"entity_id"`
	ExpectedVersion *int64          `json:"expected_version,omitempty"`
	Payload         json.RawMessage `json:"payload"`
}

// queueAppend is one encoded append and what its ambiguous-outcome read
// must find.
type queueAppend struct {
	id         string
	eventType  string
	entityID   string
	seq        int64
	body       []byte
	enqueue    bool
	worker     string
	leaseUntil string
}

func (q *Queue) encodeAppend(eventType, entityID string, expected *int64, payload any) ([]byte, error) {
	p, err := encodeJSON(payload)
	if err != nil {
		return nil, fmt.Errorf("encode queue payload: %w", err)
	}
	if len(p) > queuePayloadLimit {
		return nil, &PayloadTooLargeError{Bytes: len(p), Limit: queuePayloadLimit}
	}
	return encodeJSON(appendEnvelope{EventType: eventType, EntityID: entityID, ExpectedVersion: expected, Payload: p})
}

func (q *Queue) newAppend(state, id string, expected int64, payload any) (*queueAppend, error) {
	entity := q.entityID(id)
	eventType := q.eventType(state)
	body, err := q.encodeAppend(eventType, entity, &expected, payload)
	if err != nil {
		return nil, err
	}
	a := &queueAppend{id: id, eventType: eventType, entityID: entity, seq: expected + 1, body: body, enqueue: state == stateEnqueued}
	if c, ok := payload.(claimedPayload); ok {
		a.worker, a.leaseUntil = c.Worker, c.LeaseUntil
	}
	return a, nil
}

// append sends a conditional append and classifies the answer. conflict is
// true for a 409, or for an ambiguous outcome the read shows was not ours.
func (q *Queue) append(ctx context.Context, a *queueAppend) (version int64, conflict bool, err error) {
	resent := false
	for sends := 1; ; sends++ {
		resp, err := q.do(ctx, http.MethodPost, "/api/v1/events", a.body, nil)
		if err == nil {
			return q.ackVersion(resp, a), false, nil
		}
		if ctxErr := ctx.Err(); ctxErr != nil {
			return 0, false, ctxErr
		}
		var credErr *CredentialError
		if errors.As(err, &credErr) {
			return 0, false, err
		}
		var apiErr *APIError
		if errors.As(err, &apiErr) {
			switch {
			case apiErr.StatusCode == http.StatusConflict && apiErr.Code == "version_conflict":
				if resent {
					return 0, false, &OutcomeUnknownError{ID: a.id, Err: err}
				}
				return 0, true, nil
			case quotaError(err) != nil:
				return 0, false, quotaError(err)
			case isNamedRefusal(apiErr):
				if sends >= queueMaxSends {
					return 0, false, err
				}
				if err := q.pause(ctx, resp, sends-1); err != nil {
					return 0, false, err
				}
				continue
			case apiErr.StatusCode == http.StatusUnprocessableEntity && apiErr.Code == "schema_violation":
				detail := apiErr.Detail
				if detail == "" {
					detail = apiErr.Message
				}
				return 0, false, &EventRejectedError{Detail: detail, API: apiErr}
			case apiErr.StatusCode >= 400 && apiErr.StatusCode < 500:
				return 0, false, err
			}
		}
		if resent {
			return 0, false, &OutcomeUnknownError{ID: a.id, Err: err}
		}
		found, readErr := q.confirmAppend(ctx, a)
		if readErr != nil {
			if ctxErr := ctx.Err(); ctxErr != nil {
				return 0, false, ctxErr
			}
			if quota := quotaError(readErr); quota != nil {
				return 0, false, quota
			}
			return 0, false, &OutcomeUnknownError{ID: a.id, Err: readErr}
		}
		if found {
			return a.seq, false, nil
		}
		if a.enqueue && sends < queueMaxSends {
			resent = true
			continue
		}
		return 0, true, nil
	}
}

func (q *Queue) ackVersion(resp *response, a *queueAppend) int64 {
	var ack IngestResponse
	if json.Unmarshal(resp.body, &ack) != nil || ack.Version == 0 {
		return a.seq
	}
	if ack.Version != a.seq {
		slog.Warn("allsource: queue append version differs from the seq sent", "entity_id", a.entityID, "seq", a.seq, "version", ack.Version)
	}
	return ack.Version
}

var strongRead = http.Header{"X-Consistency": []string{"strong"}}

func (q *Queue) queryEvents(ctx context.Context, params url.Values, header http.Header) ([]Event, error) {
	resp, err := q.read(ctx, false, withQuery("/api/v1/events/query", params), header)
	if err != nil {
		return nil, err
	}
	var list EventList
	if err := json.Unmarshal(resp.body, &list); err != nil {
		return nil, fmt.Errorf("decode event list: %w", err)
	}
	return list.Events, nil
}

// confirmAppend is the one read that resolves an ambiguous append: did an
// event of the sent type land at the sent seq (for a claim, this worker's)?
func (q *Queue) confirmAppend(ctx context.Context, a *queueAppend) (bool, error) {
	params := url.Values{}
	params.Set("entity_id", a.entityID)
	params.Set("event_type", a.eventType)
	params.Set("limit", strconv.Itoa(queueConfirmLimit))
	params.Set("order", "desc")
	events, err := q.queryEvents(ctx, params, strongRead)
	if err != nil {
		return false, err
	}
	if a.enqueue {
		return len(events) > 0, nil
	}
	for _, ev := range events {
		if int64(ev.Version) != a.seq {
			continue
		}
		if a.worker != "" && (ev.Payload["worker"] != a.worker || ev.Payload["lease_until"] != a.leaseUntil) {
			continue
		}
		return true, nil
	}
	return false, nil
}

// newestEvent reads the item's highest-version event among its newest few.
func (q *Queue) newestEvent(ctx context.Context, entityID string) (*Event, error) {
	params := url.Values{}
	params.Set("entity_id", entityID)
	params.Set("limit", strconv.Itoa(queueRecoverLimit))
	params.Set("order", "desc")
	events, err := q.queryEvents(ctx, params, strongRead)
	if err != nil {
		return nil, err
	}
	var newest *Event
	for i := range events {
		if newest == nil || events[i].Version > newest.Version {
			newest = &events[i]
		}
	}
	return newest, nil
}

// NewItem is one item to enqueue. Lane defaults to "default" when listed,
// else the first lane; Rank defaults to 500,000,000, lower served first.
type NewItem struct {
	Lane string
	Rank *int
	Ref  string
	Data map[string]any
}

// Enqueued is the result of Enqueue: the item's ULID and entity version.
type Enqueued struct {
	ID      string
	Version int64
}

func (q *Queue) defaultLane() string {
	if q.hasLane("default") {
		return "default"
	}
	return q.lanes[0]
}

// Enqueue appends a new item. Inputs are checked before any request.
func (q *Queue) Enqueue(ctx context.Context, item NewItem) (*Enqueued, error) {
	lane := item.Lane
	if lane == "" {
		lane = q.defaultLane()
	}
	if !queueLanePattern.MatchString(lane) || !q.hasLane(lane) {
		return nil, &InvalidQueueInputError{Field: "lane"}
	}
	rank := queueDefaultRank
	if item.Rank != nil {
		rank = *item.Rank
	}
	if rank < 0 || rank > queueMaxRank {
		return nil, &InvalidQueueInputError{Field: "rank"}
	}
	if len(item.Ref) > queueRefLimit {
		return nil, &InvalidQueueInputError{Field: "ref"}
	}
	id := q.newID()
	if !isULID(id) {
		return nil, &InvalidQueueInputError{Field: "id"}
	}
	a, err := q.newAppend(stateEnqueued, id, 0, enqueuedPayload{
		Lane:      lane,
		Rank:      queueRank(rank),
		Seq:       1,
		ExpiresAt: queueTime(q.clock().Add(q.maxAge)),
		Ref:       item.Ref,
		Data:      item.Data,
	})
	if err != nil {
		return nil, err
	}
	if err := q.ensureView(ctx); err != nil {
		return nil, err
	}
	version, conflict, err := q.append(ctx, a)
	if err != nil {
		return nil, err
	}
	if conflict {
		return nil, &AlreadyEnqueuedError{ID: id}
	}
	return &Enqueued{ID: id, Version: version}, nil
}

// QueueRow is one open item as the queue's view holds it. Times are zero
// when the row does not carry them.
type QueueRow struct {
	ID         string
	Key        string
	Lane       string
	Rank       int
	Status     string
	Seq        int64
	Attempts   int
	Ref        string
	Worker     string
	LeaseUntil time.Time
	NotBefore  time.Time
	ExpiresAt  time.Time
	LastError  string
}

func (r QueueRow) rank() string { return queueRank(r.Rank) }

func jsonInt(v any) (int64, bool) {
	f, ok := v.(float64)
	if !ok || f != math.Trunc(f) || f < 0 || f > 1<<53 {
		return 0, false
	}
	return int64(f), true
}

func optionalString(state map[string]any, field string) (string, bool) {
	v, present := state[field]
	if !present || v == nil {
		return "", true
	}
	s, ok := v.(string)
	return s, ok
}

func optionalTime(state map[string]any, field string) (time.Time, bool) {
	s, ok := optionalString(state, field)
	if !ok || s == "" {
		return time.Time{}, ok
	}
	t, err := time.Parse(time.RFC3339Nano, s)
	return t, err == nil
}

// parseRow binds a view row; a row that fails binding is dropped, never
// coerced.
func (q *Queue) parseRow(e ViewEntity) (QueueRow, bool) {
	st := e.State
	seq, ok := jsonInt(st["seq"])
	if !ok || seq < 1 {
		return QueueRow{}, false
	}
	lane, laneOK := st["lane"].(string)
	rankStr, rankOK := st["rank"].(string)
	status, statusOK := st["status"].(string)
	if !laneOK || !rankOK || !statusOK || !queueLanePattern.MatchString(lane) || !queueRankPattern.MatchString(rankStr) {
		return QueueRow{}, false
	}
	prefix := lane + ":" + rankStr + ":" + q.entityID("")
	id, found := strings.CutPrefix(e.Key, prefix)
	if !found || !isULID(id) {
		return QueueRow{}, false
	}
	rank, _ := strconv.Atoi(rankStr)
	row := QueueRow{ID: id, Key: e.Key, Lane: lane, Rank: rank, Status: status, Seq: seq}
	if v, present := st["attempts"]; present {
		n, ok := jsonInt(v)
		if !ok {
			return QueueRow{}, false
		}
		row.Attempts = int(n)
	}
	var okRef, okWorker, okErr, okLease, okNotBefore, okExpires bool
	row.Ref, okRef = optionalString(st, "ref")
	row.Worker, okWorker = optionalString(st, "worker")
	row.LastError, okErr = optionalString(st, "last_error")
	row.LeaseUntil, okLease = optionalTime(st, "lease_until")
	row.NotBefore, okNotBefore = optionalTime(st, "not_before")
	row.ExpiresAt, okExpires = optionalTime(st, "expires_at")
	if !okRef || !okWorker || !okErr || !okLease || !okNotBefore || !okExpires {
		return QueueRow{}, false
	}
	return row, true
}

// boundRow reports whether a caller-supplied row is one parseRow could have
// produced for this queue.
func (q *Queue) boundRow(r QueueRow) bool {
	if r.Rank < 0 || r.Rank > queueMaxRank || !q.hasLane(r.Lane) {
		return false
	}
	row, ok := q.parseRow(ViewEntity{Key: r.Key, State: map[string]any{
		"seq":    float64(r.Seq),
		"lane":   r.Lane,
		"rank":   r.rank(),
		"status": r.Status,
	}})
	return ok && row.ID == r.ID
}

func (q *Queue) expired(r QueueRow, now time.Time) bool {
	return !r.ExpiresAt.IsZero() && !r.ExpiresAt.After(now)
}

func (q *Queue) leaseLapsed(r QueueRow, now time.Time) bool {
	return r.LeaseUntil.IsZero() || r.LeaseUntil.Add(q.clockSkew).Before(now)
}

func (q *Queue) claimable(r QueueRow, now time.Time) bool {
	if q.expired(r, now) {
		return false
	}
	switch r.Status {
	case stateEnqueued, stateReleased, stateRetryScheduled:
		return r.NotBefore.IsZero() || !r.NotBefore.After(now)
	case stateClaimed:
		return q.leaseLapsed(r, now)
	}
	return false
}

// rowDue is the earliest future time at which the row's claimability or
// expiry changes; zero when none.
func (q *Queue) rowDue(r QueueRow, now time.Time) time.Time {
	var due time.Time
	consider := func(t time.Time) {
		if !t.IsZero() && t.After(now) && (due.IsZero() || t.Before(due)) {
			due = t
		}
	}
	if r.Status == stateClaimed && !r.LeaseUntil.IsZero() {
		consider(r.LeaseUntil.Add(q.clockSkew))
	}
	consider(r.NotBefore)
	consider(r.ExpiresAt)
	return due
}

func (q *Queue) readPage(ctx context.Context, inWork bool, lane, after string, limit int, ifNoneMatch string) (*ViewEntitiesPage, string, error) {
	params := url.Values{}
	params.Set("prefix", lane+":")
	if after != "" {
		params.Set("after", after)
	}
	params.Set("limit", strconv.Itoa(limit))
	var header http.Header
	if ifNoneMatch != "" {
		header = http.Header{"If-None-Match": []string{ifNoneMatch}}
	}
	resp, err := q.read(ctx, inWork, withQuery(viewPath(q.view, "entities"), params), header)
	if err != nil {
		return nil, "", err
	}
	etag := resp.header.Get("ETag")
	if resp.status == http.StatusNotModified {
		return nil, etag, &NotModifiedError{ETag: etag}
	}
	var page ViewEntitiesPage
	if err := json.Unmarshal(resp.body, &page); err != nil {
		return nil, etag, fmt.Errorf("decode view entities: %w", err)
	}
	return &page, etag, nil
}

// ListOptions configures List. Limit defaults to 50, at most 500.
type ListOptions struct {
	Lane        string
	After       string
	Limit       int
	IfNoneMatch string
}

// QueuePage is one page of a lane's open items, in serving order.
type QueuePage struct {
	Rows     []QueueRow
	Next     *string
	Revision int64
	ETag     string
}

// List reads one page of a lane. With IfNoneMatch an unchanged page returns
// a *NotModifiedError.
func (q *Queue) List(ctx context.Context, opts ListOptions) (*QueuePage, error) {
	if !q.hasLane(opts.Lane) {
		return nil, &InvalidQueueInputError{Field: "lane"}
	}
	limit := opts.Limit
	if limit == 0 {
		limit = queueListLimit
	}
	if limit < 1 || limit > queueMaxPageLimit {
		return nil, &InvalidQueueInputError{Field: "limit"}
	}
	page, etag, err := q.readPage(ctx, false, opts.Lane, opts.After, limit, opts.IfNoneMatch)
	if err != nil {
		return nil, err
	}
	out := &QueuePage{Next: page.Next, Revision: page.Revision, ETag: etag, Rows: []QueueRow{}}
	for _, e := range page.Rows {
		if row, ok := q.parseRow(e); ok {
			out.Rows = append(out.Rows, row)
		}
	}
	return out, nil
}

// SweepResult counts the items Sweep expired.
type SweepResult struct {
	Expired int
}

// Sweep expires every open item past its expires_at that no live lease
// holds.
func (q *Queue) Sweep(ctx context.Context) (SweepResult, error) {
	return q.sweep(ctx, false)
}

func (q *Queue) sweep(ctx context.Context, inWork bool) (SweepResult, error) {
	var result SweepResult
	for _, lane := range q.lanes {
		after := ""
		for {
			page, _, err := q.readPage(ctx, inWork, lane, after, queueMaxPageLimit, "")
			if err != nil {
				return result, err
			}
			for _, e := range page.Rows {
				row, ok := q.parseRow(e)
				if !ok {
					continue
				}
				now := q.clock()
				if !q.expired(row, now) || (row.Status == stateClaimed && !q.leaseLapsed(row, now)) {
					continue
				}
				expired, err := q.expire(ctx, row, now)
				if err != nil {
					return result, err
				}
				if expired {
					result.Expired++
				}
			}
			if page.last() {
				break
			}
			after = *page.Next
		}
	}
	return result, nil
}

// skippable reports an append error that leaves one item for later rather
// than stopping the caller.
func skippable(err error) bool {
	if quotaError(err) != nil {
		return false
	}
	var unknown *OutcomeUnknownError
	if errors.As(err, &unknown) {
		return true
	}
	var apiErr *APIError
	return errors.As(err, &apiErr) && (apiErr.StatusCode == http.StatusTooManyRequests || apiErr.StatusCode >= 500)
}

func (q *Queue) expire(ctx context.Context, row QueueRow, now time.Time) (bool, error) {
	expireAt := func(expected int64) (bool, error) {
		a, err := q.newAppend(stateExpired, row.ID, expected, reasonPayload{Lane: row.Lane, Rank: row.rank(), Seq: expected + 1, Reason: "max_age"})
		if err != nil {
			return false, err
		}
		_, conflict, err := q.append(ctx, a)
		if err != nil {
			if skippable(err) {
				return false, nil
			}
			return false, err
		}
		return !conflict, nil
	}
	ok, err := expireAt(row.Seq)
	if ok || err != nil {
		return ok, err
	}
	newest, err := q.newestEvent(ctx, row.entityIDFor(q))
	if err != nil {
		if quotaError(err) != nil || ctx.Err() != nil {
			return false, err
		}
		return false, nil
	}
	if newest == nil {
		return false, nil
	}
	state, inVocab := q.queueState(newest.EventType)
	if !inVocab || queueTerminal[state] {
		return false, nil
	}
	if _, hasSeq := newest.Payload["seq"]; hasSeq {
		return false, nil
	}
	if state == stateClaimed {
		if s, ok := newest.Payload["lease_until"].(string); ok {
			if lease, err := time.Parse(time.RFC3339Nano, s); err == nil && lease.Add(q.clockSkew).After(now) {
				return false, nil
			}
		}
	}
	return expireAt(int64(newest.Version))
}

func (r QueueRow) entityIDFor(q *Queue) string { return q.entityID(r.ID) }

// DismissOptions configures Dismiss.
type DismissOptions struct {
	Reason string
}

// Dismiss closes an open item. The row must come from List: its lane, rank
// and seq render the key and the condition.
func (q *Queue) Dismiss(ctx context.Context, row QueueRow, opts DismissOptions) error {
	if !q.boundRow(row) {
		return &InvalidQueueInputError{Field: "item"}
	}
	reason := truncateReason(opts.Reason)
	dismissAt := func(expected int64) (bool, error) {
		a, err := q.newAppend(stateDismissed, row.ID, expected, reasonPayload{Lane: row.Lane, Rank: row.rank(), Seq: expected + 1, Reason: reason})
		if err != nil {
			return false, err
		}
		_, conflict, err := q.append(ctx, a)
		return !conflict, err
	}
	ok, err := dismissAt(row.Seq)
	if ok || err != nil {
		return err
	}
	newest, err := q.newestEvent(ctx, q.entityID(row.ID))
	if err != nil {
		return err
	}
	if newest == nil {
		return &ItemNotOpenError{ID: row.ID}
	}
	if state, inVocab := q.queueState(newest.EventType); !inVocab || queueTerminal[state] {
		return &ItemNotOpenError{ID: row.ID}
	}
	ok, err = dismissAt(int64(newest.Version))
	if err != nil {
		return err
	}
	if !ok {
		return &ItemNotOpenError{ID: row.ID}
	}
	return nil
}

// WorkOptions configures Work.
type WorkOptions struct {
	// Worker identifies this worker on its claims; ^[A-Za-z0-9_.-]{1,64}$.
	Worker string
}

// Work claims items and calls handler with each job until ctx ends, a
// request answers QuotaExceeded, or a read is refused with a 4xx. While the
// handler runs, the job's lease is extended every Lease/2. A handler error
// on a job it did not settle fails the job with the error as reason; a nil
// return leaves an unsettled job to its lease.
func (q *Queue) Work(ctx context.Context, opts WorkOptions, handler func(*Job) error) error {
	if !queueWorkerPattern.MatchString(opts.Worker) {
		return &InvalidQueueInputError{Field: "worker"}
	}
	if err := q.ensureView(ctx); err != nil {
		return err
	}
	lastSweep := q.clock()
	var revision int64
	var due time.Time
	scan := true
	failures := 0
	for {
		if err := ctx.Err(); err != nil {
			return err
		}
		if scan {
			job, rev, d, err := q.scan(ctx, opts.Worker)
			if err != nil {
				return err
			}
			if job != nil {
				if err := q.runJob(ctx, job, handler); err != nil {
					return err
				}
				continue
			}
			revision, due, scan = rev, d, false
		}

		now := q.clock()
		if now.Sub(lastSweep) >= q.lease {
			if _, err := q.sweep(ctx, true); err != nil && (quotaError(err) != nil || ctx.Err() != nil) {
				return err
			}
			lastSweep = now
		}

		wait := maxViewWait
		if !due.IsZero() && due.After(now) {
			secs := math.Ceil(due.Sub(now).Seconds())
			wait = time.Duration(min(max(secs, 1), maxViewWait.Seconds())) * time.Second
		}
		page, resp, err := q.awaitChanges(ctx, revision, wait)
		if ctxErr := ctx.Err(); ctxErr != nil {
			return ctxErr
		}
		if err != nil {
			var reset *ViewResetError
			switch {
			case errors.As(err, &reset):
				scan, failures = true, 0
			case quotaError(err) != nil:
				return quotaError(err)
			case retriableRead(err):
				if err := q.pause(ctx, resp, failures); err != nil {
					return err
				}
				failures++
			default:
				return err
			}
			continue
		}
		failures = 0
		revision = page.Revision
		if len(page.Changes) > 0 || (!due.IsZero() && !due.After(q.clock())) {
			scan = true
		}
	}
}

// scan reads every lane in order and claims the first item it can. It
// returns the minimum page revision read and the earliest future due time.
func (q *Queue) scan(ctx context.Context, worker string) (*Job, int64, time.Time, error) {
	minRev := int64(-1)
	var due time.Time
	for _, lane := range q.lanes {
		after := ""
		for pages := 0; pages < q.maxPagesPerScan; pages++ {
			page, _, err := q.readPage(ctx, true, lane, after, q.pageLimit, "")
			if err != nil {
				return nil, 0, time.Time{}, err
			}
			if minRev < 0 || page.Revision < minRev {
				minRev = page.Revision
			}
			now := q.clock()
			var candidates []QueueRow
			for _, e := range page.Rows {
				row, ok := q.parseRow(e)
				if !ok {
					continue
				}
				if q.claimable(row, now) {
					candidates = append(candidates, row)
					continue
				}
				if q.expired(row, now) {
					continue
				}
				if d := q.rowDue(row, now); !d.IsZero() && (due.IsZero() || d.Before(due)) {
					due = d
				}
			}
			if n := len(candidates); n > 0 {
				start := min(max(q.startOffset(n), 0), min(n, 4)-1)
				for i := 0; i < n; i++ {
					job, err := q.claimRow(ctx, candidates[(start+i)%n], worker)
					if err != nil {
						if skippable(err) {
							continue
						}
						return nil, 0, time.Time{}, err
					}
					if job != nil {
						return job, minRev, due, nil
					}
				}
			}
			if page.last() {
				break
			}
			after = *page.Next
		}
	}
	return nil, max(minRev, 0), due, nil
}

func (q *Queue) claimRow(ctx context.Context, row QueueRow, worker string) (*Job, error) {
	if row.Attempts >= q.maxAttempts {
		a, err := q.newAppend(stateDeadLettered, row.ID, row.Seq, reasonPayload{Lane: row.Lane, Rank: row.rank(), Seq: row.Seq + 1, Reason: "max_attempts"})
		if err != nil {
			return nil, err
		}
		_, _, err = q.append(ctx, a)
		return nil, err
	}
	now := q.clock()
	attempt := row.Attempts + 1
	a, err := q.newAppend(stateClaimed, row.ID, row.Seq, claimedPayload{
		Lane:       row.Lane,
		Rank:       row.rank(),
		Seq:        row.Seq + 1,
		Worker:     worker,
		LeaseUntil: queueTime(now.Add(q.lease)),
		Attempt:    attempt,
	})
	if err != nil {
		return nil, err
	}
	version, conflict, err := q.append(ctx, a)
	if err != nil || conflict {
		return nil, err
	}
	return &Job{
		q:         q,
		ID:        row.ID,
		Lane:      row.Lane,
		Rank:      row.Rank,
		Attempt:   attempt,
		Worker:    worker,
		Ref:       row.Ref,
		version:   version,
		held:      true,
		lastWrite: now,
		ctx:       ctx,
	}, nil
}

func (q *Queue) runJob(ctx context.Context, job *Job, handler func(*Job) error) error {
	jctx, cancel := context.WithCancel(ctx)
	job.ctx = jctx
	job.wg.Add(1)
	go job.autoExtend(jctx)
	err := handler(job)
	if err != nil && job.Held() {
		if failErr := job.Fail(ctx, FailOptions{Reason: err.Error()}); quotaError(failErr) != nil {
			cancel()
			job.wg.Wait()
			return failErr
		}
	}
	cancel()
	job.wg.Wait()
	return nil
}

type changesPoll struct {
	done    chan struct{}
	cancel  context.CancelFunc
	after   int64
	waiters int
	page    *ViewChangesPage
	resp    *response
	err     error
}

// awaitChanges waits on the queue's shared changes request, starting one
// when none is in flight. A waiter that joins another loop's request stops
// waiting at its own wait, and reports nothing changed at its own after when
// the request was made from a different after.
func (q *Queue) awaitChanges(ctx context.Context, after int64, wait time.Duration) (*ViewChangesPage, *response, error) {
	s := q.shared
	s.pollMu.Lock()
	p := s.poll
	owner := p == nil
	if owner {
		pctx, cancel := context.WithTimeout(context.Background(), wait+queueChangesGrace)
		p = &changesPoll{done: make(chan struct{}), cancel: cancel, after: after}
		s.poll = p
		go func() {
			page, resp, err := q.fetchChanges(pctx, after, wait)
			s.pollMu.Lock()
			p.page, p.resp, p.err = page, resp, err
			if s.poll == p {
				s.poll = nil
			}
			s.pollMu.Unlock()
			cancel()
			close(p.done)
		}()
	}
	p.waiters++
	s.pollMu.Unlock()

	defer func() {
		s.pollMu.Lock()
		p.waiters--
		if p.waiters == 0 && s.poll == p {
			s.poll = nil
			p.cancel()
		}
		s.pollMu.Unlock()
	}()

	var expire <-chan time.Time
	if !owner {
		timer := time.NewTimer(wait)
		defer timer.Stop()
		expire = timer.C
	}
	select {
	case <-p.done:
		s.pollMu.Lock()
		defer s.pollMu.Unlock()
		if !owner && p.err == nil && p.after != after {
			return &ViewChangesPage{Revision: after, CaughtUp: true}, nil, nil
		}
		return p.page, p.resp, p.err
	case <-ctx.Done():
		return nil, nil, ctx.Err()
	case <-expire:
		return &ViewChangesPage{Revision: after, CaughtUp: true}, nil, nil
	}
}

func (q *Queue) fetchChanges(ctx context.Context, after int64, wait time.Duration) (*ViewChangesPage, *response, error) {
	params := url.Values{}
	params.Set("after", strconv.FormatInt(after, 10))
	params.Set("wait", strconv.Itoa(int(wait.Seconds())))
	params.Set("limit", strconv.Itoa(queueChangesLimit))
	resp, err := q.do(ctx, http.MethodGet, withQuery(viewPath(q.view, "changes"), params), nil, nil)
	if err != nil {
		if apiErr, ok := apiErrorWith(err, http.StatusConflict, "view_reset"); ok {
			var generation int64
			if apiErr.Generation != nil {
				generation = *apiErr.Generation
			}
			return nil, resp, &ViewResetError{View: q.view, Generation: generation, API: apiErr}
		}
		return nil, resp, err
	}
	var page ViewChangesPage
	if err := json.Unmarshal(resp.body, &page); err != nil {
		return nil, resp, fmt.Errorf("decode view changes: %w", err)
	}
	return &page, resp, nil
}

// Job is one claimed item. Its writes are conditional on the version its
// own claim produced; a write after the lease was lost returns
// *LeaseLostError.
type Job struct {
	q       *Queue
	ID      string
	Lane    string
	Rank    int
	Attempt int
	Worker  string
	Ref     string

	mu        sync.Mutex
	version   int64
	held      bool
	lastWrite time.Time
	ctx       context.Context
	wg        sync.WaitGroup

	progressMu   sync.Mutex
	lastProgress time.Time
	pending      map[string]any
	hasPending   bool
	flushing     bool

	dataMu     sync.Mutex
	dataLoaded bool
	data       map[string]any
}

// Version is the item entity's version as of the job's last write.
func (j *Job) Version() int64 {
	j.mu.Lock()
	defer j.mu.Unlock()
	return j.version
}

// Held reports whether the job still holds its item.
func (j *Job) Held() bool {
	j.mu.Lock()
	defer j.mu.Unlock()
	return j.held
}

func (j *Job) rank() string { return queueRank(j.Rank) }

func (j *Job) discardProgress() {
	j.progressMu.Lock()
	j.pending, j.hasPending = nil, false
	j.progressMu.Unlock()
}

// write appends one event conditional on the job's version. settle marks the
// job no longer held once the append lands.
func (j *Job) write(ctx context.Context, state string, settle bool, payload func(seq int64) any) error {
	if settle {
		j.discardProgress()
	}
	j.mu.Lock()
	defer j.mu.Unlock()
	if !j.held {
		return &LeaseLostError{ID: j.ID}
	}
	a, err := j.q.newAppend(state, j.ID, j.version, payload(j.version+1))
	if err != nil {
		return err
	}
	version, conflict, err := j.q.append(ctx, a)
	if err != nil {
		return err
	}
	if conflict {
		j.held = false
		return &LeaseLostError{ID: j.ID}
	}
	j.version = version
	if settle {
		j.held = false
	}
	return nil
}

// CompleteOptions configures Job.Complete.
type CompleteOptions struct {
	Ref  string
	Data map[string]any
}

// Complete closes the item with an optional result.
func (j *Job) Complete(ctx context.Context, opts CompleteOptions) error {
	if len(opts.Ref) > queueRefLimit {
		return &InvalidQueueInputError{Field: "ref"}
	}
	return j.write(ctx, stateCompleted, true, func(seq int64) any {
		return completedPayload{Lane: j.Lane, Rank: j.rank(), Seq: seq, Ref: opts.Ref, Data: opts.Data}
	})
}

// FailOptions configures Job.Fail.
type FailOptions struct {
	Reason string
	// NoRetry dead-letters the item at once.
	NoRetry bool
}

// Fail schedules a retry while attempts remain, else dead-letters the item.
// Reason is cut to 1,024 bytes at a UTF-8 boundary.
func (j *Job) Fail(ctx context.Context, opts FailOptions) error {
	reason := truncateReason(opts.Reason)
	if reason == "" {
		return &InvalidQueueInputError{Field: "reason"}
	}
	q := j.q
	if j.Attempt < q.maxAttempts && !opts.NoRetry {
		delay := q.retryBackoff
		for i := 1; i < j.Attempt && delay < q.lease; i++ {
			delay *= 2
		}
		notBefore := queueTime(q.clock().Add(min(delay, q.lease)))
		return j.write(ctx, stateRetryScheduled, true, func(seq int64) any {
			return retryPayload{Lane: j.Lane, Rank: j.rank(), Seq: seq, NotBefore: notBefore, Reason: reason}
		})
	}
	return j.write(ctx, stateDeadLettered, true, func(seq int64) any {
		return reasonPayload{Lane: j.Lane, Rank: j.rank(), Seq: seq, Reason: reason}
	})
}

// Release returns the item to the queue without counting a failure.
func (j *Job) Release(ctx context.Context) error {
	return j.write(ctx, stateReleased, true, func(seq int64) any {
		return releasedPayload{Lane: j.Lane, Rank: j.rank(), Seq: seq}
	})
}

// ExtendOptions configures Job.Extend.
type ExtendOptions struct {
	// Lease is the new lease from now; default the queue's Lease.
	Lease time.Duration
}

// Extend renews the lease. A call within Lease/2 of the job's last claim or
// extend is a no-op, so a job writes at most one extend per half lease.
func (j *Job) Extend(ctx context.Context, opts ExtendOptions) error {
	if opts.Lease < 0 {
		return &InvalidQueueInputError{Field: "lease"}
	}
	return j.extend(ctx, orDuration(opts.Lease, j.q.lease))
}

func (j *Job) extend(ctx context.Context, lease time.Duration) error {
	j.mu.Lock()
	defer j.mu.Unlock()
	if !j.held {
		return &LeaseLostError{ID: j.ID}
	}
	now := j.q.clock()
	if now.Sub(j.lastWrite) < j.q.lease/2 {
		return nil
	}
	a, err := j.q.newAppend(stateClaimed, j.ID, j.version, claimedPayload{
		Lane:       j.Lane,
		Rank:       j.rank(),
		Seq:        j.version + 1,
		Worker:     j.Worker,
		LeaseUntil: queueTime(now.Add(lease)),
		Attempt:    j.Attempt,
	})
	if err != nil {
		return err
	}
	version, conflict, err := j.q.append(ctx, a)
	if err != nil {
		return err
	}
	if conflict {
		j.held = false
		return &LeaseLostError{ID: j.ID}
	}
	j.version, j.lastWrite = version, now
	return nil
}

func (j *Job) autoExtend(ctx context.Context) {
	defer j.wg.Done()
	ticker := time.NewTicker(j.q.extendTick)
	defer ticker.Stop()
	for {
		select {
		case <-ctx.Done():
			return
		case <-ticker.C:
			err := j.extend(ctx, j.q.lease)
			var lost *LeaseLostError
			if errors.As(err, &lost) || quotaError(err) != nil {
				return
			}
		}
	}
}

func (j *Job) progressBody(data map[string]any) ([]byte, error) {
	return j.q.encodeAppend("queue."+j.q.name+".progress.reported", "queue:"+j.q.name+":progress", nil,
		progressPayload{Item: j.ID, SeqAtReport: j.Version(), Data: data})
}

// Progress reports progress. At most one report per item is sent per 60
// seconds: later calls inside the window replace the pending value, which is
// sent when the window ends if the job is still held. Reports are never
// resent and their failures are never returned.
func (j *Job) Progress(ctx context.Context, data map[string]any) error {
	if data == nil {
		data = map[string]any{}
	}
	if !j.Held() {
		return &LeaseLostError{ID: j.ID}
	}
	if _, err := j.progressBody(data); err != nil {
		return err
	}
	j.progressMu.Lock()
	now := j.q.clock()
	if j.lastProgress.IsZero() || now.Sub(j.lastProgress) >= queueProgressWindow {
		j.lastProgress = now
		j.pending, j.hasPending = nil, false
		j.progressMu.Unlock()
		j.sendProgress(ctx, data)
		return nil
	}
	j.pending, j.hasPending = data, true
	if !j.flushing {
		j.flushing = true
		end := j.lastProgress.Add(queueProgressWindow)
		j.wg.Add(1)
		go j.flushProgress(end)
	}
	j.progressMu.Unlock()
	return nil
}

func (j *Job) flushProgress(end time.Time) {
	defer j.wg.Done()
	ctx := j.ctx
	if d := end.Sub(j.q.clock()); d > 0 {
		if err := j.q.sleep(ctx, d); err != nil {
			j.progressMu.Lock()
			j.flushing = false
			j.progressMu.Unlock()
			return
		}
	}
	j.progressMu.Lock()
	data, has := j.pending, j.hasPending
	j.pending, j.hasPending, j.flushing = nil, false, false
	if has {
		j.lastProgress = j.q.clock()
	}
	j.progressMu.Unlock()
	if has && j.Held() {
		j.sendProgress(ctx, data)
	}
}

func (j *Job) sendProgress(ctx context.Context, data map[string]any) {
	body, err := j.progressBody(data)
	if err != nil {
		return
	}
	_, _ = j.q.do(ctx, http.MethodPost, "/api/v1/events", body, nil)
}

// Data returns the item's data from its enqueued event, read once and
// cached on the job; nil when the item carries none.
func (j *Job) Data(ctx context.Context) (map[string]any, error) {
	j.dataMu.Lock()
	defer j.dataMu.Unlock()
	if j.dataLoaded {
		return j.data, nil
	}
	params := url.Values{}
	params.Set("entity_id", j.q.entityID(j.ID))
	params.Set("event_type", j.q.eventType(stateEnqueued))
	params.Set("limit", "1")
	events, err := j.q.queryEvents(ctx, params, nil)
	if err != nil {
		return nil, err
	}
	if len(events) > 0 {
		j.data, _ = events[0].Payload["data"].(map[string]any)
	}
	j.dataLoaded = true
	return j.data, nil
}
