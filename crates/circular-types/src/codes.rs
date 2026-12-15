//! The global error-code registry.
//!
//! Every error in Circular carries a [`Code`] from this single list, so the CLI shows the same
//! `CIR-NNNN` whether a failure was detected locally or reported by the server. Numbers are
//! stable and never reused: `codes.lock` is an append-only ledger checked by the tests, and
//! `docs/errors.md` is generated from [`REGISTRY`] by `just gen-errors`.

use core::fmt;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

macro_rules! codes {
    (@status -) => { None };
    (@status $s:literal) => { Some($s) };
    ($( $v:ident = $num:literal, $name:literal, $status:tt, $help:literal; )*) => {
        /// A registered error code.
        ///
        /// `Unknown` stands in for a code this build doesn't know, such as one sent by a newer
        /// server. It is the only variant without a registry entry.
        #[repr(u16)]
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
        pub enum Code {
            Unknown = 0,
            $($v = $num,)*
        }

        /// Every registered code in ascending numeric order; excludes [`Code::Unknown`].
        pub const REGISTRY: &[Code] = &[$(Code::$v,)*];

        impl Code {
            /// The display id, such as `"CIR-1004"`.
            pub const fn as_str(self) -> &'static str {
                match self {
                    Self::Unknown => "CIR-0000",
                    $(Self::$v => concat!("CIR-", stringify!($num)),)*
                }
            }

            /// The snake_case name sent on the wire, such as `"task_cycle"`.
            pub const fn name(self) -> &'static str {
                match self {
                    Self::Unknown => "unknown",
                    $(Self::$v => $name,)*
                }
            }

            /// The registered HTTP status, or `None` for codes never sent over HTTP.
            pub const fn http_status_opt(self) -> Option<u16> {
                match self {
                    Self::Unknown => None,
                    $(Self::$v => codes!(@status $status),)*
                }
            }

            /// One line of advice shown under the error message. `Unknown` shares the advice of
            /// [`Code::ClientUnknownCode`], the registered code for the same situation.
            pub const fn help(self) -> &'static str {
                match self {
                    Self::Unknown => Self::ClientUnknownCode.help(),
                    $(Self::$v => $help,)*
                }
            }

            /// The registered code with this number; `None` for 0 and unissued numbers.
            pub const fn by_number(n: u16) -> Option<Code> {
                match n {
                    $($num => Some(Self::$v),)*
                    _ => None,
                }
            }
        }
    };
}

