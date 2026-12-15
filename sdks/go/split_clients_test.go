package allsource

import (
	"context"
	"errors"
	"testing"
)

func TestSplitClientsValidateAndTrimTheBaseURL(t *testing.T) {
	if _, err := NewCoreClient("key", ""); !errors.Is(err, ErrConfig) {
		t.Fatalf("empty base URL: %v", err)
	}
	if _, err := NewQueryClient("", "http://localhost:3902"); !errors.Is(err, ErrConfig) {
		t.Fatalf("empty key: %v", err)
	}
	provider := CredentialProviderFunc(func(context.Context) (string, error) { return "t", nil })
	if _, err := NewQueryClient("", "http://localhost:3902", WithCredentialProvider(provider)); err != nil {
		t.Fatalf("provider without key: %v", err)
	}
	q, err := NewQueryClient("key", "http://localhost:3902/")
	if err != nil || q.baseURL != "http://localhost:3902" {
		t.Fatalf("%v %v", q, err)
	}
	core, err := NewCoreClient("key", "http://localhost:3900")
	if err != nil || core.CircuitState() != CircuitClosed {
		t.Fatalf("%v %v", core, err)
	}
}
