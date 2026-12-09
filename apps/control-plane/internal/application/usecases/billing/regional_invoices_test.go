package billing

import (
	"context"
	"testing"

	"github.com/allsource/control-plane/internal/application/dto"
	"github.com/allsource/control-plane/internal/infrastructure/clients"
	"github.com/allsource/control-plane/internal/infrastructure/persistence"
)

type invoiceStoreStub struct {
	clients.LemonSqueezyClient
	id        string
	currency  string
	requested string
}

func (s *invoiceStoreStub) GetStoreID() string                               { return s.id }
func (s *invoiceStoreStub) GetStoreCurrency(context.Context) (string, error) { return s.currency, nil }
func (s *invoiceStoreStub) ListInvoices(_ context.Context, id string, page int, _ string) (*clients.InvoiceListResponse, error) {
	s.requested = id
	return &clients.InvoiceListResponse{Page: page}, nil
}

func TestInvoiceListSelectsRegionalStore(t *testing.T) {
	gbp := &invoiceStoreStub{id: "1", currency: "GBP"}
	eur := &invoiceStoreStub{id: "2", currency: "EUR"}
	uc := NewAdminListInvoicesUseCase(persistence.NewMemoryTenantRepository(), persistence.NewMemoryAuditRepository(), gbp).WithRegionalStores(clients.RegionalStores{"GBP": gbp, "EUR": eur})
	_, err := uc.Execute(context.Background(), dto.AdminInvoiceListRequest{Currency: "EUR"}, "admin")
	if err != nil || eur.requested != "2" || gbp.requested != "" {
		t.Fatalf("err=%v GBP=%s EUR=%s", err, gbp.requested, eur.requested)
	}
}
