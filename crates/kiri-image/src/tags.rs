//! Registry tag lists: following their pages, and putting them newest
//! first. The engine's registry client uses it, and so does the Windows
//! window (crates/kiri-win/src/hub.rs, by #[path]: it doesn't link this crate).

/// The next page's path from a `Link` header, as the distribution spec
/// sends it: `</v2/o/r/tags/list?last=x&n=1000>; rel="next"`.
pub fn next_link(link: &str) -> Option<&str> {
    link.split(',').find(|l| l.contains("rel=\"next\"")).and_then(|l| l.split_once('<')).and_then(|(_, rest)| rest.split_once('>')).map(|(path, _)| path)
}

/// Tag names compared as versions: runs of digits by their value, so
/// `1.10` comes after `1.9`, and the rest as text.
pub fn version_order(a: &str, b: &str) -> std::cmp::Ordering {
    fn parts(s: &str) -> Vec<Result<u64, String>> {
        let mut out = Vec::new();
        let mut rest = s;
        while let Some(c) = rest.chars().next() {
            let digit = c.is_ascii_digit();
            let end = rest.find(|x: char| x.is_ascii_digit() != digit).unwrap_or(rest.len());
            let (run, tail) = rest.split_at(end);
            out.push(if digit { run.parse::<u64>().map_err(|_| run.to_owned()) } else { Err(run.to_owned()) });
            rest = tail;
        }
        out
    }
    // Pre-release tokens (e.g. `-rc1`, `a`, `b`, `rc`, `.dev`, `dev`) must
    // sort below both end-of-tag and non-pre-release tokens (like `.`), so
    // the comparator stays a strict total order (e.g. `2026.11.0b5 < 2026.11.0 < 2026.11.0.1`).
    fn is_pre(t: &str) -> bool {
        t.starts_with('-') || matches!(t, "a" | "b" | "rc" | ".dev" | "dev")
    }
    fn rank(p: Option<&Result<u64, String>>) -> (u8, Option<&str>, Option<u64>) {
        match p {
            Some(Err(t)) if is_pre(t) => (0u8, Some(t.as_str()), None),
            None => (1u8, None, None),
            Some(Err(t)) => (2u8, Some(t.as_str()), None),
            Some(Ok(n)) => (3u8, None, Some(*n)),
        }
    }
    let (pa, pb) = (parts(a), parts(b));
    for i in 0..pa.len().max(pb.len()) {
        let o = rank(pa.get(i)).cmp(&rank(pb.get(i)));
        if o.is_ne() {
            return o;
        }
    }
    std::cmp::Ordering::Equal
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn betas_without_a_dash_come_before_their_release() {
        let mut tags = ["2026.11.0b5", "2026.11.1", "2026.11.0", "2026.11.0b6", "2026.11.0rc1", "2026.10.4"].map(String::from).to_vec();
        tags.sort_by(|a, b| version_order(b, a));
        assert_eq!(tags, ["2026.11.1", "2026.11.0", "2026.11.0rc1", "2026.11.0b6", "2026.11.0b5", "2026.10.4"]);
    }

    #[test]
    fn version_order_is_transitive_across_pre_release_and_patch_tags() {
        use std::cmp::Ordering::{Greater, Less};
        // Pre-release (`b`), bare release, and dotted patch (`.1`) must form
        // a strict total order rather than the cycle b5 < bare < .1 < b5.
        assert_eq!(version_order("2026.11.0b5", "2026.11.0"), Less);
        assert_eq!(version_order("2026.11.0", "2026.11.0.1"), Less);
        assert_eq!(version_order("2026.11.0b5", "2026.11.0.1"), Less);
        assert_eq!(version_order("2026.11.0.1", "2026.11.0b5"), Greater);

        // Exhaustive transitivity check across pre-release, release, and patch tags.
        let mut tags = [
            "1.0",
            "1.0.0",
            "1.0.1",
            "1.0-rc1",
            "1.0a1",
            "1.0b2",
            "1.0rc1",
            "1.0.dev1",
            "1.0dev1",
            "2026.11.0",
            "2026.11.0.1",
            "2026.11.0b5",
            "2026.11.0rc1",
            "2026.11.1",
            "latest",
            "main",
        ]
        .map(String::from)
        .to_vec();
        for a in &tags {
            assert_eq!(version_order(a, a), std::cmp::Ordering::Equal, "{a}");
            for b in &tags {
                assert_eq!(version_order(a, b), version_order(b, a).reverse(), "{a} vs {b}");
                for c in &tags {
                    if version_order(a, b) == Less && version_order(b, c) == Less {
                        assert_eq!(version_order(a, c), Less, "cycle: {a} < {b} < {c}");
                    }
                }
            }
        }
        tags.sort_by(|a, b| version_order(b, a));
        assert!(tags.windows(2).all(|w| version_order(&w[0], &w[1]) != Less));
    }
}
