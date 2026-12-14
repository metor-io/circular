//! Serving the web GUI from `/` (plan 07 §3.2, as metor-ci D66).
//!
//! Every path outside `/api`, `/auth`, `/github` and `/healthz` lands here. Files are looked up in the
//! bundle that `just web` builds into `dist/`: embedded into the binary with the `web` feature,
//! or read from a directory in tests. A path with no file serves `index.html`, so the GUI can
//! route by path, unless it is a top-level name with an extension: the bundle is flat, so only
//! such a name can be a missing bundle file, and that is a 404. Nested routes may end in an
//! extension, as a document's path does (`/{ws}/docs/{owner}/{repo}/guide.md`).

use std::borrow::Cow;
use std::path::{Component, Path, PathBuf};

use axum::extract::State;
use axum::http::header::{ACCEPT_ENCODING, CACHE_CONTROL, CONTENT_ENCODING, CONTENT_TYPE, VARY};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, Uri};
use axum::response::{Html, IntoResponse, Response};

use super::AppState;

const INDEX: &str = "index.html";
const IMMUTABLE: &str = "public, max-age=31536000, immutable";
const NO_CACHE: &str = "no-cache";

/// Paths the GUI never serves, even when nothing else matched them.
const RESERVED: &[&str] = &["/api", "/auth", "/github", "/healthz"];

/// Shown at `/` when the binary carries no GUI.
const NOT_BUILT: &str = "<!doctype html><meta charset=\"utf-8\"><title>Circular</title>\
<p>The Circular web GUI is not built into this server.</p>\
<p>Run <code>just build-web</code> (<code>just web</code>, then build <code>circular</code> with \
<code>--features web</code>) to include it. The API is at <code>/api/v1</code>.</p>";

/// Where the GUI's files come from.
#[derive(Clone, Debug, Default)]
pub enum WebAssets {
    /// The bundle embedded at build time with the `web` feature. Without the feature, or with an
    /// empty bundle, `/` serves a short "GUI not built" page.
    #[default]
    Embedded,
    /// A bundle read from this directory on each request. Used by tests with a fixture bundle.
    Dir(PathBuf),
}

#[cfg(feature = "web")]
#[derive(rust_embed::RustEmbed)]
#[folder = "$CIRCULAR_WEB_DIST"]
struct Dist;

impl WebAssets {
    /// The contents of the bundle file at `path` (relative, `/`-separated).
    async fn get(&self, path: &str) -> Option<Cow<'static, [u8]>> {
        match self {
            #[cfg(feature = "web")]
            Self::Embedded => Dist::get(path).map(|f| f.data),
            #[cfg(not(feature = "web"))]
            Self::Embedded => None,
            Self::Dir(dir) => {
                let rel = Path::new(path);
                // Only plain names: no `..`, roots or prefixes can leave the directory.
                if !rel.components().all(|c| matches!(c, Component::Normal(_))) {
                    return None;
                }
                tokio::fs::read(dir.join(rel)).await.ok().map(Cow::Owned)
            }
        }
    }
}

/// The router's fallback: serves the GUI.
pub(super) async fn serve(
    State(s): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    s.web.respond(&method, uri.path(), &headers).await
}

impl WebAssets {
    /// The answer to a `method` request for `path`, which matched no other route.
    pub async fn respond(&self, method: &Method, path: &str, headers: &HeaderMap) -> Response {
        let reserved = RESERVED
            .iter()
            .any(|r| path == *r || path.strip_prefix(r).is_some_and(|p| p.starts_with('/')));
        if reserved {
            return super::error::not_found().await.into_response();
        }
        if *method != Method::GET && *method != Method::HEAD {
            return StatusCode::METHOD_NOT_ALLOWED.into_response();
        }
        let assets = self;
        let rel = path.trim_start_matches('/');
        let rel = if rel.is_empty() { INDEX } else { rel };
        let accept = Encodings::accepted(headers);
        if let Some(r) = file(assets, rel, accept).await {
            return r;
        }
        // Path routing: anything but a top-level file name is a GUI route, served by index.html.
        if (rel.contains('/') || !rel.contains('.'))
            && let Some(r) = file(assets, INDEX, accept).await
        {
            return r;
        }
        if rel == INDEX {
            return Html(NOT_BUILT).into_response();
        }
        StatusCode::NOT_FOUND.into_response()
    }
}

