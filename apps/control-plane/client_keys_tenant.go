package main

import (
	"context"
	"crypto/ecdsa"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"fmt"
	"io"
	"net/http"
	"slices"
	"time"

	"github.com/dgrijalva/jwt-go"
	"github.com/gin-gonic/gin"
)

const (
	rotationProofAudienceSuffix   = "/client-keys/rotate"
	revocationProofAudienceSuffix = "/client-keys/revoke"
	clientKeyProofHeader          = "AllSource-Key-Proof"
)

// clientKeyRotationMinAge is how old a key must be before it registers a
// successor; it bounds how fast a leaked key can extend its lineage.
var clientKeyRotationMinAge = time.Hour

// registerTenantClientKeyRoutes mounts the tenant routes of ADR-022 on the
// authenticated /api/v1/tenants group. The handlers are the gate: the policy
// and egress layers recognize these routes and leave them alone.
func (cp *ControlPlane) registerTenantClientKeyRoutes(tenants *gin.RouterGroup) {
	tenants.POST("/:id/client-keys", MaxBodySize(16*1024), cp.tenantClientKeyPost)
	tenants.GET("/:id/client-keys", cp.tenantClientKeyList)
	tenants.DELETE("/:id/client-keys/:kid", cp.tenantClientKeyDelete)
}

func requestClaims(c *gin.Context) *Claims {
	value, _ := c.Get("auth_claims")
	if claims, ok := value.(*Claims); ok {
		return claims
	}
	return nil
}

func ownerRequired(c *gin.Context, message string) {
	c.AbortWithStatusJSON(http.StatusForbidden, gin.H{"error": "owner_required", "message": message})
}

// clientKeyOwner admits only the tenant's team administrator, signed in as a
// human. It reads credentialType itself, so a credential the authority mode
// would only observe is still refused here.
func (cp *ControlPlane) clientKeyOwner(c *gin.Context) (tenant, actor string, ok bool) {
	tenant, ok = clientKeyTenant(c)
	if !ok {
		return "", "", false
	}
	claims := requestClaims(c)
	if claims == nil {
		ownerRequired(c, "sign in to the dashboard as the tenant's owner")
		return "", "", false
	}
	if kind, err := credentialType(claims); err != nil || kind != humanKind || claims.ViewAs || claims.IsDemo || claims.UserID == "" {
		ownerRequired(c, "client keys are managed by the tenant's owner from a dashboard session")
		return "", "", false
	}
	if claims.TenantID != tenant {
		ownerRequired(c, "this session belongs to another tenant")
		return "", "", false
	}
	state, found, err := cp.teamStateIfPresent(c.Request.Context(), tenant)
	if err != nil {
		c.Header("Retry-After", "5")
		c.AbortWithStatusJSON(http.StatusServiceUnavailable, gin.H{"error": "authority_unavailable", "message": "team membership is unavailable; retry shortly"})
		return "", "", false
	}
	if !found || teamRole(state, claims.UserID) != roleAdmin {
		ownerRequired(c, "only the tenant's team administrator manages client keys; a tenant without one can ask an operator for an owner invitation")
		return "", "", false
	}
	return tenant, claims.UserID, true
}

// teamStateIfPresent tells a missing team record (found=false) apart from an
// unreadable one (err).
func (cp *ControlPlane) teamStateIfPresent(ctx context.Context, tenant string) (teamState, bool, error) {
	if cp.client == nil || !teamTenantPattern.MatchString(tenant) {
		return teamState{}, false, errTeamUnavailable
	}
	value, found, err := cp.workspaceConfig(ctx, teamMembersConfigKey(tenant))
	if err != nil {
		return teamState{}, false, errTeamUnavailable
	}
	if !found {
		return teamState{}, false, nil
	}
	state, err := decodeTeamState(value)
	if err != nil {
		return teamState{}, false, err
	}
	return state, true, nil
}