codes! {
    // 1000–1099: metadata block (plan 01 §4)
    MetaTomlSyntax = 1001, "meta_toml_syntax", 422, "the circular metadata block is not valid TOML of the expected shape; fix it on GitHub or reset the metadata";
    MetaVersionMissing = 1002, "meta_version_missing", 422, "the metadata block needs `version = 1`";
    MetaVersionUnsupported = 1003, "meta_version_unsupported", 422, "the metadata block was written by a newer Circular; upgrade, or reset the metadata";
    MetaUnknownKey = 1004, "meta_unknown_key", 422, "the metadata block has a key Circular doesn't know; remove it or reset the metadata";
    MetaBadIssueRef = 1005, "meta_bad_issue_ref", 422, "issue references look like owner/repo#123";
    MetaDuplicatePredecessor = 1006, "meta_duplicate_predecessor", 422, "list each predecessor and link kind once";
    MetaSelfPredecessor = 1007, "meta_self_predecessor", 422, "an issue can't be its own predecessor";
    MetaFsWithoutLag = 1008, "meta_fs_without_lag", 422, "a finish-to-start link without lag is a native GitHub dependency; remove it from the block";
    MetaMultipleBlocks = 1009, "meta_multiple_blocks", 422, "an issue body may hold one circular metadata block; merge or remove the others";
    MetaTerminatorInBlock = 1010, "meta_terminator_in_block", 422, "metadata values can't contain `-->`, which would end the block";
    BadLocalId = 1011, "bad_local_id", 422, "Circular ids are a kind prefix and a ULID, such as ws_01JF8ZQK3V7W9X2Y4Z6A8B0C1D";
    EmptyNodeId = 1012, "empty_node_id", 422, "GitHub node ids are non-empty strings";
    MetaUnterminatedBlock = 1013, "meta_unterminated_block", 422, "the metadata block has no closing `-->` line, which hides the rest of the body on GitHub";
    BadRequest = 1014, "bad_request", 400, "the request was malformed; see the message";
    MappingInvalid = 1015, "mapping_invalid", 422, "a mapped field is missing from the Project or has the wrong type for its role";
    PatchInvalid = 1016, "patch_invalid", 422, "the edit names a field, option or value this workspace doesn't have; see the message";
    QueryInvalid = 1017, "query_invalid", 422, "the search query has a term that doesn't parse or names nothing in this workspace; see the message";
    SlugInvalid = 1018, "slug_invalid", 422, "a workspace slug is 2 to 40 lowercase letters, digits and single dashes, and not a reserved path";
    SlugTaken = 1019, "slug_taken", 409, "another workspace uses that slug; pick another";
    ScheduleCycle = 1020, "schedule_cycle", 422, "the link would make an issue wait on itself through its successors; remove a link on the path first";
    LinkSelf = 1021, "link_self", 422, "an issue can't be linked to itself";
    ChartRowUnknown = 1022, "chart_row_unknown", 422, "a chart's members must be issues in the workspace's Project; the details list those that aren't";
    ChartNameEmpty = 1023, "chart_name_empty", 422, "give the chart a name";
    LineNotCommentable = 1024, "line_not_commentable", 422, "GitHub takes line comments only inside its diff of the file, within one hunk; comment on the file as a whole instead";
    SuggestionInvalid = 1025, "suggestion_invalid", 422, "two of the suggestions change the same lines; apply one, then ask for the other on the new revision";
    SuggestionMissing = 1026, "suggestion_missing", 422, "the comment holds no suggestion block; pick a comment that suggests a change";
    SuggestionAmbiguous = 1027, "suggestion_ambiguous", 422, "the comment holds more than one suggestion block, so which to apply is unclear; apply it on GitHub or split it";
    SuggestionLeftSide = 1028, "suggestion_left_side", 422, "the thread is on the old side of the diff, which a commit can't change";
    SuggestionOutOfRange = 1029, "suggestion_out_of_range", 422, "the thread's lines aren't in the head's file; the file changed since the suggestion was written";
    BulkTooLarge = 1030, "bulk_too_large", 422, "the bulk edit names more issues than the server's `max_bulk_issues` allows; edit fewer at once";
    // 2000–2999: auth (plan 03)
    Unauthenticated = 2001, "unauthenticated", 401, "send a valid session token as `Authorization: Bearer …`; sign in again if it was lost";
    TokenExpired = 2002, "token_expired", 401, "the token is past its expiry; sign in again";
    Forbidden = 2003, "forbidden", 403, "your role doesn't allow this here; ask a workspace or server admin";
    SessionEnded = 2004, "session_ended", 401, "the session was signed out, revoked or expired; sign in again";
    SigninFailed = 2005, "signin_failed", 502, "GitHub couldn't complete the sign-in; try again, and check the App's client id and secret if it persists";
    SigninNotMember = 2006, "signin_not_member", 403, "you aren't in a workspace team, invited, or a server admin; ask an admin to add you";
    SigninExpired = 2007, "signin_expired", 400, "this sign-in expired or was already used; start again";
    ReturnToInvalid = 2008, "return_to_invalid", 400, "return_to must be a path on this server or http://127.0.0.1:<port>/…";
    UserTokenMissing = 2009, "user_token_missing", 401, "Circular has no working GitHub token for you; sign in again to write to GitHub";
    KeyFileInvalid = 2010, "key_file_invalid", -, "check the key file path and that it holds a key `circular auth init` wrote";
    KeyExists = 2011, "key_exists", -, "a key file is already there; pass --force to replace it, which ends every session or makes stored tokens unreadable";
    SealFailed = 2012, "seal_failed", 500, "a stored GitHub token couldn't be decrypted; the data key may have changed, so the user must sign in again";
    MintFailed = 2013, "mint_failed", 500, "internal: the server couldn't build a session token";
    // 3000–3999: server and database
    DbWrongObjectType = 3001, "db_wrong_object_type", 500, "internal: row type mismatch";
    DbCorruptPayload = 3002, "db_corrupt_payload", 500, "internal: stored payload failed to decode";
    DbBadEventOp = 3003, "db_bad_event_op", 500, "internal: unknown event op";
    VersionConflict = 3004, "version_conflict", 409, "the object changed; re-read it and retry";
    NotFound = 3005, "not_found", 404, "no object with that id";
    Unavailable = 3006, "unavailable", 503, "the server is temporarily unavailable; retry";
    MigrationFailed = 3007, "migration_failed", -, "check database connectivity and migration state";
    Database = 3008, "database", 500, "a database error occurred; see the server logs";
    ResyncRequired = 3009, "resync_required", 410, "events were pruned; reload the snapshot and watch from its version";
    PayloadTooLarge = 3010, "payload_too_large", 413, "the request body is over the server's limit";
    ServerConfig = 3011, "server_config", -, "fix the server configuration file; see the message";
    ServerIo = 3012, "server_io", -, "the server could not bind or serve its socket; check the listen address";
    EditConflict = 3013, "edit_conflict", 409, "the description changed on GitHub since you started editing; merge your text into the current version and save again";
    ModelInvalid = 3014, "model_invalid", -, "the embedding model directory must hold bge-small-en-v1.5's model.safetensors, tokenizer.json and config.json";
    ChartStale = 3015, "chart_stale", 409, "the chart changed since this edit started; apply the edit to the chart in the details and save again";
    ScheduleStale = 3016, "schedule_stale", 409, "dates or links changed since the preview; show the outcome in the details and confirm again";
    DocTooLarge = 3017, "doc_too_large", 413, "the description would be longer than GitHub allows; shorten it";
    DocChanged = 3018, "doc_changed", 409, "the description changed on GitHub and was merged into the draft; check it and save again";
    SaveInProgress = 3019, "save_in_progress", 409, "someone is saving this draft; wait for it to finish";
    DocNotLive = 3020, "doc_not_live", 409, "the draft has no session in that epoch; rejoin it";
    DocPathTaken = 3021, "doc_path_taken", 409, "a file already has that path; choose another name or folder";
    DocHasDraft = 3022, "doc_has_draft", 409, "the document has unsaved changes; save them before moving or deleting it";
    DocNotMarkdown = 3023, "doc_not_markdown", 422, "only Markdown files (.md or .markdown) open as documents";
    PullHeadMoved = 3024, "pull_head_moved", 409, "the pull request's head moved since you looked; review what changed, then try again with the new head";
    ThreadOutdated = 3025, "thread_outdated", 409, "the suggestion's lines changed since it was written; ask for a new suggestion on the current revision";
    BlobTooLarge = 3026, "blob_too_large", 413, "the file is over 10 MiB, which Circular never reads; comment on the file as a whole or view it on GitHub";
    DocNeedsPull = 3027, "doc_needs_pull", 409, "a document is edited only inside a pull request; press Edit to open one, then save there";
    // 4000–4999: GitHub and sync (plan 02)
    GithubHttp = 4001, "github_http", 502, "GitHub returned an HTTP error; see the message, and GitHub's status page if it persists";
    GithubGraphql = 4002, "github_graphql", 502, "a GitHub GraphQL query returned errors; see the message";
    GithubRateLimited = 4003, "github_rate_limited", 503, "GitHub's rate limit is exhausted; sync resumes when it resets";
    GithubAuth = 4004, "github_auth", 502, "GitHub refused the App's credentials; check app_id, the private key and that the App is installed";
    GithubPrivateKey = 4005, "github_private_key", -, "the GitHub App private key must be the PEM file GitHub generated";
    WebhookSignatureInvalid = 4006, "webhook_signature_invalid", 401, "the delivery's X-Hub-Signature-256 doesn't match the webhook secret";
    GithubUnexpected = 4007, "github_unexpected", 502, "GitHub returned a response Circular doesn't understand";
    WebhookBadPayload = 4008, "webhook_bad_payload", 400, "the delivery is missing headers or isn't JSON";
    GithubConfig = 4009, "github_config", -, "check [server.github]: set app_id and private_key_path, or token_path (D112), and make every file it names readable";
    GithubOauth = 4010, "github_oauth", 502, "GitHub refused an OAuth exchange or refresh; see the message";
    AppNotInstalled = 4011, "app_not_installed", 422, "install the GitHub App on the organization that owns the Project";
    ProjectNotFound = 4012, "project_not_found", 404, "check the owner and number; only organization Projects are supported (D65)";
    GithubForbidden = 4013, "github_forbidden", 403, "GitHub refused the write: your account lacks access to that repository or Project; ask an org owner";
    JobFailed = 4014, "job_failed", -, "a queued write failed; see the job's failures and retry it";
    GithubTokenRejected = 4015, "github_token_rejected", 502, "GitHub rejected the server token at [server.github] token_path: it is invalid, expired or revoked; put a new token in the file and restart the server";
    DocsNotPermitted = 4016, "docs_not_permitted", 403, "the GitHub App lacks Contents or Pull requests access on this repository; an org owner must approve the App's new permissions";
    ReviewsNotPermitted = 4017, "reviews_not_permitted", 403, "the GitHub App lacks the Checks, Commit statuses or Merge queues read permission review needs (D161); an org owner must approve the App's new permissions";
    MergeRefused = 4018, "merge_refused", 409, "GitHub refused to merge or queue the pull request; its message in the details says why, such as a required review, a failing check or a disallowed method";
    HeadNotWritable = 4019, "head_not_writable", 403, "the head branch is in a fork you can't push to; ask its author to apply the suggestions, or to allow edits by maintainers";
    // 5000–5099: client (plan 04)
    ClientUnknownCode = 5010, "client_unknown_code", -, "the server sent an error code this client does not know; upgrade Circular";
    ClientTransport = 5011, "client_transport", -, "the server couldn't be reached; check the URL and network";
    ClientDecode = 5012, "client_decode", -, "the server's response didn't parse; client and server versions may differ";
    // 5100–5299: CLI and config (plan 12)
}

