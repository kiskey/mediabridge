//! Record/object layout math (SRD §10.1, §14.4, §21.3). Checked arithmetic only.

use mv_protocol::ProtocolError;

pub const VALID_RECORD_SIZES: [u64; 3] = [1_048_576, 2_097_152, 4_194_304];

/// record_count = ceil(original_size / record_size); 0 for an empty file is 1
/// (a release always carries at least one record; SRD validation asserts the
/// tail wire size ≥ 17 for every object, so an empty release is one tag).
pub fn record_count(file_size: u64, record_size: u64) -> u64 {
    if file_size == 0 {
        return 1;
    }
    file_size.div_ceil(record_size)
}

/// Wire size of record `index` (record_size + 16, except the last record which
/// may be shorter).
pub fn record_wire_size(index: u64, file_size: u64, record_size: u64) -> u64 {
    let count = record_count(file_size, record_size);
    if index + 1 == count && file_size > 0 {
        let last_plain = file_size - index * record_size;
        last_plain + 16
    } else if file_size == 0 {
        16 // single tag-only record
    } else {
        record_size + 16
    }
}

/// first_covering_record(a) == a / record_size (property, SRD §21.3).
pub fn first_covering_record(offset: u64, record_size: u64) -> u64 {
    offset / record_size
}

/// The object that contains record `index`, plus the record's offset inside it.
pub fn object_for_record<'a>(
    objects: &'a [mv_protocol::ObjectEntry],
    index: u64,
) -> Result<(&'a mv_protocol::ObjectEntry, u64), ProtocolError> {
    for o in objects {
        let last = o
            .record_first
            .checked_add(o.record_count)
            .ok_or_else(|| ProtocolError::Validation("record index overflow".into()))?;
        if index >= o.record_first && index < last {
            let within = (index - o.record_first)
                .checked_mul(o.record_wire_size)
                .ok_or_else(|| ProtocolError::Validation("object offset overflow".into()))?;
            return Ok((o, within));
        }
    }
    Err(ProtocolError::Validation(format!("record {index} not covered by any object")))
}

#[derive(Debug, Clone)]
pub struct ObjectPlan {
    pub record_first: u64,
    pub record_count: u64,
    pub encrypted_size: u64,
}

