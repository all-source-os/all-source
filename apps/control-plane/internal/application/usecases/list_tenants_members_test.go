package usecases

import (
	"context"
	"encoding/json"
	"errors"
	"reflect"
	"strings"
	"testing"

	"github.com/allsource/control-plane/internal/application/dto"
	"github.com/allsource/control-plane/internal/domain/entities"
	"github.com/allsource/control-plane/internal/domain/repositories"
	"github.com/allsource/control-plane/internal/infrastructure/clients"
)

type memberCountCore struct {
	clients.CoreClient
	value any
}

func (m memberCountCore) GetConfig(_ context.Context, key string) (*clients.ConfigEntryResponse, error) {
	return &clients.ConfigEntryResponse{Key: key, Value: m.value}, nil
}

func TestMemberCountsSupportAtomicTeamState(t *testing.T) {
	members := []any{map[string]any{"user_id": "one"}, map[string]any{"user_id": "two"}}
	for _, value := range []any{members, map[string]any{"schema_version": 2, "members": members, "invitations": map[string]any{}}} {
		count, ok := memberCountFromCore(t.Context(), memberCountCore{value: value}, "team")
		if !ok || count != 2 {
			t.Fatal("admin member count lost existing team records")
		}
	}
	if _, ok := memberCountFromCore(t.Context(), memberCountCore{value: map[string]any{"schema_version": 3, "members": members}}, "team"); ok {
		t.Fatal("accepted unknown team state")
	}
}

func (m memberCountCore) GetTenantStats(context.Context, string) (*clients.TenantStatsResponse, error) {
	return nil, errors.New("no stats")
}

type detailTenants struct {
	repositories.TenantRepository
}

func (detailTenants) FindByID(id string) (*entities.Tenant, error) {
	return &entities.Tenant{ID: id, Metadata: map[string]any{"member_count": 7.0}}, nil
}

func TestAdminTenantDetailListsTheMembersItCounts(t *testing.T) {
	owner := map[string]any{"user_id": "oauth:google:owner", "email": "owner@example.test", "name": "Owner", "role": "admin", "joined_at": "2026-12-12T00:00:00Z"}
	for _, value := range []any{[]any{owner}, map[string]any{"schema_version": 2, "members": []any{owner}, "invitations": map[string]any{}}} {
		detail, err := NewGetAdminTenantDetailUseCase(detailTenants{}, memberCountCore{value: value}).Execute(t.Context(), "tenant")
		if err != nil {
			t.Fatal(err)
		}
		want := []dto.AdminTenantMember{{ID: "oauth:google:owner", Email: "owner@example.test", Name: "Owner", Role: "admin", JoinedAt: "2026-12-12T00:00:00Z"}}
		if detail.MemberCount != 1 || !reflect.DeepEqual(detail.Members, want) {
			t.Fatalf("members %+v, count %d", detail.Members, detail.MemberCount)
		}
	}
	detail, err := NewGetAdminTenantDetailUseCase(detailTenants{}, memberCountCore{value: nil}).Execute(t.Context(), "tenant")
	if err != nil {
		t.Fatal(err)
	}
	body, err := json.Marshal(detail)
	if err != nil {
		t.Fatal(err)
	}
	if detail.MemberCount != 0 || !strings.Contains(string(body), `"members":[]`) {
		t.Fatalf("an unset team must answer an empty list, not null: %s", body)
	}
}