impl Code {
    /// The numeric part of the id, such as `1004`.
    pub const fn number(self) -> u16 {
        self as u16
    }

    /// The HTTP status to send; codes never meant for HTTP map to 500.
    pub const fn http_status(self) -> u16 {
        match self.http_status_opt() {
            Some(s) => s,
            None => 500,
        }
    }

    /// Parses an id such as `"CIR-1004"`; `"CIR-0000"` is [`Code::Unknown`].
    pub fn parse(id: &str) -> Option<Code> {
        match id.strip_prefix("CIR-")?.parse::<u16>().ok()? {
            0 => Some(Code::Unknown),
            n => Code::by_number(n),
        }
    }

    /// The registered code with this wire name, such as `"task_cycle"`.
    pub fn by_name(name: &str) -> Option<Code> {
        REGISTRY.iter().copied().find(|c| c.name() == name)
    }
}

/// Error returned when parsing a string that is not a registered [`Code`].
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("unknown error code {0:?}")]
pub struct UnknownCode(pub String);

impl core::str::FromStr for Code {
    type Err = UnknownCode;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s).ok_or_else(|| UnknownCode(s.to_owned()))
    }
}

impl fmt::Display for Code {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl Serialize for Code {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for Code {
    /// Unknown ids decode to `Code::Unknown` so old clients can read newer servers' errors.
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = std::borrow::Cow::<'de, str>::deserialize(d)?;
        Ok(Code::parse(&s).unwrap_or(Code::Unknown))
    }
}

/// An error that carries a registered [`Code`].
pub trait Coded {
    /// The code identifying this error.
    fn code(&self) -> Code;

