//! The Circular server. Plan 01 built the database layer, plan 02 GitHub sync, plan 03 auth and
//! plan 04 the HTTP API and watch hub.
#![forbid(unsafe_code)]

pub mod auth;
pub mod config;
pub mod db;
pub mod error;
pub mod http;
pub mod live;
pub mod hub;
pub mod replica;
pub mod search;
pub mod sync;
