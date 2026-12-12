//! What the app needs from the browser: the location and history, `localStorage` and
//! `sessionStorage`, the document title and randomness.
//!
//! Native builds exist for tests, so there everything lives in memory: storage is a map and
//! history is a stack. As metor-ci's.

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use futures_channel::mpsc;

/// Which browser store a key lives in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Store {
    /// `localStorage`: kept across visits, shared by the browser's tabs.
    Local,
    /// `sessionStorage`: this tab only, gone when it closes. Holds the sign-in verifier, so a
    /// sign-in started in one tab can't be finished in another.
    Tab,
}

#[cfg(target_family = "wasm")]
mod imp {
    use futures_channel::mpsc;
    use wasm_bindgen::JsCast;
    use wasm_bindgen::prelude::Closure;

    use super::Store;

    fn window() -> web_sys::Window {
        web_sys::window().expect("the app runs in a browser window")
    }

    fn storage(store: Store) -> Option<web_sys::Storage> {
        match store {
            Store::Local => window().local_storage().ok().flatten(),
            Store::Tab => window().session_storage().ok().flatten(),
        }
    }

    pub fn load(store: Store, key: &str) -> Option<String> {
        storage(store)?.get_item(key).ok().flatten()
    }

    pub fn save(store: Store, key: &str, value: &str) {
        if let Some(storage) = storage(store) {
            let _ = storage.set_item(key, value);
        }
    }

    pub fn remove(store: Store, key: &str) {
        if let Some(storage) = storage(store) {
            let _ = storage.remove_item(key);
        }
    }

    pub fn location() -> String {
        let location = window().location();
        let part = |r: Result<String, _>| r.unwrap_or_default();
        format!("{}{}", part(location.pathname()), part(location.search()))
    }

    pub fn origin() -> String {
        window().location().origin().unwrap_or_default()
    }

    fn history() -> Option<web_sys::History> {
        window().history().ok()
    }

    pub fn push(location: &str) {
        if let Some(history) = history() {
            let _ = history.push_state_with_url(&wasm_bindgen::JsValue::NULL, "", Some(location));
        }
    }

    pub fn replace(location: &str) {
        if let Some(history) = history() {
            let _ = history.replace_state_with_url(&wasm_bindgen::JsValue::NULL, "", Some(location));
        }
    }

    pub fn open(url: &str) {
        let _ = window().location().assign(url);
    }

    pub fn open_tab(url: &str) {
        let _ = window().open_with_url_and_target(url, "_blank");
    }

    pub fn on_pop(tx: mpsc::UnboundedSender<String>) {
        let handler = Closure::<dyn FnMut(web_sys::PopStateEvent)>::new(move |_| {
            let _ = tx.unbounded_send(location());
        });
        window().set_onpopstate(Some(handler.as_ref().unchecked_ref()));
        // The listener lives as long as the page.
        handler.forget();
    }

    pub fn set_title(title: &str) {
        if let Some(document) = window().document() {
            document.set_title(title);
        }
    }

    pub fn random(bytes: &mut [u8]) {
        let crypto = window().crypto().expect("the browser has Web Crypto");
        crypto
            .get_random_values_with_u8_array(bytes)
            .expect("Web Crypto fills a 32-byte array");
    }
}

#[cfg(not(target_family = "wasm"))]
mod imp {
    use std::cell::RefCell;
    use std::collections::HashMap;

    use futures_channel::mpsc;

    use super::Store;

    thread_local! {
        static STORAGE: RefCell<HashMap<(Store, String), String>> = RefCell::default();
        static HISTORY: RefCell<Vec<String>> = RefCell::new(vec!["/".to_string()]);
        static OPENED: RefCell<Vec<String>> = RefCell::default();
        static TITLE: RefCell<String> = RefCell::default();
        static POPS: RefCell<Vec<mpsc::UnboundedSender<String>>> = RefCell::default();
    }

    pub fn load(store: Store, key: &str) -> Option<String> {
        STORAGE.with_borrow(|s| s.get(&(store, key.to_string())).cloned())
    }

    pub fn save(store: Store, key: &str, value: &str) {
        STORAGE.with_borrow_mut(|s| s.insert((store, key.to_string()), value.to_string()));
    }

    pub fn remove(store: Store, key: &str) {
        STORAGE.with_borrow_mut(|s| s.remove(&(store, key.to_string())));
    }

