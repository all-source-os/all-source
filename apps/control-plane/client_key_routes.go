package main

import (
	"net/http"
	"strings"

	"github.com/gin-gonic/gin"
)

// clientKeySelfScope is granted only to a client assertion, and only on the
// two routes a key may call for itself (ADR-022 §2). Managed keys never hold it.
const clientKeySelfScope = "client_keys:self"

// clientKeyRoute reports which client-key route template a path matches,
// segment by segment, so a tenant id that happens to contain "client-key" is
// never mistaken for one. kind is "keys", "key", "source" or "sync".
func clientKeyRoute(path string) (kind string, ok bool) {
	segments := strings.Split(strings.TrimPrefix(path, "/api/v1/"), "/")
	if !strings.HasPrefix(path, "/api/v1/") {
		return "", false
	}
	if len(segments) > 0 && segments[0] == roleAdmin {
		segments = segments[1:]
	}
	if len(segments) < 3 || segments[0] != "tenants" || segments[1] == "" {
		return "", false
	}
	switch {
	case len(segments) == 3 && segments[2] == "client-keys":
		return "keys", true
	case len(segments) == 4 && segments[2] == "client-keys" && segments[3] != "":
		return "key", true
	case len(segments) == 3 && segments[2] == "client-key-source":
		return "source", true
	case len(segments) == 4 && segments[2] == "client-key-source" && segments[3] == "sync":
		return "sync", true
	}
	return "", false
}

// clientKeySelfRoute is POST /api/v1/tenants/{id}/client-keys or
// DELETE /api/v1/tenants/{id}/client-keys/{kid}, outside the admin group.
func clientKeySelfRoute(method, path string) bool {
	if strings.HasPrefix(path, "/api/v1/admin/") {
		return false
	}
	kind, ok := clientKeyRoute(path)
	return ok && ((kind == "keys" && method == http.MethodPost) || (kind == "key" && method == http.MethodDelete))
}

// assertionKid is the kid that signed the request's verified client assertion.
func assertionKid(c *gin.Context) (string, bool) {
	value, ok := c.Get("auth_assertion_kid")
	kid, isString := value.(string)
	return kid, ok && isString && kid != ""
}
