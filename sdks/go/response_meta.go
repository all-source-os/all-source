package allsource

import "net/http"

// ResponseMeta is the response headers a caller needs to poll politely: the
// validator to send back as If-None-Match, and the server's advertised
// rate-limit state. Header values are verbatim.
type ResponseMeta struct {
	ETag string
	// RateLimit is the IETF draft RateLimit structured field.
	RateLimit       string
	RateLimitPolicy string
	// BodyBytes is the decoded body length; zero on a 304.
	BodyBytes int64
}

func responseMetaFrom(h http.Header) ResponseMeta {
	return ResponseMeta{
		ETag:            h.Get("ETag"),
		RateLimit:       h.Get("RateLimit"),
		RateLimitPolicy: h.Get("RateLimit-Policy"),
	}
}