/// The response for bundle file `rel`, preferring a precompressed sibling the client accepts.
async fn file(assets: &WebAssets, rel: &str, accept: Encodings) -> Option<Response> {
    let mut headers = HeaderMap::new();
    headers.insert(CONTENT_TYPE, HeaderValue::from_static(content_type(rel)));
    let cache = if is_hashed(rel) { IMMUTABLE } else { NO_CACHE };
    headers.insert(CACHE_CONTROL, HeaderValue::from_static(cache));
    headers.insert(VARY, HeaderValue::from_static("accept-encoding"));
    for (ok, ext, name) in [(accept.br, "br", "br"), (accept.gzip, "gz", "gzip")] {
        if ok && let Some(body) = assets.get(&format!("{rel}.{ext}")).await {
            headers.insert(CONTENT_ENCODING, HeaderValue::from_static(name));
            return Some((headers, body).into_response());
        }
    }
    let body = assets.get(rel).await?;
    Some((headers, body).into_response())
}

/// The precompressed encodings a request accepts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Encodings {
    br: bool,
    gzip: bool,
}

impl Encodings {
    /// Reads `Accept-Encoding`, honouring `q=0` as a refusal.
    fn accepted(headers: &HeaderMap) -> Self {
        let mut e = Self::default();
        let values = headers.get_all(ACCEPT_ENCODING).iter();
        for item in values
            .filter_map(|v| v.to_str().ok())
            .flat_map(|v| v.split(','))
        {
            let mut parts = item.split(';').map(str::trim);
            let name = parts.next().unwrap_or_default();
            let refused = parts.any(|p| {
                p.strip_prefix("q=")
                    .and_then(|q| q.parse::<f32>().ok())
                    .is_some_and(|q| q == 0.0)
            });
            match name {
                "br" => e.br = !refused,
                "gzip" => e.gzip = !refused,
                "*" => {
                    e.br |= !refused;
                    e.gzip |= !refused;
                }
                _ => {}
            }
        }
        e
    }
}

