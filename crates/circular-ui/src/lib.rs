//! Circular's GUI (plan 07): a platform-neutral gpui app on metor-gpui.
//!
//! It is plain gpui, built single-threaded for `wasm32-unknown-unknown` by `circular-web`.
//! Native builds exist for tests: the browser seams in [`platform`] keep their state in memory
//! there. A desktop build can reuse the crate unchanged (D50, D100).
//!
//! The pieces: [`route`] maps URLs to pages, [`session`] holds the token and `/me`,
//! [`workspace`] keeps the open workspace live, [`app`] is the root view, and [`views`] draws
//! the pages.

pub mod app;
pub mod board;
pub mod complete;
pub mod keys;
pub mod layout;
pub mod platform;
pub mod review;
pub mod route;
pub mod search;
pub mod session;
pub mod settings;
pub mod timeline;
pub mod views;
pub mod workspace;

use gpui::App;

pub use app::Root;

/// Installs the app's globals: metor-gpui's theme and fonts, the saved settings and session.
pub fn init(cx: &mut App) {
    metor_gpui::init(cx);
    settings::Settings::load().install(cx);
    cx.set_global(session::Session::load());
}

/// Starts the app in the browser: one window over the page's canvas.
#[cfg(target_family = "wasm")]
pub fn run() {
    use gpui::{AppContext, Bounds, TaskExt as _, WindowBounds, WindowOptions, px, size};

    gpui_platform::web_init();
    gpui_platform::application()
        .with_assets(metor_gpui::IconAssets)
        .run(|cx: &mut App| {
            init(cx);
            let bounds = Bounds::centered(None, size(px(1280.0), px(800.0)), cx);
            cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    ..Default::default()
                },
                |window, cx| cx.new(|cx| Root::new(window, cx)),
            )
            .detach_and_log_err(cx);
            cx.activate(true);
        });
}
