package usecases

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"slices"
	"strconv"
	"strings"
	"time"

	"github.com/google/uuid"

	"github.com/allsource/control-plane/internal/domain/entities"
	"github.com/allsource/control-plane/internal/infrastructure/clients"
)

// ErrNotEgressCheckout reports a Checkout Session that does not carry an egress pack binding.
var ErrNotEgressCheckout = errors.New("not an egress pack checkout")

// ErrPaymentPending reports a Stripe pack checkout that completed without payment; the async success event credits it.
var ErrPaymentPending = errors.New("egress pack payment not yet settled")

const (
	stripeProvider = "stripe"
	paidStatus     = "paid"
	unpaidStatus   = "unpaid"
)

// EgressPack defines a server-priced product, never a client-supplied byte grant.
type EgressPack struct {
	ID       string `json:"id"`
	Bytes    uint64 `json:"bytes"`
	Currency string `json:"currency"`
	Cents    int    `json:"cents"`
}

// EgressPacks are proposed products; checkout additionally requires verified live variants.
var EgressPacks = []EgressPack{
	{ID: "100gb", Bytes: 100_000_000_000, Currency: currencyGBP, Cents: 1000},
	{ID: "1tb", Bytes: 1_000_000_000_000, Currency: currencyGBP, Cents: 7500},
}

type prepaidProvider interface {
	clients.LemonSqueezyClient
	GetPrepaidVariant(context.Context, string) (*clients.VariantResponse, error)
	GetPrepaidOrder(context.Context, string) (*clients.PrepaidOrder, error)
}

type prepaidLedger interface {
	ChangeEgress(context.Context, string, map[string]any) error
}

// TenantFinder reads a tenant by id to decide which provider bills it.
type TenantFinder interface {
	FindByID(id string) (*entities.Tenant, error)
}

// StripePackProvider is the Stripe surface used to price, create and verify pack checkouts.
type StripePackProvider interface {
	OneTimePrice(context.Context, string, string) (int64, error)
	CreateCheckout(context.Context, clients.StripeOneTimeCheckoutRequest) (*clients.StripeCheckoutSession, error)
	CheckoutSession(context.Context, string) (*clients.StripeCheckoutDetails, error)
	CheckoutSessionByPaymentIntent(context.Context, string) (*clients.StripeCheckoutDetails, error)
}

// EgressPrepaid binds verified provider orders to the canonical tenant ledger.
type EgressPrepaid struct {
	core     clients.CoreClient
	provider prepaidProvider
	variants map[string]string

	tenants            TenantFinder
	stripe             StripePackProvider
	stripePrices       map[string]string
	newTenantsOnStripe bool
	successURL         string
	cancelURL          string
}

type egressCheckoutBinding struct {
	Tenant   string `json:"tenant_id"`
	Pack     string `json:"pack"`
	Variant  string `json:"variant_id,omitempty"`
	PriceID  string `json:"price_id,omitempty"`
	Provider string `json:"provider,omitempty"`
	Bytes    uint64 `json:"bytes"`
	Currency string `json:"currency"`
	Cents    int    `json:"cents"`
}

// StripePackConfig wires Stripe pack checkout. Stripe-billed tenants always buy packs on Stripe; unbilled tenants only when NewTenantsOnStripe is set.
type StripePackConfig struct {
	Tenants            TenantFinder
	Provider           StripePackProvider
	PricesJSON         string
	NewTenantsOnStripe bool
	SuccessURL         string
	CancelURL          string
}

