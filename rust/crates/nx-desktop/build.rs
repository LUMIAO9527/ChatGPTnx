//! Build-time asset generation for the native desktop shell.
//!
//! The official desktop styles/scripts are read from `tools/build.py` in order
//! and concatenated into one production HTML document. The mobile asset list
//! comes from `src/nx/remote_assets.py`; each file is embedded with its raw
//! SHA-256 digest and the reviewed LF-normalized source pin is verified. Any
//! missing or unsafe asset fails the build.

use nx_vault::json::Json;
use std::env;
use std::fmt::Write as _;
use std::fs;
use std::path::{Component, Path, PathBuf};

const DEMO_ASSETS: &[&str] = &[
    "vendor/jsQR.js",
    "demo-qr-images.js",
    "demo-authenticator.js",
    "demo.js",
    "data-preview.js",
    "preview.js",
];

fn fail(message: impl AsRef<str>) -> ! {
    eprintln!("nx-desktop build.rs: {}", message.as_ref());
    std::process::exit(1);
}

fn read_text(path: &Path, what: &str) -> String {
    fs::read_to_string(path).unwrap_or_else(|error| {
        fail(format!(
            "missing or unreadable {what} at {}: {error}",
            path.display()
        ))
    })
}

fn read_bytes(path: &Path, what: &str) -> Vec<u8> {
    fs::read(path).unwrap_or_else(|error| {
        fail(format!(
            "missing or unreadable {what} at {}: {error}",
            path.display()
        ))
    })
}

fn parse_python_tuple(source: &str, name: &str, source_path: &Path) -> Vec<String> {
    let needle = format!("{name} = (");
    let start = source.find(&needle).unwrap_or_else(|| {
        fail(format!(
            "{name} tuple not found in {}",
            source_path.display()
        ))
    }) + needle.len();
    let end = source[start..].find(')').unwrap_or_else(|| {
        fail(format!(
            "unterminated {name} tuple in {}",
            source_path.display()
        ))
    }) + start;
    let body = &source[start..end];
    let mut values = Vec::new();
    let mut chars = body.chars().peekable();
    while let Some(character) = chars.next() {
        if character == '\'' || character == '"' {
            let quote = character;
            let mut value = String::new();
            loop {
                match chars.next() {
                    Some(next) if next == quote => break,
                    Some(next) => value.push(next),
                    None => fail(format!(
                        "unterminated string in {name} tuple in {}",
                        source_path.display()
                    )),
                }
            }
            values.push(value);
        }
    }
    if values.is_empty() {
        fail(format!(
            "{name} tuple is empty in {}",
            source_path.display()
        ));
    }
    values
}

fn parse_string_constant(source: &str, name: &str, source_path: &Path) -> String {
    let needle = format!("{name} =");
    let start = source.find(&needle).unwrap_or_else(|| {
        fail(format!(
            "{name} constant not found in {}",
            source_path.display()
        ))
    }) + needle.len();
    let rest = source[start..].trim_start();
    let mut chars = rest.chars();
    let quote = match chars.next() {
        Some('\'') => '\'',
        Some('"') => '"',
        _ => fail(format!(
            "{name} in {} is not a quoted string",
            source_path.display()
        )),
    };
    let mut value = String::new();
    for character in chars {
        if character == quote {
            return value;
        }
        value.push(character);
    }
    fail(format!(
        "unterminated {name} constant in {}",
        source_path.display()
    ))
}

fn parse_int_constant(source: &str, name: &str, source_path: &Path) -> i64 {
    let needle = format!("{name} =");
    let start = source.find(&needle).unwrap_or_else(|| {
        fail(format!(
            "{name} constant not found in {}",
            source_path.display()
        ))
    }) + needle.len();
    let digits: String = source[start..]
        .trim_start()
        .chars()
        .take_while(|character| character.is_ascii_digit())
        .collect();
    digits.parse().unwrap_or_else(|_| {
        fail(format!(
            "{name} in {} is not an integer",
            source_path.display()
        ))
    })
}

