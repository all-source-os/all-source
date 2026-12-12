package allsource

import (
	"context"
	"crypto/ecdsa"
	"crypto/elliptic"
	"crypto/sha256"
	"encoding/base64"
	"encoding/json"
	"errors"
	"io"
	"math/big"
	"net/http"
	"net/http/httptest"
	"reflect"
	"sort"
	"strings"
	"sync"
	"testing"
	"time"
)

// The Rust, TypeScript and Python suites and the gateway's interop test read
// the same fixture (ADR-022 section 2).
const clientKeyFixtureDir = "../rust/tests/fixtures/"

type clientKeyFixture struct {
	ClientID string `json:"client_id"`
	Tenant   string `json:"tenant"`
	Audience string `json:"audience"`
	Iat      int64  `json:"iat"`
	Parent   struct {
		Key string            `json:"key"`
		Kid string            `json:"kid"`
		JWK map[string]string `json:"jwk"`
	} `json:"parent"`
	Successor struct {
		Key string            `json:"key"`
		Kid string            `json:"kid"`
		JWK map[string]string `json:"jwk"`
	} `json:"successor"`
	Rotation struct {
		Scopes          []string       `json:"scopes"`
		RevokeSelf      bool           `json:"revoke_self"`
		Jti             string         `json:"jti"`
		HeaderParent    map[string]any `json:"header_parent"`
		HeaderSuccessor map[string]any `json:"header_successor"`
		Claims          map[string]any `json:"claims"`
		Request         struct {
			Method string `json:"method"`
			Path   string `json:"path"`
			Body   struct {
				JWK            map[string]string `json:"jwk"`
				ParentProof    string            `json:"parent_proof"`
				SuccessorProof string            `json:"successor_proof"`
			} `json:"body"`
		} `json:"request"`
	} `json:"rotation"`
	Revoke struct {
		Jti     string         `json:"jti"`
		Header  map[string]any `json:"header"`
		Claims  map[string]any `json:"claims"`
		Request struct {
			Method  string            `json:"method"`
			Path    string            `json:"path"`
			Headers map[string]string `json:"headers"`
		} `json:"request"`
	} `json:"revoke"`
}

func loadClientKeyFixture(t *testing.T) (clientKeyFixture, []byte, []byte) {
	t.Helper()
	var f clientKeyFixture
	if err := json.Unmarshal(readFixture(t, clientKeyFixtureDir+"client_key_proofs.json"), &f); err != nil {
		t.Fatalf("fixture JSON: %v", err)
	}
	return f, readFixture(t, clientKeyFixtureDir+f.Parent.Key), readFixture(t, clientKeyFixtureDir+f.Successor.Key)
}

func verifyWithJWK(t *testing.T, token string, jwk map[string]string) {
	t.Helper()
	b64 := base64.RawURLEncoding
	x, errX := b64.DecodeString(jwk["x"])
	y, errY := b64.DecodeString(jwk["y"])
	if errX != nil || errY != nil {
		t.Fatalf("fixture JWK is not base64url")
	}
	pub := &ecdsa.PublicKey{Curve: elliptic.P256(), X: new(big.Int).SetBytes(x), Y: new(big.Int).SetBytes(y)}
	parts := strings.Split(token, ".")
	sig, err := b64.DecodeString(parts[2])
	if err != nil || len(sig) != 64 {
		t.Fatalf("signature is not raw r||s")
	}
	digest := sha256.Sum256([]byte(parts[0] + "." + parts[1]))
	if !ecdsa.Verify(pub, digest[:], new(big.Int).SetBytes(sig[:32]), new(big.Int).SetBytes(sig[32:])) {
		t.Fatalf("token does not verify with the JWK")
	}
}

// asJSON round-trips a value so typed claims compare with decoded fixture maps.
func asJSON(t *testing.T, v any) map[string]any {
	t.Helper()
	data, err := json.Marshal(v)
	if err != nil {
		t.Fatal(err)
	}
	var out map[string]any
	if err := json.Unmarshal(data, &out); err != nil {
		t.Fatal(err)
	}
	return out
}

func fixtureParent(t *testing.T, f clientKeyFixture, pem []byte) *ES256AssertionProvider {
	t.Helper()
	p, err := NewES256AssertionProvider(pem, f.ClientID, f.Tenant, f.Parent.Kid, f.Audience)
	if err != nil {
		t.Fatalf("parent provider: %v", err)
	}
	return p
}

