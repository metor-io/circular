//! Fractional-index keys for board order (D11, plan 02 §5.4).
//!
//! A key is a non-empty string of base-62 digits (`0-9A-Za-z`, in ASCII order) that never ends
//! in `0`. It reads as the fraction `0.d1d2d3…`, so comparing keys as strings compares their
//! values, and there is always room between two keys. Moving one item rewrites only its key.

const DIGITS: &[u8; 62] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
const BASE: usize = DIGITS.len();

fn digit(c: u8) -> usize {
    match c {
        b'0'..=b'9' => usize::from(c - b'0'),
        b'A'..=b'Z' => usize::from(c - b'A') + 10,
        b'a'..=b'z' => usize::from(c - b'a') + 36,
        _ => 0,
    }
}

/// Whether `key` is a well-formed position key.
pub fn is_valid(key: &str) -> bool {
    !key.is_empty() && !key.ends_with('0') && key.bytes().all(|b| b.is_ascii_alphanumeric())
}

/// A key strictly between `a` and `b`. `None` is the open end on that side.
///
/// # Panics
///
/// If a bound is malformed or `a >= b`; callers pass keys this module produced.
pub fn between(a: Option<&str>, b: Option<&str>) -> String {
    let a = a.unwrap_or("");
    assert!(a.is_empty() || is_valid(a), "bad position key {a:?}");
    if let Some(b) = b {
        assert!(is_valid(b), "bad position key {b:?}");
        assert!(a < b, "position keys out of order: {a:?} >= {b:?}");
    }
    midpoint(a.as_bytes(), b.map(str::as_bytes))
}

/// The midpoint of two digit strings, after rocicorp's fractional-indexing. `a` may be empty
/// (zero); `b` is `None` for one.
fn midpoint(a: &[u8], b: Option<&[u8]>) -> String {
    if let Some(b) = b {
        // Strip the common prefix, reading missing digits of `a` as 0.
        let n = b
            .iter()
            .enumerate()
            .take_while(|&(i, &d)| a.get(i).copied().unwrap_or(b'0') == d)
            .count();
        if n > 0 {
            let rest = midpoint(a.get(n..).unwrap_or_default(), Some(&b[n..]));
            return format!("{}{rest}", String::from_utf8_lossy(&b[..n]));
        }
    }
    let da = a.first().map_or(0, |&c| digit(c));
    let db = b.map_or(BASE, |b| digit(b[0]));
    if db - da > 1 {
        return char::from(DIGITS[(da + db).div_ceil(2)]).to_string();
    }
    // The first digits are consecutive.
    match b {
        Some(b) if b.len() > 1 => char::from(b[0]).to_string(),
        _ => {
            let rest = midpoint(a.get(1..).unwrap_or_default(), None);
            format!("{}{rest}", char::from(DIGITS[da]))
        }
    }
}

/// `n` evenly spaced, sorted keys, all of the shortest length that fits `n`.
pub fn spread(n: usize) -> Vec<String> {
    let n = n as u128;
    let mut len = 1u32;
    while (BASE as u128).pow(len) < n + 1 {
        len += 1;
    }
    let span = (BASE as u128).pow(len);
    (1..=n)
        .map(|i| {
            let mut v = i * span / (n + 1);
            let mut digits = vec![b'0'; len as usize];
            for slot in digits.iter_mut().rev() {
                *slot = DIGITS[(v % BASE as u128) as usize];
                v /= BASE as u128;
            }
            while digits.last() == Some(&b'0') {
                digits.pop();
            }
            String::from_utf8(digits).expect("ascii digits")
        })
        .collect()
}

/// New keys for items listed in their desired order with their current keys.
///
/// Keys on a longest strictly increasing run are kept (`None` in the result); every other item
/// (including those without a valid key) gets a new key (`Some`) between its kept neighbours.
/// So reordering after one drag rewrites one key.
pub fn rekey(items: &[Option<&str>]) -> Vec<Option<String>> {
    let keep = longest_increasing(items);
    let mut out: Vec<Option<String>> = vec![None; items.len()];
    let mut lo: Option<usize> = None;
    let mut i = 0;
    while i < items.len() {
        if keep[i] {
            lo = Some(i);
            i += 1;
            continue;
        }
        let end = (i..items.len()).find(|&j| keep[j]).unwrap_or(items.len());
        let lower = lo.and_then(|l| items[l]).map(str::to_owned);
        let upper = items
            .get(end)
            .copied()
            .flatten()
            .filter(|_| end < items.len());
        fill(&mut out[i..end], lower.as_deref(), upper);
        i = end;
    }
    out
}

/// Assigns keys between `lo` and `hi` to every slot, bisecting so key length grows with the log
/// of the run rather than its length.
fn fill(slots: &mut [Option<String>], lo: Option<&str>, hi: Option<&str>) {
    if slots.is_empty() {
        return;
    }
    let mid = slots.len() / 2;
    let key = between(lo, hi);
    let (left, right) = slots.split_at_mut(mid);
    let (here, right) = right.split_first_mut().expect("mid is in range");
    fill(left, lo, Some(&key));
    fill(right, Some(&key), hi);
    *here = Some(key);
}

