package main

import (
	"encoding/json"
	"fmt"
	"net/http"
	"net/http/httptest"
	"strings"
	"sync"
	"testing"
	"time"
)

// ledgerCore is a Core fake that keeps clientkey:<tenant>, enforces
// expected_version like store.rs, and serves the strict retained read.
type ledgerCore struct {
	mu     sync.Mutex
	events []map[string]any
	// beforeAppend runs inside the lock before each conditional append; it
	// stands in for a concurrent writer.
	beforeAppend func(c *ledgerCore, attempt int)
	appends      int
	conflicts    int
	unavailable  bool
	server       *httptest.Server
}

func newLedgerCore(t *testing.T, events ...map[string]any) *ledgerCore {
	t.Helper()
	core := &ledgerCore{events: events}
	core.server = httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		core.mu.Lock()
		defer core.mu.Unlock()
		if core.unavailable {
			w.WriteHeader(http.StatusServiceUnavailable)
			return
		}
		if r.Method == http.MethodPost {
			var event map[string]any
			if err := json.NewDecoder(r.Body).Decode(&event); err != nil {
				t.Error(err)
				return
			}
			core.appends++
			if core.beforeAppend != nil {
				core.beforeAppend(core, core.appends)
			}
			if expected, ok := event["expected_version"].(float64); ok && int(expected) != len(core.events) {
				core.conflicts++
				w.WriteHeader(http.StatusConflict)
				_, _ = fmt.Fprintf(w, `{"error":"version_conflict","expected_version":%d,"current_version":%d}`, int(expected), len(core.events)) //nolint:errcheck // test response
				return
			}
			delete(event, "expected_version")
			core.push(event)
			_, _ = fmt.Fprint(w, `{"event_id":"ack"}`) //nolint:errcheck // test response
			return
		}
		page := clientKeyPage(core.events...)
		if err := json.NewEncoder(w).Encode(page); err != nil {
			t.Error(err)
		}
	}))
	t.Cleanup(core.server.Close)
	return core
}

// push appends an event as Core would: next version, now, unique id.
func (c *ledgerCore) push(event map[string]any) {
	version := len(c.events) + 1
	event["version"] = version
	event["id"] = fmt.Sprintf("event-%d", version)
	if _, ok := event["timestamp"]; !ok {
		event["timestamp"] = time.Now().UTC().Format(time.RFC3339Nano)
	}
	c.events = append(c.events, event)
}

func (c *ledgerCore) written(eventType string) []map[string]any {
	c.mu.Lock()
	defer c.mu.Unlock()
	var out []map[string]any
	for _, event := range c.events {
		if event["event_type"] == eventType {
			payload, ok := event["payload"].(map[string]any)
			if !ok {
				panic(fmt.Sprintf("%s payload is %T", eventType, event["payload"]))
			}
			out = append(out, payload)
		}
	}
	return out
}

func ledgerEvent(eventType string, payload map[string]any) map[string]any {
	return map[string]any{"tenant_id": assertedTenant, "entity_id": clientKeyEntityPrefix + assertedTenant, "event_type": eventType, "payload": payload}
}

func registeredPayload(f clientKeyFixture, source, parent string) map[string]any {
	payload := map[string]any{"kid": f.kid, "client_id": assertedClient, "tenant_id": assertedTenant, "alg": "ES256",
		"jwk": map[string]any{"kty": "EC", "crv": "P-256", "x": f.jwk.X, "y": f.jwk.Y}, "role": "serviceaccount",
		"scopes": []string{managedScopeRead}, "active": true, "created_at": "2026-12-11T00:00:00Z", "created_by": "test", "source": source}
	if parent != "" {
		payload["registered_by_kid"] = parent
	}
	return payload
}

func revokedPayload(kid, source string) map[string]any {
	return map[string]any{"kid": kid, "revoked_at": "2026-12-11T00:00:01Z", "revoked_by": "test", "source": source}
}

// fillLedger pushes n operator revocations of unknown kids, which fold cleanly.
func (c *ledgerCore) fill(n int, source string, at time.Time) {
	c.mu.Lock()
	defer c.mu.Unlock()
	for i := range n {
		event := ledgerEvent(clientKeyRevoked, revokedPayload(fmt.Sprintf("filler-%d-%d", len(c.events), i), source))
		event["timestamp"] = at.Format(time.RFC3339Nano)
		c.push(event)
	}
}

func (c *ledgerCore) add(eventType string, payload map[string]any) {
	c.mu.Lock()
	defer c.mu.Unlock()
	c.push(ledgerEvent(eventType, payload))
}

