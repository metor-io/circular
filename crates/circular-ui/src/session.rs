//! Who the app talks to and as whom: the server, the session token and `/me` (plan 07 §4.1).
//!
//! Signing in leaves the app: [`Session::begin_sign_in`] saves a PKCE verifier in this tab's
//! `sessionStorage` and goes to GitHub through the server. The server sends the browser back to
//! the page it left with a one-time `code`, which [`Handoff`] reads from the URL and the app
//! exchanges, with the verifier, for a session token (plan 03).

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use circular_client::{Client, Error};
use circular_types::api::{LoginParams, Me, MeWorkspace};
use circular_types::{Slug, WorkspaceId};
use gpui::{App, BorrowAppContext, Global};
use sha2::{Digest, Sha256};
use url::{Url, form_urlencoded};

use crate::platform::{self, Store};

const TOKEN_KEY: &str = "circular.session";
const VERIFIER_KEY: &str = "circular.verifier";

/// The connection to the server, held as a [`Global`].
///
/// With no token every route shows the sign-in page. Any 401 goes through [`Session::expire`],
/// which drops the token; the route stays, so signing in again returns to it.
pub struct Session {
    /// The client without a token, for sign-in.
    anonymous: Client,
    /// The client for the session token, when signed in.
    client: Option<Client>,
    /// `/me` as last fetched for this token.
    pub me: Option<Me>,
    /// Why the last session ended or a sign-in failed, for the sign-in page.
    pub notice: Option<String>,
    /// Incremented on every sign-in and sign-out, so background tasks for an old session can
    /// tell their results are stale.
    generation: u64,
}

impl Global for Session {}

impl Session {
    /// The session saved in `localStorage`, against the page's own origin.
    pub fn load() -> Self {
        let base = Url::parse(&format!("{}/", platform::origin()))
            .unwrap_or_else(|_| Url::parse("http://localhost/").expect("a valid URL"));
        let mut session = Self::new(Client::new(base));
        if let Some(token) = platform::load(Store::Local, TOKEN_KEY) {
            session.client = Some(session.anonymous.with_token(token));
        }
        session
    }

    /// A signed-out session against `client`'s server.
    pub fn new(client: Client) -> Self {
        Self {
            anonymous: client,
            client: None,
            me: None,
            notice: None,
            generation: 0,
        }
    }

    /// A session signed in as `client`, which carries its token, and not saved. For tests.
    pub fn with_client(client: Client) -> Self {
        let mut session = Self::new(Client::new(client.base().clone()));
        session.client = Some(client);
        session
    }

    /// The client for the session token.
    pub fn client(&self) -> Option<&Client> {
        self.client.as_ref()
    }

    /// The client with no token.
    pub fn anonymous(&self) -> &Client {
        &self.anonymous
    }