// WithStripe enables Stripe pack checkout and rejects a malformed or duplicate price map.
func (s *EgressPrepaid) WithStripe(cfg StripePackConfig) (*EgressPrepaid, error) {
	prices := map[string]string{}
	if cfg.PricesJSON != "" {
		if err := json.Unmarshal([]byte(cfg.PricesJSON), &prices); err != nil {
			return nil, fmt.Errorf("invalid Stripe egress price map")
		}
	}
	seen := map[string]bool{}
	for pack, price := range prices {
		if _, ok := egressPack(pack); !ok {
			return nil, fmt.Errorf("unknown egress pack")
		}
		if !strings.HasPrefix(price, "price_") || seen[price] {
			return nil, fmt.Errorf("invalid or duplicate Stripe egress price")
		}
		seen[price] = true
	}
	s.tenants, s.stripe, s.stripePrices = cfg.Tenants, cfg.Provider, prices
	s.newTenantsOnStripe, s.successURL, s.cancelURL = cfg.NewTenantsOnStripe, cfg.SuccessURL, cfg.CancelURL
	return s, nil
}

// WithTenantFinder lets checkout route a Stripe-billed tenant even when Stripe is not configured.
func (s *EgressPrepaid) WithTenantFinder(tenants TenantFinder) *EgressPrepaid {
	s.tenants = tenants
	return s
}

// NewEgressPrepaid rejects unknown or duplicate product mappings before serving requests.
func NewEgressPrepaid(core clients.CoreClient, provider clients.LemonSqueezyClient, variantsJSON string) (*EgressPrepaid, error) {
	service := &EgressPrepaid{core: core, variants: map[string]string{}}
	if typed, ok := provider.(prepaidProvider); ok {
		service.provider = typed
	}
	if variantsJSON != "" {
		if err := json.Unmarshal([]byte(variantsJSON), &service.variants); err != nil {
			return nil, fmt.Errorf("invalid egress variant map")
		}
	}
	seen := map[string]bool{}
	for pack, variant := range service.variants {
		if _, ok := egressPack(pack); !ok {
			return nil, fmt.Errorf("unknown egress pack")
		}
		id, err := strconv.ParseUint(variant, 10, 64)
		if err != nil || id == 0 || seen[variant] {
			return nil, fmt.Errorf("invalid or duplicate egress variant")
		}
		seen[variant] = true
	}
	return service, nil
}

func egressPack(id string) (EgressPack, bool) {
	for _, pack := range EgressPacks {
		if pack.ID == id {
			return pack, true
		}
	}
	return EgressPack{}, false
}

// PackCheckout starts an egress pack purchase on the provider that bills the tenant.
func (s *EgressPrepaid) PackCheckout(ctx context.Context, tenant, packID string) (*clients.CheckoutResponse, error) {
	onStripe, err := s.billedOnStripe(tenant)
	if err != nil {
		return nil, err
	}
	if onStripe {
		return s.checkoutStripe(ctx, tenant, packID)
	}
	return s.Checkout(ctx, tenant, packID, "")
}

func (s *EgressPrepaid) billedOnStripe(tenant string) (bool, error) {
	if s.tenants == nil {
		return false, nil
	}
	record, err := s.tenants.FindByID(tenant)
	if err != nil {
		return false, fmt.Errorf("read tenant billing provider: %w", err)
	}
	sub := extractSubscription(record.Metadata)
	switch {
	case sub.PaymentProvider == stripeProvider:
		if s.stripe == nil {
			return false, fmt.Errorf("prepaid egress checkout unavailable")
		}
		return true, nil
	case sub.PaymentProvider == "" && sub.SubscriptionID == "":
		return s.newTenantsOnStripe, nil
	default:
		return false, nil
	}
}

