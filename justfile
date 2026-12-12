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
    cargo check -p circular-types -p circular-client -p circular-ui -p circular-web --target wasm32-unknown-unknown

# Build the web GUI bundle into dist/ (plan 07 §10, as metor-ci D66).
web:
    #!/usr/bin/env bash
    # wasm-bindgen output with content-hashed names, optimized with wasm-opt and precompressed
    # when those tools are available. `crates/circular-web/index.html` names the bundle as
    # __CIRCULAR_WEB_JS__ and __CIRCULAR_WEB_WASM__. Fonts and icons are compiled into the wasm
    # by metor-gpui.
    set -euo pipefail
    web=crates/circular-web
    target=${CARGO_TARGET_DIR:-target}
    cargo build -p circular-web --target wasm32-unknown-unknown --profile wasm-release
    rm -rf dist && mkdir -p dist
    out=$(mktemp -d)
    wasm-bindgen --target web --no-typescript --out-dir "$out" --out-name circular-web \
        "$target/wasm32-unknown-unknown/wasm-release/circular-web.wasm"
    if command -v wasm-opt >/dev/null; then
        wasm-opt -Oz -o "$out/circular-web_bg.wasm" "$out/circular-web_bg.wasm"
    else
        echo "warning: wasm-opt not found; the wasm stays unoptimized" >&2
    fi
    hash() { sha256sum "$1" | cut -c1-16; }
    wasm="circular-web-$(hash "$out/circular-web_bg.wasm").wasm"
    js="circular-web-$(hash "$out/circular-web.js").js"
    cp "$out/circular-web_bg.wasm" "dist/$wasm"
    cp "$out/circular-web.js" "dist/$js"
    sed -e "s|__CIRCULAR_WEB_JS__|/$js|g" -e "s|__CIRCULAR_WEB_WASM__|/$wasm|g" \
        "$web/index.html" > dist/index.html
    for f in "dist/$wasm" "dist/$js"; do
        gzip -k -9 "$f"
        if command -v brotli >/dev/null; then brotli -k -q 11 "$f"; fi
    done
    rm -rf "$out"
    mb() { [ -f "$1" ] && awk -v n="$(wc -c < "$1")" 'BEGIN { printf "%.1f MB", n / 1000000 }'; }
    echo "built dist/ ($js, $wasm: $(mb "dist/$wasm"), gzip $(mb "dist/$wasm.gz"), br $(mb "dist/$wasm.br"))"

# Build the web GUI quickly into dist-dev/: the wasm-dev profile, no wasm-opt, no compression
# and fixed names, which the server sends uncached. `circular serve --web-dir dist-dev` reads it
# on each request, so a rebuild needs only a reload.
web-dev:
    #!/usr/bin/env bash
    set -euo pipefail
    target=${CARGO_TARGET_DIR:-target}
    cargo build -p circular-web --target wasm32-unknown-unknown --profile wasm-dev
    mkdir -p dist-dev
    wasm-bindgen --target web --no-typescript --out-dir dist-dev --out-name circular-web \
        "$target/wasm32-unknown-unknown/wasm-dev/circular-web.wasm"
    mv dist-dev/circular-web_bg.wasm dist-dev/circular-web.wasm
    sed -e "s|__CIRCULAR_WEB_JS__|/circular-web.js|g" -e "s|__CIRCULAR_WEB_WASM__|/circular-web.wasm|g" \
        crates/circular-web/index.html > dist-dev/index.html
    awk -v n="$(wc -c < dist-dev/circular-web.wasm)" 'BEGIN { printf "built dist-dev/ (%.1f MB wasm)\n", n / 1000000 }'

# Serve .dev/demo for development: the GUI from dist-dev/ (`web-dev`) and a debug server
# without the embedded bundle. Rerun `just web-dev` and reload to see GUI changes.
dev: db-up web-dev
    #!/usr/bin/env bash
    set -euo pipefail
    cargo build -p circular
    cd .dev/demo
    [ -f keys/session.key ] || ../../target/debug/circular auth init keys
    exec ../../target/debug/circular serve --config circular.toml --web-dir ../../dist-dev

# Build the server binary with the web GUI embedded.
build-web: web
    cargo build -p circular --release --features web
