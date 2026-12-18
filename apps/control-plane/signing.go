package main

// Approval-gated signing (ADR-026), gateway side.
//
// Request routes admit only a verified client assertion: authenticateAssertion
// stores the principal in the gin context after the ES256 assertion verifies,
// and that context value is the only proof the handler accepts. Each admitted
// call reaches the tenant's home Core with a caller token signed by a key only
// this gateway holds. Admin routes admit only an offline-signed signing-admin
// token. Roles are judged by Core, from its own grants.

import (
	"crypto/ed25519"
	"crypto/sha256"
	"encoding/base64"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"log"
	"net/http"
	"net/url"
	"os"
	"strconv"
	"strings"
	"sync"
	"time"

	"github.com/gin-gonic/gin"

	"github.com/allsource/control-plane/internal/domain/entities"
)

const (
	signingPathPrefix      = "/api/v1/signing/"
	signingAdminPathPrefix = "/api/v1/signing/admin/"
	// signingRouteScope is the managedScope of every request route. No
	// ADR-022 or managed-key scope grants it.
	signingRouteScope       = "signing"
	signingCallerHeader     = "X-Allsource-Signing-Caller"
	signingAdminHeader      = "X-Allsource-Signing-Admin"
	signingCallerAudience   = "core-signing"
	signingAdminAudience    = "allsource-signing-admin"
	signingPrincipalKey     = "signing_principal"
	signingCallerTokenTTL   = 60 * time.Second
	signingAdminSkew        = 30
	signingAdminMaxLifetime = 300
	signingWritesPerMinute  = 60

	signingLimitSmall   = 1 << 10
	signingLimitLabel   = 4 << 10
	signingLimitRequest = 16 << 10
	signingLimitApprove = 6 << 20
)

var (
	errHomeCoreUnknown = errors.New("home core unknown")
	callerKeyEnv       = "ALLSOURCE_SIGNING_CALLER_KEY"
	adminPubkeysEnv    = "ALLSOURCE_SIGNING_ADMIN_PUBKEYS"
)

// signingPrincipal is the registered client key a verified assertion proved.
type signingPrincipal struct {
	TenantID     string
	ClientID     string
	Thumbprint   string
	AssertionJTI string
}

func isSigningRequestRoute(path string) bool {
	return strings.HasPrefix(path, signingPathPrefix) && !isSigningAdminRoute(path)
}

func isSigningAdminRoute(path string) bool {
	return strings.HasPrefix(path, signingAdminPathPrefix) || path == strings.TrimSuffix(signingAdminPathPrefix, "/")
}

// signingGateway holds the gateway's signing configuration. A missing or
// malformed key leaves its field nil and every signing route answers 503.
type signingGateway struct {
	callerKey ed25519.PrivateKey
	adminKeys map[string]ed25519.PublicKey
	limiter   *signingRateLimiter
	now       func() time.Time
}

func parseEd25519Seed(value string) ed25519.PrivateKey {
	seed, err := base64.StdEncoding.DecodeString(strings.TrimSpace(value))
	if err != nil || len(seed) != ed25519.SeedSize {
		return nil
	}
	return ed25519.NewKeyFromSeed(seed)
}

func parseEd25519Public(value string) ed25519.PublicKey {
	key, err := base64.StdEncoding.DecodeString(strings.TrimSpace(value))
	if err != nil || len(key) != ed25519.PublicKeySize {
		return nil
	}
	return ed25519.PublicKey(key)
}

// parseSigningAdminKeys reads comma-separated `<kid>=<base64 key>` pairs. One
// malformed pair makes the whole value nil, as if unset.
func parseSigningAdminKeys(value string) map[string]ed25519.PublicKey {
	keys := map[string]ed25519.PublicKey{}
	for _, pair := range strings.Split(value, ",") {
		pair = strings.TrimSpace(pair)
		if pair == "" {
			continue
		}
		kid, raw, ok := strings.Cut(pair, "=")
		kid = strings.TrimSpace(kid)
		key := parseEd25519Public(raw)
		if !ok || kid == "" || key == nil {
			return nil
		}
		if _, dup := keys[kid]; dup {
			return nil
		}
		keys[kid] = key
	}
	if len(keys) == 0 {
		return nil
	}
	return keys
}