func (cp *ControlPlane) tenantClientKeyPost(c *gin.Context) {
	if claims := requestClaims(c); claims != nil && claims.CredentialKind == clientAssertionKind {
		cp.rotateClientKey(c, claims)
		return
	}
	tenant, actor, ok := cp.clientKeyOwner(c)
	if !ok {
		return
	}
	cp.authClient.registerClientKey(c, tenant, clientKeySourceOwner, actor)
}

func (cp *ControlPlane) tenantClientKeyList(c *gin.Context) {
	tenant, _, ok := cp.clientKeyOwner(c)
	if !ok {
		return
	}
	cp.authClient.listClientKeys(c.Request.Context(), c, tenant)
}

func (cp *ControlPlane) tenantClientKeyDelete(c *gin.Context) {
	if claims := requestClaims(c); claims != nil && claims.CredentialKind == clientAssertionKind {
		cp.selfRevokeClientKey(c, claims)
		return
	}
	tenant, actor, ok := cp.clientKeyOwner(c)
	if !ok {
		return
	}
	cp.authClient.revokeClientKey(c, tenant, c.Param("kid"), clientKeySourceOwner, actor)
}

// clientKeyProofClaims is the claim set of a rotation or revocation proof.
type clientKeyProofClaims struct {
	Issuer       string          `json:"iss"`
	Subject      string          `json:"sub"`
	Audience     json.RawMessage `json:"aud"`
	ParentKid    string          `json:"parent_kid,omitempty"`
	SuccessorKid string          `json:"successor_kid,omitempty"`
	Kid          string          `json:"kid,omitempty"`
	Scopes       []string        `json:"scopes,omitempty"`
	RevokeSelf   *bool           `json:"revoke_self,omitempty"`
	JTI          string          `json:"jti"`
	IssuedAt     *int64          `json:"iat"`
	NotAfter     *int64          `json:"exp"`
}

func (clientKeyProofClaims) Valid() error { return nil }

func (p *clientKeyProofClaims) same(other *clientKeyProofClaims) bool {
	return p.Issuer == other.Issuer && p.Subject == other.Subject && string(p.Audience) == string(other.Audience) &&
		p.ParentKid == other.ParentKid && p.SuccessorKid == other.SuccessorKid && slices.Equal(p.Scopes, other.Scopes) &&
		p.RevokeSelf != nil && other.RevokeSelf != nil && *p.RevokeSelf == *other.RevokeSelf &&
		p.JTI == other.JTI && p.IssuedAt != nil && other.IssuedAt != nil && *p.IssuedAt == *other.IssuedAt &&
		p.NotAfter != nil && other.NotAfter != nil && *p.NotAfter == *other.NotAfter
}

func invalidProof(message string) *clientKeyRefusalError {
	return refuseClientKey(http.StatusBadRequest, "invalid_proof", message)
}

// verifyClientKeyProof checks a proof's ES256 signature by key, its header
// kid, its audience and its lifetime; the caller checks the remaining claims.
func verifyClientKeyProof(token string, key *ecdsa.PublicKey, kid, audience string, now time.Time) (*clientKeyProofClaims, *clientKeyRefusalError) {
	headerKid, routed := assertedHeader(token)
	if !routed || headerKid != kid || key == nil {
		return nil, invalidProof("proof must be an ES256 JWS whose header kid names the signing key")
	}
	var claims clientKeyProofClaims
	parsed, err := assertionParser.ParseWithClaims(token, &claims, func(t *jwt.Token) (any, error) {
		if method, ok := t.Method.(*jwt.SigningMethodECDSA); !ok || method.Alg() != assertionAlg {
			return nil, fmt.Errorf("unexpected signing method %v", t.Header["alg"])
		}
		return key, nil
	})
	if err != nil || !parsed.Valid {
		return nil, invalidProof("proof signature is invalid")
	}
	if !audienceMatches(claims.Audience, audience) {
		return nil, invalidProof("proof audience must be the single string " + audience)
	}
	if claims.IssuedAt == nil || claims.NotAfter == nil || claims.JTI == "" {
		return nil, invalidProof("proof needs iat, exp and jti")
	}
	iat, exp := time.Unix(*claims.IssuedAt, 0), time.Unix(*claims.NotAfter, 0)
	if !now.Before(exp.Add(assertionClockSkew)) || !exp.After(iat) || exp.Sub(iat) > assertionMaxLifetime || iat.After(now.Add(assertionClockSkew)) {
		return nil, invalidProof("proof iat and exp must be at most 60s apart and within 30s of the gateway clock")
	}
	return &claims, nil
}

