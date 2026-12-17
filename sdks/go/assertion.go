package allsource

import (
	"context"
	"crypto/ecdsa"
	"crypto/elliptic"
	"crypto/rand"
	"crypto/sha256"
	"crypto/x509"
	"encoding/base64"
	"encoding/json"
	"encoding/pem"
	"errors"
	"fmt"
	"net/http"
	"net/url"
	"sync"
	"time"
)

const (
	// AssertionLifetime is the lifetime of each assertion. The gateway refuses
	// anything longer than 60s.
	AssertionLifetime = 60 * time.Second
	// AssertionRefresh is how long before expiry a cached assertion is replaced.
	AssertionRefresh = 15 * time.Second
	// DefaultAssertionAudience is the gateway's default
	// ALLSOURCE_ASSERTION_AUDIENCE.
	DefaultAssertionAudience = "https://api.all-source.xyz"
)

type assertionHeader struct {
	Alg string `json:"alg"`
	Typ string `json:"typ"`
	Kid string `json:"kid"`
}

type assertionClaims struct {
	Iss string `json:"iss"`
	Sub string `json:"sub"`
	Aud string `json:"aud"`
	Iat int64  `json:"iat"`
	Exp int64  `json:"exp"`
	Jti string `json:"jti"`
}

// ES256AssertionProvider is a CredentialProvider that mints a 60-second ES256
// assertion signed with a P-256 private key, and reuses it until 15 seconds
// before it expires.
//
// The client id becomes iss, the tenant becomes sub, kid names the registered
// key (its RFC 7638 thumbprint, see JWKThumbprint) and the audience must equal
// the gateway's ALLSOURCE_ASSERTION_AUDIENCE. Role and scopes come from the
// key's registration, not from the token. Safe for concurrent use.
type ES256AssertionProvider struct {
	key      *ecdsa.PrivateKey
	clientID string
	tenant   string
	kid      string
	audience string
	now      func() time.Time

	mu    sync.Mutex
	token string
	exp   int64
}

// NewES256AssertionProvider builds a provider from a PKCS#8 PEM P-256 private
// key. A key that cannot sign ES256, or an empty clientID, tenant, kid or
// audience, is refused here rather than on the first request.
func NewES256AssertionProvider(pemPKCS8 []byte, clientID, tenant, kid, audience string) (*ES256AssertionProvider, error) {
	key, err := parseP256PKCS8(pemPKCS8)
	if err != nil {
		return nil, err
	}
	if clientID == "" || tenant == "" || kid == "" || audience == "" {
		return nil, errors.New("allsource: clientID, tenant, kid and audience are all required")
	}
	p := &ES256AssertionProvider{
		key:      key,
		clientID: clientID,
		tenant:   tenant,
		kid:      kid,
		audience: audience,
		now:      time.Now,
	}
	if _, err := p.MintAt(p.now().Unix()); err != nil {
		return nil, err
	}
	return p, nil
}

func parseP256PKCS8(pemPKCS8 []byte) (*ecdsa.PrivateKey, error) {
	block, _ := pem.Decode(pemPKCS8)
	if block == nil || block.Type != "PRIVATE KEY" {
		return nil, errors.New("allsource: client signing key is not a PKCS#8 PEM (\"PRIVATE KEY\" block)")
	}
	parsed, err := x509.ParsePKCS8PrivateKey(block.Bytes)
	if err != nil {
		return nil, fmt.Errorf("allsource: client signing key is not a P-256 PKCS#8 PEM: %w", err)
	}
	key, ok := parsed.(*ecdsa.PrivateKey)
	if !ok || key.Curve != elliptic.P256() {
		return nil, errors.New("allsource: client signing key is not a P-256 PKCS#8 PEM")
	}
	return key, nil
}

// Bearer returns the cached assertion, minting a new one when fewer than 15
// seconds of its lifetime remain.
func (p *ES256AssertionProvider) Bearer(_ context.Context) (string, error) {
	now := p.now().Unix()
	p.mu.Lock()
	defer p.mu.Unlock()
	if p.token != "" && now+int64(AssertionRefresh/time.Second) < p.exp {
		return p.token, nil
	}
	token, err := p.MintAt(now)
	if err != nil {
		return "", err
	}
	p.token = token
	p.exp = now + int64(AssertionLifetime/time.Second)
	return token, nil
}