func newSigningGateway(callerKey, adminKeys string) *signingGateway {
	return &signingGateway{
		callerKey: parseEd25519Seed(callerKey),
		adminKeys: parseSigningAdminKeys(adminKeys),
		limiter:   newSigningRateLimiter(signingWritesPerMinute, time.Minute),
		now:       time.Now,
	}
}

func signingGatewayFromEnv() *signingGateway {
	g := newSigningGateway(os.Getenv(callerKeyEnv), os.Getenv(adminPubkeysEnv))
	if g.callerKey == nil || g.adminKeys == nil {
		log.Printf("approval-gated signing off: %s or %s missing or malformed", callerKeyEnv, adminPubkeysEnv)
	}
	return g
}

func (g *signingGateway) configured() bool {
	return g != nil && g.callerKey != nil && g.adminKeys != nil
}

// signingConfiguredMiddleware answers 503 signing_unconfigured on every
// signing route before authentication runs (ADR-026 section 4, "checked
// first").
func (cp *ControlPlane) signingConfiguredMiddleware() gin.HandlerFunc {
	return func(c *gin.Context) {
		path := c.Request.URL.Path
		if (isSigningRequestRoute(path) || isSigningAdminRoute(path)) && !cp.signing.configured() {
			signingError(c, http.StatusServiceUnavailable, "signing_unconfigured", "signing is not configured on this gateway")
			return
		}
		c.Next()
	}
}

func signingError(c *gin.Context, status int, code, message string) {
	c.AbortWithStatusJSON(status, gin.H{"error": code, "message": message})
}

func encodeJWS(key ed25519.PrivateKey, header, claims any) (string, error) {
	h, err := json.Marshal(header)
	if err != nil {
		return "", err
	}
	p, err := json.Marshal(claims)
	if err != nil {
		return "", err
	}
	signed := base64.RawURLEncoding.EncodeToString(h) + "." + base64.RawURLEncoding.EncodeToString(p)
	signature := ed25519.Sign(key, []byte(signed))
	return signed + "." + base64.RawURLEncoding.EncodeToString(signature), nil
}

func sha256Hex(body []byte) string {
	sum := sha256.Sum256(body)
	return hex.EncodeToString(sum[:])
}

// signingCallerClaims is the caller token Core verifies (ADR-026 section 4).
type signingCallerClaims struct {
	Aud           string `json:"aud"`
	TenantID      string `json:"tenant_id"`
	Route         string `json:"route"`
	ClientID      string `json:"client_id"`
	Thumbprint    string `json:"thumbprint"`
	AssertionJTI  string `json:"assertion_jti"`
	BodySHA256    string `json:"body_sha256"`
	IssuedAt      int64  `json:"iat"`
	ExpiresAt     int64  `json:"exp"`
	RequestID     string `json:"request_id,omitempty"`
	PayloadDigest string `json:"payload_digest,omitempty"`
}

func mintCallerToken(key ed25519.PrivateKey, claims signingCallerClaims) (string, error) {
	return encodeJWS(key, map[string]string{"alg": "EdDSA", "typ": "JWT"}, claims)
}

// signingRoute is one request route: the template the caller token names,
// its body limit, and what it binds.
type signingRoute struct {
	method       string
	template     string
	bodyLimit    int64
	write        bool
	bindsRequest bool
	bindsDigest  bool
}

var signingRequestRoutes = []signingRoute{
	{method: http.MethodPost, template: "/api/v1/signing/requests", bodyLimit: signingLimitRequest, write: true},
	{method: http.MethodGet, template: "/api/v1/signing/requests"},
	{method: http.MethodGet, template: "/api/v1/signing/requests/{id}", bindsRequest: false},
	{method: http.MethodPost, template: "/api/v1/signing/requests/{id}/approve", bodyLimit: signingLimitApprove, write: true, bindsRequest: true, bindsDigest: true},
	{method: http.MethodPost, template: "/api/v1/signing/requests/{id}/reject", bodyLimit: signingLimitRequest, write: true, bindsRequest: true, bindsDigest: true},
	{method: http.MethodPost, template: "/api/v1/signing/requests/{id}/cancel", bodyLimit: signingLimitSmall, write: true, bindsRequest: true},
	{method: http.MethodGet, template: "/api/v1/signing/keys"},
	{method: http.MethodGet, template: "/api/v1/signing/keys/{alias}"},
}