// claimProofJTI records a proof id once; a second claim of the same id fails.
func (cp *ControlPlane) claimProofJTI(ctx context.Context, tenant, kid, jti string) error {
	sum := sha256.Sum256([]byte(tenant + "|" + kid + "|" + jti))
	key := "clientkey_jti_v1." + hex.EncodeToString(sum[:])
	response, err := cp.workspaceRequest(ctx).SetBody(map[string]any{
		"key": key, "value": map[string]any{"version": 1, "tenant_id": tenant, "kid": kid, "claimed_at": time.Now().UTC().Format(time.RFC3339)},
		"changed_by": "clientkey:" + kid, "condition": map[string]string{"kind": "absent"},
	}).Post("/api/v1/config/conditional/set")
	if err != nil {
		return errKeyAuthorityUnavailable
	}
	if response.StatusCode() == http.StatusConflict {
		var conflict struct {
			Error string `json:"error"`
		}
		if json.Unmarshal(response.Body(), &conflict) == nil && conflict.Error == configPreconditionFailed {
			return refuseClientKey(http.StatusConflict, "proof_replayed", "this proof was already used; sign a new one")
		}
		return errKeyAuthorityUnavailable
	}
	var ack struct {
		Saved bool `json:"saved"`
	}
	if response.StatusCode() != http.StatusOK || json.Unmarshal(response.Body(), &ack) != nil || !ack.Saved {
		return errKeyAuthorityUnavailable
	}
	return nil
}

// callerKey resolves the verified assertion's kid and tenant against the route.
func callerKey(c *gin.Context, claims *Claims) (tenant, kid string, ok bool) {
	tenant, ok = clientKeyTenant(c)
	if !ok {
		return "", "", false
	}
	kid, ok = assertionKid(c)
	if !ok || claims.TenantID != tenant {
		c.AbortWithStatusJSON(http.StatusForbidden, gin.H{"error": "own_key_only", "message": "a client key acts only on its own tenant"})
		return "", "", false
	}
	return tenant, kid, true
}

