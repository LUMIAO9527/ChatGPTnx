//! Build-generated desktop HTML and mobile asset manifest.
//!
//! `build.rs` writes `generated.rs`, `panel.html` and the staged mobile files
//! into `OUT_DIR`; including the generated module keeps the compiled binary
//! self-contained without any runtime asset lookup.

include!(concat!(env!("OUT_DIR"), "/generated.rs"));

use nx_vault::json::Json;

/// Complete production desktop document, ready for the WebView2 host.
pub fn desktop_html() -> &'static str {
    DESKTOP_HTML
}

/// Embedded mobile asset manifest in the exact `remote_assets.FILES` order.
pub fn mobile_assets() -> &'static [MobileAsset] {
    MOBILE_ASSETS
}

/// Look up one embedded mobile asset by its exact name.
pub fn mobile_asset(name: &str) -> Option<&'static MobileAsset> {
    MOBILE_ASSETS.iter().find(|asset| asset.name == name)
}

/// Deterministic manifest object suitable for diagnostics or tests.
pub fn mobile_manifest() -> Json {
    Json::object([
        ("source_digest", Json::from(MOBILE_SOURCE_DIGEST)),
        ("source_pin", Json::from(MOBILE_SOURCE_PIN)),
        (
            "files",
            Json::Array(
                MOBILE_ASSETS
                    .iter()
                    .map(|asset| {
                        Json::object([
                            ("name", Json::from(asset.name)),
                            ("sha256", Json::from(asset.sha256)),
                            ("bytes", Json::Int(asset.bytes.len() as i64)),
                        ])
                    })
                    .collect(),
            ),
        ),
    ])
}

/// Inject `NX_SETUP` immediately before `NX_CONFIG` for the first-run
/// location flow without mutating the shared embedded desktop document.
pub fn desktop_html_with_setup(setup: &Json) -> String {
    let marker = "window.NX_CONFIG=";
    let encoded = setup.to_compact().unwrap_or_else(|_| "null".to_owned());
    let encoded = escape_inline_json(&encoded);
    let insert = format!("window.NX_SETUP={encoded};\n{marker}");
    DESKTOP_HTML.replacen(marker, &insert, 1)
}

/// Escape JSON so it cannot terminate or confuse an inline `<script>` block.
pub(crate) fn escape_inline_json(text: &str) -> String {
    let mut output = String::with_capacity(text.len());
    for character in text.chars() {
        match character {
            '<' => output.push_str("\\u003c"),
            '>' => output.push_str("\\u003e"),
            '&' => output.push_str("\\u0026"),
            '\u{2028}' => output.push_str("\\u2028"),
            '\u{2029}' => output.push_str("\\u2029"),
            other => output.push(other),
        }
    }
    output
}

/// SHA-256 digest of the embedded desktop document (UTF-8 bytes).
pub fn desktop_html_digest() -> &'static str {
    DESKTOP_HTML_SHA256
}
