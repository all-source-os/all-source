package main

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"io"
	"net/http"
	"strings"
	"time"

	"github.com/gin-gonic/gin"
	"github.com/prometheus/client_golang/prometheus"

	"github.com/allsource/control-plane/internal/domain/entities"
)

// Writers of clientkey:<tenant> (ADR-022). The value is stored as the event's
// source; an event written before ADR-022 has none and counts as operator.
const (
	clientKeySourceOperator = "operator"
	clientKeySourceOwner    = "owner"
	clientKeySourceKey      = "key"
	clientKeySourceJWKS     = "jwks"
)

const (
	// clientKeyReadCap is the most events clientKeyHistory accepts; past it
	// every asserted key of the tenant stops verifying.
	clientKeyReadCap = 1000
	// clientKeySelfServeBudget leaves the last 100 events to revocations and
	// operator registrations.
	clientKeySelfServeBudget = 900
	// clientKeyAutomatedRate caps key and JWKS events per rolling window, so a
	// leaked key cannot fill the stream.
	clientKeyAutomatedRate   = 8
	clientKeyAutomatedWindow = 24 * time.Hour
	clientKeyWriteAttempts   = 4
)

var (
	errClientKeyVersionConflict = errors.New("client key stream changed")

	clientKeyHistoryEvents = tenantMetrics.NewGaugeVec(prometheus.GaugeOpts{
		Name: "control_plane_client_key_history_events",
		Help: "Events on a tenant's clientkey stream at the last write-path read; self-serve writes stop at 900, reads fail past 1000.",
	}, []string{"tenant"})
)

// clientKeyLedger is one folded read of clientkey:<tenant> as the write path
// sees it.
type clientKeyLedger struct {
	states  map[string]*clientKeyState
	version uint64
	count   int
	// automated counts key and JWKS events inside clientKeyAutomatedWindow.
	automated int
}

func (l *clientKeyLedger) automatedAllowance() int {
	return max(0, clientKeyAutomatedRate-l.automated)
}

// descendants lists every kid whose registered_by_kid chain reaches kid,
// walking through revoked kids, nearest first.
func (l *clientKeyLedger) descendants(kid string) []string {
	children := map[string][]string{}
	for child, state := range l.states {
		if state.record != nil && state.record.RegisteredByKid != "" {
			children[state.record.RegisteredByKid] = append(children[state.record.RegisteredByKid], child)
		}
	}
	var out []string
	seen := map[string]bool{kid: true}
	queue := []string{kid}
	for len(queue) > 0 {
		next := queue[0]
		queue = queue[1:]
		for _, child := range children[next] {
			if !seen[child] {
				seen[child] = true
				out = append(out, child)
				queue = append(queue, child)
			}
		}
	}
	return out
}

func (l *clientKeyLedger) activeDescendants(kid string) []string {
	out := []string{}
	for _, child := range l.descendants(kid) {
		if state := l.states[child]; state != nil && state.usable() {
			out = append(out, child)
		}
	}
	return out
}

type clientKeyWrite struct {
	eventType string
	kid       string
	payload   any
}

func (w clientKeyWrite) revocation() bool { return w.eventType == clientKeyRevoked }

// clientKeyRefusalError is a decision not to write, answered to the caller as is.
type clientKeyRefusalError struct {
	status  int
	code    string
	message string
	extra   gin.H
}

func (r *clientKeyRefusalError) Error() string { return r.code + ": " + r.message }

func refuseClientKey(status int, code, message string) *clientKeyRefusalError {
	return &clientKeyRefusalError{status: status, code: code, message: message}
}

func eventSource(payload json.RawMessage) string {
	var tagged struct {
		Source string `json:"source"`
	}
	if json.Unmarshal(payload, &tagged) != nil || tagged.Source == "" {
		return clientKeySourceOperator
	}
	return tagged.Source
}

func (a *AuthClient) clientKeyLedger(ctx context.Context, tenant string) (*clientKeyLedger, error) {
	events, version, err := a.clientKeyHistory(ctx, tenant)
	if err != nil {
		return nil, err
	}
	states, err := foldClientKeys(tenant, events, version)
	if err != nil {
		return nil, err
	}
	ledger := &clientKeyLedger{states: states, version: version, count: len(events)}
	since := a.asserted.now().Add(-clientKeyAutomatedWindow)
	for _, event := range events {
		if source := eventSource(event.Payload); (source == clientKeySourceKey || source == clientKeySourceJWKS) && event.Timestamp.After(since) {
			ledger.automated++
		}
	}
	clientKeyHistoryEvents.WithLabelValues(tenant).Set(float64(len(events)))
	return ledger, nil
}

// checkClientKeyBudget applies ADR-022's budget to one decided batch.
func checkClientKeyBudget(ledger *clientKeyLedger, writer string, writes []clientKeyWrite) *clientKeyRefusalError {
	if writer == clientKeySourceKey || writer == clientKeySourceJWKS {
		if ledger.automated+len(writes) > clientKeyAutomatedRate {
			return refuseClientKey(http.StatusTooManyRequests, "key_write_rate", "at most 8 key and JWKS writes per tenant per 24 hours")
		}
	}
	limit := clientKeySelfServeBudget
	revocationsOnly := true
	for _, write := range writes {
		revocationsOnly = revocationsOnly && write.revocation()
	}
	if writer == clientKeySourceOperator || (writer == clientKeySourceOwner && revocationsOnly) {
		limit = clientKeyReadCap
	}
	if ledger.count+len(writes) > limit {
		return refuseClientKey(http.StatusConflict, "key_history_full", "this tenant's client key history is full; ask an operator")
	}
	return nil
}

