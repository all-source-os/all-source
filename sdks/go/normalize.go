package allsource

import (
	"strings"
	"unicode"
)

// NormalizeEventType converts an event type to AllSource's
// lowercase.dot.separated convention: "VerificationCreated" and
// "verification_created" both become "verification.created", "APIKeyCreated"
// becomes "api.key.created". A type that already contains a dot is only
// lowercased. Ingest, IngestWithOptions and IngestBatch apply it.
func NormalizeEventType(eventType string) string {
	if strings.Contains(eventType, ".") {
		return strings.ToLower(eventType)
	}
	if strings.ContainsAny(eventType, "_-") {
		return strings.ToLower(strings.NewReplacer("_", ".", "-", ".").Replace(eventType))
	}
	runes := []rune(eventType)
	var b strings.Builder
	b.Grow(len(eventType) + 4)
	for i, r := range runes {
		if i > 0 && unicode.IsUpper(r) {
			prevUpper := unicode.IsUpper(runes[i-1])
			prevLower := unicode.IsLower(runes[i-1])
			nextLower := i+1 < len(runes) && unicode.IsLower(runes[i+1])
			// "user|Created", and the last capital of an acronym: "API|Key".
			if prevLower || (prevUpper && nextLower) {
				b.WriteByte('.')
			}
		}
		b.WriteRune(unicode.ToLower(r))
	}
	return b.String()
}