fn parse_py_string_field(source: &str, key: &str, source_path: &Path) -> String {
    let needle = format!("'{key}':");
    let start = source.find(&needle).unwrap_or_else(|| {
        fail(format!(
            "PANEL_CONFIG field '{key}' not found in {}",
            source_path.display()
        ))
    }) + needle.len();
    let rest = source[start..].trim_start();
    let mut chars = rest.chars();
    let quote = chars
        .next()
        .filter(|character| *character == '\'' || *character == '"')
        .unwrap_or_else(|| {
            fail(format!(
                "PANEL_CONFIG field '{key}' in {} is not a string",
                source_path.display()
            ))
        });
    let mut value = String::new();
    for character in chars {
        if character == quote {
            return value;
        }
        value.push(character);
    }
    fail(format!(
        "unterminated PANEL_CONFIG field '{key}' in {}",
        source_path.display()
    ))
}

fn parse_py_int_field(source: &str, key: &str, source_path: &Path) -> i64 {
    let needle = format!("'{key}':");
    let start = source.find(&needle).unwrap_or_else(|| {
        fail(format!(
            "PANEL_CONFIG field '{key}' not found in {}",
            source_path.display()
        ))
    }) + needle.len();
    let digits: String = source[start..]
        .trim_start()
        .chars()
        .take_while(|character| character.is_ascii_digit())
        .collect();
    digits.parse().unwrap_or_else(|_| {
        fail(format!(
            "PANEL_CONFIG field '{key}' in {} is not an integer",
            source_path.display()
        ))
    })
}

fn parse_py_pair_field(source: &str, key: &str, source_path: &Path) -> (i64, i64) {
    let needle = format!("'{key}': [");
    let start = source.find(&needle).unwrap_or_else(|| {
        fail(format!(
            "PANEL_CONFIG field '{key}' not found in {}",
            source_path.display()
        ))
    }) + needle.len();
    let end = source[start..].find(']').unwrap_or_else(|| {
        fail(format!(
            "unterminated PANEL_CONFIG field '{key}' in {}",
            source_path.display()
        ))
    }) + start;
    let parts: Vec<&str> = source[start..end].split(',').map(str::trim).collect();
    if parts.len() != 2 {
        fail(format!(
            "PANEL_CONFIG field '{key}' in {} is not a pair",
            source_path.display()
        ));
    }
    let first = parts[0].parse::<i64>().unwrap_or_else(|_| {
        fail(format!(
            "PANEL_CONFIG field '{key}' in {} has an invalid width",
            source_path.display()
        ))
    });
    let second = parts[1].parse::<i64>().unwrap_or_else(|_| {
        fail(format!(
            "PANEL_CONFIG field '{key}' in {} has an invalid height",
            source_path.display()
        ))
    });
    (first, second)
}

fn safe_relative(name: &str) -> bool {
    if name.is_empty() || name.contains('\\') || name.contains(':') {
        return false;
    }
    let path = Path::new(name);
    path.components()
        .all(|component| matches!(component, Component::Normal(_)))
}

fn normalized_lf(bytes: &[u8]) -> Vec<u8> {
    let mut output = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'\r' && bytes.get(index + 1) == Some(&b'\n') {
            output.push(b'\n');
            index += 2;
        } else {
            output.push(bytes[index]);
            index += 1;
        }
    }
    output
}

fn source_digest(files: &[(&str, &[u8])]) -> String {
    let mut names: Vec<&str> = files.iter().map(|(name, _)| *name).collect();
    names.sort_unstable();
    let mut hasher = nx_vault::sha256::Sha256::new();
    for name in names {
        let bytes = files
            .iter()
            .find(|(candidate, _)| *candidate == name)
            .map(|(_, bytes)| *bytes)
            .unwrap_or(&[]);
        let normalized = normalized_lf(bytes);
        hasher.update(name.as_bytes());
        hasher.update(&[0]);
        hasher.update(&normalized);
        hasher.update(&[0]);
    }
    nx_vault::sha256::hex(&hasher.finalize())
}

