use serde_json::json;

use super::*;

const NONCE_A: &str = "0123456789abcdef0123456789abcdef";
const NONCE_B: &str = "fedcba9876543210fedcba9876543210";

fn at(s: &str) -> WriterTime {
    WriterTime::parse(s).expect("valid at")
}

fn nonce(s: &str) -> Nonce {
    Nonce::parse(s).expect("valid nonce")
}

#[test]
fn at_round_trips_rfc3339_millis_z() {
    let s = "2026-12-17T21:46:04.123Z";
    assert_eq!(at(s).to_string(), s);
}

#[test]
fn at_rejects_other_shapes() {
    for bad in [
        "2026-12-17T21:46:04Z",
        "2026-12-17T21:46:04.1234Z",
        "2026-12-17T21:46:04.123+00:00",
        "2026-12-17 21:46:04.123Z",
        "2026-13-17T21:46:04.123Z",
        "not a time",
        "",
    ] {
        assert!(WriterTime::parse(bad).is_err(), "accepted {bad:?}");
    }
}

#[test]
fn at_from_datetime_truncates_to_millis() {
    let dt = chrono::DateTime::parse_from_rfc3339("2026-12-17T21:46:04.123987Z")
        .expect("dt")
        .with_timezone(&chrono::Utc);
    assert_eq!(
        WriterTime::from_datetime(dt).to_string(),
        "2026-12-17T21:46:04.123Z"
    );
}

#[test]
fn nonce_round_trips_lowercase_hex() {
    assert_eq!(nonce(NONCE_A).to_string(), NONCE_A);
    assert_eq!(Nonce::from_u128(1).to_string(), format!("{:032x}", 1));
}

#[test]
fn nonce_rejects_bad_input() {
    for bad in [
        "0123456789ABCDEF0123456789ABCDEF",
        "0123456789abcdef0123456789abcde",
        "0123456789abcdef0123456789abcdef0",
        "0123456789abcdef0123456789abcdeg",
        "+123456789abcdef0123456789abcdef",
        "",
    ] {
        assert!(Nonce::parse(bad).is_err(), "accepted {bad:?}");
    }
}

#[test]
fn order_key_compares_at_then_nonce() {
    let early = OrderKey::writer(at("2026-12-17T21:46:04.122Z"), nonce(NONCE_B));
    let late_a = OrderKey::writer(at("2026-12-17T21:46:04.123Z"), nonce(NONCE_A));
    let late_b = OrderKey::writer(at("2026-12-17T21:46:04.123Z"), nonce(NONCE_B));
    assert!(early < late_a);
    assert!(late_a < late_b);
    assert_eq!(
        late_a,
        OrderKey::writer(late_a.at().unwrap(), nonce(NONCE_A))
    );
}

#[test]
fn hlc_uses_now_when_ahead_of_record() {
    let now = at("2026-12-17T21:46:04.500Z");
    let seen = at("2026-12-17T21:46:04.100Z");
    assert_eq!(WriterTime::next(now, Some(seen)), now);
    assert_eq!(WriterTime::next(now, None), now);
}

#[test]
fn hlc_never_goes_back_on_a_record() {
    let now = at("2026-12-17T21:46:04.100Z");
    let seen = at("2026-12-17T21:46:04.500Z");
    assert_eq!(
        WriterTime::next(now, Some(seen)).to_string(),
        "2026-12-17T21:46:04.501Z"
    );
    let same = at("2026-12-17T21:46:04.100Z");
    assert!(WriterTime::next(now, Some(same)) > same);
}

#[test]
fn fallback_key_sorts_after_earlier_arrived_writer_events() {
    let mut order = ArrivalOrder::new();
    let first = order.key(Some("2026-12-17T21:46:04.500Z"), Some(NONCE_B));
    let legacy = order.key(None, None);
    let later = order.key(Some("2026-12-17T21:46:04.501Z"), Some(NONCE_A));
    assert!(!first.is_inferred());
    assert!(legacy.is_inferred());
    assert!(first < legacy);
    assert!(legacy < later);
}

#[test]
fn fallback_keys_keep_arrival_sequence() {
    let mut order = ArrivalOrder::new();
    let a = order.key(None, None);
    let b = order.key(None, None);
    let c = order.key(Some("2026-12-17T21:46:04.500Z"), Some(NONCE_A));
    let d = order.key(None, None);
    assert!(a < b);
    assert!(b < c);
    assert!(c < d);
}

#[test]
fn fallback_anchors_on_greatest_at_not_latest() {
    let mut order = ArrivalOrder::new();
    order.key(Some("2026-12-17T21:46:05.000Z"), Some(NONCE_A));
    order.key(Some("2026-12-17T21:46:01.000Z"), Some(NONCE_B));
    let legacy = order.key(None, None);
    let between = OrderKey::writer(at("2026-12-17T21:46:04.999Z"), nonce(NONCE_A));
    assert!(between < legacy);
}

#[test]
fn malformed_at_or_nonce_gets_fallback_key() {
    let mut order = ArrivalOrder::new();
    assert!(
        order
            .key(Some("2026-12-17T21:46:04Z"), Some(NONCE_A))
            .is_inferred()
    );
    assert!(
        order
            .key(Some("2026-12-17T21:46:04.500Z"), Some("XYZ"))
            .is_inferred()
    );
    assert!(
        order
            .key(Some("2026-12-17T21:46:04.500Z"), None)
            .is_inferred()
    );
    assert!(order.key(None, Some(NONCE_A)).is_inferred());
}

#[test]
fn malformed_at_does_not_raise_the_anchor() {
    let mut order = ArrivalOrder::new();
    order.key(Some("2099-01-01T00:00:00Z"), Some(NONCE_A));
    let legacy = order.key(None, None);
    let writer = OrderKey::writer(at("2026-12-17T21:46:04.500Z"), nonce(NONCE_A));
    assert!(legacy < writer);
}

#[test]
fn key_for_payload_reads_at_and_nonce() {
    let mut order = ArrivalOrder::new();
    let k = order.key_for_payload(&json!({"at": "2026-12-17T21:46:04.500Z", "nonce": NONCE_A}));
    assert_eq!(
        k,
        OrderKey::writer(at("2026-12-17T21:46:04.500Z"), nonce(NONCE_A))
    );
    assert!(
        order
            .key_for_payload(&json!({"at": 5, "nonce": NONCE_A}))
            .is_inferred()
    );
    assert!(order.key_for_payload(&json!({"title": "x"})).is_inferred());
}