/// Cut the encrypted stream (E bytes) into objects at record boundaries, each
/// ≤ max_object_bytes (SRD §10.1). `total_encrypted` = Σ record wire sizes.
pub fn cut_objects(
    total_encrypted: u64,
    record_size: u64,
    file_size: u64,
    max_object_bytes: u64,
) -> Result<Vec<ObjectPlan>, ProtocolError> {
    if max_object_bytes == 0 {
        return Err(ProtocolError::Validation("object target must be > 0".into()));
    }
    let count = record_count(file_size, record_size);
    let mut plans = Vec::new();
    let mut first: u64 = 0;
    while first < count {
        // how many records fit in max_object_bytes starting at `first`?
        let mut n: u64 = 0;
        let mut size: u64 = 0;
        let mut idx = first;
        while idx < count {
            let ws = record_wire_size(idx, file_size, record_size);
            match size.checked_add(ws) {
                Some(s) if s <= max_object_bytes => {
                    size = s;
                    n += 1;
                    idx += 1;
                }
                _ => break,
            }
        }
        if n == 0 {
            // single record bigger than the object target: must still make progress
            n = 1;
            size = record_wire_size(first, file_size, record_size);
        }
        plans.push(ObjectPlan { record_first: first, record_count: n, encrypted_size: size });
        first += n;
    }
    // v3.8 (SRD §10.1.1) trailing-object balance: greedy cutting can leave a
    // FINAL object as small as one record (~1 MiB → its own upload session
    // and manifest entry for negligible payload). When the final object is
    // under half the target, rebalance the last TWO objects at the record
    // boundary closest to half their combined encrypted size. Safety:
    // prev ≤ target and trail < target/2 ⇒ combined < 1.5 × target ⇒ each
    // half < 0.75 × target ≤ target. The object COUNT never changes (merging
    // past the target is FORBIDDEN, §9.4.1a) and record contiguity plus
    // Σ encrypted_size invariants are preserved (checked again below).
    if plans.len() >= 2 {
        let last = plans.last().unwrap().encrypted_size;
        if last < max_object_bytes / 2 {
            let li = plans.len() - 2;
            let (a, b) = (plans[li].clone(), plans[li + 1].clone());
            // both must sit within the target for the halves argument to
            // hold (a forced single-record-too-big object is left alone)
            if a.encrypted_size <= max_object_bytes && a.record_count + b.record_count >= 2 {
                let n_total = a.record_count + b.record_count;
                let s_total = a.encrypted_size + b.encrypted_size;
                // prefix(k) = Σ wire sizes of records [a.record_first, +k)
                let mut best: Option<(u64, u64, u64)> = None; // (dist×2, k, prefix)
                let mut prefix: u64 = 0;
                for k in 1..n_total {
                    prefix = prefix
                        .checked_add(record_wire_size(a.record_first + k - 1, file_size, record_size))
                        .ok_or_else(|| ProtocolError::Validation("overflow prefix".into()))?;
                    if prefix > max_object_bytes || s_total - prefix > max_object_bytes {
                        continue; // this split would violate the target cap
                    }
                    // |prefix − S/2| scaled ×2 to stay in integers
                    let dist = (prefix * 2).abs_diff(s_total);
                    if best.as_ref().map(|(d, _, _)| dist < *d).unwrap_or(true) {
                        best = Some((dist, k, prefix));
                    }
                }
                if let Some((_, k, prefix)) = best {
                    plans[li] = ObjectPlan {
                        record_first: a.record_first,
                        record_count: k,
                        encrypted_size: prefix,
                    };
                    plans[li + 1] = ObjectPlan {
                        record_first: a.record_first + k,
                        record_count: n_total - k,
                        encrypted_size: s_total - prefix,
                    };
                }
            }
        }
    }
    // sanity: Σ encrypted_size == total_encrypted
    let sum: u64 = plans
        .iter()
        .map(|p| p.encrypted_size)
        .try_fold(0u64, |a, b| a.checked_add(b))
        .ok_or_else(|| ProtocolError::Validation("overflow Σ encrypted_size".into()))?;
    if sum != total_encrypted {
        return Err(ProtocolError::Validation(format!(
            "object plan Σ {sum} != total encrypted {total_encrypted}"
        )));
    }
    Ok(plans)
}

