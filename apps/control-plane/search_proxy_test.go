package main

import (
	"bytes"
	"context"
	"encoding/json"
	"io"
	"net/http"
	"net/http/httptest"
	"strings"
	"sync/atomic"
	"testing"

	"github.com/gin-gonic/gin"

	"github.com/allsource/control-plane/internal/application/usecases"
	"github.com/allsource/control-plane/internal/domain/entities"
)

type searchCore struct {
	backend    *fakeBackend
	increments atomic.Int64
	searches   atomic.Int64
}

// newSearchCore answers every search with status and headers, and counts
// durable query-usage increments separately from searches.
func newSearchCore(t *testing.T, status int, headers map[string]string) (core *searchCore, baseURL string) {
	t.Helper()
	core = &searchCore{backend: &fakeBackend{}}
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if strings.HasSuffix(r.URL.Path, "/usage/increment") {
			core.increments.Add(1)
			w.Header().Set("Content-Type", "application/json")
			_, _ = w.Write([]byte(`{"type":"queries","used":1}`)) //nolint:errcheck // test response
			return
		}
		core.searches.Add(1)
		body, _ := io.ReadAll(r.Body) //nolint:errcheck // test reader
		core.backend.method = r.Method
		core.backend.path = r.URL.Path
		core.backend.query = r.URL.Query()
		core.backend.auth = r.Header.Get("Authorization")
		core.backend.body = body
		for name, value := range headers {
			w.Header().Set(name, value)
		}
		w.Header().Set("Content-Type", "application/json")
		w.WriteHeader(status)
		_, _ = w.Write([]byte(`{"results":[],"count":0}`)) //nolint:errcheck // test response
	}))
	t.Cleanup(server.Close)
	return core, server.URL
}

func searchTestRouter(cp *ControlPlane, role entities.Role) *gin.Engine {
	router := gin.New()
	router.Use(func(c *gin.Context) {
		c.Set("auth", &AuthContext{UserID: "user-searcher", TenantID: "search-tenant", Role: role})
		c.Set("auth_tenant_id", "search-tenant")
		c.Set("auth_user_id", "user-searcher")
		c.Set("auth_role", role)
		c.Next()
	})
	cp.registerSearchRoutes(router.Group("/api/v1"))
	return router
}

func serveSearch(router *gin.Engine, method, target, body string) *httptest.ResponseRecorder {
	var reader io.Reader = http.NoBody
	if body != "" {
		reader = strings.NewReader(body)
	}
	request := httptest.NewRequestWithContext(context.Background(), method, target, reader)
	request.Header.Set("Authorization", "Bearer ask_caller_key")
	response := httptest.NewRecorder()
	router.ServeHTTP(response, request)
	return response
}

func TestSearchSemanticForcesTheAuthenticatedTenant(t *testing.T) {
	core, url := newSearchCore(t, http.StatusOK, nil)
	cp := newTestCP(t, url, url)

	response := serveSearch(searchTestRouter(cp, entities.RoleDeveloper), http.MethodGet, "/api/v1/search/semantic?query=refund&limit=5&tenant_id=spoof", "")
	cp.queryMeter.flush(t.Context())

	if response.Code != http.StatusOK {
		t.Fatalf("status=%d body=%s", response.Code, response.Body.String())
	}
	got := core.backend
	if got.method != http.MethodGet || got.path != "/api/v1/search/semantic" {
		t.Errorf("upstream: %s %s", got.method, got.path)
	}
	if got.query.Get("tenant_id") != "search-tenant" {
		t.Errorf("tenant_id=%q, want search-tenant", got.query.Get("tenant_id"))
	}
	if got.query.Get("query") != "refund" || got.query.Get("limit") != "5" {
		t.Errorf("caller parameters not forwarded: %v", got.query)
	}
	if got.auth != "Bearer test-token:user-searcher:search-tenant:developer" {
		t.Errorf("upstream auth=%q, want the delegation JWT and never the caller key", got.auth)
	}
}

func TestSearchHybridForcesTheAuthenticatedTenantInTheBody(t *testing.T) {
	core, url := newSearchCore(t, http.StatusOK, nil)
	cp := newTestCP(t, url, url)

	response := serveSearch(searchTestRouter(cp, entities.RoleDeveloper), http.MethodPost, "/api/v1/search/hybrid?tenant_id=spoof",
		`{"query":"refund","tenant_id":"spoof","limit":7}`)
	cp.queryMeter.flush(t.Context())

	if response.Code != http.StatusOK {
		t.Fatalf("status=%d body=%s", response.Code, response.Body.String())
	}
	got := core.backend
	if got.method != http.MethodPost || got.path != "/api/v1/search/hybrid" {
		t.Errorf("upstream: %s %s", got.method, got.path)
	}
	var body map[string]any
	if err := json.Unmarshal(got.body, &body); err != nil {
		t.Fatalf("upstream body: %v (%s)", err, got.body)
	}
	if body["tenant_id"] != "search-tenant" || body["query"] != "refund" || body["limit"] != float64(7) {
		t.Errorf("upstream body=%v", body)
	}
	if tenant := got.query.Get("tenant_id"); tenant != "" && tenant != "search-tenant" {
		t.Errorf("caller query tenant_id forwarded: %q", tenant)
	}
	if got.auth != "Bearer test-token:user-searcher:search-tenant:developer" {
		t.Errorf("upstream auth=%q, want the delegation JWT and never the caller key", got.auth)
	}
}