func ginPath(template string) string {
	template = strings.ReplaceAll(template, "{id}", ":id")
	return strings.ReplaceAll(template, "{alias}", ":alias")
}

// readSigningBody reads at most limit bytes; over it answers 413.
func readSigningBody(c *gin.Context, limit int64) ([]byte, bool) {
	if limit == 0 || c.Request.Body == nil {
		return nil, true
	}
	if c.Request.ContentLength > limit {
		signingError(c, http.StatusRequestEntityTooLarge, "payload_too_large", fmt.Sprintf("body exceeds %d bytes", limit))
		return nil, false
	}
	body, err := io.ReadAll(io.LimitReader(c.Request.Body, limit+1))
	if err != nil {
		signingError(c, http.StatusBadRequest, "invalid_body", "request body could not be read")
		return nil, false
	}
	if int64(len(body)) > limit {
		signingError(c, http.StatusRequestEntityTooLarge, "payload_too_large", fmt.Sprintf("body exceeds %d bytes", limit))
		return nil, false
	}
	return body, true
}

// signingHomeCore is the tenant's home Core for signing. Unlike
// coreForTenant it never falls back to the default Core on a failed lookup:
// keys live only on the home Core.
func (d *delegationClient) signingHomeCore(tenantID string) (*url.URL, error) {
	if tenantID == "" {
		return nil, errHomeCoreUnknown
	}
	if len(d.coreByRegion) == 0 || d.homeRegion == nil {
		return d.core, nil
	}
	region, err := d.homeRegion(tenantID)
	if err != nil {
		return nil, errHomeCoreUnknown
	}
	if u, ok := d.coreByRegion[region]; ok {
		return u, nil
	}
	// Keys created on the default Core for an unmapped region would be
	// stranded there once that region's Core is configured.
	if region == entities.DefaultHomeRegion {
		return d.core, nil
	}
	return nil, errHomeCoreUnknown
}

func (cp *ControlPlane) signingRequestHandler(route signingRoute) gin.HandlerFunc {
	return func(c *gin.Context) {
		g := cp.signing
		if !g.configured() {
			signingError(c, http.StatusServiceUnavailable, "signing_unconfigured", "signing is not configured on this gateway")
			return
		}
		value, exists := c.Get(signingPrincipalKey)
		principal, ok := value.(signingPrincipal)
		if !exists || !ok || principal.ClientID == "" || principal.Thumbprint == "" {
			signingError(c, http.StatusForbidden, "signing_credential_refused", "signing routes accept only a registered client key assertion")
			return
		}
		if route.write {
			if wait, allowed := g.limiter.allow(signingLimitKey(principal.TenantID, principal.ClientID), g.now()); !allowed {
				c.Header("Retry-After", strconv.Itoa(wait))
				signingError(c, http.StatusTooManyRequests, "signing_rate_limited", "over 60 signing writes per minute")
				return
			}
		}
		body, ok := readSigningBody(c, route.bodyLimit)
		if !ok {
			return
		}
		home, err := cp.delegation.signingHomeCore(principal.TenantID)
		if err != nil {
			signingError(c, http.StatusServiceUnavailable, "home_core_unknown", "the tenant's home Core could not be resolved")
			return
		}

		now := g.now()
		claims := signingCallerClaims{
			Aud:          signingCallerAudience,
			TenantID:     principal.TenantID,
			Route:        route.method + " " + route.template,
			ClientID:     principal.ClientID,
			Thumbprint:   principal.Thumbprint,
			AssertionJTI: principal.AssertionJTI,
			BodySHA256:   sha256Hex(body),
			IssuedAt:     now.Unix(),
			ExpiresAt:    now.Add(signingCallerTokenTTL).Unix(),
		}
		if route.bindsRequest {
			claims.RequestID = c.Param("id")
		}
		if route.bindsDigest {
			var digest struct {
				PayloadDigest string `json:"payload_digest"`
			}
			// A body that is not JSON binds no digest; Core refuses the call.
			if err := json.Unmarshal(body, &digest); err == nil {
				claims.PayloadDigest = digest.PayloadDigest
			}
		}
		token, err := mintCallerToken(g.callerKey, claims)
		if err != nil {
			signingError(c, http.StatusInternalServerError, "caller_token_failed", "caller token could not be signed")
			return
		}
		bearer, ok := cp.mintBearer(c)
		if !ok {
			return
		}
		var forwardBody []byte
		if route.method != http.MethodGet {
			forwardBody = body
			if forwardBody == nil {
				forwardBody = []byte{}
			}
		}
		cp.delegation.forwardRequestChecked(c, route.method, home, c.Request.URL.Path, c.Request.URL.Query(), forwardBody, bearer,
			map[string]string{signingCallerHeader: token}, nil)
	}
}