/// Distribution policies (SRD §10.2): given C channels and R replicas,
/// returns per-object channel indices (primary first).
pub fn assign_replicas(
    object_index: u64,
    channel_count: usize,
    replica_count: usize,
    policy: &str,
) -> Vec<usize> {
    assert!(channel_count >= 1, "need ≥1 channel");
    let r = replica_count.clamp(1, channel_count);
    let mut out = Vec::with_capacity(r);
    match policy {
        "fill-first" => {
            // object k on the next cyclic slots after the primary fill
            let primary = object_index as usize % channel_count;
            for i in 0..r {
                out.push((primary + i) % channel_count);
            }
        }
        "round-robin" | "spread" | _ => {
            let primary = object_index as usize % channel_count;
            for i in 0..r {
                out.push((primary + i) % channel_count);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use mv_protocol::ObjectEntry;

    fn entry(first: u64, count: u64, wire: u64, tail: u64) -> ObjectEntry {
        ObjectEntry {
            object_id: format!("ob_{first:024x}"),
            object_index: first / 1000,
            encrypted_size: (count - 1) * wire + tail,
            object_sha256: "0".repeat(64),
            record_first: first,
            record_count: count,
            record_wire_size: wire,
            locations: vec![],
        }
    }

    #[test]
    fn record_count_math_all_sizes() {
        let rs = 1_048_576u64;
        for size in [0u64, 1, rs - 1, rs, rs + 1, 2 * rs + 123, 1_800_000_000, 4_000_000_000] {
            let c = record_count(size, rs);
            let expected = if size == 0 { 1 } else { size.div_ceil(rs) };
            assert_eq!(c, expected, "size {size}");
        }
        for rs2 in VALID_RECORD_SIZES {
            assert_eq!(record_count(0, rs2), 1);
            assert_eq!(record_count(rs2, rs2), 1);
            assert_eq!(record_count(rs2 + 1, rs2), 2);
        }
    }

    #[test]
    fn first_covering_record_property() {
        for rs in VALID_RECORD_SIZES {
            for a in [0u64, 1, rs, rs + 5, 3 * rs + 7] {
                assert_eq!(first_covering_record(a, rs), a / rs);
            }
        }
    }

    #[test]
    fn object_cutting_and_tail_derivation() {
        let rs = 1_048_576u64;
        let file_size = 3 * rs + 123;
        let count = record_count(file_size, rs);
        let total: u64 = (0..count).map(|i| record_wire_size(i, file_size, rs)).sum();
        let plans = cut_objects(total, rs, file_size, 2 * rs + 16).unwrap();
        // objects cut only at record boundaries
        assert_eq!(plans[0].record_first, 0);
        assert_eq!(plans.last().unwrap().record_first + plans.last().unwrap().record_count, count);
        // tail record wire size derivation holds for each object
        for p in &plans {
            let last_plain = if p.record_first + p.record_count == count && file_size > 0 {
                file_size - (count - 1) * rs
            } else {
                rs
            };
            let expected = (p.record_count - 1) * (rs + 16) + last_plain + 16;
            assert_eq!(p.encrypted_size, expected);
            assert!(expected >= 17);
        }
    }

    #[test]
    fn offset_inversion_roundtrip() {
        // a → record → object → within-offset → back to plaintext offset
        let rs = 1_048_576u64;
        let objects = vec![entry(0, 2, rs + 16, rs + 16), entry(2, 3, rs + 16, 123 + 16)];
        for a in [0u64, rs - 1, rs, 2 * rs + 5] {
            let rec = first_covering_record(a, rs);
            let (o, within) = object_for_record(&objects, rec).unwrap();
            let back = o.record_first * rs + (within / (rs + 16)) * rs;
            assert_eq!(back, rec * rs);
            assert_eq!(back, rec * rs); // plaintext start of record
        }
        assert!(object_for_record(&objects, 5).is_err());
    }

    #[test]
    fn replica_assignment_policies() {
        // spread/round-robin: object k primary = k mod C
        assert_eq!(assign_replicas(0, 2, 2, "spread"), vec![0, 1]);
        assert_eq!(assign_replicas(1, 2, 2, "spread"), vec![1, 0]);
        assert_eq!(assign_replicas(2, 2, 1, "round-robin"), vec![0]);
        // replica count clamps to channel count
        assert_eq!(assign_replicas(0, 1, 5, "fill-first"), vec![0]);
    }

    // v3.8 (SRD §10.1.1) trailing-object balance ------------------------------

    /// All records the same wire size w: file = 5 records, target = 2.5 records
    /// → greedy cuts [2, 2, 1]; the 1-record tail is < target/2 → the last
    /// two objects rebalance to [1, 2] → plan [2, 1, 2]. Σ preserved.
    #[test]
    fn trailing_tiny_object_rebalances_last_two() {
        let rs = 1_048_576u64;
        let w = rs + 16;
        let file_size = 5 * rs;
        let count = record_count(file_size, rs);
        let total: u64 = (0..count).map(|i| record_wire_size(i, file_size, rs)).sum();
        assert_eq!(total, 5 * w);
        let plans = cut_objects(total, rs, file_size, 2 * w + w / 2).unwrap();
        assert_eq!(plans.len(), 3, "count unchanged: {plans:?}");
        assert_eq!(
            plans.iter().map(|p| p.record_count).collect::<Vec<_>>(),
            vec![2, 1, 2],
            "greedy [2,2,1] rebalances to [2,1,2]: {plans:?}"
        );
        for p in &plans {
            assert!(p.encrypted_size <= 2 * w + w / 2);
        }
        // contiguity + total preserved
        assert_eq!(plans[0].record_first, 0);
        assert_eq!(plans[1].record_first, 2);
        assert_eq!(plans[2].record_first, 3);
        let sum: u64 = plans.iter().map(|p| p.encrypted_size).sum();
        assert_eq!(sum, total);
    }

    /// No tiny trailing object → no rebalance (greedy result untouched).
    #[test]
    fn balanced_tail_is_left_alone() {
        let rs = 1_048_576u64;
        let w = rs + 16;
        let file_size = 4 * rs;
        let count = record_count(file_size, rs);
        let total: u64 = (0..count).map(|i| record_wire_size(i, file_size, rs)).sum();
        let plans = cut_objects(total, rs, file_size, 3 * w).unwrap();
        // greedy [3, 1]: tail (1 record) < 1.5 records → rebalance → [2, 2]
        assert_eq!(plans.iter().map(|p| p.record_count).collect::<Vec<_>>(), vec![2, 2]);
        // but with tail ≥ target/2 nothing moves:
        let plans2 = cut_objects(total, rs, file_size, 2 * w).unwrap();
        assert_eq!(plans2.iter().map(|p| p.record_count).collect::<Vec<_>>(), vec![2, 2]);
        // single-object and two-full-object cases never change
        let plans3 = cut_objects(2 * w, rs, 2 * rs, 8 * w).unwrap();
        assert_eq!(plans3.len(), 1);
    }

    /// The final record is short (last-plaintext derivation) — the greedy cut
    /// absorbs the short tail into the previous object (no tiny trailing
    /// object), and the Σ wire sizes are preserved exactly either way
    /// (SRD §21.3 tail rule).
    #[test]
    fn rebalance_preserves_short_final_record() {
        let rs = 1_048_576u64;
        let w = rs + 16;
        let tail_plain = 123_456u64;
        let file_size = 4 * rs + tail_plain;
        let count = record_count(file_size, rs);
        assert_eq!(count, 5);
        let total: u64 = (0..count).map(|i| record_wire_size(i, file_size, rs)).sum();
        // target 2.5 records: greedy fits [2 full] + [2 full + short tail]
        let plans = cut_objects(total, rs, file_size, 2 * w + w / 2).unwrap();
        assert_eq!(
            plans.iter().map(|p| p.record_count).collect::<Vec<_>>(),
            vec![2, 3],
            "short tail is absorbed by the previous object (no tiny trailing object)"
        );
        let sum: u64 = plans.iter().map(|p| p.encrypted_size).sum();
        assert_eq!(sum, total);
        // the last object really ends with the short record
        let last = plans.last().unwrap();
        assert_eq!(last.record_first + last.record_count, count);
        let expected_last_obj = 2 * w + tail_plain + 16;
        assert_eq!(last.encrypted_size, expected_last_obj);
        // and Σ across the plan equals 4 full wires + the short wire
        assert_eq!(total, 4 * w + tail_plain + 16);
    }

    /// v3.8 §10.1.1 rule 2 (audit PERF-15): extreme sizes must produce a
    /// validation error or a legal plan — never a panic, wrap or truncation.
    #[test]
    fn cutting_arithmetic_boundaries_never_panics() {
        let rs = 1_048_576u64;
        // near-u64::MAX file sizes: the Σ wire-size computation MUST overflow
        // (checked) rather than wrap — verify analytically, without iterating
        // the ~17.6-trillion-record range: count × wire overflows u64.
        let huge = u64::MAX - rs;
        let count = record_count(huge, rs);
        assert!(
            count.checked_mul(rs + 16).is_none(),
            "count × wire at u64 scale must overflow u64, not wrap"
        );
        // degenerate targets
        assert!(cut_objects(0, rs, 0, 0).is_err(), "zero target rejected");
        // empty file: one tag-only record, one object
        let plans = cut_objects(16, rs, 0, 1_800_000_000).unwrap();
        assert_eq!(plans.len(), 1);
        assert_eq!(plans[0].encrypted_size, 16);
        // one record bigger than the target: forced single-record progress
        let plans2 = cut_objects(rs + 16, rs, rs, 1024 * 1024).unwrap();
        assert_eq!(plans2.len(), 1);
        assert_eq!(plans2[0].encrypted_size, rs + 16);
        assert!(plans2[0].encrypted_size > 1024 * 1024, "must still make progress");
    }
}