func TestSearchHybridRejectsABodyThatIsNotAnObject(t *testing.T) {
	core, url := newSearchCore(t, http.StatusOK, nil)
	cp := newTestCP(t, url, url)

	for _, body := range []string{`[1,2]`, `not json`} {
		response := serveSearch(searchTestRouter(cp, entities.RoleDeveloper), http.MethodPost, "/api/v1/search/hybrid", body)
		if response.Code != http.StatusBadRequest {
			t.Errorf("%s: status=%d, want 400", body, response.Code)
		}
	}
	if core.searches.Load() != 0 {
		t.Errorf("Core received %d searches for invalid bodies", core.searches.Load())
	}
}

func TestSearchCopiesBackRetryAndSearchHeaders(t *testing.T) {
	headers := map[string]string{
		"Retry-After":                 "2",
		"X-Allsource-Search-Partial":  "true",
		"X-Allsource-Search-Mode":     "keyword",
		"X-Allsource-Unlisted-Header": "dropped",
	}
	for _, tc := range []struct {
		name, method, target, body string
	}{
		{"semantic", http.MethodGet, "/api/v1/search/semantic?query=refund", ""},
		{"hybrid", http.MethodPost, "/api/v1/search/hybrid", `{"query":"refund"}`},
	} {
		t.Run(tc.name, func(t *testing.T) {
			_, url := newSearchCore(t, http.StatusOK, headers)
			cp := newTestCP(t, url, url)
			response := serveSearch(searchTestRouter(cp, entities.RoleDeveloper), tc.method, tc.target, tc.body)
			cp.queryMeter.flush(t.Context())
			for _, name := range []string{"Retry-After", "X-Allsource-Search-Partial", "X-Allsource-Search-Mode"} {
				if got := response.Header().Get(name); got != headers[name] {
					t.Errorf("%s=%q, want %q", name, got, headers[name])
				}
			}
			if got := response.Header().Get("X-Allsource-Unlisted-Header"); got != "" {
				t.Errorf("unlisted header copied: %q", got)
			}
		})
	}
}

func TestSearchIndexBuildingPassesThroughWithRetryAfter(t *testing.T) {
	_, url := newSearchCore(t, http.StatusServiceUnavailable, map[string]string{"Retry-After": "2"})
	cp := newTestCP(t, url, url)

	response := serveSearch(searchTestRouter(cp, entities.RoleDeveloper), http.MethodGet, "/api/v1/search/semantic?query=refund", "")

	if response.Code != http.StatusServiceUnavailable || response.Header().Get("Retry-After") != "2" {
		t.Fatalf("status=%d Retry-After=%q", response.Code, response.Header().Get("Retry-After"))
	}
}

func TestSearchRecordsQueryUsageOnlyOnSuccess(t *testing.T) {
	for _, tc := range []struct {
		name       string
		upstream   int
		increments int64
	}{
		{"ok", http.StatusOK, 1},
		{"bad input", http.StatusBadRequest, 0},
		{"tenant mismatch", http.StatusBadRequest, 0},
		{"index building", http.StatusServiceUnavailable, 0},
	} {
		for _, route := range []struct{ method, target, body string }{
			{http.MethodGet, "/api/v1/search/semantic?query=refund", ""},
			{http.MethodPost, "/api/v1/search/hybrid", `{"query":"refund"}`},
		} {
			t.Run(tc.name+" "+route.method, func(t *testing.T) {
				core, url := newSearchCore(t, tc.upstream, nil)
				cp := newTestCP(t, url, url)
				response := serveSearch(searchTestRouter(cp, entities.RoleDeveloper), route.method, route.target, route.body)
				cp.queryMeter.flush(t.Context())
				if response.Code != tc.upstream {
					t.Fatalf("status=%d, want %d", response.Code, tc.upstream)
				}
				if got := core.increments.Load(); got != tc.increments {
					t.Errorf("query-usage increments=%d, want %d", got, tc.increments)
				}
			})
		}
	}
}