    pub fn location() -> String {
        HISTORY.with_borrow(|h| h.last().cloned().unwrap_or_default())
    }

    pub fn origin() -> String {
        "http://127.0.0.1:8430".to_string()
    }

    pub fn push(location: &str) {
        HISTORY.with_borrow_mut(|h| h.push(location.to_string()));
    }

    pub fn replace(location: &str) {
        HISTORY.with_borrow_mut(|h| {
            h.pop();
            h.push(location.to_string());
        });
    }

    pub fn open(url: &str) {
        OPENED.with_borrow_mut(|o| o.push(url.to_string()));
    }

    pub fn open_tab(url: &str) {
        open(url);
    }

    pub fn opened() -> Vec<String> {
        OPENED.with_borrow(Clone::clone)
    }

    pub fn on_pop(tx: mpsc::UnboundedSender<String>) {
        POPS.with_borrow_mut(|p| p.push(tx));
    }

    pub fn back() {
        let Some(location) = HISTORY.with_borrow_mut(|h| {
            (h.len() > 1).then(|| {
                h.pop();
                h.last().cloned().unwrap_or_default()
            })
        }) else {
            return;
        };
        POPS.with_borrow_mut(|p| p.retain(|tx| tx.unbounded_send(location.clone()).is_ok()));
    }

    pub fn set_title(title: &str) {
        TITLE.with_borrow_mut(|t| title.clone_into(t));
    }

    pub fn title() -> String {
        TITLE.with_borrow(Clone::clone)
    }

    pub fn random(bytes: &mut [u8]) {
        rand::fill(bytes);
    }
}

/// The value stored under `key`.
pub fn load(store: Store, key: &str) -> Option<String> {
    imp::load(store, key)
}

/// Stores `value` under `key`. Failures, such as a full or disabled store, are ignored: what
/// the app keeps there is a convenience or can be redone.
pub fn save(store: Store, key: &str, value: &str) {
    imp::save(store, key, value);
}

/// Removes `key`.
pub fn remove(store: Store, key: &str) {
    imp::remove(store, key);
}

/// The current location: path and query.
pub fn location() -> String {
    imp::location()
}

/// The page's origin, such as `https://circular.example.com`, which is the API's.
pub fn origin() -> String {
    imp::origin()
}

/// Adds `location` to the history and shows it in the URL bar.
pub fn push(location: &str) {
    imp::push(location);
}

/// Shows `location` in the URL bar in place of the current entry.
pub fn replace(location: &str) {
    imp::replace(location);
}

/// Leaves the app for `url`, such as GitHub's sign-in page.
pub fn open(url: &str) {
    imp::open(url);
}

/// Opens `url` in a new browser tab, such as an issue on GitHub.
pub fn open_tab(url: &str) {
    imp::open_tab(url);
}

/// Goes back one history entry, as the browser's Back button does, in tests.
#[cfg(not(target_family = "wasm"))]
pub fn back() {
    imp::back();
}

/// The URLs [`open`] was asked for, in tests.
#[cfg(not(target_family = "wasm"))]
pub fn opened() -> Vec<String> {
    imp::opened()
}

/// The locations the user moves to with back and forward.
pub fn pops() -> mpsc::UnboundedReceiver<String> {
    let (tx, rx) = mpsc::unbounded();
    imp::on_pop(tx);
    rx
}

/// Sets the browser tab's title.
pub fn set_title(title: &str) {
    imp::set_title(title);
}

/// The title last set, in tests.
#[cfg(not(target_family = "wasm"))]
pub fn title() -> String {
    imp::title()
}

/// 32 random bytes as base64url: 43 characters, a PKCE verifier's length.
pub fn random_token() -> String {
    let mut bytes = [0u8; 32];
    imp::random(&mut bytes);
    URL_SAFE_NO_PAD.encode(bytes)
}

/// The time now. chrono's clock doesn't reach the browser's, so this reads it through
/// `web_time`.
pub fn now() -> chrono::DateTime<chrono::Utc> {
    let since_epoch = web_time::SystemTime::now()
        .duration_since(web_time::UNIX_EPOCH)
        .unwrap_or_default();
    chrono::DateTime::from_timestamp(since_epoch.as_secs() as i64, 0).unwrap_or_default()
}

/// Today in UTC, for date filters and overdue marks.
pub fn today() -> chrono::NaiveDate {
    now().date_naive()
}