func (s *EgressPrepaid) checkoutStripe(ctx context.Context, tenant, packID string) (*clients.CheckoutResponse, error) {
	pack, ok := egressPack(packID)
	price := s.stripePrices[packID]
	if !ok || price == "" || s.stripe == nil {
		return nil, fmt.Errorf("prepaid egress checkout unavailable")
	}
	ctx, cancel := context.WithTimeout(ctx, 10*time.Second)
	defer cancel()
	// Stripe holds the pack's amounts; the checkout presents the buyer's currency.
	if _, err := s.stripe.OneTimePrice(ctx, price, ""); err != nil {
		return nil, fmt.Errorf("prepaid price not verified")
	}
	nonce := uuid.NewString()
	binding := map[string]any{"provider": stripeProvider, "tenant_id": tenant, "pack": packID, "price_id": price, "bytes": pack.Bytes}
	if err := s.core.SetConfig(ctx, clients.SetConfigRequest{Key: "billing:egress-checkout:" + nonce, Value: binding, ChangedBy: "billing"}); err != nil {
		return nil, fmt.Errorf("prepaid checkout binding unavailable")
	}
	session, err := s.stripe.CreateCheckout(ctx, clients.StripeOneTimeCheckoutRequest{
		PriceID: price, TenantID: tenant, Pack: packID, Nonce: nonce,
		SuccessURL: s.successURL, CancelURL: s.cancelURL, IdempotencyKey: nonce,
	})
	if err != nil {
		return nil, fmt.Errorf("prepaid checkout unavailable: %w", err)
	}
	return &clients.CheckoutResponse{ID: session.ID, URL: session.URL}, nil
}

// ProcessStripeCheckout credits a paid pack session. Core dedupes ChangeEgress on
// payment_id, so a redelivered event replays the same credit.
func (s *EgressPrepaid) ProcessStripeCheckout(ctx context.Context, sessionID string) error {
	if s.stripe == nil {
		return fmt.Errorf("prepaid payment processing unavailable")
	}
	ctx, cancel := context.WithTimeout(ctx, 10*time.Second)
	defer cancel()
	session, err := s.stripe.CheckoutSession(ctx, sessionID)
	if err != nil || session == nil {
		return fmt.Errorf("prepaid session verification unavailable")
	}
	if session.Metadata["egress_checkout"] == "" {
		return ErrNotEgressCheckout
	}
	if session.PaymentStatus == unpaidStatus {
		return ErrPaymentPending
	}
	binding, err := s.stripeBinding(ctx, session)
	if err != nil {
		return err
	}
	// Tax and discounts change amount_total, so the price is verified on the pre-tax subtotal.
	amount, err := s.stripe.OneTimePrice(ctx, binding.PriceID, session.Currency)
	if err != nil || session.AmountSubtotal != amount {
		return fmt.Errorf("prepaid session does not match funded product")
	}
	return s.creditStripePack(ctx, sessionID, binding, false)
}

// stripeClawback is the ledger state of one Stripe pack purchase. Core reverses a whole
// payment and never part of one, so a partial clawback refunds the head payment and
// credits the remainder under a new payment id. Head holds the bytes not yet reversed.
type stripeClawback struct {
	Head      string   `json:"head"`
	HeadBytes uint64   `json:"head_bytes"`
	Seq       uint64   `json:"seq"`
	Refunded  uint64   `json:"refunded"`
	Open      []string `json:"open,omitempty"`
	Lost      bool     `json:"lost,omitempty"`
}

func clawbackKey(sessionID string) string {
	return "billing:egress-clawback:" + sessionID
}

// desiredClawed is the bytes the pack should have lost: the whole pack while a dispute
// is open or was lost, otherwise the pro-rata refund share.
func desiredClawed(st stripeClawback, packBytes uint64) uint64 {
	if len(st.Open) > 0 || st.Lost {
		return packBytes
	}
	return min(st.Refunded, packBytes)
}

// ProcessStripeCharge applies a refund to a pack purchase. amountRefunded and amountCaptured are the
// charge's cumulative totals, so a redelivered or later event gives the same target.
// https://docs.stripe.com/api/charges/object
func (s *EgressPrepaid) ProcessStripeCharge(ctx context.Context, paymentIntentID string, amountCaptured, amountRefunded int64) error {
	if amountCaptured <= 0 || amountRefunded <= 0 {
		return nil
	}
	return s.updateStripeClawback(ctx, paymentIntentID, func(st *stripeClawback, packBytes uint64) {
		refunded := min(amountRefunded, amountCaptured)
		target := packBytes * uint64(refunded) / uint64(amountCaptured) //nolint:gosec // both amounts are positive, checked above
		st.Refunded = max(st.Refunded, target)
	})
}

