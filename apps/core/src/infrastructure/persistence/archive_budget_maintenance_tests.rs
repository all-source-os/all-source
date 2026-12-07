use super::*;

const MIB: u64 = 1024 * 1024;

#[test]
fn the_listing_profile_admits_large_tenants_and_any_file_size() {
    let limits = ArchiveReadLimits::maintenance_listing();
    assert_eq!(limits.max_files, 100_000);
    assert_eq!(limits.max_entries, 200_000);
    assert_eq!(limits.max_file_bytes, u64::MAX);
    assert_eq!(limits.max_compressed_bytes, u64::MAX);
    assert_eq!(limits.max_uncompressed_bytes, u64::MAX);
    assert_eq!(limits.max_rows, u64::MAX);
}

#[test]
fn the_file_profile_bounds_one_file_and_its_predicate_decode() {
    let limits = ArchiveReadLimits::maintenance_file();
    assert_eq!(limits.max_file_bytes, 256 * MIB);
    assert_eq!(limits.max_uncompressed_bytes, 256 * MIB);
    assert_eq!(limits.max_compressed_bytes, u64::MAX);
    assert_eq!(limits.max_rows, u64::MAX);
}

#[test]
fn the_batch_profile_bounds_one_batch_of_kept_payloads() {
    let limits = ArchiveReadLimits::maintenance_batch();
    assert_eq!(limits.max_uncompressed_bytes, 64 * MIB);
    assert_eq!(limits.max_rows, u64::MAX);
}

#[test]
fn a_fresh_budget_per_batch_stands_in_for_a_release() {
    let limits = ArchiveReadLimits {
        max_uncompressed_bytes: 8,
        ..ArchiveReadLimits::maintenance_batch()
    };
    for _ in 0..3 {
        let mut budget = ArchiveReadBudget::new(limits.clone());
        budget.decoded_payload(8).unwrap();
        assert!(budget.decoded_payload(1).is_err());
    }
}
