//! Circular's GitHub client: App authentication, the hand-written GraphQL and REST calls sync
//! makes, and webhook deliveries (plan 02 §3, D66).

mod auth;
mod client;
mod error;
mod features;
pub mod files;
pub mod mutation;
mod oauth;
pub mod pulls;
pub mod queries;
mod secret;
pub mod webhook;

#[cfg(feature = "testing")]
pub mod fake;

pub use auth::{AppCredentials, Credentials};
pub use client::{GitHub, Query, TOKEN_INSTALLATION};
pub use error::GitHubError;
pub use features::{Feature, Features};
pub use mutation::{DraftThread, FieldInput, Mutation, MutationError, NewField, Writer};
pub use oauth::{OAuthApp, UserTokens};
pub use secret::Secret;
pub use webhook::{Delivery, RevisionCause, Signal, WebhookSecret};
