package allsource

import (
	"crypto/rand"
	"encoding/binary"
	"sync"
	"time"
)

const crockford = "0123456789ABCDEFGHJKMNPQRSTVWXYZ"

// ulidSource makes ULIDs that sort in creation order within one process:
// inside one millisecond the random part is the previous one plus one.
type ulidSource struct {
	mu     sync.Mutex
	clock  func() time.Time
	lastMs uint64
	last   [10]byte
}

func (s *ulidSource) next() string {
	s.mu.Lock()
	defer s.mu.Unlock()
	ms := uint64(max(s.clock().UnixMilli(), 0))
	if ms <= s.lastMs && s.lastMs != 0 {
		ms = s.lastMs
		if !increment(s.last[:]) {
			ms++
			readRandom(s.last[:])
		}
	} else {
		readRandom(s.last[:])
	}
	s.lastMs = ms
	return encodeULID(ms, s.last)
}

func increment(b []byte) bool {
	for i := len(b) - 1; i >= 0; i-- {
		b[i]++
		if b[i] != 0 {
			return true
		}
	}
	return false
}

func readRandom(b []byte) {
	if _, err := rand.Read(b); err != nil {
		panic("allsource: crypto/rand failed: " + err.Error())
	}
}

func encodeULID(ms uint64, entropy [10]byte) string {
	var raw [16]byte
	raw[0] = byte(ms >> 40)
	raw[1] = byte(ms >> 32)
	raw[2] = byte(ms >> 24)
	raw[3] = byte(ms >> 16)
	raw[4] = byte(ms >> 8)
	raw[5] = byte(ms)
	copy(raw[6:], entropy[:])
	hi := binary.BigEndian.Uint64(raw[:8])
	lo := binary.BigEndian.Uint64(raw[8:])
	out := make([]byte, 26)
	// 128 bits in 26 five-bit digits: the first digit carries the top 3 bits.
	for i := 25; i >= 0; i-- {
		out[i] = crockford[lo&31]
		lo = lo>>5 | hi<<59
		hi >>= 5
	}
	return string(out)
}

func isULID(s string) bool {
	if len(s) != 26 {
		return false
	}
	for i := 0; i < len(s); i++ {
		if !isCrockford(s[i]) {
			return false
		}
	}
	return true
}

func isCrockford(c byte) bool {
	for i := 0; i < len(crockford); i++ {
		if crockford[i] == c {
			return true
		}
	}
	return false
}

// cryptoFloat is a float in [0, 1) from crypto/rand.
func cryptoFloat() float64 {
	var b [8]byte
	readRandom(b[:])
	return float64(binary.BigEndian.Uint64(b[:])>>11) / (1 << 53)
}
