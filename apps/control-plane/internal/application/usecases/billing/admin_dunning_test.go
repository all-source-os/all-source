package billing

import (
	"testing"
	"time"

	"github.com/allsource/control-plane/internal/domain/entities"
	"github.com/allsource/control-plane/internal/infrastructure/persistence"
)

func TestAdminDunningListsFailedAndIncompleteSubscriptions(t *testing.T) {
	repo := persistence.NewMemoryTenantRepository()
	statuses := map[string]string{
		"tenant-incomplete": "incomplete",
		"tenant-past-due":   "past_due",
		"tenant-paused":     "paused",
		"tenant-active":     "active",
	}
	for id, status := range statuses {
		if err := repo.Save(&entities.Tenant{
			ID:        id,
			Name:      id,
			Status:    entities.TenantStatusActive,
			CreatedAt: time.Now(),
			UpdatedAt: time.Now(),
			Metadata: map[string]interface{}{
				"subscription": &entities.SubscriptionMetadata{Tier: "indie", Status: status, PaymentProvider: "stripe"},
			},
		}); err != nil {
			t.Fatal(err)
		}
	}

	result, err := NewAdminDunningUseCase(repo, persistence.NewMemoryAuditRepository()).Execute("admin")
	if err != nil {
		t.Fatal(err)
	}
	got := map[string]string{}
	for _, item := range result.Items {
		got[item.TenantID] = item.RetryStatus
	}
	want := map[string]string{
		"tenant-incomplete": "first_payment_failed",
		"tenant-past-due":   "pending_retry",
	}
	if len(got) != len(want) {
		t.Fatalf("listed %v, want %v", got, want)
	}
	for id, retry := range want {
		if got[id] != retry {
			t.Errorf("%s retry = %q, want %q", id, got[id], retry)
		}
	}
}
