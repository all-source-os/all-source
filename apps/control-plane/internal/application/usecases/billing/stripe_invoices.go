package billing

import (
	"context"
	"fmt"

	"github.com/allsource/control-plane/internal/domain/entities"
	"github.com/allsource/control-plane/internal/domain/repositories"
	"github.com/allsource/control-plane/internal/infrastructure/clients"
)

// StripeInvoiceReader preserves provider cursors and invoice currencies.
type StripeInvoiceReader interface {
	Invoices(context.Context, string) (*clients.StripeInvoicePage, error)
}

// StripeInvoicesUseCase records administrator access to invoice data.
type StripeInvoicesUseCase struct {
	reader StripeInvoiceReader
	audit  repositories.AuditRepository
}

// NewStripeInvoicesUseCase requires an audit repository for financial data access.
func NewStripeInvoicesUseCase(reader StripeInvoiceReader, audit repositories.AuditRepository) *StripeInvoicesUseCase {
	return &StripeInvoicesUseCase{reader: reader, audit: audit}
}

// Execute fails when the invoice read or its audit record cannot be completed.
func (uc *StripeInvoicesUseCase) Execute(ctx context.Context, after, adminID string) (*clients.StripeInvoicePage, error) {
	page, err := uc.reader.Invoices(ctx, after)
	if err != nil {
		return nil, err
	}
	event, err := entities.NewAuditEvent("admin.billing.stripe_invoices.list", "list", "GET", "/api/v1/admin/billing/stripe-invoices")
	if err != nil {
		return nil, fmt.Errorf("create audit event: %w", err)
	}
	event.WithUser(adminID, "").WithResource("invoices", "")
	if err := uc.audit.Log(event); err != nil {
		return nil, fmt.Errorf("record audit event: %w", err)
	}
	return page, nil
}
