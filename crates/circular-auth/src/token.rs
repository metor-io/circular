//! Session biscuits and the authorization policy (plan 03 §3.2).

use std::collections::HashMap;
use std::time::{Duration, SystemTime};

use biscuit_auth::builder::{date, fact, string};
use biscuit_auth::error::{FailedCheck, Logic, Token};
use biscuit_auth::{AuthorizerBuilder, AuthorizerLimits, Biscuit};
use circular_types::{Role, SessionId, UserId, WorkspaceId};

use crate::{AuthError, SessionKey};

/// The longest a biscuit is accepted, whatever its session says (gap-fill 3). Liveness comes
/// from the sliding session object.
pub const BACKSTOP: Duration = Duration::from_secs(365 * 24 * 3600);

/// The server's policy. Policies see only authority and authorizer facts, so a block appended
/// to a token can restrict it but never widen it.
pub const POLICY: &str = r#"
allow if server_admin(true);
allow if workspace($ws), role($ws, "admin");
allow if workspace($ws), role($ws, "member"), operation($op), ["read", "watch", "write", "system_write"].contains($op);
allow if resource("self");
deny if true;
"#;

/// Datalog limits for every run; metor-ci's, whose comment explains the generous time budget.
fn limits() -> AuthorizerLimits {
    AuthorizerLimits {
        max_time: Duration::from_secs(1),
        ..AuthorizerLimits::default()
    }
}

/// What a session biscuit says (D76).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionClaims {
    pub session: SessionId,
    pub user: UserId,
}

/// What a request does (plan 03 §3.2).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Operation {
    Read,
    Watch,
    /// A write to GitHub with the user's own token.
    Write,
    /// A write with the installation token that any member may trigger (D28).
    SystemWrite,
    /// Changing Circular-only settings: status categories, field mappings, access. Charts and
    /// views, which any member may edit (D9), are `Write`.
    Configure,
}

impl Operation {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Watch => "watch",
            Self::Write => "write",
            Self::SystemWrite => "system_write",
            Self::Configure => "configure",
        }
    }
}

/// What a request acts on.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Resource {
    /// Anything inside the workspace the request names.
    Workspace,
    /// The server itself: creating workspaces and other server-admin work.
    Server,
    /// The caller's own sessions and profile.
    OwnSelf,
}

impl Resource {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Workspace => "workspace",
            Self::Server => "server",
            Self::OwnSelf => "self",
        }
    }
}

/// The facts the server adds for one request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RequestFacts<'a> {
    pub op: Operation,
    pub resource: Resource,
    pub workspace: Option<&'a WorkspaceId>,
    /// The caller's memberships.
    pub roles: &'a [(WorkspaceId, Role)],
    pub server_admin: bool,
    pub now: SystemTime,
}

/// A biscuit whose signature checked out against the session key.
#[derive(Clone, Debug)]
pub struct VerifiedToken {
    biscuit: Biscuit,
    pub claims: SessionClaims,
}

fn unauth(e: impl std::fmt::Display) -> AuthError {
    AuthError::Unauthenticated(e.to_string())
}

impl SessionKey {
    /// Mints a session biscuit:
    /// ```text
    /// session("ses_…");
    /// user("U_…");
    /// check if time($t), $t <= <now + BACKSTOP>;
    /// ```
    pub fn mint(&self, claims: &SessionClaims, now: SystemTime) -> Result<String, AuthError> {
        let mint = |e: Token| AuthError::Mint(e.to_string());
        let exp = now + BACKSTOP;
        let params = HashMap::from([("exp".to_owned(), date(&exp))]);
        Biscuit::builder()
            .fact(fact("session", &[string(claims.session.as_str())]))
            .and_then(|b| b.fact(fact("user", &[string(claims.user.as_str())])))
            .and_then(|b| {
                b.code_with_params("check if time($t), $t <= {exp};", params, HashMap::new())
            })
            .and_then(|b| b.build(&self.0))
            .and_then(|t| t.to_base64())
            .map_err(mint)
    }

    /// Checks `token`'s signature and reads its claims. Anything wrong is `unauthenticated`.
    pub fn verify(&self, token: &str) -> Result<VerifiedToken, AuthError> {
        // Browsers send the token unpadded in a WebSocket subprotocol, where `=` isn't allowed.
        let mut token = token.trim().to_owned();
        token.extend(std::iter::repeat_n('=', (4 - token.len() % 4) % 4));
        let biscuit = Biscuit::from_base64(&token, self.0.public()).map_err(unauth)?;
        let mut authorizer = AuthorizerBuilder::new()
            .set_limits(limits())
            .build(&biscuit)
            .map_err(unauth)?;
        let sessions: Vec<(String,)> = authorizer
            .query("data($s) <- session($s)")
            .map_err(unauth)?;
        let users: Vec<(String,)> = authorizer.query("data($u) <- user($u)").map_err(unauth)?;
        let ([(session,)], [(user,)]) = (sessions.as_slice(), users.as_slice()) else {
            return Err(unauth("a session token names one session and one user"));
        };
        let session = SessionId::parse(session).map_err(unauth)?;
        if user.is_empty() {
            return Err(unauth("empty user"));
        }
        Ok(VerifiedToken {
            biscuit,
            claims: SessionClaims {
                session,
                user: UserId::from(user.clone()),
            },
        })
    }
}

impl VerifiedToken {
    /// Runs [`POLICY`] and the token's own checks against `facts`. A failed time check is
    /// `token_expired`; anything else that isn't allowed is `forbidden`.
    pub fn authorize(&self, facts: &RequestFacts<'_>) -> Result<(), AuthError> {
        let forbidden = |e: Token| AuthError::Forbidden {
            detail: e.to_string(),
        };
        let mut b = AuthorizerBuilder::new()
            .code(POLICY)
            .and_then(|b| b.fact(fact("operation", &[string(facts.op.as_str())])))
            .and_then(|b| b.fact(fact("resource", &[string(facts.resource.as_str())])))
            .and_then(|b| b.fact(fact("time", &[date(&facts.now)])))
            .map_err(forbidden)?;
        if let Some(ws) = facts.workspace {
            b = b
                .fact(fact("workspace", &[string(ws.as_str())]))
                .map_err(forbidden)?;
        }
        if facts.server_admin {
            b = b
                .fact(fact(
                    "server_admin",
                    &[biscuit_auth::builder::boolean(true)],
                ))
                .map_err(forbidden)?;
        }
        for (ws, role) in facts.roles {
            let role = match role {
                Role::Admin => "admin",
                Role::Member => "member",
            };
            b = b
                .fact(fact("role", &[string(ws.as_str()), string(role)]))
                .map_err(forbidden)?;
        }
        let mut authorizer = b
            .set_limits(limits())
            .build(&self.biscuit)
            .map_err(forbidden)?;
        match authorizer.authorize() {
            Ok(_) => Ok(()),
            Err(Token::FailedLogic(
                Logic::Unauthorized { ref checks, .. } | Logic::NoMatchingPolicy { ref checks },
            )) if failed(checks, "check if time(") => Err(AuthError::TokenExpired),
            Err(e) => Err(forbidden(e)),
        }
    }
}

fn failed(checks: &[FailedCheck], prefix: &str) -> bool {
    checks.iter().any(|c| match c {
        FailedCheck::Block(b) => b.rule.starts_with(prefix),
        FailedCheck::Authorizer(a) => a.rule.starts_with(prefix),
    })
}