    pub fn is_signed_in(&self) -> bool {
        self.client.is_some()
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// The workspace `slug` names, now or formerly, and whether the slug is a former one.
    pub fn workspace_by_slug(&self, slug: &Slug) -> Option<(&MeWorkspace, bool)> {
        let workspaces = &self.me.as_ref()?.workspaces;
        if let Some(w) = workspaces.iter().find(|w| &w.slug == slug) {
            return Some((w, false));
        }
        workspaces
            .iter()
            .find(|w| w.former_slugs.contains(slug))
            .map(|w| (w, true))
    }

    /// The workspace with `id`.
    pub fn workspace(&self, id: &WorkspaceId) -> Option<&MeWorkspace> {
        self.me.as_ref()?.workspaces.iter().find(|w| &w.id == id)
    }

    /// Leaves for GitHub's sign-in, to come back to `return_to`, a path on this server.
    pub fn begin_sign_in(&mut self, return_to: &str) {
        let verifier = platform::random_token();
        platform::save(Store::Tab, VERIFIER_KEY, &verifier);
        let params = LoginParams {
            return_to: return_to.to_string(),
            challenge: URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes())),
        };
        match self.anonymous.login_url(&params) {
            Ok(url) => platform::open(url.as_str()),
            Err(e) => self.notice = Some(format!("Couldn't start signing in: {e}")),
        }
    }

    /// The verifier the last sign-in in this tab saved, taken so it is used once.
    pub fn take_verifier() -> Option<String> {
        let verifier = platform::load(Store::Tab, VERIFIER_KEY);
        platform::remove(Store::Tab, VERIFIER_KEY);
        verifier
    }

    /// Adopts `token` and saves it.
    pub fn sign_in(&mut self, token: String) {
        platform::save(Store::Local, TOKEN_KEY, &token);
        self.generation = self.generation.wrapping_add(1);
        self.notice = None;
        self.me = None;
        self.client = Some(self.anonymous.with_token(token));
    }

    /// Forgets the token, here and in `localStorage`.
    pub fn sign_out(&mut self) {
        platform::remove(Store::Local, TOKEN_KEY);
        self.generation = self.generation.wrapping_add(1);
        self.client = None;
        self.me = None;
    }

    /// Signs out if `error` says the token is no longer accepted. Returns whether it did.
    pub fn expire(error: &Error, cx: &mut App) -> bool {
        if !matches!(error, Error::Api { status: 401, .. }) {
            return false;
        }
        cx.update_global::<Self, _>(|session, _| {
            if session.is_signed_in() {
                session.notice = Some("Your session ended. Sign in again.".into());
            }
            session.sign_out();
        });
        true
    }

    /// The session global.
    pub fn get(cx: &App) -> &Self {
        cx.global::<Self>()
    }

    /// GitHub's web origin from `/me`, `https://github.com` before it loads.
    pub fn github_url(cx: &App) -> &str {
        cx.try_global::<Self>()
            .and_then(|s| s.me.as_ref())
            .map_or("https://github.com", |me| me.github_url.as_str())
    }
}

/// What a sign-in left in the URL when the server sent the browser back.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Handoff {
    /// The one-time code to exchange.
    Code(String),
    /// Why sign-in was refused: the error's code and message.
    Refused { code: String, message: String },
}

impl Handoff {
    /// The handoff in `location`, if any, and the location without it.
    pub fn take(location: &str) -> Option<(Self, String)> {
        let (path, query) = location.split_once('?')?;
        let mut code = None;
        let mut error = None;
        let mut message = None;
        let mut rest = form_urlencoded::Serializer::new(String::new());
        for (k, v) in form_urlencoded::parse(query.as_bytes()) {
            match k.as_ref() {
                "code" => code = Some(v.into_owned()),
                "error" => error = Some(v.into_owned()),
                "message" => message = Some(v.into_owned()),
                _ => {
                    rest.append_pair(&k, &v);
                }
            }
        }
        let handoff = match (code, error) {
            (_, Some(code)) => Self::Refused {
                code,
                message: message.unwrap_or_default(),
            },
            (Some(code), None) => Self::Code(code),
            (None, None) => return None,
        };
        let rest = rest.finish();
        let clean = if rest.is_empty() {
            path.to_string()
        } else {
            format!("{path}?{rest}")
        };
        Some((handoff, clean))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handoff_reads_and_strips_the_url() {
        assert_eq!(Handoff::take("/metor/issues"), None);
        assert_eq!(Handoff::take("/metor/issues?view=all"), None);
        assert_eq!(
            Handoff::take("/metor/issues?view=all&code=abc"),
            Some((Handoff::Code("abc".into()), "/metor/issues?view=all".into()))
        );
        assert_eq!(
            Handoff::take("/?error=CIR-2005&message=not+a+member"),
            Some((
                Handoff::Refused {
                    code: "CIR-2005".into(),
                    message: "not a member".into()
                },
                "/".into()
            ))
        );
    }

    #[test]
    fn verifier_is_used_once() {
        platform::save(Store::Tab, VERIFIER_KEY, "v");
        assert_eq!(Session::take_verifier().as_deref(), Some("v"));
        assert_eq!(Session::take_verifier(), None);
    }
}