// SingleUseBearer mints a fresh assertion that is never cached, so no later
// request reuses its jti.
func (p *ES256AssertionProvider) SingleUseBearer(_ context.Context) (string, error) {
	return p.MintAt(p.now().Unix())
}

// MintAt mints an uncached assertion issued at iat (Unix seconds), for
// fixtures that pin the clock. Requests should go through Bearer.
func (p *ES256AssertionProvider) MintAt(iat int64) (string, error) {
	jti, err := newUUIDv4()
	if err != nil {
		return "", fmt.Errorf("allsource: client assertion jti: %w", err)
	}
	return signES256(p.key, p.kid, assertionClaims{
		Iss: p.clientID,
		Sub: p.tenant,
		Aud: p.audience,
		Iat: iat,
		Exp: iat + int64(AssertionLifetime/time.Second),
		Jti: jti,
	})
}

func signES256(key *ecdsa.PrivateKey, kid string, claims any) (string, error) {
	header, err := json.Marshal(assertionHeader{Alg: "ES256", Typ: "JWT", Kid: kid})
	if err != nil {
		return "", fmt.Errorf("allsource: client assertion header: %w", err)
	}
	payload, err := json.Marshal(claims)
	if err != nil {
		return "", fmt.Errorf("allsource: client assertion claims: %w", err)
	}
	b64 := base64.RawURLEncoding
	signingInput := b64.EncodeToString(header) + "." + b64.EncodeToString(payload)
	digest := sha256.Sum256([]byte(signingInput))
	r, s, err := ecdsa.Sign(rand.Reader, key, digest[:])
	if err != nil {
		return "", fmt.Errorf("allsource: client assertion signing failed: %w", err)
	}
	// JWS ES256 is the fixed-width r||s concatenation (RFC 7518 §3.4), not ASN.1.
	sig := make([]byte, 64)
	r.FillBytes(sig[:32])
	s.FillBytes(sig[32:])
	return signingInput + "." + b64.EncodeToString(sig), nil
}

// JWKThumbprint returns the RFC 7638 SHA-256 thumbprint of a P-256 public key,
// base64url without padding. The gateway expects it as the assertion's kid.
func JWKThumbprint(pub *ecdsa.PublicKey) (string, error) {
	jwk, err := PublicJWKOf(pub)
	if err != nil {
		return "", err
	}
	// RFC 7638 §3.2: required members only, lexicographic order, no whitespace.
	canonical := `{"crv":"P-256","kty":"EC","x":"` + jwk.X + `","y":"` + jwk.Y + `"}`
	sum := sha256.Sum256([]byte(canonical))
	return base64.RawURLEncoding.EncodeToString(sum[:]), nil
}

// PublicJWK is a P-256 public key as the gateway registers it.
type PublicJWK struct {
	Kty string `json:"kty"`
	Crv string `json:"crv"`
	X   string `json:"x"`
	Y   string `json:"y"`
}

// PublicJWKOf returns the JWK of a P-256 public key: kty, crv, x, y only.
func PublicJWKOf(pub *ecdsa.PublicKey) (PublicJWK, error) {
	if pub == nil || pub.Curve != elliptic.P256() {
		return PublicJWK{}, errors.New("allsource: JWK needs a P-256 public key")
	}
	point, err := pub.Bytes()
	if err != nil {
		return PublicJWK{}, fmt.Errorf("allsource: JWK: %w", err)
	}
	b64 := base64.RawURLEncoding
	return PublicJWK{Kty: "EC", Crv: "P-256", X: b64.EncodeToString(point[1:33]), Y: b64.EncodeToString(point[33:65])}, nil
}

// KeyProofHeader carries a self-revocation proof.
const KeyProofHeader = "AllSource-Key-Proof"

// SuccessorKey is the key a client rotates to. Its kid is the RFC 7638
// thumbprint of its public half, computed here, because the gateway refuses
// any other.
type SuccessorKey struct {
	key *ecdsa.PrivateKey
	kid string
	jwk PublicJWK
}

// NewSuccessorKey loads a PKCS#8 PEM P-256 private key.
func NewSuccessorKey(pemPKCS8 []byte) (*SuccessorKey, error) {
	key, err := parseP256PKCS8(pemPKCS8)
	if err != nil {
		return nil, err
	}
	jwk, err := PublicJWKOf(&key.PublicKey)
	if err != nil {
		return nil, err
	}
	kid, err := JWKThumbprint(&key.PublicKey)
	if err != nil {
		return nil, err
	}
	return &SuccessorKey{key: key, kid: kid, jwk: jwk}, nil
}