func operatorPath(kid string) string {
	path := "/api/v1/admin/tenants/" + assertedTenant + "/client-keys"
	if kid != "" {
		path += "/" + kid
	}
	return path
}

func decodeBody(t *testing.T, recorder *httptest.ResponseRecorder) map[string]any {
	t.Helper()
	var body map[string]any
	if err := json.Unmarshal(recorder.Body.Bytes(), &body); err != nil {
		t.Fatalf("body is not JSON: %s", recorder.Body)
	}
	return body
}

func bodyString(t *testing.T, recorder *httptest.ResponseRecorder, field string) string {
	t.Helper()
	value, ok := decodeBody(t, recorder)[field].(string)
	if !ok {
		t.Fatalf("response has no string %q: %s", field, recorder.Body)
	}
	return value
}

func bodyList(t *testing.T, body map[string]any, field string) []any {
	t.Helper()
	list, ok := body[field].([]any)
	if !ok {
		t.Fatalf("response has no list %q: %v", field, body)
	}
	return list
}

func TestClientKeyWriteRetriesOnVersionConflict(t *testing.T) {
	f := newClientKeyFixture(t)
	core := newLedgerCore(t)
	core.beforeAppend = func(c *ledgerCore, attempt int) {
		if attempt == 1 {
			c.push(ledgerEvent(clientKeyRevoked, revokedPayload("someone-else", clientKeySourceOperator)))
		}
	}
	client := NewAuthClient("synthetic-secret", core.server.URL)
	public := map[string]any{"kty": "EC", "crv": "P-256", "x": f.jwk.X, "y": f.jwk.Y}
	recorder := clientKeyAdminRequest(t, client, operatorToken(t, client), http.MethodPost, operatorPath(""), registrationBody(t, public, managedScopeRead))
	if recorder.Code != http.StatusCreated {
		t.Fatalf("registration after a concurrent write: %d %s", recorder.Code, recorder.Body)
	}
	if core.conflicts != 1 || len(core.written(clientKeyRegistered)) != 1 {
		t.Fatalf("want one conflict then one registration, got %d conflicts, %d registrations", core.conflicts, len(core.written(clientKeyRegistered)))
	}
	if source := core.written(clientKeyRegistered)[0]["source"]; source != clientKeySourceOperator {
		t.Fatalf("operator registration source = %v", source)
	}

	core.beforeAppend = func(c *ledgerCore, _ int) {
		c.push(ledgerEvent(clientKeyRevoked, revokedPayload(fmt.Sprintf("racer-%d", len(c.events)), clientKeySourceOperator)))
	}
	recorder = clientKeyAdminRequest(t, client, operatorToken(t, client), http.MethodDelete, operatorPath(f.kid), "")
	if recorder.Code != http.StatusConflict || decodeBody(t, recorder)["error"] != "authority_conflict" {
		t.Fatalf("endless conflicts must end in authority_conflict: %d %s", recorder.Code, recorder.Body)
	}
}

