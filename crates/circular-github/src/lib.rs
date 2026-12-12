//! Circular's GitHub client: App authentication, the hand-written GraphQL and REST calls sync
//! makes, and webhook deliveries (plan 02 §3, D66).

mod auth;
mod client;
mod error;
mod oauth;
pub mod queries;
mod secret;
pub mod webhook;

#[cfg(feature = "testing")]
pub mod fake;

pub use auth::AppCredentials;
pub use client::{GitHub, Query};
pub use error::GitHubError;
pub use oauth::{OAuthApp, UserTokens};
pub use secret::Secret;
pub use webhook::{Delivery, Signal, WebhookSecret};
