package http

import (
	"context"
	"encoding/json"
	"errors"

	"github.com/allsource/control-plane/internal/application/usecases"
)

// WithEgressPrepaid must be set only when Stripe pack checkout is configured: a nil
// egress skips pack events, and a configured one fails closed on any unverified session.
func (h *StripeWebhookHandler) WithEgressPrepaid(egress *usecases.EgressPrepaid) *StripeWebhookHandler {
	h.egress = egress
	return h
}

func (h *StripeWebhookHandler) creditEgressCheckout(ctx context.Context, sessionID string) error {
	if h.egress == nil {
		return nil
	}
	err := h.egress.ProcessStripeCheckout(ctx, sessionID)
	if errors.Is(err, usecases.ErrNotEgressCheckout) || errors.Is(err, usecases.ErrPaymentPending) {
		return nil
	}
	return err
}

// clawbackEgressCharge takes back the pro-rata share of a pack on a refund (charge.refunded),
// the whole remaining pack while a dispute is open (charge.dispute.created), and restores it
// when a dispute is won (charge.dispute.closed).
// https://docs.stripe.com/api/charges/object https://docs.stripe.com/api/disputes/object
func (h *StripeWebhookHandler) clawbackEgressCharge(ctx context.Context, eventType string, body []byte) error {
	if h.egress == nil {
		return nil
	}
	var event struct {
		Data struct {
			Object struct {
				ID             string `json:"id"`
				PaymentIntent  string `json:"payment_intent"`
				AmountCaptured int64  `json:"amount_captured"`
				AmountRefunded int64  `json:"amount_refunded"`
				Status         string `json:"status"`
			} `json:"object"`
		} `json:"data"`
	}
	if err := json.Unmarshal(body, &event); err != nil {
		return err
	}
	obj := event.Data.Object
	if obj.PaymentIntent == "" {
		return nil
	}
	var err error
	switch eventType {
	case "charge.refunded":
		err = h.egress.ProcessStripeCharge(ctx, obj.PaymentIntent, obj.AmountCaptured, obj.AmountRefunded)
	case "charge.dispute.created":
		err = h.egress.ProcessStripeDisputeOpened(ctx, obj.PaymentIntent, obj.ID)
	case "charge.dispute.closed":
		err = h.egress.ProcessStripeDisputeClosed(ctx, obj.PaymentIntent, obj.ID, obj.Status)
	}
	if errors.Is(err, usecases.ErrNotEgressCheckout) {
		return nil
	}
	return err
}
