package main

import (
	"context"
	"encoding/json"
	"errors"
	"io"
	"net/http"
	"sort"
	"time"

	"github.com/gin-gonic/gin"

	"github.com/allsource/control-plane/internal/domain/entities"
	httphandlers "github.com/allsource/control-plane/internal/interfaces/http"
)

// registerClientKeyRoutes mounts the operator routes on the admin group, so
// AdminAuthMiddleware has already refused every API credential.
func registerClientKeyRoutes(admin *gin.RouterGroup, a *AuthClient) {
	admin.POST("/tenants/:id/client-keys", MaxBodySize(16*1024), a.registerClientKeyHandler)
	admin.GET("/tenants/:id/client-keys", a.listClientKeysHandler)
	admin.DELETE("/tenants/:id/client-keys/:kid", a.revokeClientKeyHandler)
}

func clientKeyOperator(c *gin.Context) (string, bool) {
	operator, err := httphandlers.GetAdminAuthContext(c)
	if err != nil || operator.Role != entities.RoleAdmin || operator.UserID == "" {
		c.AbortWithStatusJSON(http.StatusForbidden, gin.H{"error": "forbidden", "message": "client keys are managed by platform operators only"})
		return "", false
	}
	return operator.UserID, true
}

func clientKeyTenant(c *gin.Context) (string, bool) {
	tenant := c.Param("id")
	if !validTenantID(tenant) {
		c.JSON(http.StatusBadRequest, gin.H{"error": "invalid_tenant", "message": "tenant id is invalid"})
		return "", false
	}
	return tenant, true
}

func clientKeyAuthorityFailure(c *gin.Context, err error) {
	if errors.Is(err, errKeyAuthorityUnavailable) {
		c.Header("Retry-After", "5")
		c.JSON(http.StatusServiceUnavailable, gin.H{"error": "authority_unavailable", "message": "client key authority is unavailable; retry shortly"})
		return
	}
	c.JSON(http.StatusConflict, gin.H{"error": "authority_invalid", "message": err.Error()})
}

// parsePublicClientJWK holds the key checks every writer runs: a public P-256
// point on the curve, no private member, and the server-computed kid. A JWK
// naming its own kid must name that thumbprint unless ignoreKid is set.
func parsePublicClientJWK(raw map[string]json.RawMessage, ignoreKid bool) (ecJWK, *clientKeyRefusalError) {
	if _, private := raw["d"]; private {
		return ecJWK{}, refuseClientKey(http.StatusBadRequest, "private_key_refused", "send the public JWK only; a JWK with d is refused")
	}
	invalid := refuseClientKey(http.StatusBadRequest, "invalid_jwk", "jwk must be a public P-256 key: kty EC, crv P-256, 32-byte base64url x and y on the curve")
	var jwk ecJWK
	encoded, err := json.Marshal(raw)
	if err == nil {
		err = json.Unmarshal(encoded, &jwk)
	}
	if err == nil {
		_, err = jwk.publicKey()
	}
	if err != nil {
		return ecJWK{}, invalid
	}
	jwk = ecJWK{Kty: jwk.Kty, Crv: jwk.Crv, X: jwk.X, Y: jwk.Y}
	if named, ok := raw["kid"]; ok && !ignoreKid {
		var kid string
		if json.Unmarshal(named, &kid) != nil || kid != jwk.thumbprint() {
			return ecJWK{}, refuseClientKey(http.StatusBadRequest, "invalid_jwk", "the JWK's kid must be its RFC 7638 thumbprint")
		}
	}
	return jwk, nil
}

func validClientKeyFields(clientID string, scopes []string) *clientKeyRefusalError {
	if !validClientID(clientID) {
		return refuseClientKey(http.StatusBadRequest, "invalid_client_id", "client_id must be 1-200 characters of letters, digits and . _ @ : / -")
	}
	if !validKeyScopes(scopes) {
		return refuseClientKey(http.StatusBadRequest, "invalid_scopes", "scopes must be a non-empty subset of the managed key scopes")
	}
	return nil
}

// decideRegistration is the per-kid decision every registering writer shares.
// It answers the existing state, or nil writes and nil error when the same key
// is already registered.
func decideRegistration(ledger *clientKeyLedger, record *clientKeyRecord) ([]clientKeyWrite, *clientKeyRefusalError) {
	existing := ledger.states[record.Kid]
	switch {
	case existing == nil:
		return []clientKeyWrite{{eventType: clientKeyRegistered, kid: record.Kid, payload: record}}, nil
	case existing.revoked:
		return nil, &clientKeyRefusalError{status: http.StatusConflict, code: "kid_revoked", message: "this key was revoked; generate a new keypair", extra: gin.H{"kid": record.Kid}}
	case existing.record != nil && sameClientKey(existing.record, record) && !existing.invalid:
		return nil, nil
	default:
		return nil, &clientKeyRefusalError{status: http.StatusConflict, code: "kid_conflict", message: "this key is already registered with a different client or scopes; revoke it and use a new keypair", extra: gin.H{"kid": record.Kid}}
	}
}

