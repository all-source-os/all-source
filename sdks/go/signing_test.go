package allsource

import (
	"context"
	"encoding/base64"
	"encoding/json"
	"errors"
	"net/http"
	"os"
	"reflect"
	"strings"
	"sync/atomic"
	"testing"
	"time"
)

const signingRequestID = "5f1c2a9e-3b7d-4c11-9a0e-6d2f8b4c1e70"

type signingVector struct {
	Payload         string `json:"payload"`
	PayloadSHA256   string `json:"payload_sha256"`
	SignatureBase64 string `json:"signature_base64"`
}

func loadSigningVector(t *testing.T) signingVector {
	t.Helper()
	data, err := os.ReadFile("../../apps/core/tests/fixtures/signing/longhand_skill_vector.json")
	if err != nil {
		t.Fatal(err)
	}
	var v signingVector
	if err := json.Unmarshal(data, &v); err != nil {
		t.Fatal(err)
	}
	return v
}

func signingFileParams(t *testing.T) FileSignatureRequestParams {
	v := loadSigningVector(t)
	return FileSignatureRequestParams{
		KeyAlias:        "longhand-skills",
		PayloadDigest:   v.PayloadSHA256,
		PayloadSize:     int64(len(v.Payload)),
		Purpose:         "longhand.skill.publish",
		Subject:         "pr-summary@1.2.0",
		OnBehalfOf:      OnBehalfOf{Subject: "user-7", Kind: "agent"},
		ClientRequestID: "longhand.skill.publish:pr-summary@1.2.0:" + v.PayloadSHA256,
	}
}

var signingApprover = Approver{Subject: "user-admin-1", Display: "admin@longhand.example", SessionKind: "human"}

func approveFixture(t *testing.T, c *Client) (*SignatureRequest, error) {
	v := loadSigningVector(t)
	return c.ApproveSignatureRequest(context.Background(), signingRequestID, v.PayloadSHA256, []byte(v.Payload), signingApprover)
}

func runSigningFile(t *testing.T, fx contractFixture) {
	c, hits := fixtureClient(t, fx)
	filed, err := c.FileSignatureRequest(context.Background(), signingFileParams(t))
	if err != nil {
		t.Fatal(err)
	}
	if hits.Load() != 1 || !filed.Created || filed.Request.State != "pending" || filed.Request.RequestID != signingRequestID {
		t.Errorf("filed %+v after %d requests", filed, hits.Load())
	}
}

func runSigningFileIdempotent(t *testing.T, fx contractFixture) {
	c, _ := fixtureClient(t, fx)
	filed, err := c.FileSignatureRequest(context.Background(), signingFileParams(t))
	if err != nil {
		t.Fatal(err)
	}
	if filed.Created || filed.Request.RequestID != signingRequestID {
		t.Errorf("idempotent hit %+v", filed)
	}
}

func runSigningGetIssued(t *testing.T, fx contractFixture) {
	c, _ := fixtureClient(t, fx)
	req, err := c.GetSignatureRequest(context.Background(), signingRequestID)
	if err != nil {
		t.Fatal(err)
	}
	if req.State != "issued" || req.Signature != loadSigningVector(t).SignatureBase64 || len(req.History) != 2 || req.History[1].Type != "issued" {
		t.Errorf("issued request %+v", req)
	}
}

func runSigningList(t *testing.T, fx contractFixture) {
	c, _ := fixtureClient(t, fx)
	page, err := c.ListSignatureRequests(context.Background(), ListSignatureRequestsParams{State: "pending", Purpose: "longhand.skill.publish", Limit: 2})
	if err != nil {
		t.Fatal(err)
	}
	if len(page.Requests) != 2 || page.Next == nil || *page.Next != "MjAyNi0xMi0xNlQxMjowMDowMCswMDowMHw4YTJkNGY2MS0wYzNlLTRiOWEtYjdkNS0xOWUzYzZhMGY4NDI" {
		t.Errorf("page %+v", page)
	}
}

