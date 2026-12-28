//! Sets of code points as sorted, disjoint, inclusive ranges.
use super::data;

pub type Ranges = Vec<(u32, u32)>;

pub const LAST: u32 = 0x10FFFF;

pub fn normalize(mut ranges: Ranges) -> Ranges {
    ranges.sort_unstable();
    let mut out: Ranges = Vec::with_capacity(ranges.len());
    for (start, end) in ranges {
        match out.last_mut() {
            Some(last) if start <= last.1.saturating_add(1) => last.1 = last.1.max(end),
            _ => out.push((start, end)),
        }
    }
    out
}

pub fn union(a: &[(u32, u32)], b: &[(u32, u32)]) -> Ranges {
    normalize(a.iter().chain(b).copied().collect())
}

pub fn complement(ranges: &[(u32, u32)], last: u32) -> Ranges {
    let mut out = Ranges::new();
    let mut next = 0u32;
    for &(start, end) in ranges {
        if start > last {
            break;
        }
        if start > next {
            out.push((next, start - 1));
        }
        next = end.saturating_add(1);
    }
    if next <= last {
        out.push((next, last));
    }
    out
}

pub fn intersect(a: &[(u32, u32)], b: &[(u32, u32)]) -> Ranges {
    let (mut out, mut i, mut j) = (Ranges::new(), 0, 0);
    while i < a.len() && j < b.len() {
        let (start, end) = (a[i].0.max(b[j].0), a[i].1.min(b[j].1));
        if start <= end {
            out.push((start, end));
        }
        if a[i].1 < b[j].1 { i += 1 } else { j += 1 }
    }
    out
}

pub fn subtract(a: &[(u32, u32)], b: &[(u32, u32)]) -> Ranges {
    intersect(a, &complement(b, u32::MAX - 1))
}

pub fn contains(ranges: &[(u32, u32)], c: u32) -> bool {
    let at = ranges.partition_point(|&(_, end)| end < c);
    ranges.get(at).is_some_and(|&(start, _)| start <= c)
}

/// The set with every character that is case-equivalent to a member added.
pub fn close(ranges: &[(u32, u32)], unicode: bool) -> Ranges {
    let mut out = ranges.to_vec();
    for class in data::folds().classes(unicode) {
        if class.iter().any(|&c| contains(ranges, c)) {
            out.extend(class.iter().map(|&c| (c, c)));
        }
    }
    normalize(out)
}

pub fn single(c: u32) -> Ranges {
    vec![(c, c)]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn set_operations_work_on_ranges() {
        let a = normalize(vec![(5, 9), (0, 2), (3, 4), (20, 30)]);
        assert_eq!(a, vec![(0, 9), (20, 30)]);
        assert_eq!(complement(&a, 40), vec![(10, 19), (31, 40)]);
        assert_eq!(intersect(&a, &[(8, 25)]), vec![(8, 9), (20, 25)]);
        assert_eq!(subtract(&a, &[(2, 3), (25, 100)]), vec![(0, 1), (4, 9), (20, 24)]);
        assert!(contains(&a, 30) && !contains(&a, 10));
        assert_eq!(union(&[(1, 1)], &[(2, 2)]), vec![(1, 2)]);
    }
}
