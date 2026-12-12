//! The Circular server. Plan 01 built the database layer, plan 02 GitHub sync and plan 03
//! auth.
#![forbid(unsafe_code)]

pub mod auth;
pub mod db;
pub mod error;
pub mod sync;
