//! The write path's tables (plan 05 §6): job leases and status intents. Jobs themselves are
//! `write_job` objects, so they stream to clients.

use sea_orm_migration::prelude::*;

use super::run;

#[derive(DeriveMigrationName)]
pub struct Migration;

const UP: &[&str] = &[
    // One row per unfinished job. Workers claim with FOR UPDATE SKIP LOCKED.
    "CREATE TABLE write_job_leases (
       job          text PRIMARY KEY,
       workspace    text NOT NULL,
       created_at   timestamptz NOT NULL DEFAULT now(),
       not_before   timestamptz NOT NULL DEFAULT now(),
       leased_until timestamptz,
       -- Issues the job touches, so jobs for one issue run in order.
       issues       text[] NOT NULL DEFAULT '{}')",
    "CREATE INDEX write_job_leases_due ON write_job_leases (not_before, created_at)",
    // What Circular last wrote to an item's status, for reassertion (D43).
    "CREATE TABLE status_intents (
       item       text PRIMARY KEY,
       option     text NOT NULL,
       written_at timestamptz NOT NULL DEFAULT now(),
       used       boolean NOT NULL DEFAULT false)",
    "CREATE INDEX objects_write_job_state ON objects ((payload->>'state')) WHERE type = 'write_job'",
];

const DOWN: &[&str] = &[
    "DROP INDEX objects_write_job_state",
    "DROP TABLE status_intents",
    "DROP TABLE write_job_leases",
];

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        run(manager, UP).await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        run(manager, DOWN).await
    }
}
