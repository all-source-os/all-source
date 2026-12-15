package allsource

import (
	"context"
	"errors"
	"fmt"
	"net/http"
	"strconv"
	"strings"
	"testing"
)

func TestEventPaginatorStopsOnAShortPageWithoutHasMore(t *testing.T) {
	calls := 0
	srv, client := setupTestServer(func(w http.ResponseWriter, r *http.Request) {
		calls++
		offset, _ := strconv.Atoi(r.URL.Query().Get("offset"))
		if offset == 0 {
			_, _ = w.Write([]byte(`{"events":[{"id":"a"},{"id":"b"}],"count":2}`))
			return
		}
		_, _ = w.Write([]byte(`{"events":[{"id":"c"}],"count":1}`))
	})
	defer srv.Close()

	all, err := client.QueryPaged(QueryOptions{Limit: 2}).CollectAll(context.Background())
	if err != nil {
		t.Fatal(err)
	}
	if len(all) != 3 || calls != 2 {
		t.Fatalf("%d events over %d calls", len(all), calls)
	}
}

func TestEventPaginatorRefusesAServerThatIgnoresOffset(t *testing.T) {
	srv, client := setupTestServer(func(w http.ResponseWriter, r *http.Request) {
		_, _ = w.Write([]byte(`{"events":[{"id":"a"},{"id":"b"}],"count":2,"has_more":true}`))
	})
	defer srv.Close()

	p := client.QueryPaged(QueryOptions{Limit: 2})
	if _, err := p.NextPage(context.Background()); err != nil {
		t.Fatal(err)
	}
	_, err := p.NextPage(context.Background())
	var pe *ProtocolError
	if !errors.As(err, &pe) || !strings.Contains(pe.Message, "offset=2") {
		t.Fatalf("err %v", err)
	}
	if !p.Exhausted() {
		t.Fatal("paginator not exhausted after the protocol error")
	}
}

func TestEventPaginatorStartsAtTheGivenOffset(t *testing.T) {
	pages := &pagedEvents{total: 5}
	srv, client := setupTestServer(pages.ServeHTTP)
	defer srv.Close()

	p := client.QueryPaged(QueryOptions{Offset: 3})
	if p.PageSize() != DefaultPageSize {
		t.Fatalf("page size %d", p.PageSize())
	}
	page, err := p.NextPage(context.Background())
	if err != nil || len(page) != 2 || page[0].ID != "evt-3" {
		t.Fatalf("page %v, err %v", page, err)
	}
	if p.Offset() != 5 || !p.Exhausted() {
		t.Fatalf("offset %d exhausted %t", p.Offset(), p.Exhausted())
	}
	if page, err := p.NextPage(context.Background()); page != nil || err != nil {
		t.Fatalf("after exhaustion: %v %v", page, err)
	}
}

func entityPage(ids []string, hasMore bool) string {
	var rows []string
	for _, id := range ids {
		rows = append(rows, fmt.Sprintf(`{"entity_id":%q,"event_count":1,"last_event_type":"t","last_event_at":"t"}`, id))
	}
	return fmt.Sprintf(`{"entities":[%s],"total":3,"has_more":%t}`, strings.Join(rows, ","), hasMore)
}

func TestListEntitiesSendsItsParams(t *testing.T) {
	srv, client := setupTestServer(func(w http.ResponseWriter, r *http.Request) {
		if r.URL.Path != "/api/v1/entities" || r.URL.RawQuery != "event_type_prefix=auth.org.&limit=50&offset=100&order=asc" {
			t.Errorf("%s?%s", r.URL.Path, r.URL.RawQuery)
		}
		_, _ = w.Write([]byte(entityPage([]string{"a"}, false)))
	})
	defer srv.Close()

	resp, err := client.ListEntities(context.Background(), ListEntitiesOptions{EventTypePrefix: "auth.org.", Limit: 50, Offset: 100, Order: SortAsc})
	if err != nil {
		t.Fatal(err)
	}
	if resp.Total != 3 || resp.Entities[0].EntityID != "a" {
		t.Fatalf("%+v", resp)
	}
}

func TestEntityPaginatorWalksUntilHasMoreIsFalse(t *testing.T) {
	srv, client := setupTestServer(func(w http.ResponseWriter, r *http.Request) {
		if r.URL.Query().Get("offset") == "" {
			_, _ = w.Write([]byte(entityPage([]string{"a", "b"}, true)))
			return
		}
		_, _ = w.Write([]byte(entityPage([]string{"c"}, false)))
	})
	defer srv.Close()

	all, err := client.ListEntitiesPaged(ListEntitiesOptions{Limit: 2}).CollectAll(context.Background())
	if err != nil || len(all) != 3 {
		t.Fatalf("%v %v", all, err)
	}
}

func TestEntityPaginatorRefusesAServerThatIgnoresOffset(t *testing.T) {
	srv, client := setupTestServer(func(w http.ResponseWriter, r *http.Request) {
		_, _ = w.Write([]byte(entityPage([]string{"a", "b"}, true)))
	})
	defer srv.Close()

	_, err := client.ListEntitiesPaged(ListEntitiesOptions{Limit: 2}).CollectAll(context.Background())
	var pe *ProtocolError
	if !errors.As(err, &pe) || !strings.Contains(pe.Message, "entities") {
		t.Fatalf("err %v", err)
	}
}

func TestDetectDuplicates(t *testing.T) {
	srv, client := setupTestServer(func(w http.ResponseWriter, r *http.Request) {
		if r.URL.Path != "/api/v1/entities/duplicates" || r.URL.RawQuery != "event_type_prefix=user.&group_by=email&limit=10" {
			t.Errorf("%s?%s", r.URL.Path, r.URL.RawQuery)
		}
		_, _ = w.Write([]byte(`{"duplicates":[{"key":{"email":"a@x"},"entity_ids":["u1","u2"],"count":2}],"total":1,"has_more":false}`))
	})
	defer srv.Close()

	resp, err := client.DetectDuplicates(context.Background(), DetectDuplicatesOptions{EventTypePrefix: "user.", GroupBy: "email", Limit: 10})
	if err != nil {
		t.Fatal(err)
	}
	if resp.Total != 1 || resp.Duplicates[0].Count != 2 || len(resp.Duplicates[0].EntityIDs) != 2 {
		t.Fatalf("%+v", resp)
	}
}