// Kid is the thumbprint the successor's assertions must carry.
func (k *SuccessorKey) Kid() string { return k.kid }

// PublicJWK is the JWK the rotation registers.
func (k *SuccessorKey) PublicJWK() PublicJWK { return k.jwk }

type rotationClaims struct {
	Iss          string   `json:"iss"`
	Sub          string   `json:"sub"`
	Aud          string   `json:"aud"`
	ParentKid    string   `json:"parent_kid"`
	SuccessorKid string   `json:"successor_kid"`
	Scopes       []string `json:"scopes"`
	RevokeSelf   bool     `json:"revoke_self"`
	Jti          string   `json:"jti"`
	Iat          int64    `json:"iat"`
	Exp          int64    `json:"exp"`
}

type revokeClaims struct {
	Iss string `json:"iss"`
	Sub string `json:"sub"`
	Aud string `json:"aud"`
	Kid string `json:"kid"`
	Jti string `json:"jti"`
	Iat int64  `json:"iat"`
	Exp int64  `json:"exp"`
}

// RotationBody is what RotateClientKey sends.
type RotationBody struct {
	JWK            PublicJWK `json:"jwk"`
	ParentProof    string    `json:"parent_proof"`
	SuccessorProof string    `json:"successor_proof"`
}

// Kid is the registered key's kid.
func (p *ES256AssertionProvider) Kid() string { return p.kid }

// Tenant is the tenant the key is registered on.
func (p *ES256AssertionProvider) Tenant() string { return p.tenant }

// RotationBody mints the body of a key-authenticated rotation: one claim set
// signed once by this key and once by successor. scopes must be a non-empty
// subset of this key's; with revokeSelf the gateway revokes this key in the
// same write. Each call mints a new jti.
func (p *ES256AssertionProvider) RotationBody(successor *SuccessorKey, scopes []string, revokeSelf bool) (RotationBody, error) {
	jti, err := newUUIDv4()
	if err != nil {
		return RotationBody{}, fmt.Errorf("allsource: rotation proof jti: %w", err)
	}
	return p.RotationBodyAt(successor, scopes, revokeSelf, jti, p.now().Unix())
}

// RotationBodyAt is RotationBody with a pinned jti and issue time, for fixtures.
func (p *ES256AssertionProvider) RotationBodyAt(successor *SuccessorKey, scopes []string, revokeSelf bool, jti string, iat int64) (RotationBody, error) {
	if successor == nil || len(scopes) == 0 {
		return RotationBody{}, errors.New("allsource: a rotation needs a successor key and at least one scope")
	}
	claims := rotationClaims{
		Iss:          p.clientID,
		Sub:          p.tenant,
		Aud:          p.audience + "/client-keys/rotate",
		ParentKid:    p.kid,
		SuccessorKid: successor.kid,
		Scopes:       scopes,
		RevokeSelf:   revokeSelf,
		Jti:          jti,
		Iat:          iat,
		Exp:          iat + int64(AssertionLifetime/time.Second),
	}
	parentProof, err := signES256(p.key, p.kid, claims)
	if err != nil {
		return RotationBody{}, err
	}
	successorProof, err := signES256(successor.key, successor.kid, claims)
	if err != nil {
		return RotationBody{}, err
	}
	return RotationBody{JWK: successor.jwk, ParentProof: parentProof, SuccessorProof: successorProof}, nil
}

// RevokeProof mints the AllSource-Key-Proof value for revoking this key with
// its own credential. Each call mints a new jti.
func (p *ES256AssertionProvider) RevokeProof() (string, error) {
	jti, err := newUUIDv4()
	if err != nil {
		return "", fmt.Errorf("allsource: revoke proof jti: %w", err)
	}
	return p.RevokeProofAt(jti, p.now().Unix())
}

// RevokeProofAt is RevokeProof with a pinned jti and issue time, for fixtures.
func (p *ES256AssertionProvider) RevokeProofAt(jti string, iat int64) (string, error) {
	return signES256(p.key, p.kid, revokeClaims{
		Iss: p.clientID,
		Sub: p.tenant,
		Aud: p.audience + "/client-keys/revoke",
		Kid: p.kid,
		Jti: jti,
		Iat: iat,
		Exp: iat + int64(AssertionLifetime/time.Second),
	})
}

