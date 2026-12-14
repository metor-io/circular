//! Typed client for the Circular API (plan 04 §7): [`Client`] for the HTTP routes, [`Watch`] for
//! a workspace's event stream, and [`Replica`], the pure reducer that keeps a workspace's objects
//! current. Builds natively and for wasm (D50).

mod backoff;
mod chart;
mod client;
mod error;
mod live;
mod pending;
mod replica;
mod time;
mod watch;
mod ws;

pub use backoff::Backoff;
pub use chart::ChartEdit;
pub use client::Client;
pub use error::{Error, Result};
pub use pending::{IssueView, Pending, PendingId, PullEdit};
pub use replica::{Column, PullDocument, Replica, Snapshot, Table};
pub use live::{Applied, LiveDoc};
pub use watch::{Outbox, Watch, WatchEvent};