    /// The HTTP status for this error, from the registry.
    fn http_status(&self) -> u16 {
        self.code().http_status()
    }
}

/// Implements [`Coded`] and [`miette::Diagnostic`] for an error type.
///
/// The closure maps a reference to the error to its [`Code`]; the diagnostic's code and help
/// strings then come from the registry. `#[diagnostic(code(..))]` can't be used for this because
/// it takes a path, and `CIR-1004` isn't one.
///
/// ```ignore
/// coded_diagnostic!(MyError, |e| match e {
///     MyError::NotFound(_) => Code::NotFound,
///     MyError::Io(_) => Code::Io,
/// });
/// ```
#[macro_export]
macro_rules! coded_diagnostic {
    ($ty:ty, |$e:ident| $code:expr) => {
        impl $crate::codes::Coded for $ty {
            fn code(&self) -> $crate::codes::Code {
                let $e = self;
                $code
            }
        }

        impl $crate::__miette::Diagnostic for $ty {
            fn code<'a>(&'a self) -> Option<Box<dyn core::fmt::Display + 'a>> {
                Some(Box::new($crate::codes::Coded::code(self).as_str()))
            }

            fn help<'a>(&'a self) -> Option<Box<dyn core::fmt::Display + 'a>> {
                Some(Box::new($crate::codes::Coded::code(self).help()))
            }
        }
    };
}

#[cfg(test)]
mod tests;