// ProcessStripeDisputeOpened takes back the whole remaining pack while the dispute is open.
// https://docs.stripe.com/api/disputes/object
func (s *EgressPrepaid) ProcessStripeDisputeOpened(ctx context.Context, paymentIntentID, disputeID string) error {
	return s.updateStripeClawback(ctx, paymentIntentID, func(st *stripeClawback, _ uint64) {
		if !slices.Contains(st.Open, disputeID) {
			st.Open = append(st.Open, disputeID)
		}
	})
}

// ProcessStripeDisputeClosed restores the pack when a dispute is won, and keeps it taken back when lost.
// Any other status is not a closure this ledger acts on.
// https://docs.stripe.com/api/disputes/object
func (s *EgressPrepaid) ProcessStripeDisputeClosed(ctx context.Context, paymentIntentID, disputeID, status string) error {
	if status != "won" && status != "lost" {
		return nil
	}
	return s.updateStripeClawback(ctx, paymentIntentID, func(st *stripeClawback, _ uint64) {
		st.Open = slices.DeleteFunc(st.Open, func(id string) bool { return id == disputeID })
		if status == "lost" {
			st.Lost = true
		}
	})
}

// updateStripeClawback loads the pack's clawback state, applies one provider event, moves the ledger to
// the new target and persists the state. Redelivery recomputes the same payment ids, which Core replays.
func (s *EgressPrepaid) updateStripeClawback(ctx context.Context, paymentIntentID string, apply func(*stripeClawback, uint64)) error {
	if s.stripe == nil {
		return fmt.Errorf("prepaid payment processing unavailable")
	}
	sink, ok := s.core.(prepaidLedger)
	if !ok {
		return fmt.Errorf("durable prepaid ledger unavailable")
	}
	ctx, cancel := context.WithTimeout(ctx, 10*time.Second)
	defer cancel()
	session, err := s.stripe.CheckoutSessionByPaymentIntent(ctx, paymentIntentID)
	if err != nil {
		return fmt.Errorf("prepaid session lookup unavailable")
	}
	if session == nil || session.Metadata["egress_checkout"] == "" {
		return ErrNotEgressCheckout
	}
	binding, err := s.stripeBinding(ctx, session)
	if err != nil {
		return err
	}
	st, err := s.loadClawback(ctx, session.ID, binding.Bytes)
	if err != nil {
		return err
	}
	apply(&st, binding.Bytes)
	if target := binding.Bytes - desiredClawed(st, binding.Bytes); target != st.HeadBytes {
		if err := sink.ChangeEgress(ctx, binding.Tenant, map[string]any{"operation": "refund", "payment_id": st.Head}); err != nil {
			return err
		}
		st.HeadBytes = 0
		if target > 0 {
			next := fmt.Sprintf("stripe:%s:v%d", session.ID, st.Seq+1)
			if err := sink.ChangeEgress(ctx, binding.Tenant, map[string]any{
				"operation": "payment", "payment_id": next, "bytes": target, "refunded": false,
			}); err != nil {
				return err
			}
			st.Head, st.HeadBytes, st.Seq = next, target, st.Seq+1
		}
	}
	if err := s.core.SetConfig(ctx, clients.SetConfigRequest{Key: clawbackKey(session.ID), Value: st, ChangedBy: "billing"}); err != nil {
		return fmt.Errorf("prepaid clawback state unavailable")
	}
	return nil
}

