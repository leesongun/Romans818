use crate::Error;

const fn binomial_table() -> [[u64; 61]; 61] {
    let mut table = [[0; 61]; 61];
    let mut n = 0;
    while n <= 60 {
        table[n][0] = 1;
        table[n][n] = 1;
        let mut k = 1;
        while k < n {
            table[n][k] = table[n - 1][k - 1] + table[n - 1][k];
            k += 1;
        }
        n += 1;
    }
    table
}
static BINOMIAL: [[u64; 61]; 61] = binomial_table();

pub fn combinations(edges: u8, remaining: u8) -> u64 {
    if edges > 60 || remaining > edges {
        0
    } else {
        BINOMIAL[edges as usize][remaining as usize]
    }
}

/// Colexicographic rank within the fixed-popcount layer. Rank order agrees
/// with numeric mask order; all 60-edge ranks fit in u64.
pub fn rank(mask: u64, edges: u8) -> Result<u64, Error> {
    if edges > 60 || mask >> edges != 0 {
        return Err(Error(
            "combination mask is outside the edge universe".into(),
        ));
    }
    Ok(rank_unchecked(mask))
}

pub(crate) fn rank_unchecked(mut mask: u64) -> u64 {
    let mut rank = 0;
    let mut ordinal = 1;
    while mask != 0 {
        let bit = mask.trailing_zeros() as usize;
        mask &= mask - 1;
        rank += BINOMIAL[bit][ordinal];
        ordinal += 1;
    }
    rank
}

pub fn unrank(edges: u8, remaining: u8, mut rank: u64) -> Result<u64, Error> {
    if rank >= combinations(edges, remaining) {
        return Err(Error("combination rank is outside its layer".into()));
    }
    let mut mask = 0;
    let mut limit = edges;
    for ordinal in (1..=remaining).rev() {
        let mut bit = limit - 1;
        while BINOMIAL[bit as usize][ordinal as usize] > rank {
            bit -= 1;
        }
        mask |= 1u64 << bit;
        rank -= BINOMIAL[bit as usize][ordinal as usize];
        limit = bit;
    }
    Ok(mask)
}

pub(crate) fn next(mask: u64) -> u64 {
    let low = mask & mask.wrapping_neg();
    let upper = mask + low;
    upper | (((mask ^ upper) >> 2) / low)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exhaustive_rank_unrank_and_successor() {
        let mut counts = [0u64; 13];
        for mask in 0u64..1 << 12 {
            let k = mask.count_ones() as u8;
            let rank = rank(mask, 12).unwrap();
            assert_eq!(rank, counts[k as usize]);
            assert_eq!(unrank(12, k, rank).unwrap(), mask);
            if rank + 1 < combinations(12, k) {
                assert_eq!(unrank(12, k, rank + 1).unwrap(), next(mask));
            }
            counts[k as usize] += 1;
        }
        for k in 0..=12 {
            assert_eq!(counts[k as usize], combinations(12, k));
        }
    }

    #[test]
    fn sixty_edge_extremes_and_large_middle_ranks() {
        assert_eq!(combinations(60, 30), 118_264_581_564_861_424);
        let mut sum = 0u64;
        for k in 0..=60 {
            let count = combinations(60, k);
            sum += count;
            for r in [0, count / 2, count - 1] {
                let mask = unrank(60, k, r).unwrap();
                assert_eq!(mask.count_ones(), u32::from(k));
                assert_eq!(rank(mask, 60).unwrap(), r);
            }
        }
        assert_eq!(sum, 1 << 60);
        assert!(rank(1 << 60, 60).is_err());
        assert!(unrank(60, 61, 0).is_err());
    }
}
