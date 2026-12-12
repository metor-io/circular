//! Circular's auth primitives (plan 03 §3), adapted from `metor-ci-auth` (D32): the server's
//! session key, session biscuits and the policy they run, sealing for stored GitHub tokens, and
//! PKCE.
//!
//! The server holds one key (D73). A biscuit names only the session and the GitHub user (D76);
//! the server supplies the user's roles as facts on each request, and [`POLICY`] decides.

mod error;
mod keys;
mod pkce;
mod seal;
mod token;

pub use error::AuthError;
pub use keys::{DataKey, SessionKey, init};
pub use pkce::{Pkce, random_token};
pub use token::{
    BACKSTOP, Operation, POLICY, RequestFacts, Resource, SessionClaims, VerifiedToken,
};

#[cfg(test)]
mod tests;
