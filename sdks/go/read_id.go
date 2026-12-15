package allsource

import (
	"crypto/rand"
	"encoding/hex"
	"errors"
)

// ReadID identifies one read walk. Every page of an EventPaginator carries
// the same id in X-Allsource-Read-Id, so the server counts a walk's pages
// together.
type ReadID string

// ErrInvalidReadID is returned by ParseReadID for text that is not 16
// lowercase hex characters.
var ErrInvalidReadID = errors.New("allsource: a read id is 16 lowercase hex characters")

// NewReadID returns a random id of 16 lowercase hex characters.
func NewReadID() ReadID {
	var b [8]byte
	if _, err := rand.Read(b[:]); err != nil {
		panic("allsource: crypto/rand failed: " + err.Error())
	}
	return ReadID(hex.EncodeToString(b[:]))
}

// ParseReadID accepts exactly 16 lowercase hex characters, the pattern Core
// and the gateway accept.
func ParseReadID(text string) (ReadID, error) {
	if len(text) != 16 {
		return "", ErrInvalidReadID
	}
	for i := 0; i < len(text); i++ {
		c := text[i]
		if (c < '0' || c > '9') && (c < 'a' || c > 'f') {
			return "", ErrInvalidReadID
		}
	}
	return ReadID(text), nil
}
