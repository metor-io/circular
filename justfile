export DATABASE_URL := env_var_or_default("DATABASE_URL", "postgres://circular@127.0.0.1:54339/circular")
pgdata := justfile_directory() / ".dev/pg"

default:
    @just --list

# Start the local dev Postgres (port 54339), creating it on first use.
db-up:
    test -d {{pgdata}} || initdb -D {{pgdata}} -U circular --auth=trust
    pg_ctl -D {{pgdata}} status >/dev/null || pg_ctl -D {{pgdata}} -l {{pgdata}}/log -w start -o "-p 54339 -k {{pgdata}} -c listen_addresses=127.0.0.1" || { tail -n 20 {{pgdata}}/log; exit 1; }
    createdb -h 127.0.0.1 -p 54339 -U circular circular 2>/dev/null || true

db-down:
    -pg_ctl -D {{pgdata}} stop

db-reset: db-down
    rm -rf {{pgdata}}
    just db-up migrate

migrate *args="up":
    cargo run -q -p circular -- migrate {{args}}

test *args:
    cargo nextest run --workspace {{args}}

# Append new codes to codes.lock and regenerate docs/errors.md.
gen-errors:
    UPDATE_CODES=1 cargo test -p circular-types --lib codes::

check:
    cargo clippy --workspace --all-targets -- -D warnings
    cargo check -p circular-types -p circular-client -p circular-ui --target wasm32-unknown-unknown
