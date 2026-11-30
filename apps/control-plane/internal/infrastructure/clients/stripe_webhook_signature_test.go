package clients

import (
	"crypto/hmac"
	"crypto/sha256"
	"encoding/hex"
	"strconv"
	"testing"
	"time"
)

func TestVerifyStripeWebhook(t *testing.T) {
	now := time.Unix(1800000000, 0)
	body := []byte(`{"id":"evt_1"}`)
	timestamp := strconv.FormatInt(now.Unix(), 10)
	mac := hmac.New(sha256.New, []byte("secret"))
	_, _ = mac.Write([]byte(timestamp + "."))
	_, _ = mac.Write(body)
	header := "t=" + timestamp + ",v1=bad,v1=" + hex.EncodeToString(mac.Sum(nil))
	if err := VerifyStripeWebhook(body, header, "secret", now); err != nil {
		t.Fatal(err)
	}
	if VerifyStripeWebhook([]byte(`{"id":"evt_2"}`), header, "secret", now) == nil {
		t.Fatal("accepted changed body")
	}
	if VerifyStripeWebhook(body, header, "secret", now.Add(6*time.Minute)) == nil {
		t.Fatal("accepted expired signature")
	}
	if VerifyStripeWebhook(body, header, "", now) == nil {
		t.Fatal("accepted empty secret")
	}
}