// loadClawback reads the pack's state. A pack with no state yet is whole and still on its original credit.
func (s *EgressPrepaid) loadClawback(ctx context.Context, sessionID string, packBytes uint64) (stripeClawback, error) {
	entry, err := s.core.GetConfig(ctx, clawbackKey(sessionID))
	if errors.Is(err, clients.ErrConfigNotFound) {
		return stripeClawback{Head: "stripe:" + sessionID, HeadBytes: packBytes}, nil
	}
	if err != nil || entry == nil {
		return stripeClawback{}, fmt.Errorf("prepaid clawback state unavailable")
	}
	encoded, err := json.Marshal(entry.Value)
	if err != nil {
		return stripeClawback{}, fmt.Errorf("invalid prepaid clawback state")
	}
	var st stripeClawback
	if err := json.Unmarshal(encoded, &st); err != nil || st.Head == "" {
		return stripeClawback{}, fmt.Errorf("invalid prepaid clawback state")
	}
	return st, nil
}

// stripeBinding loads the nonce-bound order and checks the provider session against it.
func (s *EgressPrepaid) stripeBinding(ctx context.Context, session *clients.StripeCheckoutDetails) (egressCheckoutBinding, error) {
	nonce := session.Metadata["egress_checkout"]
	if _, err := uuid.Parse(nonce); err != nil {
		return egressCheckoutBinding{}, fmt.Errorf("invalid prepaid checkout binding")
	}
	entry, err := s.core.GetConfig(ctx, "billing:egress-checkout:"+nonce)
	if err != nil || entry == nil {
		return egressCheckoutBinding{}, fmt.Errorf("prepaid checkout binding unavailable")
	}
	encoded, err := json.Marshal(entry.Value)
	if err != nil {
		return egressCheckoutBinding{}, fmt.Errorf("invalid prepaid checkout binding")
	}
	var binding egressCheckoutBinding
	if err := json.Unmarshal(encoded, &binding); err != nil {
		return egressCheckoutBinding{}, fmt.Errorf("invalid prepaid binding fields")
	}
	if binding.Provider != stripeProvider || binding.Tenant == "" || binding.PriceID == "" || binding.Pack == "" || binding.Bytes == 0 || binding.Bytes > 1_000_000_000_000 {
		return egressCheckoutBinding{}, fmt.Errorf("prepaid checkout product mismatch")
	}
	if session.Mode != "payment" || session.PaymentStatus != paidStatus || session.Currency == "" ||
		session.Metadata["tenant_id"] != binding.Tenant || session.Metadata["egress_pack"] != binding.Pack ||
		len(session.LineItems.Data) != 1 || session.LineItems.Data[0].Price.ID != binding.PriceID || session.LineItems.Data[0].Quantity != 1 {
		return egressCheckoutBinding{}, fmt.Errorf("prepaid session does not match funded product")
	}
	return binding, nil
}

func (s *EgressPrepaid) creditStripePack(ctx context.Context, sessionID string, binding egressCheckoutBinding, refunded bool) error {
	sink, ok := s.core.(prepaidLedger)
	if !ok {
		return fmt.Errorf("durable prepaid ledger unavailable")
	}
	return sink.ChangeEgress(ctx, binding.Tenant, map[string]any{
		"operation": "payment", "payment_id": "stripe:" + sessionID,
		"bytes": binding.Bytes, "refunded": refunded,
	})
}

// Checkout durably binds ownership before creating the provider checkout.
func (s *EgressPrepaid) Checkout(ctx context.Context, tenant, packID, email string) (*clients.CheckoutResponse, error) {
	pack, ok := egressPack(packID)
	variant := s.variants[packID]
	if !ok || variant == "" || s.provider == nil {
		return nil, fmt.Errorf("prepaid egress checkout unavailable")
	}
	ctx, cancel := context.WithTimeout(ctx, 10*time.Second)
	defer cancel()
	currency, err := s.provider.GetStoreCurrency(ctx)
	if err != nil || currency != pack.Currency {
		return nil, fmt.Errorf("prepaid currency not verified")
	}
	price, err := s.provider.GetPrepaidVariant(ctx, variant)
	if err != nil || price == nil || price.Price != pack.Cents || price.Interval != "" {
		return nil, fmt.Errorf("prepaid price not verified")
	}
	nonce := uuid.NewString()
	binding := map[string]any{"tenant_id": tenant, "pack": packID, "variant_id": variant, "bytes": pack.Bytes, "currency": pack.Currency, "cents": pack.Cents}
	if err := s.core.SetConfig(ctx, clients.SetConfigRequest{Key: "billing:egress-checkout:" + nonce, Value: binding, ChangedBy: "billing"}); err != nil {
		return nil, fmt.Errorf("prepaid checkout binding unavailable")
	}
	return s.provider.CreateCheckout(ctx, clients.CreateCheckoutRequest{
		VariantID: variant, Email: email,
		CustomData: map[string]string{"tenant_id": tenant, "egress_checkout": nonce},
	})
}