func runSigningApprove(t *testing.T, fx contractFixture) {
	c, hits := fixtureClient(t, fx)
	req, err := approveFixture(t, c)
	if err != nil {
		t.Fatal(err)
	}
	if hits.Load() != 1 || req.State != "issued" || req.Signature != loadSigningVector(t).SignatureBase64 || req.Approver == nil || req.Approver.SessionKind != "human" {
		t.Errorf("approved %+v", req)
	}
}

func runSigningReject(t *testing.T, fx contractFixture) {
	c, _ := fixtureClient(t, fx)
	req, err := c.RejectSignatureRequest(context.Background(), signingRequestID, loadSigningVector(t).PayloadSHA256, "wrong version", signingApprover)
	if err != nil {
		t.Fatal(err)
	}
	if req.State != "rejected" || req.Reason != "wrong version" {
		t.Errorf("rejected %+v", req)
	}
}

func runSigningCancel(t *testing.T, fx contractFixture) {
	c, _ := fixtureClient(t, fx)
	req, err := c.CancelSignatureRequest(context.Background(), signingRequestID)
	if err != nil {
		t.Fatal(err)
	}
	if req.State != "cancelled" {
		t.Errorf("cancelled %+v", req)
	}
}

func runSigningKeyGet(t *testing.T, fx contractFixture) {
	c, _ := fixtureClient(t, fx)
	key, err := c.GetSigningKey(context.Background(), "longhand-skills")
	if err != nil {
		t.Fatal(err)
	}
	if key.Origin != "imported" || key.PublicKey != "jJNlBvUdH2EUhjocuEqp7JiMyGS9t5sQxWLcJ2qwmSg=" {
		t.Errorf("key %+v", key)
	}
}

func runSigningKeysList(t *testing.T, fx contractFixture) {
	c, _ := fixtureClient(t, fx)
	keys, err := c.ListSigningKeys(context.Background())
	if err != nil {
		t.Fatal(err)
	}
	if len(keys) != 1 || keys[0].Alias != "longhand-skills" {
		t.Errorf("keys %+v", keys)
	}
}

func expectSigningError(t *testing.T, err error, code string) *SigningError {
	t.Helper()
	var serr *SigningError
	if !errors.As(err, &serr) || serr.Code != code {
		t.Fatalf("want SigningError %s, got %T: %v", code, err, err)
	}
	return serr
}

func signingRefusal(code string) func(t *testing.T, fx contractFixture) {
	return func(t *testing.T, fx contractFixture) {
		c, hits := fixtureClient(t, fx, fastRetry(), WithCircuitBreaker(1, time.Minute))
		_, err := approveFixture(t, c)
		expectSigningError(t, err, code)
		if hits.Load() != 1 {
			t.Errorf("requests %d, want 1 (never retried)", hits.Load())
		}
		if c.CircuitState() != CircuitClosed {
			t.Errorf("breaker %v after a signing refusal", c.CircuitState())
		}
	}
}

func runSigningPendingLimit(t *testing.T, fx contractFixture) {
	c, hits := fixtureClient(t, fx, fastRetry(), WithCircuitBreaker(1, time.Minute))
	var clock fakeClock
	clock.install(c)
	_, err := c.FileSignatureRequest(context.Background(), signingFileParams(t))
	expectSigningError(t, err, "signing_pending_limit")
	if hits.Load() != 1 || len(clock.sleeps) != 0 {
		t.Errorf("requests %d sleeps %v, want 1 and none", hits.Load(), clock.sleeps)
	}
}

