//! The Circular server. Plan 01 provides only the database layer: the schema, its migrations
//! and the write transaction.
#![forbid(unsafe_code)]

pub mod db;
pub mod error;
pub mod sync;
