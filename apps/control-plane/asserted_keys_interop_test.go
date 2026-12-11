package main

import (
	"crypto/ecdsa"
	"crypto/x509"
	"encoding/base64"
	"encoding/json"
	"encoding/pem"
	"net/http"
	"os"
	"strings"
	"testing"
	"time"
)

// The Rust SDK's tests/es256_assertion.rs mints the token fixture from the key
// fixture with this client, tenant, audience and issue time, and fails when what
// it mints today no longer matches the committed token.
const (
	interopFixtureDir = "../../sdks/rust/tests/fixtures/"
	interopIssuedAt   = 1794009600
)

func interopClientKey(t *testing.T) clientKeyFixture {
	t.Helper()
	raw, err := os.ReadFile(interopFixtureDir + "es256_interop_test_key.pem")
	if err != nil {
		t.Fatal(err)
	}
	block, _ := pem.Decode(raw)
	if block == nil {
		t.Fatal("interop test key is not PEM")
	}
	key, err := x509.ParsePKCS8PrivateKey(block.Bytes)
	if err != nil {
		t.Fatal(err)
	}
	private, ok := key.(*ecdsa.PrivateKey)
	if !ok {
		t.Fatalf("interop test key is %T, want P-256", key)
	}
	return clientKeyFixtureFor(private)
}

func interopToken(t *testing.T) string {
	t.Helper()
	raw, err := os.ReadFile(interopFixtureDir + "es256_interop_token.jwt")
	if err != nil {
		t.Fatal(err)
	}
	return strings.TrimSpace(string(raw))
}

func TestRustMintedAssertionIsAccepted(t *testing.T) {
	f := interopClientKey(t)
	token := interopToken(t)
	core := newFakeClientKeyCore(t, clientKeyRegisteredEvent(f, 1))
	client := NewAuthClient("synthetic-secret", core.server.URL)
	client.asserted.now = func() time.Time { return time.Unix(interopIssuedAt, 0) }

	recorder := assertedRequest(t, client, token, http.MethodGet, queryEventsPath, "")
	if recorder.Code != http.StatusOK {
		t.Fatalf("Rust-minted assertion refused: %d %s", recorder.Code, recorder.Body)
	}
	var got map[string]any
	if err := json.Unmarshal(recorder.Body.Bytes(), &got); err != nil {
		t.Fatal(err)
	}
	if got["user"] != assertedClient+":"+f.kid || got["tenant"] != assertedTenant || got["jti"] == "" {
		t.Fatalf("auth context does not match the fixture identity: %v", got)
	}

	parts := strings.Split(token, ".")
	signature, err := base64.RawURLEncoding.DecodeString(parts[2])
	if err != nil {
		t.Fatal(err)
	}
	signature[len(signature)/2] ^= 1
	tampered := parts[0] + "." + parts[1] + "." + base64.RawURLEncoding.EncodeToString(signature)
	recorder = assertedRequest(t, client, tampered, http.MethodGet, queryEventsPath, "")
	if recorder.Code != http.StatusUnauthorized || assertedReason(t, recorder) != denialAssertedSignature {
		t.Fatalf("tampered signature: %d %s", recorder.Code, recorder.Body)
	}
}

func interopKeyFile(t *testing.T, name string) clientKeyFixture {
	t.Helper()
	raw, err := os.ReadFile(interopFixtureDir + name)
	if err != nil {
		t.Fatal(err)
	}
	block, _ := pem.Decode(raw)
	if block == nil {
		t.Fatalf("%s is not PEM", name)
	}
	key, err := x509.ParsePKCS8PrivateKey(block.Bytes)
	if err != nil {
		t.Fatal(err)
	}
	private, ok := key.(*ecdsa.PrivateKey)
	if !ok {
		t.Fatalf("%s is %T, want P-256", name, key)
	}
	return clientKeyFixtureFor(private)
}

