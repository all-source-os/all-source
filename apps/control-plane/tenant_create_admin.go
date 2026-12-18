package main

import (
	"bytes"
	"encoding/json"
	"io"
	"net/http"

	"github.com/gin-gonic/gin"
)

// operatorCreateTenant is the tenant create handler behind the id rule every
// later operator route needs. The handler alone accepts any id up to 255
// bytes, and a tenant whose id fails teamTenantPattern cannot get an owner or
// a JWKS source once it exists.
func (cp *ControlPlane) operatorCreateTenant(c *gin.Context) {
	body, err := io.ReadAll(c.Request.Body)
	if err != nil {
		c.JSON(http.StatusBadRequest, gin.H{"error": "invalid_request", "message": "request body could not be read"})
		return
	}
	var request struct {
		ID string `json:"id"`
	}
	if json.Unmarshal(body, &request) != nil || !teamTenantPattern.MatchString(request.ID) {
		c.JSON(http.StatusBadRequest, gin.H{"error": "invalid_tenant", "message": "tenant id must be 1-128 characters: letters, digits, - and _, starting with a letter or digit"})
		return
	}
	body, err = withDefaultSubscription(body)
	if err != nil {
		c.JSON(http.StatusBadRequest, gin.H{"error": "invalid_request", "message": "metadata must be a JSON object"})
		return
	}
	c.Request.Body = io.NopCloser(bytes.NewReader(body))
	cp.container.TenantHandler.Create(c)
}

// withDefaultSubscription stamps metadata.subscription = free/active when the
// request carries none. Core grants egress only from that block, so without it
// an operator-created tenant cannot read. Free has no expiry; the trial sweep
// only touches tier "trial".
func withDefaultSubscription(body []byte) ([]byte, error) {
	var fields map[string]json.RawMessage
	if err := json.Unmarshal(body, &fields); err != nil {
		return nil, err
	}
	metadata := map[string]any{}
	if raw, ok := fields["metadata"]; ok && string(raw) != "null" {
		if err := json.Unmarshal(raw, &metadata); err != nil {
			return nil, err
		}
	}
	if _, ok := metadata["subscription"]; ok {
		return body, nil
	}
	metadata["subscription"] = map[string]any{"tier": "free", "status": "active"}
	raw, err := json.Marshal(metadata)
	if err != nil {
		return nil, err
	}
	fields["metadata"] = raw
	return json.Marshal(fields)
}