// signingAdminClaims is the offline signing-admin token (ADR-026 section 4).
type signingAdminClaims struct {
	Sub        string `json:"sub"`
	Aud        string `json:"aud"`
	TenantID   string `json:"tenant_id"`
	Method     string `json:"method"`
	Path       string `json:"path"`
	BodySHA256 string `json:"body_sha256"`
	JTI        string `json:"jti"`
	IssuedAt   int64  `json:"iat"`
	ExpiresAt  int64  `json:"exp"`
}

func verifySigningAdminToken(token string, keys map[string]ed25519.PublicKey, method, path string, body []byte, now int64) (*signingAdminClaims, error) {
	parts := strings.Split(strings.TrimSpace(token), ".")
	if len(parts) != 3 {
		return nil, errors.New("not a compact JWS")
	}
	rawHeader, err := base64.RawURLEncoding.DecodeString(parts[0])
	if err != nil {
		return nil, errors.New("bad header")
	}
	var header struct {
		Alg string `json:"alg"`
		Kid string `json:"kid"`
	}
	if json.Unmarshal(rawHeader, &header) != nil || header.Alg != "EdDSA" {
		return nil, errors.New("bad header")
	}
	key, ok := keys[header.Kid]
	if !ok {
		return nil, errors.New("unknown kid")
	}
	signature, err := base64.RawURLEncoding.DecodeString(parts[2])
	if err != nil || !ed25519.Verify(key, []byte(parts[0]+"."+parts[1]), signature) {
		return nil, errors.New("bad signature")
	}
	rawClaims, err := base64.RawURLEncoding.DecodeString(parts[1])
	if err != nil {
		return nil, errors.New("bad claims")
	}
	var claims signingAdminClaims
	if json.Unmarshal(rawClaims, &claims) != nil {
		return nil, errors.New("bad claims")
	}
	switch {
	case claims.Aud != signingAdminAudience:
		return nil, errors.New("wrong audience")
	case claims.ExpiresAt-claims.IssuedAt > signingAdminMaxLifetime || claims.ExpiresAt < claims.IssuedAt:
		return nil, errors.New("lifetime over 300 seconds")
	case claims.ExpiresAt+signingAdminSkew < now || claims.IssuedAt > now+signingAdminSkew:
		return nil, errors.New("expired")
	case !strings.EqualFold(claims.Method, method):
		return nil, errors.New("wrong method")
	case claims.Path != path:
		return nil, errors.New("wrong path")
	case claims.BodySHA256 != sha256Hex(body):
		return nil, errors.New("body digest mismatch")
	case claims.Sub == "" || claims.JTI == "" || claims.TenantID == "":
		return nil, errors.New("missing sub, jti or tenant")
	}
	return &claims, nil
}

// signingAdminBodyLimit is the ADR-026 section 4 limit for an admin route:
// 1 KiB for key disable and enable, 4 KiB for every other write.
func signingAdminBodyLimit(method, path string) int64 {
	if method == http.MethodGet {
		return 0
	}
	if strings.HasPrefix(path, signingAdminPathPrefix+"keys/") &&
		(strings.HasSuffix(path, "/disable") || strings.HasSuffix(path, "/enable")) {
		return signingLimitSmall
	}
	return signingLimitLabel
}