// TestSDKMintedKeyProofsAreAccepted verifies the shared ADR-022 proof fixture
// that every SDK mints and checks.
func TestSDKMintedKeyProofsAreAccepted(t *testing.T) {
	raw, err := os.ReadFile(interopFixtureDir + "client_key_proofs.json")
	if err != nil {
		t.Fatal(err)
	}
	var fixture struct {
		Audience string `json:"audience"`
		ClientID string `json:"client_id"`
		Tenant   string `json:"tenant"`
		IssuedAt int64  `json:"iat"`
		Parent   struct {
			Key string `json:"key"`
			Kid string `json:"kid"`
		} `json:"parent"`
		Successor struct {
			Key string `json:"key"`
			Kid string `json:"kid"`
		} `json:"successor"`
		Rotation struct {
			Scopes  []string `json:"scopes"`
			Request struct {
				Body struct {
					JWK            map[string]json.RawMessage `json:"jwk"`
					ParentProof    string                     `json:"parent_proof"`
					SuccessorProof string                     `json:"successor_proof"`
				} `json:"body"`
			} `json:"request"`
		} `json:"rotation"`
		Revoke struct {
			Request struct {
				Headers map[string]string `json:"headers"`
			} `json:"request"`
		} `json:"revoke"`
	}
	if err := json.Unmarshal(raw, &fixture); err != nil {
		t.Fatal(err)
	}
	parent, successor := interopKeyFile(t, fixture.Parent.Key), interopKeyFile(t, fixture.Successor.Key)
	if parent.kid != fixture.Parent.Kid || successor.kid != fixture.Successor.Kid {
		t.Fatalf("fixture kids are not the keys' thumbprints: %s %s", parent.kid, successor.kid)
	}
	jwk, refusal := parsePublicClientJWK(fixture.Rotation.Request.Body.JWK, false)
	if refusal != nil || jwk.thumbprint() != successor.kid {
		t.Fatalf("successor JWK: %v", refusal)
	}
	now := time.Unix(fixture.IssuedAt, 0)
	rotate := fixture.Audience + rotationProofAudienceSuffix
	parentClaims, refusal := verifyClientKeyProof(fixture.Rotation.Request.Body.ParentProof, &parent.private.PublicKey, parent.kid, rotate, now)
	if refusal != nil {
		t.Fatalf("parent proof: %v", refusal)
	}
	successorClaims, refusal := verifyClientKeyProof(fixture.Rotation.Request.Body.SuccessorProof, &successor.private.PublicKey, successor.kid, rotate, now)
	if refusal != nil {
		t.Fatalf("successor proof: %v", refusal)
	}
	if !parentClaims.same(successorClaims) || parentClaims.Issuer != fixture.ClientID || parentClaims.Subject != fixture.Tenant ||
		parentClaims.ParentKid != parent.kid || parentClaims.SuccessorKid != successor.kid || strings.Join(parentClaims.Scopes, " ") != strings.Join(fixture.Rotation.Scopes, " ") {
		t.Fatalf("rotation claims: %+v", parentClaims)
	}
	if _, refusal := verifyClientKeyProof(fixture.Rotation.Request.Body.SuccessorProof, &parent.private.PublicKey, successor.kid, rotate, now); refusal == nil {
		t.Fatal("a successor proof verified with the parent's key")
	}
	revokeClaims, refusal := verifyClientKeyProof(fixture.Revoke.Request.Headers[clientKeyProofHeader], &parent.private.PublicKey, parent.kid, fixture.Audience+revocationProofAudienceSuffix, now)
	if refusal != nil || revokeClaims.Kid != parent.kid || revokeClaims.Issuer != fixture.ClientID || revokeClaims.Subject != fixture.Tenant {
		t.Fatalf("revoke proof: %v %+v", refusal, revokeClaims)
	}
	if _, refusal := verifyClientKeyProof(fixture.Revoke.Request.Headers[clientKeyProofHeader], &parent.private.PublicKey, parent.kid, rotate, now); refusal == nil {
		t.Fatal("a revoke proof was accepted as a rotation proof")
	}
}
