//! Runs schema migrations: `circular-migrate up`, `down`, `status` and so on.

use circular_server::db::Migrator;

#[tokio::main]
async fn main() {
    sea_orm_migration::cli::run_cli(Migrator).await;
}