/// Whether a file name carries a content hash, `<stem>-<hash>.<ext>` with a hash of at least 8
/// hex digits, as `just web` writes them. Such files never change, so they are cached forever.
fn is_hashed(rel: &str) -> bool {
    let name = rel.rsplit('/').next().unwrap_or(rel);
    let stem = name.split('.').next().unwrap_or(name);
    stem.rsplit_once('-')
        .is_some_and(|(_, h)| h.len() >= 8 && h.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// The `Content-Type` for a bundle file, by extension.
fn content_type(rel: &str) -> &'static str {
    let ext = rel.rsplit_once('.').map_or("", |(_, e)| e);
    match ext {
        "html" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "wasm" => "application/wasm",
        "css" => "text/css; charset=utf-8",
        "json" | "map" => "application/json",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "ico" => "image/x-icon",
        "ttf" => "font/ttf",
        "otf" => "font/otf",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "txt" => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hashed_names() {
        assert!(is_hashed("circular-web-0123456789abcdef.wasm"));
        assert!(is_hashed("assets/app-deadbeef.js"));
        assert!(!is_hashed("index.html"));
        assert!(!is_hashed("favicon.ico"));
        assert!(!is_hashed("circular-web.js"));
        assert!(!is_hashed("font-regular.ttf"));
    }

    #[test]
    fn accept_encoding() {
        let parse = |v: &str| {
            let mut h = HeaderMap::new();
            h.insert(ACCEPT_ENCODING, HeaderValue::from_str(v).unwrap());
            Encodings::accepted(&h)
        };
        let both = Encodings {
            br: true,
            gzip: true,
        };
        assert_eq!(parse("gzip, deflate, br"), both);
        assert_eq!(
            parse("br;q=0, gzip;q=0.5"),
            Encodings {
                br: false,
                gzip: true
            }
        );
        assert_eq!(parse("*"), both);
        assert_eq!(parse("identity"), Encodings::default());
        assert_eq!(Encodings::accepted(&HeaderMap::new()), Encodings::default());
    }

    /// A bundle as `just web` lays one out, in a fresh directory.
    fn fixture() -> WebAssets {
        let dir = std::env::temp_dir().join(format!("circular-web-{}", ulid::Ulid::new()));
        std::fs::create_dir_all(&dir).unwrap();
        for (name, body) in [
            ("index.html", "<!doctype html>index"),
            ("circular-web-0123456789abcdef.js", "export default 1;\n"),
            ("circular-web-0123456789abcdef.js.br", "br-bytes"),
            ("circular-web-0123456789abcdef.js.gz", "gz-bytes"),
        ] {
            std::fs::write(dir.join(name), body).unwrap();
        }
        WebAssets::Dir(dir)
    }

    async fn get(assets: &WebAssets, path: &str, accept: &str) -> (StatusCode, HeaderMap, String) {
        let mut headers = HeaderMap::new();
        headers.insert(ACCEPT_ENCODING, HeaderValue::from_str(accept).unwrap());
        let r = assets.respond(&Method::GET, path, &headers).await;
        let (parts, body) = r.into_parts();
        let body = axum::body::to_bytes(body, usize::MAX).await.unwrap();
        (parts.status, parts.headers, String::from_utf8_lossy(&body).into_owned())
    }

    #[tokio::test]
    async fn serves_the_bundle() {
        let assets = fixture();
        let js = "/circular-web-0123456789abcdef.js";
        for (accept, encoding, body) in [
            ("gzip, br", "br", "br-bytes"),
            ("gzip", "gzip", "gz-bytes"),
            ("identity", "", "export default 1;\n"),
        ] {
            let (status, headers, got) = get(&assets, js, accept).await;
            assert_eq!(status, StatusCode::OK);
            let enc = headers.get(CONTENT_ENCODING).map_or("", |v| v.to_str().unwrap());
            assert_eq!((enc, got.as_str()), (encoding, body), "{accept}");
            assert_eq!(headers[CACHE_CONTROL], IMMUTABLE);
        }
        // GUI routes serve index.html, uncached; reserved paths and missing files don't.
        for path in ["/", "/metor/issues", "/metor/issue/o/r/1", "/metor/docs/o/r/docs/guide.md"] {
            let (status, headers, body) = get(&assets, path, "").await;
            assert_eq!((status, body.as_str()), (StatusCode::OK, "<!doctype html>index"), "{path}");
            assert_eq!(headers[CACHE_CONTROL], NO_CACHE);
        }
        for path in ["/api/v1/nope", "/auth/x", "/github", "/healthz/x", "/missing.js"] {
            let (status, ..) = get(&assets, path, "").await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{path}");
        }
        let r = assets.respond(&Method::POST, "/metor/issues", &HeaderMap::new()).await;
        assert_eq!(r.status(), StatusCode::METHOD_NOT_ALLOWED);
        // Without a bundle, / explains itself.
        let (status, _, body) = get(&WebAssets::Dir("/nonexistent".into()), "/", "").await;
        assert_eq!(status, StatusCode::OK);
        assert!(body.contains("not built"));
    }

    #[test]
    fn content_types() {
        assert_eq!(content_type("a-0123abcd.wasm"), "application/wasm");
        assert_eq!(content_type("x/y.js"), "text/javascript; charset=utf-8");
        assert_eq!(content_type("f.ttf"), "font/ttf");
        assert_eq!(content_type("noext"), "application/octet-stream");
    }
}
