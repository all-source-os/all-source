package http

import (
	"bytes"
	"context"
	"crypto/hmac"
	"crypto/sha256"
	"encoding/hex"
	"fmt"
	"net/http"
	"net/http/httptest"
	"testing"
	"time"

	"github.com/gin-gonic/gin"

	"github.com/allsource/control-plane/internal/application/usecases"
	"github.com/allsource/control-plane/internal/domain/entities"
	"github.com/allsource/control-plane/internal/infrastructure/clients"
	"github.com/allsource/control-plane/internal/infrastructure/persistence"
)

type packCoreFake struct {
	clients.CoreClient
	values map[string]any
	ledger []string
}

func (c *packCoreFake) SetConfig(_ context.Context, request clients.SetConfigRequest) error {
	c.values[request.Key] = request.Value
	return nil
}

func (c *packCoreFake) GetConfig(_ context.Context, key string) (*clients.ConfigEntryResponse, error) {
	value, ok := c.values[key]
	if !ok {
		return nil, clients.ErrConfigNotFound
	}
	return &clients.ConfigEntryResponse{Value: value}, nil
}

func (c *packCoreFake) ChangeEgress(_ context.Context, _ string, command map[string]any) error {
	c.ledger = append(c.ledger, fmt.Sprint(command["payment_id"]))
	return nil
}

type packStripeFake struct {
	nonce   string
	session clients.StripeCheckoutDetails
}

func (s *packStripeFake) OneTimePrice(context.Context, string, string) (int64, error) {
	return 1000, nil
}

func (s *packStripeFake) CreateCheckout(_ context.Context, request clients.StripeOneTimeCheckoutRequest) (*clients.StripeCheckoutSession, error) {
	s.nonce = request.Nonce
	return &clients.StripeCheckoutSession{ID: "cs_pack_1", URL: "https://checkout.stripe.test/pack"}, nil
}

func (s *packStripeFake) CheckoutSession(context.Context, string) (*clients.StripeCheckoutDetails, error) {
	session := s.session
	return &session, nil
}

func (s *packStripeFake) CheckoutSessionByPaymentIntent(context.Context, string) (*clients.StripeCheckoutDetails, error) {
	session := s.session
	return &session, nil
}

func paidPackSession(nonce string) clients.StripeCheckoutDetails {
	session := clients.StripeCheckoutDetails{
		ID: "cs_pack_1", Mode: "payment", PaymentStatus: "paid", Currency: "gbp", AmountSubtotal: 1000, AmountTotal: 1000,
		Metadata: map[string]string{"tenant_id": "owner", "egress_pack": "100gb", "egress_checkout": nonce},
	}
	session.LineItems.Data = append(session.LineItems.Data, struct {
		Quantity int64 `json:"quantity"`
		Price    struct {
			ID string `json:"id"`
		} `json:"price"`
	}{Quantity: 1})
	session.LineItems.Data[0].Price.ID = "price_gbp_100gb"
	return session
}

type packWebhookFixture struct {
	router *gin.Engine
	core   *packCoreFake
	stripe *packStripeFake
}

func newPackWebhookFixture(t *testing.T) packWebhookFixture {
	t.Helper()
	tenants := persistence.NewMemoryTenantRepository()
	owner := &entities.Tenant{ID: "owner", Name: "owner", Status: entities.TenantStatusActive, CreatedAt: time.Now(), UpdatedAt: time.Now(),
		Metadata: map[string]interface{}{"subscription": &entities.SubscriptionMetadata{SubscriptionID: "sub_1", PaymentProvider: "stripe"}}}
	if err := tenants.Save(owner); err != nil {
		t.Fatal(err)
	}
	core := &packCoreFake{values: map[string]any{}}
	stripe := &packStripeFake{}
	egress, err := usecases.NewEgressPrepaid(core, nil, "")
	if err != nil {
		t.Fatal(err)
	}
	egress, err = egress.WithStripe(usecases.StripePackConfig{Tenants: tenants, Provider: stripe, PricesJSON: `{"100gb":"price_gbp_100gb"}`, SuccessURL: "https://app.test/success", CancelURL: "https://app.test/cancel"})
	if err != nil {
		t.Fatal(err)
	}
	if _, err := egress.PackCheckout(context.Background(), "owner", "100gb"); err != nil {
		t.Fatal(err)
	}
	stripe.session = paidPackSession(stripe.nonce)
	handler := NewStripeWebhookHandler("secret", nil)
	handler.WithEgressPrepaid(egress)
	router := gin.New()
	router.POST("/webhook", handler.Handle)
	return packWebhookFixture{router: router, core: core, stripe: stripe}
}

func (f packWebhookFixture) post(t *testing.T, eventType, sessionID string) int {
	t.Helper()
	return f.postRaw(t, []byte(fmt.Sprintf(`{"id":"evt_1","type":%q,"data":{"object":{"id":%q}}}`, eventType, sessionID)))
}

