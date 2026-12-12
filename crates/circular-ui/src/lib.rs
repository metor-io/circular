//! Circular's GUI (plan 07): a gpui app with no platform code outside `platform`, so the web
//! entry (`circular-web`) and a later desktop one share all of it (D50, D100).

use gpui::App;

/// Sets up what every window needs: metor-gpui's fonts, icons and themes.
pub fn init(cx: &mut App) {
    metor_gpui::init(cx);
}