func runSigningRateLimited(t *testing.T, fx contractFixture) {
	var hits atomic.Int32
	transport := stubTransport(func(r *http.Request) (*http.Response, error) {
		n := int(hits.Add(1))
		if n > len(fx.Exchanges) {
			t.Fatalf("unexpected request %d", n)
		}
		step := fx.Exchanges[n-1]
		assertFixtureRequest(t, contractFixture{Name: fx.Name, Request: step.Request, Response: step.Response}, r, false)
		return stubResponse(r, step.Response), nil
	})
	c := New("test-api-key", stubBaseURL, WithHTTPClient(&http.Client{Transport: transport, Timeout: 30 * time.Second}))
	var clock fakeClock
	clock.install(c)
	filed, err := c.FileSignatureRequest(context.Background(), signingFileParams(t))
	if err != nil {
		t.Fatal(err)
	}
	if hits.Load() != 2 || !filed.Created {
		t.Errorf("requests %d created %v", hits.Load(), filed.Created)
	}
	if !reflect.DeepEqual(clock.sleeps, []time.Duration{time.Second}) {
		t.Errorf("sleeps %v, want [1s]", clock.sleeps)
	}

	limited := fx.Exchanges[0]
	var approveHits atomic.Int32
	approveTransport := stubTransport(func(r *http.Request) (*http.Response, error) {
		approveHits.Add(1)
		return stubResponse(r, limited.Response), nil
	})
	ac := New("test-api-key", stubBaseURL, WithHTTPClient(&http.Client{Transport: approveTransport}), fastRetry())
	var approveClock fakeClock
	approveClock.install(ac)
	_, err = approveFixture(t, ac)
	serr := expectSigningError(t, err, "signing_rate_limited")
	if serr.RetryAfter != time.Second || approveHits.Load() != 1 || len(approveClock.sleeps) != 0 {
		t.Errorf("approve retry-after %s requests %d sleeps %v", serr.RetryAfter, approveHits.Load(), approveClock.sleeps)
	}
}

func assertionJTI(t *testing.T, authorization string) string {
	t.Helper()
	parts := strings.Split(strings.TrimPrefix(authorization, "Bearer "), ".")
	raw, err := base64.RawURLEncoding.DecodeString(parts[1])
	if err != nil {
		t.Fatal(err)
	}
	var claims struct {
		JTI string `json:"jti"`
	}
	if err := json.Unmarshal(raw, &claims); err != nil {
		t.Fatal(err)
	}
	return claims.JTI
}

// Core spends a client assertion on its first signing write, so two signing
// writes inside the cache window carry two assertions; reads reuse one.
func TestSigningWritesCarryAFreshAssertion(t *testing.T) {
	pemBytes, err := os.ReadFile(interopKeyPath)
	if err != nil {
		t.Fatal(err)
	}
	provider, err := NewES256AssertionProvider(pemBytes, "longhand-control-plane", "asserted-tenant", "kid-1", "https://api.all-source.xyz")
	if err != nil {
		t.Fatal(err)
	}
	var seen []string
	transport := stubTransport(func(r *http.Request) (*http.Response, error) {
		seen = append(seen, r.Header.Get("Authorization"))
		return stubResponse(r, &fixtureResponse{Status: 201, Body: json.RawMessage(`{"request_id":"r1","state":"pending","history":[]}`)}), nil
	})
	c := New("", stubBaseURL, WithHTTPClient(&http.Client{Transport: transport}), WithCredentialProvider(provider))
	ctx := context.Background()
	params := FileSignatureRequestParams{KeyAlias: "k", PayloadDigest: "d", PayloadSize: 1, Purpose: "p", Subject: "s", OnBehalfOf: OnBehalfOf{Subject: "u", Kind: "agent"}}
	for _, call := range []func() error{
		func() error { _, err := c.FileSignatureRequest(ctx, params); return err },
		func() error { _, err := c.FileSignatureRequest(ctx, params); return err },
		func() error { _, err := c.CancelSignatureRequest(ctx, "r1"); return err },
		func() error {
			_, err := c.ApproveSignatureRequest(ctx, "r1", "d", []byte("x"), signingApprover)
			return err
		},
		func() error { _, err := c.GetSignatureRequest(ctx, "r1"); return err },
		func() error { _, err := c.GetSignatureRequest(ctx, "r1"); return err },
	} {
		if err := call(); err != nil {
			t.Fatal(err)
		}
	}
	if len(seen) != 6 {
		t.Fatalf("requests %d, want 6", len(seen))
	}
	jtis := make([]string, len(seen))
	writes := map[string]bool{}
	for i, auth := range seen {
		jtis[i] = assertionJTI(t, auth)
		if i < 4 {
			writes[jtis[i]] = true
		}
	}
	if len(writes) != 4 {
		t.Errorf("signing writes reused an assertion: %v", jtis)
	}
	if jtis[4] != jtis[5] || writes[jtis[4]] {
		t.Errorf("reads must reuse a cached assertion no write used: %v", jtis)
	}
}