func TestClientKeyFixtureProofsVerify(t *testing.T) {
	f, _, _ := loadClientKeyFixture(t)
	body := f.Rotation.Request.Body
	verifyWithJWK(t, body.ParentProof, f.Parent.JWK)
	verifyWithJWK(t, body.SuccessorProof, f.Successor.JWK)
	for _, proof := range []string{body.ParentProof, body.SuccessorProof} {
		if got := decodeSegment(t, proof, 1); !reflect.DeepEqual(got, f.Rotation.Claims) {
			t.Fatalf("proof claims %v, want %v", got, f.Rotation.Claims)
		}
	}
	proof := f.Revoke.Request.Headers[KeyProofHeader]
	verifyWithJWK(t, proof, f.Parent.JWK)
	if got := decodeSegment(t, proof, 1); !reflect.DeepEqual(got, f.Revoke.Claims) {
		t.Fatalf("revoke claims %v, want %v", got, f.Revoke.Claims)
	}
}

func TestClientKeyFixtureKidsAndJWK(t *testing.T) {
	f, parentPEM, successorPEM := loadClientKeyFixture(t)
	successor, err := NewSuccessorKey(successorPEM)
	if err != nil {
		t.Fatal(err)
	}
	if successor.Kid() != f.Successor.Kid {
		t.Fatalf("successor kid %s, want %s", successor.Kid(), f.Successor.Kid)
	}
	if got := asJSON(t, successor.PublicJWK()); !reflect.DeepEqual(got, asJSON(t, f.Successor.JWK)) {
		t.Fatalf("successor JWK %v, want %v", got, f.Successor.JWK)
	}
	parent, err := NewSuccessorKey(parentPEM)
	if err != nil || parent.Kid() != f.Parent.Kid {
		t.Fatalf("parent kid %v (%v), want %s", parent, err, f.Parent.Kid)
	}
}

func TestClientKeyFixtureMintsTheCommittedHeadersAndClaims(t *testing.T) {
	f, parentPEM, successorPEM := loadClientKeyFixture(t)
	successor, err := NewSuccessorKey(successorPEM)
	if err != nil {
		t.Fatal(err)
	}
	parent := fixtureParent(t, f, parentPEM)

	body, err := parent.RotationBodyAt(successor, f.Rotation.Scopes, f.Rotation.RevokeSelf, f.Rotation.Jti, f.Iat)
	if err != nil {
		t.Fatal(err)
	}
	if !reflect.DeepEqual(asJSON(t, body.JWK), asJSON(t, f.Rotation.Request.Body.JWK)) {
		t.Fatalf("jwk %v, want %v", body.JWK, f.Rotation.Request.Body.JWK)
	}
	checks := []struct {
		got, want map[string]any
		what      string
	}{
		{decodeSegment(t, body.ParentProof, 0), f.Rotation.HeaderParent, "parent header"},
		{decodeSegment(t, body.SuccessorProof, 0), f.Rotation.HeaderSuccessor, "successor header"},
		{decodeSegment(t, body.ParentProof, 1), f.Rotation.Claims, "parent claims"},
		{decodeSegment(t, body.SuccessorProof, 1), f.Rotation.Claims, "successor claims"},
	}
	proof, err := parent.RevokeProofAt(f.Revoke.Jti, f.Iat)
	if err != nil {
		t.Fatal(err)
	}
	checks = append(checks,
		struct {
			got, want map[string]any
			what      string
		}{decodeSegment(t, proof, 0), f.Revoke.Header, "revoke header"},
		struct {
			got, want map[string]any
			what      string
		}{decodeSegment(t, proof, 1), f.Revoke.Claims, "revoke claims"},
	)
	for _, c := range checks {
		if !reflect.DeepEqual(c.got, c.want) {
			t.Fatalf("%s %v, want %v", c.what, c.got, c.want)
		}
	}
	verifyWithJWK(t, body.SuccessorProof, f.Successor.JWK)

	if _, err := parent.RotationBody(successor, nil, false); err == nil {
		t.Fatal("a rotation without scopes was minted")
	}
}

type recorded struct {
	method string
	path   string
	header http.Header
	body   []byte
}

func recordingServer(t *testing.T, answers []struct {
	status int
	body   string
}) (*httptest.Server, func() []recorded) {
	t.Helper()
	var mu sync.Mutex
	var seen []recorded
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		body, _ := io.ReadAll(r.Body)
		mu.Lock()
		seen = append(seen, recorded{r.Method, r.URL.Path, r.Header.Clone(), body})
		answer := answers[min(len(seen)-1, len(answers)-1)]
		mu.Unlock()
		w.WriteHeader(answer.status)
		_, _ = w.Write([]byte(answer.body))
	}))
	t.Cleanup(srv.Close)
	return srv, func() []recorded {
		mu.Lock()
		defer mu.Unlock()
		return append([]recorded(nil), seen...)
	}
}

func bearerKidOf(t *testing.T, h http.Header) any {
	t.Helper()
	return decodeSegment(t, strings.TrimPrefix(h.Get("Authorization"), "Bearer "), 0)["kid"]
}

