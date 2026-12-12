//! The metadata block: structured data GitHub can't hold, kept as TOML inside an HTML comment at
//! the end of an issue body (D27, D38).
//!
//! ```text
//! The issue's prose.
//!
//! <!-- circular
//! version = 1
//!
//! [[predecessors]]
//! issue = "metor-io/ci#42"
//! kind = "ss"
//! lag_days = 2
//! -->
//! ```
//!
//! [`MetaState::split`] and [`MetaState::join`] convert between a GitHub body and prose plus
//! metadata. A block that doesn't parse is kept byte for byte and reported, never rewritten
//! (D40).

mod codec;

use serde::{Deserialize, Serialize};

use crate::coded_diagnostic;
use crate::codes::Code;
use crate::issue::IssueRef;

pub use codec::is_block_start;

/// The block schema version this build reads and writes.
pub const META_VERSION: i64 = 1;

/// The parsed contents of a valid block (D38).
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
pub struct Meta {
    #[serde(default)]
    pub predecessors: Vec<Predecessor>,
}

/// A predecessor link that GitHub's native "blocked by" can't express (D16, D18): any SS, FF or
/// SF link, and an FS link with a lag.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Predecessor {
    pub issue: IssueRef,
    pub kind: LinkKind,
    /// Days added to the constraint (D49); negative for a lead.
    #[serde(default)]
    pub lag_days: i32,
}

/// The four predecessor link kinds (D16).
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[serde(rename_all = "snake_case")]
pub enum LinkKind {
    /// Finish-to-start.
    Fs,
    /// Start-to-start.
    Ss,
    /// Finish-to-finish.
    Ff,
    /// Start-to-finish.
    Sf,
}

impl LinkKind {
    /// The name the block uses, such as `"ss"`.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Fs => "fs",
            Self::Ss => "ss",
            Self::Ff => "ff",
            Self::Sf => "sf",
        }
    }
}

impl core::fmt::Display for LinkKind {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// What an issue body's metadata block holds.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum MetaState {
    /// No block (D61).
    #[default]
    Absent,
    Valid(Meta),
    /// A block that doesn't parse or validate. `raw` is its exact text, markers included, kept
    /// until someone fixes it on GitHub or resets the metadata (D40).
    Invalid {
        raw: String,
        error: MetaError,
    },
    /// A block with a `version` this build doesn't know. Read-only, like `Invalid`.
    Unsupported {
        raw: String,
        version: i64,
    },
}

impl MetaState {
    /// The metadata, if the block is valid or absent (which reads as empty).
    pub fn meta(&self) -> Option<Meta> {
        match self {
            Self::Absent => Some(Meta::default()),
            Self::Valid(m) => Some(m.clone()),
            Self::Invalid { .. } | Self::Unsupported { .. } => None,
        }
    }

    /// Why the block can't be read, if it can't.
    pub fn error(&self) -> Option<MetaError> {
        match self {
            Self::Absent | Self::Valid(_) => None,
            Self::Invalid { error, .. } => Some(error.clone()),
            Self::Unsupported { version, .. } => {
                Some(MetaError::VersionUnsupported { version: *version })
            }
        }
    }
}

/// Why a metadata block can't be read or written.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[serde(tag = "reason", rename_all = "snake_case")]
pub enum MetaError {
    #[error("metadata block is not valid: {message}")]
    TomlSyntax { message: String },
    #[error("metadata block has no version")]
    VersionMissing,
    #[error("metadata block has version {version}; this build reads version {META_VERSION}")]
    VersionUnsupported { version: i64 },
    #[error("metadata block has unknown key {path}")]
    UnknownKey { path: String },
    #[error("invalid issue reference {value:?}: expected owner/repo#123")]
    BadIssueRef { value: String },
    #[error("predecessor {issue} ({kind}) is listed twice")]
    DuplicatePredecessor { issue: IssueRef, kind: LinkKind },
    #[error("issue {issue} is its own predecessor")]
    SelfPredecessor { issue: IssueRef },
    #[error("finish-to-start link to {issue} has no lag; it belongs in a native GitHub dependency")]
    FsWithoutLag { issue: IssueRef },
    #[error("body holds {count} metadata blocks")]
    MultipleBlocks { count: usize },
    #[error("metadata contains `-->`, which would end the block")]
    TerminatorInBlock,
    #[error("metadata block has no closing `-->` line")]
    UnterminatedBlock,
}

coded_diagnostic!(MetaError, |e| match e {
    MetaError::TomlSyntax { .. } => Code::MetaTomlSyntax,
    MetaError::VersionMissing => Code::MetaVersionMissing,
    MetaError::VersionUnsupported { .. } => Code::MetaVersionUnsupported,
    MetaError::UnknownKey { .. } => Code::MetaUnknownKey,
    MetaError::BadIssueRef { .. } => Code::MetaBadIssueRef,
    MetaError::DuplicatePredecessor { .. } => Code::MetaDuplicatePredecessor,
    MetaError::SelfPredecessor { .. } => Code::MetaSelfPredecessor,
    MetaError::FsWithoutLag { .. } => Code::MetaFsWithoutLag,
    MetaError::MultipleBlocks { .. } => Code::MetaMultipleBlocks,
    MetaError::TerminatorInBlock => Code::MetaTerminatorInBlock,
    MetaError::UnterminatedBlock => Code::MetaUnterminatedBlock,
});

impl Meta {
    /// Whether the block would be empty, in which case none is written (D61).
    pub fn is_empty(&self) -> bool {
        self.predecessors.is_empty()
    }

    /// Checks the rules of plan 01 §4.1 and reports the first broken one. `own` is the issue the
    /// block belongs to, when known, for the self-link check.
    pub fn validate(&self, own: Option<&IssueRef>) -> Result<(), MetaError> {
        for (i, p) in self.predecessors.iter().enumerate() {
            if own.is_some_and(|o| o.same_issue(&p.issue)) {
                return Err(MetaError::SelfPredecessor {
                    issue: p.issue.clone(),
                });
            }
            if p.kind == LinkKind::Fs && p.lag_days == 0 {
                return Err(MetaError::FsWithoutLag {
                    issue: p.issue.clone(),
                });
            }
            let dup = self.predecessors[..i]
                .iter()
                .any(|q| q.kind == p.kind && q.issue.same_issue(&p.issue));
            if dup {
                return Err(MetaError::DuplicatePredecessor {
                    issue: p.issue.clone(),
                    kind: p.kind,
                });
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