// Process requires an HMAC-verified webhook and rechecks the current provider order.
func (s *EgressPrepaid) Process(ctx context.Context, event LemonSqueezyWebhookEvent) error {
	custom, ok := event.Meta["custom_data"].(map[string]interface{})
	if !ok {
		return fmt.Errorf("invalid prepaid checkout metadata")
	}
	nonce, ok := custom["egress_checkout"].(string)
	if !ok {
		return fmt.Errorf("invalid prepaid checkout nonce")
	}
	if _, err := uuid.Parse(nonce); err != nil {
		return fmt.Errorf("invalid prepaid checkout binding")
	}
	if s.provider == nil || event.Data.Type != "orders" || (event.EventName != "order_created" && event.EventName != "order_refunded") {
		return fmt.Errorf("prepaid payment processing unavailable")
	}
	ctx, cancel := context.WithTimeout(ctx, 10*time.Second)
	defer cancel()
	entry, err := s.core.GetConfig(ctx, "billing:egress-checkout:"+nonce)
	if err != nil || entry == nil {
		return fmt.Errorf("prepaid checkout binding unavailable")
	}
	encoded, err := json.Marshal(entry.Value)
	if err != nil {
		return fmt.Errorf("invalid prepaid checkout binding")
	}
	var binding egressCheckoutBinding
	if err := json.Unmarshal(encoded, &binding); err != nil {
		return fmt.Errorf("invalid prepaid binding fields")
	}
	if binding.Provider != "" || binding.Tenant == "" || binding.Variant == "" || binding.Pack == "" || binding.Bytes == 0 || binding.Bytes > 1_000_000_000_000 || binding.Currency != currencyGBP || binding.Cents <= 0 {
		return fmt.Errorf("prepaid checkout product mismatch")
	}
	order, err := s.provider.GetPrepaidOrder(ctx, event.Data.ID)
	if err != nil || order == nil {
		return fmt.Errorf("prepaid order verification unavailable")
	}
	if order.TestMode || fmt.Sprint(order.StoreID) != s.provider.GetStoreID() || order.Currency != binding.Currency ||
		fmt.Sprint(order.Item.VariantID) != binding.Variant || order.Item.Price != binding.Cents || order.Item.Quantity < 1 || order.Item.Quantity > 100 ||
		order.Subtotal != binding.Cents*order.Item.Quantity || order.DiscountTotal != 0 || order.SetupFee != 0 {
		return fmt.Errorf("prepaid order does not match funded product")
	}
	refunded := order.Status == "refunded" || order.Status == "partial_refund" || order.Status == "fraudulent" || order.RefundedAmount > 0
	if order.Status != paidStatus && !refunded {
		return fmt.Errorf("prepaid order is not settled")
	}
	sink, ok := s.core.(prepaidLedger)
	if !ok {
		return fmt.Errorf("durable prepaid ledger unavailable")
	}
	return sink.ChangeEgress(ctx, binding.Tenant, map[string]any{
		"operation": "payment", "payment_id": "lemonsqueezy:" + s.provider.GetStoreID() + ":" + event.Data.ID,
		"bytes": binding.Bytes * uint64(order.Item.Quantity), "refunded": refunded,
	})
}
