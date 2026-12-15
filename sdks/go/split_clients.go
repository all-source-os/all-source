package allsource

import (
	"errors"
	"strings"
)

// CoreClient is a Client pointed at AllSource Core (port 3900): one hop, no
// rate-limit or quota layer. Use it for co-located writers, projection
// workers and anything latency-sensitive. Every Client method is available.
type CoreClient struct {
	*Client
}

// QueryClient is a Client pointed at the Query Service gateway (port 3902):
// multi-tenant, rate-limited and quota-enforced. Use it for external and
// billing-gated traffic. Every Client method is available.
type QueryClient struct {
	*Client
}

// ErrConfig is returned by NewCoreClient and NewQueryClient for an empty base
// URL, or an empty API key without WithCredentialProvider.
var ErrConfig = errors.New("allsource: base URL and API key or credential provider are required")

// NewCoreClient builds a client for Core. Unlike New it validates its
// arguments and trims a trailing slash from baseURL.
func NewCoreClient(apiKey, baseURL string, opts ...Option) (*CoreClient, error) {
	c, err := newChecked(apiKey, baseURL, opts)
	if err != nil {
		return nil, err
	}
	return &CoreClient{c}, nil
}

// NewQueryClient builds a client for the Query Service. Unlike New it
// validates its arguments and trims a trailing slash from baseURL.
func NewQueryClient(apiKey, baseURL string, opts ...Option) (*QueryClient, error) {
	c, err := newChecked(apiKey, baseURL, opts)
	if err != nil {
		return nil, err
	}
	return &QueryClient{c}, nil
}

func newChecked(apiKey, baseURL string, opts []Option) (*Client, error) {
	baseURL = strings.TrimRight(baseURL, "/")
	c := New(apiKey, baseURL, opts...)
	if baseURL == "" || (apiKey == "" && c.cred == nil) {
		return nil, ErrConfig
	}
	return c, nil
}