func newClientKeyRecord(tenant, clientID string, jwk ecJWK, scopes []string, source, actor string) *clientKeyRecord {
	active := true
	return &clientKeyRecord{Kid: jwk.thumbprint(), ClientID: clientID, TenantID: tenant, Alg: assertionAlg, JWK: jwk,
		Role: entities.RoleServiceAccount, Scopes: scopes, Active: &active,
		CreatedAt: time.Now().UTC().Format(time.RFC3339), CreatedBy: actor, Source: source}
}

// registerClientKey writes one registration for an operator or owner and
// answers the route.
func (a *AuthClient) registerClientKey(c *gin.Context, tenant, source, actor string) {
	var request struct {
		ClientID string                     `json:"client_id"`
		JWK      map[string]json.RawMessage `json:"jwk"`
		Scopes   []string                   `json:"scopes"`
	}
	decoder := json.NewDecoder(c.Request.Body)
	decoder.DisallowUnknownFields()
	if decoder.Decode(&request) != nil || decoder.Decode(new(any)) != io.EOF {
		c.JSON(http.StatusBadRequest, gin.H{"error": "invalid_request", "message": "body must be {client_id, jwk, scopes}"})
		return
	}
	jwk, refusal := parsePublicClientJWK(request.JWK, false)
	if refusal == nil {
		refusal = validClientKeyFields(request.ClientID, request.Scopes)
	}
	if refusal != nil {
		clientKeyWriteFailure(c, refusal)
		return
	}
	record := newClientKeyRecord(tenant, request.ClientID, jwk, request.Scopes, source, actor)
	writes, err := a.writeClientKeyEvents(c.Request.Context(), tenant, source, func(ledger *clientKeyLedger) ([]clientKeyWrite, error) {
		writes, refusal := decideRegistration(ledger, record)
		if refusal != nil {
			return nil, refusal
		}
		return writes, nil
	})
	if err != nil {
		clientKeyWriteFailure(c, err)
		return
	}
	if len(writes) == 0 {
		c.JSON(http.StatusOK, gin.H{"kid": record.Kid, "tenant_id": tenant, "client_id": record.ClientID, "already_registered": true})
		return
	}
	logClientKeyWrite("registered", tenant, record.Kid, actor)
	c.JSON(http.StatusCreated, gin.H{"kid": record.Kid, "tenant_id": tenant, "client_id": record.ClientID, "alg": assertionAlg, "role": record.Role, "scopes": record.Scopes, "source": source})
}

// cascadeParam reads ?cascade; nil means the default for the kid's state.
func cascadeParam(c *gin.Context) (*bool, bool) {
	switch c.Query("cascade") {
	case "":
		return nil, true
	case envValueTrue:
		on := true
		return &on, true
	case "false":
		off := false
		return &off, true
	}
	c.JSON(http.StatusBadRequest, gin.H{"error": "invalid_request", "message": "cascade must be true or false"})
	return nil, false
}

// decideRevocation revokes kid for an owner or operator and, when cascading,
// every active descendant. It defaults to cascading for an active kid only.
func decideRevocation(ledger *clientKeyLedger, kid string, cascade *bool, source, actor string) ([]clientKeyWrite, *clientKeyRefusalError) {
	state := ledger.states[kid]
	if state == nil || (state.record == nil && !state.revoked) {
		return nil, refuseClientKey(http.StatusNotFound, "not_found", "no client key with this kid on this tenant")
	}
	walk := !state.revoked
	if cascade != nil {
		walk = *cascade
	}
	now := time.Now().UTC().Format(time.RFC3339)
	var writes []clientKeyWrite
	if !state.revoked {
		writes = append(writes, clientKeyWrite{eventType: clientKeyRevoked, kid: kid,
			payload: clientKeyRevocation{Kid: kid, RevokedAt: now, RevokedBy: actor, Source: source}})
	}
	if walk {
		for _, child := range ledger.activeDescendants(kid) {
			writes = append(writes, clientKeyWrite{eventType: clientKeyRevoked, kid: child,
				payload: clientKeyRevocation{Kid: child, RevokedAt: now, RevokedBy: actor, Source: source, CascadeOf: kid}})
		}
	}
	return writes, nil
}