// writeClientKeyEvents is the only writer of clientkey:<tenant>. decide sees a
// fresh fold on every attempt and must be idempotent over its own earlier
// partial writes; each event is appended at the version it was decided against.
func (a *AuthClient) writeClientKeyEvents(ctx context.Context, tenant, writer string, decide func(*clientKeyLedger) ([]clientKeyWrite, error)) ([]clientKeyWrite, error) {
	// landed collects every event this call appended, across attempts, so a
	// retry after a partial write still answers what it wrote.
	var landed []clientKeyWrite
	for range clientKeyWriteAttempts {
		ledger, err := a.clientKeyLedger(ctx, tenant)
		if err != nil {
			return nil, err
		}
		writes, err := decide(ledger)
		if err != nil {
			return nil, err
		}
		if len(writes) == 0 {
			return landed, nil
		}
		if refusal := checkClientKeyBudget(ledger, writer, writes); refusal != nil {
			return nil, refusal
		}
		version := ledger.version
		var revoked []string
		conflict := false
		for _, write := range writes {
			err := a.appendLifecycleEventAt(ctx, tenant, clientKeyEntityPrefix+tenant, write.eventType, write.payload, &version)
			if errors.Is(err, errClientKeyVersionConflict) {
				conflict = true
				break
			}
			if err != nil {
				a.asserted.observeWrite(tenant, revoked)
				return nil, err
			}
			version++
			landed = append(landed, write)
			if write.revocation() {
				revoked = append(revoked, write.kid)
			}
		}
		a.asserted.observeWrite(tenant, revoked)
		if !conflict {
			return landed, nil
		}
	}
	return nil, refuseClientKey(http.StatusConflict, "authority_conflict", "client keys changed concurrently; retry")
}

func (a *AuthClient) appendLifecycleEvent(ctx context.Context, tenant, entity, eventType string, payload any) error {
	return a.appendLifecycleEventAt(ctx, tenant, entity, eventType, payload, nil)
}

// appendLifecycleEventAt appends one event; with expected set, Core refuses it
// unless the entity is still at that version.
func (a *AuthClient) appendLifecycleEventAt(ctx context.Context, tenant, entity, eventType string, payload any, expected *uint64) error {
	base := a.lifecycleBase(tenant)
	if base == "" {
		return errKeyAuthorityUnavailable
	}
	event := map[string]any{"tenant_id": tenant, "entity_id": entity, "event_type": eventType, "payload": payload}
	if expected != nil {
		event["expected_version"] = *expected
	}
	body, err := json.Marshal(event)
	if err != nil {
		return err
	}
	ctx, cancel := context.WithTimeout(ctx, 5*time.Second)
	defer cancel()
	req, err := http.NewRequestWithContext(ctx, http.MethodPost, strings.TrimRight(base, "/")+ingestEventsPath, bytes.NewReader(body))
	if err != nil {
		return err
	}
	bearer, err := a.SignDelegationJWT("control-plane", tenant, entities.RoleAdmin)
	if err != nil {
		return err
	}
	req.Header.Set("Authorization", "Bearer "+bearer)
	req.Header.Set("Content-Type", "application/json")
	response, err := a.http.Do(req)
	if err != nil {
		return errKeyAuthorityUnavailable
	}
	defer closeResponseBody(response)
	var ack struct {
		ID    string `json:"event_id"`
		Error string `json:"error"`
	}
	decodeErr := json.NewDecoder(io.LimitReader(response.Body, 65536)).Decode(&ack)
	if response.StatusCode == http.StatusConflict && decodeErr == nil && ack.Error == "version_conflict" {
		return errClientKeyVersionConflict
	}
	if (response.StatusCode != http.StatusOK && response.StatusCode != http.StatusCreated) || decodeErr != nil || ack.ID == "" {
		return errors.New("client key write was not acknowledged")
	}
	return nil
}

func clientKeyWriteFailure(c *gin.Context, err error) {
	var refusal *clientKeyRefusalError
	if errors.As(err, &refusal) {
		body := gin.H{"error": refusal.code, "message": refusal.message}
		for key, value := range refusal.extra {
			body[key] = value
		}
		c.JSON(refusal.status, body)
		return
	}
	clientKeyAuthorityFailure(c, err)
}

// observeWrite makes this machine's next answer come from Core. Kids the write
// revoked are refused from now on, and no last-good key survives the write.
func (k *assertedKeys) observeWrite(tenant string, revoked []string) {
	k.mu.Lock()
	defer k.mu.Unlock()
	entry := k.entry(tenant)
	entry.generation++
	entry.fetched, entry.unavailableUntil = time.Time{}, time.Time{}
	entry.good = nil
	for _, kid := range revoked {
		entry.revoked[kid] = true
	}
}
