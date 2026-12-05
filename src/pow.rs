//! Compact targets and proof-of-work.
//!
//! The compact encoding matches Bitcoin's nBits so the retarget math is the
//! familiar one. Work per block is `(~target / (target + 1)) + 1`, accumulated
//! as an integer. The chain with the most work wins, not the most blocks.

use num_bigint::BigUint;
use num_traits::{One, Zero};

use crate::error::{Result, err};
use crate::hashutil::Hash;
use crate::params::{DIFFICULTY_INTERVAL, POW_LIMIT_BITS, TARGET_SPACING};

pub fn pow_limit() -> BigUint {
    decode_bits(POW_LIMIT_BITS).expect("pow limit bits are valid")
}

/// Decode compact nBits into a target, rejecting targets above the pow limit.
pub fn target_from_bits(bits: u32) -> Result<BigUint> {
    let target = decode_bits(bits)?;
    if target > pow_limit() {
        return Err(err("difficulty target above pow limit"));
    }
    Ok(target)
}

fn decode_bits(bits: u32) -> Result<BigUint> {
    let size = (bits >> 24) as u32;
    let word = bits & 0x007f_ffff;
    if bits & 0x0080_0000 != 0 {
        return Err(err("negative difficulty compact"));
    }
    if word == 0 {
        return Err(err("zero difficulty target"));
    }
    // Overflow bounds copied from Bitcoin's SetCompact.
    if size > 34 || (word > 0xff && size > 33) || (word > 0xffff && size > 32) {
        return Err(err("difficulty compact overflows"));
    }
    let mut target = BigUint::from(word);
    if size <= 3 {
        target >>= 8 * (3 - size);
    } else {
        target <<= 8 * (size - 3);
    }
    if target.is_zero() {
        return Err(err("difficulty target vanished"));
    }
    Ok(target)
}

pub fn bits_from_target(target: &BigUint) -> Result<u32> {
    if target.is_zero() {
        return Err(err("cannot encode a zero target"));
    }
    if target > &pow_limit() {
        return Err(err("target above pow limit"));
    }
    let bits_len = target.bits() as usize;
    let mut size = (bits_len + 7) / 8;
    let mut compact = if size <= 3 {
        let low = u64_low(target);
        low << (8 * (3 - size))
    } else {
        let shifted = target >> (8 * (size - 3));
        u64_low(&shifted)
    };
    if compact & 0x0080_0000 != 0 {
        compact >>= 8;
        size += 1;
    }
    if size > 0xff {
        return Err(err("compact size overflow"));
    }
    Ok(((size as u32) << 24) | (compact as u32 & 0x007f_ffff))
}

fn u64_low(n: &BigUint) -> u64 {
    let bytes = n.to_bytes_le();
    let mut buf = [0u8; 8];
    let ncopy = bytes.len().min(8);
    buf[..ncopy].copy_from_slice(&bytes[..ncopy]);
    u64::from_le_bytes(buf)
}

pub fn hash_value(hash: &Hash) -> BigUint {
    BigUint::from_bytes_be(&hash.0)
}

pub fn hash_meets_target(hash: &Hash, bits: u32) -> Result<bool> {
    let target = target_from_bits(bits)?;
    Ok(hash_value(hash) <= target)
}

/// Work contributed by one block at `bits`.
pub fn block_work(bits: u32) -> Result<BigUint> {
    let target = target_from_bits(bits)?;
    let not_target = (BigUint::one() << 256) - BigUint::one() - &target;
    let denom = &target + BigUint::one();
    Ok((not_target / denom) + BigUint::one())
}

/// Bitcoin-style retarget. `timespan` is the actual seconds spanned by the
/// last [`DIFFICULTY_INTERVAL`] blocks; it is clamped to a factor of 4.
pub fn retarget(previous_bits: u32, timespan: u64) -> Result<u32> {
    let expected = TARGET_SPACING.saturating_mul(DIFFICULTY_INTERVAL);
    let min_span = expected / 4;
    let max_span = expected.saturating_mul(4);
    let clamped = timespan.clamp(min_span, max_span);
    let target = target_from_bits(previous_bits)?;
    let mut next = target * BigUint::from(clamped) / BigUint::from(expected);
    let limit = pow_limit();
    if next > limit {
        next = limit;
    }
    if next.is_zero() {
        next = BigUint::one();
    }
    bits_from_target(&next)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pow_limit_roundtrip() {
        let target = target_from_bits(POW_LIMIT_BITS).unwrap();
        let bits = bits_from_target(&target).unwrap();
        assert_eq!(bits, POW_LIMIT_BITS);
    }

    #[test]
    fn equal_timespan_keeps_easy_target() {
        let bits = retarget(POW_LIMIT_BITS, TARGET_SPACING * DIFFICULTY_INTERVAL).unwrap();
        assert_eq!(bits, POW_LIMIT_BITS);
    }

    #[test]
    fn fast_blocks_raise_difficulty_within_factor_four() {
        let bits = retarget(POW_LIMIT_BITS, 1).unwrap();
        let old = target_from_bits(POW_LIMIT_BITS).unwrap();
        let new = target_from_bits(bits).unwrap();
        // Clamped to 1/4 of the expected timespan, so the target shrinks by ~4.
        assert!(new < old);
        let ratio = &old / &new;
        assert!(ratio >= BigUint::from(3u32) && ratio <= BigUint::from(5u32));
    }
}