/// Marks the items on one longest strictly increasing subsequence of valid keys.
fn longest_increasing(items: &[Option<&str>]) -> Vec<bool> {
    // tails[k]: index of the smallest tail of an increasing run of length k + 1.
    let mut tails: Vec<usize> = Vec::new();
    let mut prev: Vec<Option<usize>> = vec![None; items.len()];
    for (i, key) in items.iter().enumerate() {
        let Some(key) = key.filter(|k| is_valid(k)) else {
            continue;
        };
        let k = tails.partition_point(|&t| items[t].expect("tails hold keys") < key);
        prev[i] = k.checked_sub(1).map(|p| tails[p]);
        if k == tails.len() {
            tails.push(i);
        } else {
            tails[k] = i;
        }
    }
    let mut keep = vec![false; items.len()];
    let mut at = tails.last().copied();
    while let Some(i) = at {
        keep[i] = true;
        at = prev[i];
    }
    keep
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    #[test]
    fn between_examples() {
        assert_eq!(between(None, None), "V");
        assert_eq!(between(Some("V"), None), "l");
        assert_eq!(between(None, Some("V")), "G");
        assert_eq!(between(Some("1"), Some("2")), "1V");
        assert_eq!(between(Some("z"), None), "zV");
        assert_eq!(between(None, Some("1")), "0V");
        assert_eq!(between(Some("49"), Some("5")), "4a");
    }

    #[test]
    #[should_panic(expected = "out of order")]
    fn between_rejects_reversed_bounds() {
        between(Some("b"), Some("a"));
    }

    #[test]
    fn spread_is_sorted_short_and_valid() {
        assert_eq!(spread(0), Vec::<String>::new());
        assert_eq!(spread(1), ["V"]);
        for n in [5, 61, 62, 100, 5000] {
            let keys = spread(n);
            assert_eq!(keys.len(), n);
            assert!(keys.windows(2).all(|w| w[0] < w[1]), "{n}");
            assert!(keys.iter().all(|k| is_valid(k)), "{n}");
            let max = keys.iter().map(String::len).max().unwrap();
            assert!(max <= if n < 62 { 1 } else { 3 }, "{n}: {max}");
        }
    }

    #[test]
    fn rekey_rewrites_only_the_moved_item() {
        let keys = spread(6);
        let k: Vec<&str> = keys.iter().map(String::as_str).collect();
        // Move the fifth item to the front.
        let order = [
            Some(k[4]),
            Some(k[0]),
            Some(k[1]),
            Some(k[2]),
            Some(k[3]),
            Some(k[5]),
        ];
        let out = rekey(&order);
        assert_eq!(out.iter().filter(|o| o.is_some()).count(), 1);
        assert!(out[0].as_deref().unwrap() < k[0]);
    }

    #[test]
    fn rekey_fills_missing_keys() {
        let out = rekey(&[None, Some("V"), None, None]);
        assert!(out[1].is_none());
        let a = out[0].as_deref().unwrap();
        let c = out[2].as_deref().unwrap();
        let d = out[3].as_deref().unwrap();
        assert!(a < "V" && "V" < c && c < d);
    }

    fn apply(items: &[Option<&str>], out: &[Option<String>]) -> Vec<String> {
        items
            .iter()
            .zip(out)
            .map(|(old, new)| new.clone().unwrap_or_else(|| old.unwrap().to_owned()))
            .collect()
    }

    proptest! {
        #[test]
        fn between_is_strictly_between(a in 0usize..300, gap in 1usize..300) {
            let keys = spread(700);
            let (lo, hi) = (&keys[a], &keys[a + gap]);
            let k = between(Some(lo), Some(hi));
            prop_assert!(is_valid(&k));
            prop_assert!(lo.as_str() < k.as_str() && k.as_str() < hi.as_str());
            let below = between(None, Some(lo));
            let above = between(Some(hi), None);
            prop_assert!(below.as_str() < lo.as_str() && hi.as_str() < above.as_str());
        }

        #[test]
        fn repeated_inserts_stay_ordered(choices in prop::collection::vec(0usize..1000, 1..200)) {
            let mut keys: Vec<String> = Vec::new();
            for c in choices {
                let at = c % (keys.len() + 1);
                let lo = at.checked_sub(1).map(|i| keys[i].as_str());
                let hi = keys.get(at).map(String::as_str);
                let k = between(lo, hi);
                keys.insert(at, k);
            }
            prop_assert!(keys.windows(2).all(|w| w[0] < w[1]));
        }

        #[test]
        fn rekey_sorts_any_permutation(perm in Just((0..40).collect::<Vec<usize>>()).prop_shuffle(),
                                       holes in prop::collection::vec(any::<bool>(), 40)) {
            let keys = spread(40);
            let items: Vec<Option<&str>> = perm
                .iter()
                .zip(&holes)
                .map(|(&i, &hole)| (!hole || i % 3 != 0).then_some(keys[i].as_str()))
                .collect();
            let out = rekey(&items);
            let filled: Vec<Option<&str>> = items.iter().zip(&out)
                .map(|(o, n)| n.as_deref().or(*o)).collect();
            prop_assert!(filled.iter().all(Option::is_some));
            let result = apply(&filled, &vec![None; filled.len()]);
            prop_assert!(result.windows(2).all(|w| w[0] < w[1]), "{:?}", result);
            // Kept keys form a longest increasing run, so nothing kept could have been rekeyed.
            let kept = out.iter().zip(&items).filter(|(n, o)| n.is_none() && o.is_some()).count();
            let lis = longest_increasing(&items).iter().filter(|&&k| k).count();
            prop_assert_eq!(kept, lis);
        }
    }
}