func (a *AuthClient) revokeClientKey(c *gin.Context, tenant, kid, source, actor string) {
	cascade, ok := cascadeParam(c)
	if !ok {
		return
	}
	var wasRevoked bool
	var revokedAt string
	first := true
	writes, err := a.writeClientKeyEvents(c.Request.Context(), tenant, source, func(ledger *clientKeyLedger) ([]clientKeyWrite, error) {
		state := ledger.states[kid]
		if state != nil && state.revoked {
			revokedAt = state.revocation.RevokedAt
		}
		// A retry after a partial write sees this request's own revocation;
		// the cascade default and the answer stay those of the first read.
		if first {
			first = false
			wasRevoked = state != nil && state.revoked
			if cascade == nil {
				walk := !wasRevoked
				cascade = &walk
			}
		}
		writes, refusal := decideRevocation(ledger, kid, cascade, source, actor)
		if refusal != nil {
			return nil, refusal
		}
		return writes, nil
	})
	if err != nil {
		clientKeyWriteFailure(c, err)
		return
	}
	cascaded := []string{}
	for _, write := range writes {
		if write.kid == kid {
			if revocation, ok := write.payload.(clientKeyRevocation); ok {
				revokedAt = revocation.RevokedAt
			}
		} else {
			cascaded = append(cascaded, write.kid)
		}
		logClientKeyWrite("revoked", tenant, write.kid, actor)
	}
	answer := gin.H{"kid": kid, "tenant_id": tenant, "revoked_at": revokedAt, "cascaded": cascaded}
	if wasRevoked {
		answer["already_revoked"] = true
	}
	c.JSON(http.StatusOK, answer)
}

func (a *AuthClient) registerClientKeyHandler(c *gin.Context) {
	operator, ok := clientKeyOperator(c)
	if !ok {
		return
	}
	tenant, ok := clientKeyTenant(c)
	if !ok {
		return
	}
	a.registerClientKey(c, tenant, clientKeySourceOperator, operator)
}

func (a *AuthClient) revokeClientKeyHandler(c *gin.Context) {
	operator, ok := clientKeyOperator(c)
	if !ok {
		return
	}
	tenant, ok := clientKeyTenant(c)
	if !ok {
		return
	}
	a.revokeClientKey(c, tenant, c.Param("kid"), clientKeySourceOperator, operator)
}

func (a *AuthClient) listClientKeysHandler(c *gin.Context) {
	if _, ok := clientKeyOperator(c); !ok {
		return
	}
	tenant, ok := clientKeyTenant(c)
	if !ok {
		return
	}
	a.listClientKeys(c.Request.Context(), c, tenant)
}

func (a *AuthClient) listClientKeys(ctx context.Context, c *gin.Context, tenant string) {
	ledger, err := a.clientKeyLedger(ctx, tenant)
	if err != nil {
		clientKeyAuthorityFailure(c, err)
		return
	}
	keys := make([]gin.H, 0, len(ledger.states))
	for kid, state := range ledger.states {
		entry := gin.H{"kid": kid, "revoked": state.revoked, "invalid": state.invalid, "active": state.usable(), "descendants": ledger.activeDescendants(kid)}
		if record := state.record; record != nil {
			source := record.Source
			if source == "" {
				source = clientKeySourceOperator
			}
			entry["client_id"] = record.ClientID
			entry["alg"] = record.Alg
			entry["role"] = record.Role
			entry["scopes"] = record.Scopes
			entry["created_at"] = record.CreatedAt
			entry["created_by"] = record.CreatedBy
			entry["source"] = source
			entry["registered_by_kid"] = record.RegisteredByKid
			entry["jwk"] = gin.H{"kty": record.JWK.Kty, "crv": record.JWK.Crv, "x": record.JWK.X, "y": record.JWK.Y}
		}
		if state.revoked {
			entry["revoked_at"] = state.revocation.RevokedAt
			entry["revoked_by"] = state.revocation.RevokedBy
			entry["cascade_of"] = state.revocation.CascadeOf
		}
		keys = append(keys, entry)
	}
	sort.Slice(keys, func(i, j int) bool {
		left, leftOK := keys[i]["kid"].(string)
		right, rightOK := keys[j]["kid"].(string)
		return leftOK && rightOK && left < right
	})
	c.JSON(http.StatusOK, gin.H{"tenant_id": tenant, "event_count": ledger.count, "client_keys": keys})
}
