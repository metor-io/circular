//! Splitting GitHub bodies into prose and metadata, and joining them back (plan 01 §4.3).

use serde::{Deserialize, Serialize};

use super::{LinkKind, META_VERSION, Meta, MetaError, MetaState, Predecessor};
use crate::issue::IssueRef;

const START: &str = "<!-- circular";
const END: &str = "-->";
/// What [`MetaState::join`] puts between the prose and the block.
const SEPARATOR: &str = "\n\n";

/// Whether `line` opens a metadata block: exactly `<!-- circular`, ignoring trailing whitespace
/// and the line ending.
pub fn is_block_start(line: &str) -> bool {
    line.trim_end() == START
}

fn is_block_end(line: &str) -> bool {
    line.trim_end() == END
}

/// One block found in a body, as byte offsets into it.
struct Found {
    start: usize,
    end: usize,
    /// The TOML between the marker lines; `None` when the block is unterminated.
    inner: Option<String>,
}

impl MetaState {
    /// Splits a GitHub issue body into its prose and its metadata block.
    ///
    /// A block is recognized anywhere in the body, though [`join`](Self::join) always writes it
    /// at the end. The prose is the body with the block removed, along with the blank line
    /// before it when it ends the body; everything else is byte-exact. `own` is the issue the
    /// body belongs to, when known, for the self-link check.
    pub fn split(body: &str, own: Option<&IssueRef>) -> (String, MetaState) {
        let blocks = find_blocks(body);
        let Some(last) = blocks.last() else {
            return (body.to_owned(), MetaState::Absent);
        };

        let mut prose = String::with_capacity(body.len());
        let mut at = 0;
        for b in &blocks {
            prose.push_str(&body[at..b.start]);
            at = b.end;
        }
        let tail = &body[last.end..];
        if tail.trim().is_empty() {
            strip_separator(&mut prose);
        } else {
            prose.push_str(tail);
        }

        let raw: String = blocks.iter().map(|b| &body[b.start..b.end]).collect();
        let invalid = |error| MetaState::Invalid {
            raw: raw.clone(),
            error,
        };
        let state = match blocks.as_slice() {
            [one] => match &one.inner {
                None => invalid(MetaError::UnterminatedBlock),
                Some(inner) => match decode(inner, own) {
                    Ok(meta) => MetaState::Valid(meta),
                    Err(Decoded::Unsupported(version)) => MetaState::Unsupported {
                        raw: raw.clone(),
                        version,
                    },
                    Err(Decoded::Invalid(error)) => invalid(error),
                },
            },
            many => invalid(MetaError::MultipleBlocks { count: many.len() }),
        };
        (prose, state)
    }

    /// Rebuilds a GitHub issue body from `prose` and this metadata.
    ///
    /// Valid metadata is validated and encoded canonically, so the same metadata always gives the
    /// same bytes; empty metadata writes no block (D61). An invalid or unsupported block is put
    /// back byte for byte (D40). The block always goes at the end, after a blank line.
    pub fn join(&self, prose: &str) -> Result<String, MetaError> {
        if prose.lines().any(is_block_start) {
            return Err(MetaError::MultipleBlocks { count: 2 });
        }
        let block = match self {
            MetaState::Absent => return Ok(prose.to_owned()),
            MetaState::Valid(m) if m.is_empty() => return Ok(prose.to_owned()),
            MetaState::Valid(m) => encode(m)?,
            MetaState::Invalid { raw, .. } | MetaState::Unsupported { raw, .. } => raw.clone(),
        };
        if prose.is_empty() {
            return Ok(block);
        }
        Ok(format!("{prose}{SEPARATOR}{block}"))
    }
}

/// Finds every block in `body`. An unterminated block runs to the end of the body.
fn find_blocks(body: &str) -> Vec<Found> {
    let mut lines = Vec::new();
    let mut offset = 0;
    for line in body.split_inclusive('\n') {
        lines.push((offset, line));
        offset += line.len();
    }

    let mut found = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let (start, line) = lines[i];
        if !is_block_start(line) {
            i += 1;
            continue;
        }
        match (i + 1..lines.len()).find(|&j| is_block_end(lines[j].1)) {
            Some(j) => {
                let inner = lines[i + 1..j].iter().map(|(_, l)| *l).collect();
                let (end_at, end_line) = lines[j];
                found.push(Found {
                    start,
                    end: end_at + end_line.len(),
                    inner: Some(inner),
                });
                i = j + 1;
            }
            None => {
                found.push(Found {
                    start,
                    end: body.len(),
                    inner: None,
                });
                break;
            }
        }
    }
    found
}

