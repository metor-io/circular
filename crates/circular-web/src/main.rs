//! The wasm entry point. `just web` builds this binary and runs wasm-bindgen on it.
//!
//! Natively there is nothing to run: the GUI is `circular-ui`, which builds on the host for its
//! tests.

#![cfg_attr(target_family = "wasm", no_main)]

#[cfg(target_family = "wasm")]
#[wasm_bindgen::prelude::wasm_bindgen(start)]
pub fn start() {
    circular_ui::run();
}

#[cfg(not(target_family = "wasm"))]
fn main() {
    eprintln!("circular-web runs in the browser; build it with `just web`");
}