func (f packWebhookFixture) postRaw(t *testing.T, body []byte) int {
	t.Helper()
	timestamp := fmt.Sprint(time.Now().Unix())
	mac := hmac.New(sha256.New, []byte("secret"))
	_, _ = mac.Write([]byte(timestamp + "."))
	_, _ = mac.Write(body)
	req := httptest.NewRequestWithContext(context.Background(), http.MethodPost, "/webhook", bytes.NewReader(body))
	req.Header.Set("Stripe-Signature", "t="+timestamp+",v1="+hex.EncodeToString(mac.Sum(nil)))
	response := httptest.NewRecorder()
	f.router.ServeHTTP(response, req)
	return response.Code
}

// Asserts that each delivery sends the same payment id to the ledger; deduplication is Core's, not this fake's.
func TestStripeCheckoutCompletedCreditsPackOnceAndRetriesDelivery(t *testing.T) {
	for _, eventType := range []string{"checkout.session.completed", "checkout.session.async_payment_succeeded"} {
		f := newPackWebhookFixture(t)
		for range 2 {
			if code := f.post(t, eventType, "cs_pack_1"); code != http.StatusOK {
				t.Fatalf("%s: status %d", eventType, code)
			}
		}
		if len(f.core.ledger) != 2 || f.core.ledger[0] != "stripe:cs_pack_1" || f.core.ledger[1] != "stripe:cs_pack_1" {
			t.Fatalf("%s: ledger=%v", eventType, f.core.ledger)
		}
	}
}

func TestStripeCheckoutCompletedIgnoresSubscriptionSessions(t *testing.T) {
	f := newPackWebhookFixture(t)
	f.stripe.session = clients.StripeCheckoutDetails{ID: "cs_sub_1", Mode: "subscription", PaymentStatus: "paid", Metadata: map[string]string{"tenant_id": "owner"}}
	if code := f.post(t, "checkout.session.completed", "cs_sub_1"); code != http.StatusOK {
		t.Fatalf("subscription session: status %d", code)
	}
	if len(f.core.ledger) != 0 {
		t.Fatalf("subscription session credited: %v", f.core.ledger)
	}
}

// Asserts an unpaid completed session is acknowledged without a credit; the async success event credits it.
func TestStripeCheckoutCompletedUnpaidWaitsForAsyncSuccess(t *testing.T) {
	f := newPackWebhookFixture(t)
	f.stripe.session = paidPackSessionWithStatus(f.stripe.nonce, "unpaid")
	if code := f.post(t, "checkout.session.completed", "cs_pack_1"); code != http.StatusOK {
		t.Fatalf("unpaid pack session: status %d", code)
	}
	if len(f.core.ledger) != 0 {
		t.Fatalf("unpaid pack session credited: %v", f.core.ledger)
	}
	f.stripe.session = paidPackSession(f.stripe.nonce)
	if code := f.post(t, "checkout.session.async_payment_succeeded", "cs_pack_1"); code != http.StatusOK {
		t.Fatalf("async success: status %d", code)
	}
	if len(f.core.ledger) != 1 {
		t.Fatalf("async success ledger=%v, want one credit", f.core.ledger)
	}
}

// Asserts a partial refund reverses the head payment and credits the remainder under a new id, and a
// dispute and its win are applied to the same ledger.
func TestStripeChargeRefundAndDisputeUseLedger(t *testing.T) {
	f := newPackWebhookFixture(t)
	if code := f.post(t, "checkout.session.completed", "cs_pack_1"); code != http.StatusOK {
		t.Fatalf("credit: status %d", code)
	}
	partial := []byte(`{"id":"evt_p","type":"charge.refunded","data":{"object":{"id":"ch_1","payment_intent":"pi_1","amount_captured":1000,"amount_refunded":400}}}`)
	if code := f.postRaw(t, partial); code != http.StatusOK {
		t.Fatalf("partial refund: status %d", code)
	}
	want := []string{"stripe:cs_pack_1", "stripe:cs_pack_1", "stripe:cs_pack_1:v1"}
	if fmt.Sprint(f.core.ledger) != fmt.Sprint(want) {
		t.Fatalf("partial refund ledger=%v, want %v", f.core.ledger, want)
	}
	dispute := []byte(`{"id":"evt_d","type":"charge.dispute.created","data":{"object":{"id":"dp_1","payment_intent":"pi_1","status":"needs_response"}}}`)
	if code := f.postRaw(t, dispute); code != http.StatusOK {
		t.Fatalf("dispute: status %d", code)
	}
	if n := len(f.core.ledger); n != 4 || f.core.ledger[3] != "stripe:cs_pack_1:v1" {
		t.Fatalf("dispute ledger=%v, want the remainder reversed under v1", f.core.ledger)
	}
	won := []byte(`{"id":"evt_w","type":"charge.dispute.closed","data":{"object":{"id":"dp_1","payment_intent":"pi_1","status":"won"}}}`)
	if code := f.postRaw(t, won); code != http.StatusOK {
		t.Fatalf("dispute won: status %d", code)
	}
	if n := len(f.core.ledger); n != 6 || f.core.ledger[5] != "stripe:cs_pack_1:v2" {
		t.Fatalf("dispute won ledger=%v, want the taken share credited under v2", f.core.ledger)
	}
}

func paidPackSessionWithStatus(nonce, status string) clients.StripeCheckoutDetails {
	session := paidPackSession(nonce)
	session.PaymentStatus = status
	return session
}