/// Removes the blank line before a block that ends the body: the `\n\n` that `join` writes, or
/// up to two line endings of a hand-written body.
fn strip_separator(prose: &mut String) {
    if prose.ends_with(SEPARATOR) {
        prose.truncate(prose.len() - SEPARATOR.len());
        return;
    }
    for _ in 0..2 {
        if prose.ends_with("\r\n") {
            prose.truncate(prose.len() - 2);
        } else if prose.ends_with('\n') {
            prose.truncate(prose.len() - 1);
        } else {
            break;
        }
    }
}

/// Why a block's TOML didn't decode to [`Meta`].
enum Decoded {
    Unsupported(i64),
    Invalid(MetaError),
}

impl From<MetaError> for Decoded {
    fn from(e: MetaError) -> Self {
        Self::Invalid(e)
    }
}

/// The block's TOML as written, before issue references are checked.
#[derive(Deserialize)]
struct WireIn {
    #[serde(default)]
    predecessors: Vec<PredecessorIn>,
}

#[derive(Deserialize)]
struct PredecessorIn {
    issue: String,
    kind: LinkKind,
    #[serde(default)]
    lag_days: i32,
}

/// The block's TOML as `encode` writes it: fixed key order, `version` first.
#[derive(Serialize)]
struct WireOut<'a> {
    version: i64,
    predecessors: &'a [Predecessor],
}

const ROOT_KEYS: &[&str] = &["version", "predecessors"];
const PREDECESSOR_KEYS: &[&str] = &["issue", "kind", "lag_days"];

/// Decodes the TOML between a block's marker lines.
///
/// The version is checked before anything else, so a newer schema's keys read as
/// `Unsupported` rather than `UnknownKey`.
fn decode(inner: &str, own: Option<&IssueRef>) -> Result<Meta, Decoded> {
    // D64: GitHub's HTML would end the comment here, whatever the TOML means.
    if inner.contains(END) {
        return Err(MetaError::TerminatorInBlock.into());
    }
    let syntax = |message: String| MetaError::TomlSyntax { message };
    let table: toml::Table = inner
        .parse()
        .map_err(|e: toml::de::Error| syntax(e.message().to_owned()))?;

    match table.get("version") {
        None => return Err(MetaError::VersionMissing.into()),
        Some(toml::Value::Integer(v)) if *v == META_VERSION => {}
        Some(toml::Value::Integer(v)) => return Err(Decoded::Unsupported(*v)),
        Some(_) => return Err(syntax("version must be an integer".into()).into()),
    }
    if let Some(key) = table.keys().find(|k| !ROOT_KEYS.contains(&k.as_str())) {
        return Err(MetaError::UnknownKey { path: key.clone() }.into());
    }
    if let Some(toml::Value::Array(preds)) = table.get("predecessors") {
        for (i, p) in preds.iter().enumerate() {
            let Some(p) = p.as_table() else { continue };
            if let Some(key) = p.keys().find(|k| !PREDECESSOR_KEYS.contains(&k.as_str())) {
                let path = format!("predecessors[{i}].{key}");
                return Err(MetaError::UnknownKey { path }.into());
            }
        }
    }

    let wire: WireIn = toml::Value::Table(table)
        .try_into()
        .map_err(|e: toml::de::Error| syntax(e.message().to_owned()))?;
    let predecessors = wire
        .predecessors
        .into_iter()
        .map(|p| {
            let issue =
                IssueRef::parse(&p.issue).map_err(|_| MetaError::BadIssueRef { value: p.issue })?;
            Ok(Predecessor {
                issue,
                kind: p.kind,
                lag_days: p.lag_days,
            })
        })
        .collect::<Result<Vec<_>, MetaError>>()?;
    let meta = Meta { predecessors };
    meta.validate(own)?;
    Ok(meta)
}

/// Encodes valid, non-empty metadata as a complete block, markers included.
fn encode(meta: &Meta) -> Result<String, MetaError> {
    meta.validate(None)?;
    let mut toml = toml::to_string(&WireOut {
        version: META_VERSION,
        predecessors: &meta.predecessors,
    })
    .map_err(|e| MetaError::TomlSyntax {
        message: e.to_string(),
    })?;
    // D64: nothing in the v1 schema can produce it, but a future field must not end the block.
    if toml.contains(END) {
        return Err(MetaError::TerminatorInBlock);
    }
    if !toml.ends_with('\n') {
        toml.push('\n');
    }
    Ok(format!("{START}\n{toml}{END}\n"))
}