func TestSearchHybridRefusesBodiesOver16KiB(t *testing.T) {
	core, url := newSearchCore(t, http.StatusOK, nil)
	cp := newTestCP(t, url, url)
	router := searchTestRouter(cp, entities.RoleDeveloper)
	oversized := `{"query":"` + strings.Repeat("a", 16*1024) + `"}`

	response := serveSearch(router, http.MethodPost, "/api/v1/search/hybrid", oversized)
	if response.Code != http.StatusRequestEntityTooLarge {
		t.Errorf("declared length: status=%d, want 413", response.Code)
	}

	// A chunked body carries no Content-Length; the body reader enforces the cap.
	request := httptest.NewRequestWithContext(context.Background(), http.MethodPost, "/api/v1/search/hybrid", io.MultiReader(bytes.NewReader([]byte(oversized))))
	request.ContentLength = -1
	chunked := httptest.NewRecorder()
	router.ServeHTTP(chunked, request)
	if chunked.Code != http.StatusRequestEntityTooLarge {
		t.Errorf("chunked: status=%d, want 413", chunked.Code)
	}

	if core.searches.Load() != 0 {
		t.Errorf("Core received %d oversized searches", core.searches.Load())
	}
}

func TestSearchRequiresReadPermission(t *testing.T) {
	core, url := newSearchCore(t, http.StatusOK, nil)
	cp := newTestCP(t, url, url)
	router := searchTestRouter(cp, entities.Role("no-permissions"))

	for _, route := range []struct{ method, target, body string }{
		{http.MethodGet, "/api/v1/search/semantic?query=refund", ""},
		{http.MethodPost, "/api/v1/search/hybrid", `{"query":"refund"}`},
	} {
		if response := serveSearch(router, route.method, route.target, route.body); response.Code != http.StatusForbidden {
			t.Errorf("%s %s: status=%d, want 403", route.method, route.target, response.Code)
		}
	}
	if core.searches.Load() != 0 {
		t.Errorf("Core received %d searches without read permission", core.searches.Load())
	}
}

func TestSearchViewAsRefusesHybridAndAllowsSemantic(t *testing.T) {
	const secret = "search-view-as-secret"
	auth := NewAuthClient(secret, "")
	token, err := auth.SignViewAsJWT("admin-7", "t-77")
	if err != nil {
		t.Fatalf("mint view-as token: %v", err)
	}
	core, url := newSearchCore(t, http.StatusOK, nil)
	cp := newTestCP(t, url, url)
	audit := &refusalFakeCore{}
	router := gin.New()
	router.Use(AuthMiddleware(auth))
	router.Use(ViewAsWriteRefusal(usecases.NewViewAsAuditor(audit).RecordWriteRefused))
	cp.registerSearchRoutes(router.Group("/api/v1"))

	send := func(method, target, body string) *httptest.ResponseRecorder {
		var reader io.Reader = http.NoBody
		if body != "" {
			reader = strings.NewReader(body)
		}
		request := httptest.NewRequestWithContext(context.Background(), method, target, reader)
		request.Header.Set("Authorization", "Bearer "+token)
		response := httptest.NewRecorder()
		router.ServeHTTP(response, request)
		return response
	}

	if response := send(http.MethodPost, "/api/v1/search/hybrid", `{"query":"refund"}`); response.Code != http.StatusForbidden {
		t.Fatalf("view-as hybrid: status=%d, want 403 (%s)", response.Code, response.Body.String())
	}
	if core.searches.Load() != 0 {
		t.Fatalf("view-as hybrid reached Core")
	}
	refused := false
	for _, event := range audit.ingested {
		if event.EventType == usecases.ViewAsWriteRefusedEventType && event.EntityID == "viewas:t-77" {
			refused = true
		}
	}
	if !refused {
		t.Errorf("no admin.viewas.write_refused event: %+v", audit.ingested)
	}

	response := send(http.MethodGet, "/api/v1/search/semantic?query=refund", "")
	cp.queryMeter.flush(t.Context())
	if response.Code != http.StatusOK {
		t.Fatalf("view-as semantic: status=%d, want 200 (%s)", response.Code, response.Body.String())
	}
	if core.backend.query.Get("tenant_id") != "t-77" {
		t.Errorf("view-as semantic tenant_id=%q, want t-77", core.backend.query.Get("tenant_id"))
	}
}

func TestSearchDebitsEgressLikeOtherReads(t *testing.T) {
	for _, route := range []struct{ method, target string }{
		{http.MethodGet, "/api/v1/search/semantic?query=refund"},
		{http.MethodPost, "/api/v1/search/hybrid"},
	} {
		request := httptest.NewRequestWithContext(context.Background(), route.method, route.target, http.NoBody)
		if !billableEgressRequest(request) {
			t.Errorf("%s %s is not billable egress", route.method, route.target)
		}
	}
}
