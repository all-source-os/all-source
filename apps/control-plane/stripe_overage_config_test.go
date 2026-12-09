package main

import "testing"

func TestStripeOverageConfigError(t *testing.T) {
	cases := []struct {
		name             string
		meter, price     string
		stripeConfigured bool
		wantErr          bool
	}{
		{"unset", "", "", false, false},
		{"unset with stripe", "", "", true, false},
		{"both set", "overage_units", "price_overage", true, false},
		{"meter only", "overage_units", "", true, true},
		{"price only", "", "price_overage", true, true},
		{"both set without stripe", "overage_units", "price_overage", false, true},
	}
	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			err := stripeOverageConfigError(tc.meter, tc.price, tc.stripeConfigured)
			if (err != nil) != tc.wantErr {
				t.Fatalf("err = %v, wantErr %v", err, tc.wantErr)
			}
		})
	}
}