// signingAdminHandler admits only a signing-admin token; a bearer credential
// alone proves nothing here. Core verifies the token again.
func (cp *ControlPlane) signingAdminHandler(c *gin.Context) {
	g := cp.signing
	if !g.configured() {
		signingError(c, http.StatusServiceUnavailable, "signing_unconfigured", "signing is not configured on this gateway")
		return
	}
	token := c.GetHeader(signingAdminHeader)
	if token == "" {
		signingError(c, http.StatusForbidden, "signing_admin_required", "admin routes need a signing-admin token")
		return
	}
	// The token binds method, path and body only; a query it cannot cover
	// is refused rather than forwarded.
	if c.Request.URL.RawQuery != "" {
		signingError(c, http.StatusForbidden, "signing_admin_required", "admin routes take no query string")
		return
	}
	body, ok := readSigningBody(c, signingAdminBodyLimit(c.Request.Method, c.Request.URL.Path))
	if !ok {
		return
	}
	claims, err := verifySigningAdminToken(token, g.adminKeys, c.Request.Method, c.Request.URL.Path, body, g.now().Unix())
	if err != nil {
		// The reason stays in the log: it tells an unauthenticated caller
		// which kids exist and which check failed.
		log.Printf("signing-admin token refused: %v", err)
		signingError(c, http.StatusForbidden, "signing_admin_required", "signing-admin token refused")
		return
	}
	home, err := cp.delegation.signingHomeCore(claims.TenantID)
	if err != nil {
		signingError(c, http.StatusServiceUnavailable, "home_core_unknown", "the tenant's home Core could not be resolved")
		return
	}
	bearer, err := cp.delegation.signToken("signing-admin:"+claims.Sub, claims.TenantID, entities.RoleAdmin)
	if err != nil {
		signingError(c, http.StatusInternalServerError, "delegation_failed", "delegation could not be signed")
		return
	}
	var forwardBody []byte
	if c.Request.Method != http.MethodGet {
		forwardBody = body
		if forwardBody == nil {
			forwardBody = []byte{}
		}
	}
	cp.delegation.forwardRequestChecked(c, c.Request.Method, home, c.Request.URL.Path, c.Request.URL.Query(), forwardBody, bearer,
		map[string]string{signingAdminHeader: token}, nil)
}

func (cp *ControlPlane) setupSigningRoutes() {
	for _, route := range signingRequestRoutes {
		cp.router.Handle(route.method, ginPath(route.template), cp.signingRequestHandler(route))
	}
	cp.router.Any("/api/v1/signing/admin/*path", cp.signingAdminHandler)
}

// signingLimitKey buckets writes per registered client, so a requester in a
// loop cannot spend the approver's allowance in the same tenant. Client ids
// are printable ASCII, so the NUL separator cannot collide.
func signingLimitKey(tenantID, clientID string) string {
	return tenantID + "\x00" + clientID
}

// signingRateLimiter allows `limit` writes per key per window on this
// machine.
type signingRateLimiter struct {
	mu     sync.Mutex
	limit  int
	window time.Duration
	writes map[string][]time.Time
}

func newSigningRateLimiter(limit int, window time.Duration) *signingRateLimiter {
	return &signingRateLimiter{limit: limit, window: window, writes: map[string][]time.Time{}}
}

// allow records a write, or returns the whole seconds until one is allowed.
func (l *signingRateLimiter) allow(key string, now time.Time) (int, bool) {
	l.mu.Lock()
	defer l.mu.Unlock()
	cutoff := now.Add(-l.window)
	kept := l.writes[key][:0]
	for _, at := range l.writes[key] {
		if at.After(cutoff) {
			kept = append(kept, at)
		}
	}
	if len(kept) >= l.limit {
		l.writes[key] = kept
		wait := int(kept[0].Add(l.window).Sub(now).Seconds()) + 1
		return wait, false
	}
	if len(kept) == 0 {
		delete(l.writes, key)
		kept = nil
	}
	l.writes[key] = append(kept, now)
	return 0, true
}
