//! Generated files and lockfiles, which a review collapses (plan 16 §5.5).

/// Files collapsed whatever `.gitattributes` says, unless it unsets `linguist-generated` for
/// them.
const KNOWN: &[&str] = &[
    "Cargo.lock",
    "package-lock.json",
    "yarn.lock",
    "pnpm-lock.yaml",
    "poetry.lock",
    "go.sum",
    "flake.lock",
    "*.min.js",
    "*.min.css",
];

/// Decides which paths are generated: the root `.gitattributes`' `linguist-generated` and
/// `-diff` patterns, plus a fixed list of lockfiles and minified files.
///
/// Later lines win, as in git. Nested `.gitattributes` aren't read yet (plan 16 gap-fill 10).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Generated {
    /// Each pattern with whether it marks paths generated, in file order.
    rules: Vec<(String, bool)>,
}

impl Generated {
    /// Reads the repository's root `.gitattributes`; pass `""` when it has none.
    pub fn new(gitattributes: &str) -> Self {
        let mut rules: Vec<(String, bool)> = KNOWN.iter().map(|p| (p.to_string(), true)).collect();
        for line in gitattributes.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let mut words = line.split_whitespace();
            let Some(pattern) = words.next() else {
                continue;
            };
            // Quoted patterns and macro definitions are rare in a root file; skip them.
            if pattern.starts_with('"') || pattern.starts_with("[attr]") {
                continue;
            }
            let mut generated = None;
            for attr in words {
                match attr {
                    "linguist-generated" | "linguist-generated=true" | "-diff" | "binary" => {
                        generated = Some(true)
                    }
                    "-linguist-generated" | "linguist-generated=false" | "!linguist-generated" => {
                        generated = Some(false)
                    }
                    _ => {}
                }
            }
            if let Some(generated) = generated {
                rules.push((pattern.to_string(), generated));
            }
        }
        Self { rules }
    }

    /// True when `path`, relative to the repository root with `/` separators, is generated.
    pub fn is_generated(&self, path: &str) -> bool {
        self.rules
            .iter()
            .rev()
            .find(|(pattern, _)| matches(pattern, path))
            .is_some_and(|(_, generated)| *generated)
    }
}

/// Matches a `.gitattributes` pattern: one without a `/` matches the file name at any depth;
/// one with a `/` matches the whole path from the root.
fn matches(pattern: &str, path: &str) -> bool {
    let path = path.trim_start_matches('/');
    if pattern.contains('/') {
        glob(pattern.trim_start_matches('/').as_bytes(), path.as_bytes())
    } else {
        let name = path.rsplit('/').next().unwrap_or(path);
        glob(pattern.as_bytes(), name.as_bytes())
    }
}

/// git's wildmatch, enough of it for attributes: `*`, `?`, `[...]`, `\` escapes, and `**` as a
/// whole path component.
fn glob(pattern: &[u8], text: &[u8]) -> bool {
    match pattern {
        [] => text.is_empty(),
        [b'*', b'*', rest @ ..] => match rest {
            // `**/` matches zero or more whole directories.
            [b'/', rest @ ..] => {
                glob(rest, text)
                    || text
                        .iter()
                        .enumerate()
                        .filter(|(_, c)| **c == b'/')
                        .any(|(at, _)| glob(rest, &text[at + 1..]))
            }
            // A trailing `**`, or `/**` inside, matches anything.
            _ => (0..=text.len()).any(|at| glob(rest, &text[at..])),
        },
        [b'*', rest @ ..] => {
            let segment = text.iter().position(|c| *c == b'/').unwrap_or(text.len());
            (0..=segment).any(|at| glob(rest, &text[at..]))
        }
        [b'?', rest @ ..] => text.first().is_some_and(|c| *c != b'/') && glob(rest, &text[1..]),
        [b'[', rest @ ..] => match class(rest) {
            Some((negated, members, rest)) => {
                text.first()
                    .is_some_and(|c| *c != b'/' && in_class(members, *c) != negated)
                    && glob(rest, &text[1..])
            }
            None => text.first() == Some(&b'[') && glob(rest, &text[1..]),
        },
        [b'\\', c, rest @ ..] => text.first() == Some(c) && glob(rest, &text[1..]),
        [c, rest @ ..] => text.first() == Some(c) && glob(rest, &text[1..]),
    }
}

/// Splits a bracket class after its `[` into whether it is negated, its members and the pattern
/// after the `]`, or `None` when the class isn't closed.
fn class(pattern: &[u8]) -> Option<(bool, &[u8], &[u8])> {
    let (negated, body) = match pattern {
        [b'!' | b'^', rest @ ..] => (true, rest),
        _ => (false, pattern),
    };
    // A `]` right after the opening is a member, not the end.
    let close = body.iter().skip(1).position(|c| *c == b']')? + 1;
    Some((negated, &body[..close], &body[close + 1..]))
}

/// True when `c` is among a class's members, which may hold ranges such as `a-z`.
fn in_class(members: &[u8], c: u8) -> bool {
    let mut at = 0;
    while at < members.len() {
        if at + 2 < members.len() && members[at + 1] == b'-' {
            if (members[at]..=members[at + 2]).contains(&c) {
                return true;
            }
            at += 3;
        } else {
            if members[at] == c {
                return true;
            }
            at += 1;
        }
    }
    false
}