func TestClientKeyCascadeWalksRevokedLinksAndResumes(t *testing.T) {
	kid1, k2, k3 := newClientKeyFixture(t), newClientKeyFixture(t), newClientKeyFixture(t)
	core := newLedgerCore(t)
	core.add(clientKeyRegistered, registeredPayload(kid1, clientKeySourceOwner, ""))
	core.add(clientKeyRegistered, registeredPayload(k2, clientKeySourceKey, kid1.kid))
	core.add(clientKeyRevoked, revokedPayload(kid1.kid, clientKeySourceKey))
	core.add(clientKeyRegistered, registeredPayload(k3, clientKeySourceKey, k2.kid))
	core.add(clientKeyRevoked, revokedPayload(k2.kid, clientKeySourceKey))
	client := NewAuthClient("synthetic-secret", core.server.URL)

	recorder := clientKeyAdminRequest(t, client, operatorToken(t, client), http.MethodDelete, operatorPath(kid1.kid), "")
	body := decodeBody(t, recorder)
	if recorder.Code != http.StatusOK || body["already_revoked"] != true || len(bodyList(t, body, "cascaded")) != 0 {
		t.Fatalf("a revoked kid does not cascade by default: %d %s", recorder.Code, recorder.Body)
	}

	recorder = clientKeyAdminRequest(t, client, operatorToken(t, client), http.MethodDelete, operatorPath(kid1.kid)+"?cascade=true", "")
	body = decodeBody(t, recorder)
	if recorder.Code != http.StatusOK || body["already_revoked"] != true || fmt.Sprint(body["cascaded"]) != fmt.Sprint([]any{k3.kid}) {
		t.Fatalf("cascade through revoked links: %d %s", recorder.Code, recorder.Body)
	}
	last := core.written(clientKeyRevoked)
	if revocation := last[len(last)-1]; revocation["kid"] != k3.kid || revocation["cascade_of"] != kid1.kid || revocation["source"] != clientKeySourceOperator {
		t.Fatalf("cascaded revocation: %v", revocation)
	}

	// An active parent with an active child: the second append loses CAS, and
	// the retry must only write what is still missing.
	parent, child := newClientKeyFixture(t), newClientKeyFixture(t)
	core.add(clientKeyRegistered, registeredPayload(parent, clientKeySourceOwner, ""))
	core.add(clientKeyRegistered, registeredPayload(child, clientKeySourceKey, parent.kid))
	start := core.appends
	core.beforeAppend = func(c *ledgerCore, attempt int) {
		if attempt == start+2 {
			c.push(ledgerEvent(clientKeyRevoked, revokedPayload("interleaved", clientKeySourceOperator)))
		}
	}
	recorder = clientKeyAdminRequest(t, client, operatorToken(t, client), http.MethodDelete, operatorPath(parent.kid), "")
	if recorder.Code != http.StatusOK {
		t.Fatalf("cascade with a lost append: %d %s", recorder.Code, recorder.Body)
	}
	revokedKids := map[string]int{}
	for _, revocation := range core.written(clientKeyRevoked) {
		kid, ok := revocation["kid"].(string)
		if !ok {
			t.Fatalf("revocation without a kid: %v", revocation)
		}
		revokedKids[kid]++
	}
	if revokedKids[parent.kid] != 1 || revokedKids[child.kid] != 1 {
		t.Fatalf("each kid must be revoked exactly once after the retry: %v", revokedKids)
	}
}

func TestClientKeyBudgetAndRate(t *testing.T) {
	f := newClientKeyFixture(t)
	public := map[string]any{"kty": "EC", "crv": "P-256", "x": f.jwk.X, "y": f.jwk.Y}
	core := newLedgerCore(t)
	core.fill(clientKeySelfServeBudget, clientKeySourceOperator, time.Now().Add(-48*time.Hour))
	client := NewAuthClient("synthetic-secret", core.server.URL)
	ledger, err := client.clientKeyLedger(t.Context(), assertedTenant)
	if err != nil {
		t.Fatal(err)
	}
	registration := []clientKeyWrite{{eventType: clientKeyRegistered}}
	revocation := []clientKeyWrite{{eventType: clientKeyRevoked}}
	for name, tc := range map[string]struct {
		writer string
		writes []clientKeyWrite
		code   string
	}{
		"owner registration at 900":    {clientKeySourceOwner, registration, "key_history_full"},
		"key registration at 900":      {clientKeySourceKey, registration, "key_history_full"},
		"owner revocation at 900":      {clientKeySourceOwner, revocation, ""},
		"operator registration at 900": {clientKeySourceOperator, registration, ""},
	} {
		refusal := checkClientKeyBudget(ledger, tc.writer, tc.writes)
		if (refusal == nil) != (tc.code == "") || (refusal != nil && refusal.code != tc.code) {
			t.Fatalf("%s: %v", name, refusal)
		}
	}

	if recorder := clientKeyAdminRequest(t, client, operatorToken(t, client), http.MethodPost, operatorPath(""), registrationBody(t, public, managedScopeRead)); recorder.Code != http.StatusCreated {
		t.Fatalf("operator may register inside the headroom: %d %s", recorder.Code, recorder.Body)
	}
	core.fill(clientKeyReadCap-len(core.events), clientKeySourceOperator, time.Now())
	if recorder := clientKeyAdminRequest(t, client, operatorToken(t, client), http.MethodDelete, operatorPath(f.kid), ""); recorder.Code != http.StatusConflict || decodeBody(t, recorder)["error"] != "key_history_full" {
		t.Fatalf("no writer may push the stream past the read cap: %d %s", recorder.Code, recorder.Body)
	}

	fresh := newLedgerCore(t)
	fresh.fill(3, clientKeySourceJWKS, time.Now().Add(-30*time.Hour))
	fresh.fill(clientKeyAutomatedRate, clientKeySourceKey, time.Now().Add(-time.Hour))
	freshClient := NewAuthClient("synthetic-secret", fresh.server.URL)
	ledger, err = freshClient.clientKeyLedger(t.Context(), assertedTenant)
	if err != nil {
		t.Fatal(err)
	}
	if ledger.automated != clientKeyAutomatedRate || ledger.automatedAllowance() != 0 {
		t.Fatalf("automated count %d; events older than 24 h must not count", ledger.automated)
	}
	if refusal := checkClientKeyBudget(ledger, clientKeySourceKey, registration); refusal == nil || refusal.code != "key_write_rate" || refusal.status != http.StatusTooManyRequests {
		t.Fatalf("ninth key write: %v", refusal)
	}
	if refusal := checkClientKeyBudget(ledger, clientKeySourceOwner, revocation); refusal != nil {
		t.Fatalf("a leaked key's writes must not block the owner: %v", refusal)
	}
	if refusal := checkClientKeyBudget(ledger, clientKeySourceOwner, registration); refusal != nil {
		t.Fatalf("owner registrations are not rate limited: %v", refusal)
	}
}