// RotatedClientKey is the gateway's answer to a key-authenticated rotation.
type RotatedClientKey struct {
	// Kid is the successor's kid.
	Kid      string `json:"kid"`
	TenantID string `json:"tenant_id"`
	// ClientID is inherited from the parent.
	ClientID string   `json:"client_id"`
	Alg      string   `json:"alg,omitempty"`
	Role     string   `json:"role,omitempty"`
	Scopes   []string `json:"scopes,omitempty"`
	// Source is "key" for a rotation.
	Source string `json:"source,omitempty"`
	// RevokedKid is the parent's kid when the request asked for revoke_self.
	RevokedKid string `json:"revoked_kid,omitempty"`
}

// RevokedClientKey is the gateway's answer to a self-revocation.
type RevokedClientKey struct {
	Kid            string `json:"kid"`
	RevokedAt      string `json:"revoked_at,omitempty"`
	AlreadyRevoked bool   `json:"already_revoked,omitempty"`
	// Cascaded is always empty for a self-revocation, which never cascades.
	Cascaded []string `json:"cascaded,omitempty"`
}

// RotateClientKey registers successor as a new client key of parent's tenant,
// authenticated by parent alone: POST /api/v1/tenants/{tenant}/client-keys
// with parent's assertion as the bearer (not the client's credential) and a
// proof signed by each key. The successor inherits the parent's client id and
// gets scopes, a non-empty subset of the parent's. With revokeSelf the parent
// is revoked in the same write. Every attempt mints new proofs, so a retry is
// never refused as proof_replayed.
func (c *Client) RotateClientKey(ctx context.Context, parent *ES256AssertionProvider, successor *SuccessorKey, scopes []string, revokeSelf bool) (*RotatedClientKey, error) {
	if len(scopes) == 0 {
		return nil, errors.New("allsource: a successor needs at least one scope")
	}
	path := "/api/v1/tenants/" + url.PathEscape(parent.tenant) + "/client-keys"
	resp, err := c.sendWith(ctx, http.MethodPost, path, nil, nil, sendOptions{
		mint: func(ctx context.Context) (mintedAttempt, error) {
			bearer, err := parent.Bearer(ctx)
			if err != nil {
				return mintedAttempt{}, err
			}
			body, err := parent.RotationBody(successor, scopes, revokeSelf)
			if err != nil {
				return mintedAttempt{}, err
			}
			return mintedAttempt{bearer: bearer, body: body}, nil
		},
	})
	if err != nil {
		return nil, err
	}
	var out RotatedClientKey
	if err := json.Unmarshal(resp.body, &out); err != nil {
		return nil, fmt.Errorf("allsource: decode rotation answer: %w", err)
	}
	return &out, nil
}

// RevokeOwnClientKey revokes key with its own credential: DELETE
// /api/v1/tenants/{tenant}/client-keys/{kid} with key's assertion and an
// AllSource-Key-Proof header. A self-revocation never revokes successors.
func (c *Client) RevokeOwnClientKey(ctx context.Context, key *ES256AssertionProvider) (*RevokedClientKey, error) {
	path := "/api/v1/tenants/" + url.PathEscape(key.tenant) + "/client-keys/" + url.PathEscape(key.kid)
	resp, err := c.sendWith(ctx, http.MethodDelete, path, nil, nil, sendOptions{
		mint: func(ctx context.Context) (mintedAttempt, error) {
			bearer, err := key.Bearer(ctx)
			if err != nil {
				return mintedAttempt{}, err
			}
			proof, err := key.RevokeProof()
			if err != nil {
				return mintedAttempt{}, err
			}
			return mintedAttempt{bearer: bearer, header: http.Header{KeyProofHeader: {proof}}}, nil
		},
	})
	if err != nil {
		return nil, err
	}
	var out RevokedClientKey
	if err := json.Unmarshal(resp.body, &out); err != nil {
		return nil, fmt.Errorf("allsource: decode revocation answer: %w", err)
	}
	return &out, nil
}

func newUUIDv4() (string, error) {
	var b [16]byte
	if _, err := rand.Read(b[:]); err != nil {
		return "", err
	}
	b[6] = (b[6] & 0x0f) | 0x40
	b[8] = (b[8] & 0x3f) | 0x80
	return fmt.Sprintf("%x-%x-%x-%x-%x", b[0:4], b[4:6], b[6:8], b[8:10], b[10:16]), nil
}