func (cp *ControlPlane) rotateClientKey(c *gin.Context, claims *Claims) {
	tenant, parentKid, ok := callerKey(c, claims)
	if !ok {
		return
	}
	var request struct {
		JWK            map[string]json.RawMessage `json:"jwk"`
		ParentProof    string                     `json:"parent_proof"`
		SuccessorProof string                     `json:"successor_proof"`
	}
	decoder := json.NewDecoder(c.Request.Body)
	decoder.DisallowUnknownFields()
	if decoder.Decode(&request) != nil || decoder.Decode(new(any)) != io.EOF || request.ParentProof == "" || request.SuccessorProof == "" {
		c.JSON(http.StatusBadRequest, gin.H{"error": "invalid_request", "message": "body must be {jwk, parent_proof, successor_proof}"})
		return
	}
	jwk, refusal := parsePublicClientJWK(request.JWK, false)
	if refusal != nil {
		clientKeyWriteFailure(c, refusal)
		return
	}
	successorKid := jwk.thumbprint()
	successorKey, err := jwk.publicKey()
	if err != nil {
		clientKeyWriteFailure(c, invalidProof("successor key is invalid"))
		return
	}
	a := cp.authClient
	audience := a.assertionAudience + rotationProofAudienceSuffix
	claimed := false
	var revokedKid, clientID string
	writes, err := a.writeClientKeyEvents(c.Request.Context(), tenant, clientKeySourceKey, func(ledger *clientKeyLedger) ([]clientKeyWrite, error) {
		parent := ledger.states[parentKid]
		if parent == nil || parent.record == nil || parent.invalid {
			return nil, refuseClientKey(http.StatusForbidden, "own_key_only", "the signing key is not registered on this tenant")
		}
		clientID = parent.record.ClientID
		now := a.asserted.now()
		parentClaims, refusal := verifyClientKeyProof(request.ParentProof, parent.key, parentKid, audience, now)
		if refusal != nil {
			return nil, refusal
		}
		successorClaims, refusal := verifyClientKeyProof(request.SuccessorProof, successorKey, successorKid, audience, now)
		if refusal != nil {
			return nil, refusal
		}
		if !parentClaims.same(successorClaims) || parentClaims.Issuer != parent.record.ClientID || parentClaims.Subject != tenant ||
			parentClaims.ParentKid != parentKid || parentClaims.SuccessorKid != successorKid {
			return nil, invalidProof("both proofs must carry the same claims, naming this tenant, the signing key and the successor")
		}
		scopes := parentClaims.Scopes
		if !validKeyScopes(scopes) {
			return nil, refuseClientKey(http.StatusBadRequest, "invalid_scopes", "scopes must be a non-empty subset of the managed key scopes")
		}
		for _, scope := range scopes {
			if !slices.Contains(parent.record.Scopes, scope) {
				return nil, refuseClientKey(http.StatusForbidden, "scope_escalation", "a successor's scopes must be a subset of its parent's")
			}
		}
		revokeSelf := *parentClaims.RevokeSelf
		var writes []clientKeyWrite
		existing := ledger.states[successorKid]
		resumed := existing != nil && existing.record != nil && existing.record.RegisteredByKid == parentKid
		if !resumed {
			if refusal := rotationAllowed(ledger, parentKid, now); refusal != nil {
				return nil, refusal
			}
			record := newClientKeyRecord(tenant, parent.record.ClientID, jwk, scopes, clientKeySourceKey, "clientkey:"+parentKid)
			record.RegisteredByKid = parentKid
			registration, refusal := decideRegistration(ledger, record)
			if refusal != nil {
				return nil, refusal
			}
			writes = append(writes, registration...)
		}
		if revokeSelf && !parent.revoked {
			revokedKid = parentKid
			writes = append(writes, clientKeyWrite{eventType: clientKeyRevoked, kid: parentKid, payload: clientKeyRevocation{
				Kid: parentKid, RevokedAt: time.Now().UTC().Format(time.RFC3339), RevokedBy: "clientkey:" + parentKid, Source: clientKeySourceKey}})
		}
		// The proof is spent even when nothing is left to write, so replaying a
		// request that already landed answers proof_replayed.
		if !claimed {
			if refusal := checkClientKeyBudget(ledger, clientKeySourceKey, writes); len(writes) > 0 && refusal != nil {
				return nil, refusal
			}
			if err := cp.claimProofJTI(c.Request.Context(), tenant, parentKid, parentClaims.JTI); err != nil {
				return nil, err
			}
			claimed = true
		}
		return writes, nil
	})
	if err != nil {
		clientKeyWriteFailure(c, err)
		return
	}
	for _, write := range writes {
		logClientKeyWrite(map[bool]string{true: "revoked", false: "registered"}[write.revocation()], tenant, write.kid, "clientkey:"+parentKid)
	}
	answer := gin.H{"kid": successorKid, "tenant_id": tenant, "client_id": clientID, "registered_by_kid": parentKid, "source": clientKeySourceKey}
	if revokedKid != "" {
		answer["revoked_kid"] = revokedKid
	}
	c.JSON(http.StatusCreated, answer)
}