func TestClientKeyLegacyEventsCountAsOperator(t *testing.T) {
	f := newClientKeyFixture(t)
	core := newLedgerCore(t)
	legacy := registeredPayload(f, "", "")
	delete(legacy, "source")
	core.add(clientKeyRegistered, legacy)
	client := NewAuthClient("synthetic-secret", core.server.URL)
	ledger, err := client.clientKeyLedger(t.Context(), assertedTenant)
	if err != nil || ledger.automated != 0 || !ledger.states[f.kid].usable() {
		t.Fatalf("legacy registration: %v %+v", err, ledger)
	}
	recorder := clientKeyAdminRequest(t, client, operatorToken(t, client), http.MethodGet, operatorPath(""), "")
	if recorder.Code != http.StatusOK || !strings.Contains(recorder.Body.String(), `"source":"operator"`) || !strings.Contains(recorder.Body.String(), `"event_count":1`) {
		t.Fatalf("list of a legacy stream: %d %s", recorder.Code, recorder.Body)
	}
}

func TestDeployedFoldAcceptsADR022Fields(t *testing.T) {
	parent, child := newClientKeyFixture(t), newClientKeyFixture(t)
	record := registeredPayload(child, clientKeySourceJWKS, parent.kid)
	record["source_uri_sha256"] = strings.Repeat("ab", 32)
	revocation := revokedPayload(parent.kid, clientKeySourceOwner)
	revocation["cascade_of"] = parent.kid
	events := make([]clientKeyEvent, 0, 2)
	for i, raw := range []map[string]any{ledgerEvent(clientKeyRegistered, record), ledgerEvent(clientKeyRevoked, revocation)} {
		payload, err := json.Marshal(raw["payload"])
		if err != nil {
			t.Fatal(err)
		}
		eventType, ok := raw["event_type"].(string)
		if !ok {
			t.Fatalf("event without a type: %v", raw)
		}
		events = append(events, clientKeyEvent{ID: fmt.Sprint(i), TenantID: assertedTenant, EntityID: clientKeyEntityPrefix + assertedTenant,
			EventType: eventType, Timestamp: time.Date(2026, 12, 11, 0, 0, i, 0, time.UTC), Version: uint64(i + 1), Payload: payload})
	}
	states, err := foldClientKeys(assertedTenant, events, 2)
	if err != nil || !states[child.kid].usable() || !states[parent.kid].revoked {
		t.Fatalf("fold with ADR-022 fields: %v %+v", err, states)
	}
}

func TestClientKeyWriteDropsLastGoodKeys(t *testing.T) {
	parent, child := newClientKeyFixture(t), newClientKeyFixture(t)
	core := newLedgerCore(t)
	core.add(clientKeyRegistered, registeredPayload(parent, clientKeySourceOwner, ""))
	core.add(clientKeyRegistered, registeredPayload(child, clientKeySourceKey, parent.kid))
	client := NewAuthClient("synthetic-secret", core.server.URL)
	if state, err := client.asserted.resolve(t.Context(), assertedTenant, child.kid); err != nil || !state.usable() {
		t.Fatalf("child before cascade: %v", err)
	}
	if recorder := clientKeyAdminRequest(t, client, operatorToken(t, client), http.MethodDelete, operatorPath(parent.kid), ""); recorder.Code != http.StatusOK {
		t.Fatalf("cascade: %d %s", recorder.Code, recorder.Body)
	}
	core.mu.Lock()
	core.unavailable = true
	core.mu.Unlock()
	if state, err := client.asserted.resolve(t.Context(), assertedTenant, child.kid); err == nil && state.usable() {
		t.Fatal("a cascaded kid was served from the last-good window during an outage")
	}
}