fn escape_inline_json(text: &str) -> String {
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

fn desktop_resources(root: &Path, out: &Path, version: &str) {
    if env::var("TARGET").as_deref() != Ok("x86_64-pc-windows-msvc") {
        return;
    }
    println!("cargo:rerun-if-env-changed=NX_RC");
    let rc = env::var_os("NX_RC")
        .map(PathBuf::from)
        .or_else(|| {
            let sdk = PathBuf::from(env::var_os("ProgramFiles(x86)")?).join("Windows Kits/10/bin");
            fs::read_dir(sdk)
                .ok()?
                .flatten()
                .map(|e| e.path().join("x64/rc.exe"))
                .filter(|p| p.is_file())
                .max()
        })
        .unwrap_or_else(|| PathBuf::from("rc.exe"));
    for name in ["nx.ico", "nx-light.ico", "nx-dark.ico"] {
        let icon = root.join("src/assets").join(name);
        println!("cargo:rerun-if-changed={}", icon.display());
        fs::copy(icon, out.join(name)).expect("desktop icon");
    }
    let numbers = version.replace('.', ",");
    let script = format!(
        r#"1 ICON "nx.ico"
2 ICON "nx-light.ico"
3 ICON "nx-dark.ico"
1 VERSIONINFO
FILEVERSION {numbers},0
PRODUCTVERSION {numbers},0
FILEOS 0x40004
FILETYPE 1
BEGIN
 BLOCK "StringFileInfo"
 BEGIN
  BLOCK "040904B0"
  BEGIN
   VALUE "ProductName", "ChatGPTnx"
   VALUE "FileDescription", "ChatGPTnx"
   VALUE "OriginalFilename", "ChatGPTnx.exe"
   VALUE "FileVersion", "{version}"
   VALUE "ProductVersion", "{version}"
  END
 END
 BLOCK "VarFileInfo"
 BEGIN
  VALUE "Translation", 0x0409, 1200
 END
END
"#
    );
    fs::write(out.join("desktop.rc"), script).expect("desktop resources");
    let status = std::process::Command::new(rc)
        .current_dir(out)
        .args(["/nologo", "/fo", "desktop.res", "desktop.rc"])
        .status()
        .expect("Windows SDK rc.exe");
    if !status.success() {
        fail("Windows resource compilation failed");
    }
    println!(
        "cargo:rustc-link-arg-tests={}",
        out.join("desktop.res").display()
    );
    println!(
        "cargo:rustc-link-arg-bin=ChatGPTnx={}",
        out.join("desktop.res").display()
    );
}

fn main() {
    println!("cargo:rustc-check-cfg=cfg(nx_static_webview)");
    println!("cargo:rerun-if-env-changed=NX_WEBVIEW2_LIB");
    if let Some(source) = env::var_os("NX_WEBVIEW2_LIB") {
        let lib = PathBuf::from(source);
        if env::var("TARGET").as_deref() != Ok("x86_64-pc-windows-msvc") || !lib.is_absolute() {
            fail("NX_WEBVIEW2_LIB requires an absolute path and an x64 Windows MSVC target");
        }
        println!("cargo:rerun-if-changed={}", lib.display());
        let bytes = read_bytes(&lib, "Microsoft.Web.WebView2 1.0.3856.49 x64 loader");
        if nx_vault::sha256::digest_hex(&bytes)
            != "2a3c39e0fda442afd8c5f240a3028a5be9ba506dcf4bab96dd81f5c0d325fd19"
        {
            fail("Unexpected WebView2 static loader digest");
        }
        let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
        fs::write(out.join("WebView2LoaderStatic.lib"), bytes).unwrap();
        println!("cargo:rustc-link-search=native={}", out.display());
        println!("cargo:rustc-link-lib=static=WebView2LoaderStatic");
        println!("cargo:rustc-link-lib=version");
        println!("cargo:rustc-link-lib=oleaut32");
        println!("cargo:rustc-cfg=nx_static_webview");
    }
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let root = manifest_dir.join("../../..");
    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR"));
    let ui_dir = root.join("src/ui");
    let build_py = root.join("tools/build.py");
    let remote_assets_py = root.join("src/nx/remote_assets.py");
    let design_py = root.join("src/nx/design.py");
    let account_meta_py = root.join("src/nx/account_meta.py");

    for path in [&build_py, &remote_assets_py, &design_py, &account_meta_py] {
        println!("cargo:rerun-if-changed={}", path.display());
    }

    let build_source = read_text(&build_py, "build script");
    let remote_source = read_text(&remote_assets_py, "mobile asset manifest");
    let design_source = read_text(&design_py, "panel design");
    let account_meta_source = read_text(&account_meta_py, "account metadata");

    let version = env::var("CARGO_PKG_VERSION").expect("desktop package version");
    desktop_resources(&root, &out_dir, &version);
    if version.is_empty() || version == "0.1.0" {
        fail(format!("refusing product version {version:?}"));
    }
    let alias_limit = parse_int_constant(&account_meta_source, "ALIAS_LIMIT", &account_meta_py);

    let styles: Vec<String> = parse_python_tuple(&build_source, "STYLES", &build_py)
        .into_iter()
        .filter(|name| !DEMO_ASSETS.contains(&name.as_str()))
        .collect();
    let scripts: Vec<String> = parse_python_tuple(&build_source, "SCRIPTS", &build_py)
        .into_iter()
        .filter(|name| !DEMO_ASSETS.contains(&name.as_str()))
        .collect();
    if styles.is_empty() || scripts.is_empty() {
        fail("official styles or scripts list is empty after filtering demo assets");
    }
    for name in styles.iter().chain(scripts.iter()) {
        if !safe_relative(name) {
            fail(format!("unsafe style or script path: {name}"));
        }
    }

    let panel_id = parse_py_string_field(&design_source, "id", &design_py);
    let panel_name = parse_py_string_field(&design_source, "name", &design_py);
    let panel_mode = parse_py_string_field(&design_source, "mode", &design_py);
    let panel_background = parse_py_string_field(&design_source, "background", &design_py);
    let panel_radius = parse_py_int_field(&design_source, "radius", &design_py);
    let list_page_size = parse_py_int_field(&design_source, "list_page_size", &design_py);
    let home_size = parse_py_pair_field(&design_source, "home", &design_py);
    let workspace_size = parse_py_pair_field(&design_source, "workspace", &design_py);
    let config = Json::object([
        ("id", Json::from(panel_id)),
        ("name", Json::from(panel_name)),
        ("mode", Json::from(panel_mode)),
        ("background", Json::from(panel_background)),
        ("radius", Json::Int(panel_radius)),
        ("list_page_size", Json::Int(list_page_size)),
        (
            "sizes",
            Json::object([
                (
                    "home",
                    Json::Array(vec![Json::Int(home_size.0), Json::Int(home_size.1)]),
                ),
                (
                    "workspace",
                    Json::Array(vec![
                        Json::Int(workspace_size.0),
                        Json::Int(workspace_size.1),
                    ]),
                ),
            ]),
        ),
        ("demo", Json::Bool(false)),
        ("version", Json::from(version.clone())),
        ("limits", Json::object([("alias", Json::Int(alias_limit))])),
    ]);
    let config_json = escape_inline_json(
        &config
            .to_compact()
            .unwrap_or_else(|error| fail(format!("failed to encode NX_CONFIG: {error}"))),
    );

    let mut style_texts = Vec::new();
    for name in &styles {
        let path = ui_dir.join(name);
        println!("cargo:rerun-if-changed={}", path.display());
        style_texts.push(read_text(&path, "desktop style"));
    }
    let css = format!(
        ":root{{--panel-width:{}px;--panel-height:{}px;--list-page-size:{};}}\n{}",
        home_size.0,
        home_size.1,
        list_page_size,
        style_texts.join("\n")
    );

    let mut script_texts = Vec::new();
    for name in &scripts {
        let path = ui_dir.join(name);
        println!("cargo:rerun-if-changed={}", path.display());
        script_texts.push(read_text(&path, "desktop script"));
    }
    let js = script_texts.join("\n");
    if js.contains("@example.com") || js.contains("function seed(") {
        fail("demonstration data leaked into production panel");
    }

    let brand_svg_path = root.join("src/assets/nx-mark.svg");
    let support_png_path = root.join("src/assets/support-alipay.png");
    println!("cargo:rerun-if-changed={}", brand_svg_path.display());
    println!("cargo:rerun-if-changed={}", support_png_path.display());
    let brand_svg = read_text(&brand_svg_path, "brand mark").trim().to_owned();
    let support_png = read_bytes(&support_png_path, "support QR image");
    let support_uri = format!(
        "data:image/png;base64,{}",
        nx_vault::base64::encode(&support_png)
    );
    let brand_mark_json = escape_inline_json(
        &Json::Str(brand_svg)
            .to_compact()
            .unwrap_or_else(|error| fail(format!("failed to encode brand mark: {error}"))),
    );
    let support_json = escape_inline_json(
        &Json::Str(support_uri)
            .to_compact()
            .unwrap_or_else(|error| fail(format!("failed to encode support QR: {error}"))),
    );
    let brand_block =
        format!("window.NX_BRAND_MARK={brand_mark_json};\nwindow.NX_SUPPORT_QR={support_json};\n");

    let html = format!(
        "<!doctype html>\n<html lang=\"zh-CN\"><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width,initial-scale=1\"><title>n× · ChatGPTnx</title><style>{css}</style></head>\n<body class=\"live\"><div id=\"app\"></div><script>window.NX_CONFIG=Object.freeze({config_json});\n{brand_block}{js}</script></body></html>"
    );
    fs::write(out_dir.join("panel.html"), html.as_bytes())
        .unwrap_or_else(|error| fail(format!("failed to write generated panel HTML: {error}")));

    let mobile_files = parse_python_tuple(&remote_source, "FILES", &remote_assets_py);
    let mobile_pin = parse_string_constant(&remote_source, "SOURCE_SHA256", &remote_assets_py);
    if mobile_pin.len() != 64 || !mobile_pin.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        fail(format!("invalid mobile source pin: {mobile_pin}"));
    }
    let mobile_out = out_dir.join("remote-mobile");
    fs::create_dir_all(&mobile_out)
        .unwrap_or_else(|error| fail(format!("failed to create mobile output directory: {error}")));

    let mut mobile_bytes: Vec<(String, Vec<u8>)> = Vec::new();
    for name in &mobile_files {
        if !safe_relative(name) || name.contains('/') {
            fail(format!("unsafe mobile asset name: {name}"));
        }
        let source_path = if name == "tokens.css" {
            ui_dir.join(name)
        } else {
            ui_dir.join("remote-mobile").join(name)
        };
        println!("cargo:rerun-if-changed={}", source_path.display());
        let bytes = read_bytes(&source_path, "mobile asset");
        fs::write(mobile_out.join(name), &bytes)
            .unwrap_or_else(|error| fail(format!("failed to stage mobile asset {name}: {error}")));
        mobile_bytes.push((name.clone(), bytes));
    }
    let digest_inputs: Vec<(&str, &[u8])> = mobile_bytes
        .iter()
        .map(|(name, bytes)| (name.as_str(), bytes.as_slice()))
        .collect();
    let source_digest_hex = source_digest(&digest_inputs);
    if source_digest_hex != mobile_pin {
        fail(format!(
            "mobile source digest {source_digest_hex} disagrees with reviewed pin {mobile_pin}"
        ));
    }

    let mut generated = String::new();
    let _ = writeln!(
        generated,
        "pub const PRODUCT_VERSION: &str = {:?};",
        version
    );
    let _ = writeln!(
        generated,
        "pub const DESKTOP_HTML: &str = include_str!(concat!(env!(\"OUT_DIR\"), \"/panel.html\"));"
    );
    let _ = writeln!(
        generated,
        "pub const DESKTOP_HTML_SHA256: &str = {:?};",
        nx_vault::sha256::digest_hex(html.as_bytes())
    );
    let _ = writeln!(
        generated,
        "pub const MOBILE_SOURCE_DIGEST: &str = {:?};",
        source_digest_hex
    );
    let _ = writeln!(
        generated,
        "pub const MOBILE_SOURCE_PIN: &str = {:?};",
        mobile_pin
    );
    let _ = writeln!(
        generated,
        "pub struct MobileAsset {{\n    pub name: &'static str,\n    pub bytes: &'static [u8],\n    pub sha256: &'static str,\n}}"
    );
    let _ = writeln!(generated, "pub const MOBILE_ASSETS: &[MobileAsset] = &[");
    for (name, bytes) in &mobile_bytes {
        let _ = writeln!(
            generated,
            "    MobileAsset {{ name: {:?}, bytes: include_bytes!(concat!(env!(\"OUT_DIR\"), \"/remote-mobile/{}\")), sha256: {:?} }},",
            name,
            name,
            nx_vault::sha256::digest_hex(bytes)
        );
    }
    let _ = writeln!(generated, "];");
    fs::write(out_dir.join("generated.rs"), generated)
        .unwrap_or_else(|error| fail(format!("failed to write generated Rust module: {error}")));
}