// rotationAllowed applies ADR-022's lineage rules to a parent.
func rotationAllowed(ledger *clientKeyLedger, parentKid string, now time.Time) *clientKeyRefusalError {
	parent := ledger.states[parentKid]
	switch {
	case !parent.usable():
		return refuseClientKey(http.StatusForbidden, "own_key_only", "the signing key is revoked")
	case parent.record.Source == clientKeySourceJWKS:
		return refuseClientKey(http.StatusConflict, "parent_is_jwks", "a key from a JWKS rotates by changing the JWKS")
	case now.Sub(parent.registeredAt) < clientKeyRotationMinAge:
		return refuseClientKey(http.StatusTooManyRequests, "rotation_too_soon", "a key must be an hour old before it registers a successor")
	}
	for kid, state := range ledger.states {
		if state.usable() && state.record.RegisteredByKid == parentKid && kid != parentKid {
			return refuseClientKey(http.StatusConflict, "successor_exists", "this key already has an active successor")
		}
	}
	if grand := parent.record.RegisteredByKid; grand != "" {
		if state := ledger.states[grand]; state != nil && !state.revoked {
			return refuseClientKey(http.StatusConflict, "lineage_active", "revoke this key's parent before it registers a successor")
		}
	}
	return nil
}

func (cp *ControlPlane) selfRevokeClientKey(c *gin.Context, claims *Claims) {
	tenant, callerKid, ok := callerKey(c, claims)
	if !ok {
		return
	}
	kid := c.Param("kid")
	if kid != callerKid {
		c.JSON(http.StatusForbidden, gin.H{"error": "own_key_only", "message": "a client key may revoke only itself"})
		return
	}
	proof := c.GetHeader(clientKeyProofHeader)
	if proof == "" {
		clientKeyWriteFailure(c, invalidProof("self-revocation needs an "+clientKeyProofHeader+" proof"))
		return
	}
	a := cp.authClient
	audience := a.assertionAudience + revocationProofAudienceSuffix
	claimed, wasRevoked := false, false
	var revokedAt string
	_, err := a.writeClientKeyEvents(c.Request.Context(), tenant, clientKeySourceKey, func(ledger *clientKeyLedger) ([]clientKeyWrite, error) {
		state := ledger.states[kid]
		if state == nil || state.record == nil || state.invalid {
			return nil, refuseClientKey(http.StatusForbidden, "own_key_only", "the signing key is not registered on this tenant")
		}
		proofClaims, refusal := verifyClientKeyProof(proof, state.key, kid, audience, a.asserted.now())
		if refusal != nil {
			return nil, refusal
		}
		if proofClaims.Issuer != state.record.ClientID || proofClaims.Subject != tenant || proofClaims.Kid != kid {
			return nil, invalidProof("revocation proof must name this client, tenant and kid")
		}
		if state.revoked {
			if !claimed {
				wasRevoked = true
			}
			revokedAt = state.revocation.RevokedAt
			return nil, nil
		}
		revokedAt = time.Now().UTC().Format(time.RFC3339)
		writes := []clientKeyWrite{{eventType: clientKeyRevoked, kid: kid, payload: clientKeyRevocation{
			Kid: kid, RevokedAt: revokedAt, RevokedBy: "clientkey:" + kid, Source: clientKeySourceKey}}}
		if !claimed {
			if refusal := checkClientKeyBudget(ledger, clientKeySourceKey, writes); refusal != nil {
				return nil, refusal
			}
			if err := cp.claimProofJTI(c.Request.Context(), tenant, kid, proofClaims.JTI); err != nil {
				return nil, err
			}
			claimed = true
		}
		return writes, nil
	})
	if err != nil {
		clientKeyWriteFailure(c, err)
		return
	}
	answer := gin.H{"kid": kid, "tenant_id": tenant, "revoked_at": revokedAt, "cascaded": []string{}}
	if wasRevoked {
		answer["already_revoked"] = true
	} else {
		logClientKeyWrite("revoked", tenant, kid, "clientkey:"+kid)
	}
	c.JSON(http.StatusOK, answer)
}