func TestRotateClientKeySendsBothProofsAndMintsPerAttempt(t *testing.T) {
	f, parentPEM, successorPEM := loadClientKeyFixture(t)
	successor, err := NewSuccessorKey(successorPEM)
	if err != nil {
		t.Fatal(err)
	}
	srv, seen := recordingServer(t, []struct {
		status int
		body   string
	}{
		{503, `{"error":"authority_unavailable","message":"retry"}`},
		{201, `{"kid":"` + f.Successor.Kid + `","tenant_id":"` + f.Tenant + `","client_id":"` + f.ClientID + `","source":"key","revoked_kid":"` + f.Parent.Kid + `"}`},
	})
	client := New("static-key-not-used", srv.URL, WithRetry(RetryConfig{MaxRetries: 2, BaseDelay: time.Millisecond, MaxDelay: time.Millisecond, BackoffFactor: 1}))

	rotated, err := client.RotateClientKey(context.Background(), fixtureParent(t, f, parentPEM), successor, f.Rotation.Scopes, true)
	if err != nil {
		t.Fatal(err)
	}
	if rotated.Kid != f.Successor.Kid || rotated.RevokedKid != f.Parent.Kid || rotated.Source != "key" {
		t.Fatalf("rotated %+v", rotated)
	}

	requests := seen()
	if len(requests) != 2 {
		t.Fatalf("%d requests, want 2 (503 retried once)", len(requests))
	}
	jtis := map[any]bool{}
	for _, r := range requests {
		if r.method != f.Rotation.Request.Method || r.path != f.Rotation.Request.Path {
			t.Fatalf("%s %s, want %s %s", r.method, r.path, f.Rotation.Request.Method, f.Rotation.Request.Path)
		}
		if got := bearerKidOf(t, r.header); got != f.Parent.Kid {
			t.Fatalf("bearer kid %v, want the parent's", got)
		}
		if r.header.Get("X-API-Key") != "" {
			t.Fatal("the static key rode along with the parent's bearer")
		}
		var body map[string]any
		if err := json.Unmarshal(r.body, &body); err != nil {
			t.Fatal(err)
		}
		keys := make([]string, 0, len(body))
		for k := range body {
			keys = append(keys, k)
		}
		sort.Strings(keys)
		if !reflect.DeepEqual(keys, []string{"jwk", "parent_proof", "successor_proof"}) {
			t.Fatalf("body keys %v", keys)
		}
		claims := decodeSegment(t, body["parent_proof"].(string), 1)
		if claims["revoke_self"] != true {
			t.Fatalf("revoke_self %v", claims["revoke_self"])
		}
		jtis[claims["jti"]] = true
	}
	if len(jtis) != 2 {
		t.Fatal("a retry resent the same proof")
	}
}

func TestRevokeOwnClientKeySendsTheKeyProofHeader(t *testing.T) {
	f, parentPEM, _ := loadClientKeyFixture(t)
	srv, seen := recordingServer(t, []struct {
		status int
		body   string
	}{{200, `{"kid":"` + f.Parent.Kid + `","cascaded":[]}`}})
	client := New("static-key-not-used", srv.URL)

	revoked, err := client.RevokeOwnClientKey(context.Background(), fixtureParent(t, f, parentPEM))
	if err != nil {
		t.Fatal(err)
	}
	if revoked.Kid != f.Parent.Kid || len(revoked.Cascaded) != 0 {
		t.Fatalf("revoked %+v", revoked)
	}
	r := seen()[0]
	if r.method != http.MethodDelete || r.path != f.Revoke.Request.Path {
		t.Fatalf("%s %s, want DELETE %s", r.method, r.path, f.Revoke.Request.Path)
	}
	if got := bearerKidOf(t, r.header); got != f.Parent.Kid {
		t.Fatalf("bearer kid %v", got)
	}
	claims := decodeSegment(t, r.header.Get(KeyProofHeader), 1)
	want := map[string]any{}
	for k, v := range f.Revoke.Claims {
		want[k] = v
	}
	for _, unpinned := range []string{"jti", "iat", "exp"} {
		delete(claims, unpinned)
		delete(want, unpinned)
	}
	if !reflect.DeepEqual(claims, want) {
		t.Fatalf("revoke claims %v, want %v", claims, want)
	}
}

func TestRotateClientKeyRefusalCarriesTheGatewayCode(t *testing.T) {
	f, parentPEM, successorPEM := loadClientKeyFixture(t)
	successor, err := NewSuccessorKey(successorPEM)
	if err != nil {
		t.Fatal(err)
	}
	srv, _ := recordingServer(t, []struct {
		status int
		body   string
	}{{409, `{"error":"successor_exists","message":"has a successor"}`}})
	_, err = New("k", srv.URL).RotateClientKey(context.Background(), fixtureParent(t, f, parentPEM), successor, []string{"events:read"}, false)
	var apiErr *APIError
	if !errors.As(err, &apiErr) || apiErr.StatusCode != 409 || apiErr.Code != "successor_exists" {
		t.Fatalf("err %v, want 409 successor_exists", err)
	}
}
