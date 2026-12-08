package main

import (
	"encoding/json"
	"errors"
	"io"
	"log"
	"net/http"
	"strings"
	"time"

	"github.com/gin-gonic/gin"
	"github.com/google/uuid"

	"github.com/allsource/control-plane/internal/domain"
	"github.com/allsource/control-plane/internal/domain/entities"
)

const managedKeyNameLimit = 200
const managedKeyReasonLimit = 500

// The only path to a working key for a tenant whose owner cannot sign in to the dashboard.
func registerManagedKeyRoutes(admin *gin.RouterGroup, a *AuthClient, tenantExists func(string) error) {
	admin.POST("/tenants/:id/api-keys", MaxBodySize(16*1024), func(c *gin.Context) { a.issueManagedKeyHandler(c, tenantExists) })
	admin.DELETE("/tenants/:id/api-keys/:key_id", a.revokeManagedKeyHandler)
}

func (a *AuthClient) revokeManagedKeyHandler(c *gin.Context) {
	operator, ok := clientKeyOperator(c)
	if !ok {
		return
	}
	tenant, ok := clientKeyTenant(c)
	if !ok {
		return
	}
	keyID := c.Param("key_id")
	if _, err := uuid.Parse(keyID); err != nil {
		c.JSON(http.StatusBadRequest, gin.H{"error": "invalid_key_id", "message": "key_id must be the uuid returned when the key was issued"})
		return
	}
	_, err := a.managedKey(c.Request.Context(), &Claims{UserID: keyID, TenantID: tenant})
	switch {
	case errors.Is(err, errRevokedAPIKey):
		c.JSON(http.StatusOK, gin.H{"tenant_id": tenant, "key_id": keyID, "already_revoked": true})
		return
	case err != nil && denialReason(err) == denialUnregistered:
		c.JSON(http.StatusNotFound, gin.H{"error": "not_found", "message": "no managed key with this id on this tenant"})
		return
	case err != nil && denialReason(err) != denialExpired:
		clientKeyAuthorityFailure(c, err)
		return
	}
	revokedAt := time.Now().UTC().Format(time.RFC3339)
	if err := a.appendLifecycleEvent(c.Request.Context(), tenant, "apikey:"+tenant, "apikey.revoked",
		map[string]any{"key_id": keyID, "revoked_at": revokedAt, "revoked_by": operator}); err != nil {
		clientKeyAuthorityFailure(c, err)
		return
	}
	log.Printf("managed API key revoked: tenant=%s key_id=%s by=%s", tenant, keyID, operator) //nolint:gosec // G706: tenant is validated, key id parsed as a uuid, operator comes from a verified admin token.
	c.JSON(http.StatusOK, gin.H{"tenant_id": tenant, "key_id": keyID, "revoked_at": revokedAt})
}

func (a *AuthClient) issueManagedKeyHandler(c *gin.Context, tenantExists func(string) error) {
	operator, ok := clientKeyOperator(c)
	if !ok {
		return
	}
	tenant, ok := clientKeyTenant(c)
	if !ok {
		return
	}
	var request struct {
		Name   string `json:"name"`
		Reason string `json:"reason"`
	}
	decoder := json.NewDecoder(c.Request.Body)
	decoder.DisallowUnknownFields()
	if decoder.Decode(&request) != nil || decoder.Decode(new(any)) != io.EOF {
		c.JSON(http.StatusBadRequest, gin.H{"error": "invalid_request", "message": "body must be {name, reason}"})
		return
	}
	request.Name = strings.TrimSpace(request.Name)
	request.Reason = strings.TrimSpace(request.Reason)
	if request.Name == "" || len(request.Name) > managedKeyNameLimit || request.Reason == "" || len(request.Reason) > managedKeyReasonLimit {
		c.JSON(http.StatusBadRequest, gin.H{"error": "invalid_request", "message": "name (1-200 characters) and reason (1-500 characters) are required"})
		return
	}
	if err := tenantExists(tenant); err != nil {
		if errors.Is(err, domain.ErrTenantNotFound) {
			c.JSON(http.StatusNotFound, gin.H{"error": "tenant_not_found", "message": "no tenant with this id"})
			return
		}
		c.Header("Retry-After", "5")
		c.JSON(http.StatusServiceUnavailable, gin.H{"error": "tenant_lookup_unavailable", "message": "tenant lookup failed; retry shortly"})
		return
	}
	issued, err := a.issueManagedAPIKey(c.Request.Context(), tenant, request.Name, entities.RoleDeveloper,
		map[string]any{"created_by": operator, "issue_reason": request.Reason})
	if err != nil {
		c.Header("Retry-After", "5")
		c.JSON(http.StatusServiceUnavailable, gin.H{"error": "authority_unavailable", "message": "the key was not registered and no key was issued; retry shortly"})
		return
	}
	log.Printf("managed API key issued: tenant=%s key_id=%s by=%s", tenant, issued.id, operator) //nolint:gosec // G706: tenant is validated, key id is a fresh uuid, operator comes from a verified admin token.
	c.Header("Cache-Control", "no-store")
	c.JSON(http.StatusCreated, gin.H{"tenant_id": tenant, "key_id": issued.id, "api_key": issued.secret, "name": request.Name,
		"role": entities.RoleDeveloper, "scopes": issued.scopes, "expires_at": issued.expires.Format(time.RFC3339),
		"message": "This is the only time the key is shown. Store it now."})
}
