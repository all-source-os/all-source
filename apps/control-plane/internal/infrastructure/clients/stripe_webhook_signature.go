package clients

import (
	"crypto/hmac"
	"crypto/sha256"
	"encoding/hex"
	"fmt"
	"strconv"
	"strings"
	"time"
)

// VerifyStripeWebhook authenticates the raw body and rejects timestamps outside five minutes.
func VerifyStripeWebhook(body []byte, header, secret string, now time.Time) error {
	if secret == "" {
		return fmt.Errorf("stripe webhook secret missing")
	}
	var timestamp string
	var signatures []string
	for _, part := range strings.Split(header, ",") {
		pair := strings.SplitN(strings.TrimSpace(part), "=", 2)
		if len(pair) != 2 {
			continue
		}
		switch pair[0] {
		case "t":
			if timestamp != "" {
				return fmt.Errorf("multiple webhook timestamps")
			}
			timestamp = pair[1]
		case "v1":
			signatures = append(signatures, pair[1])
		}
	}
	seconds, err := strconv.ParseInt(timestamp, 10, 64)
	if err != nil || len(signatures) == 0 {
		return fmt.Errorf("invalid webhook signature header")
	}
	delta := now.Sub(time.Unix(seconds, 0))
	if delta > 5*time.Minute || delta < -5*time.Minute {
		return fmt.Errorf("webhook timestamp outside tolerance")
	}
	mac := hmac.New(sha256.New, []byte(secret))
	_, _ = mac.Write([]byte(timestamp + "."))
	_, _ = mac.Write(body)
	expected := mac.Sum(nil)
	for _, signature := range signatures {
		actual, decodeErr := hex.DecodeString(signature)
		if decodeErr == nil && hmac.Equal(expected, actual) {
			return nil
		}
	}
	return fmt.Errorf("webhook signature mismatch")
}
