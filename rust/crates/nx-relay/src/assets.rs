//! The fixed mobile assets and their reviewed source digest.
use crate::crypto::{self, Sha256};
use std::fs;
use std::path::Path;

pub const NAMES: [&str; 12] = [
    "index.html",
    "app.js",
    "relay.js",
    "tokens.css",
    "control.js",
    "keyboard.js",
    "notifications.js",
    "window.js",
    "rtc.js",
    "viewport.js",
    "surface.js",
    "mobile.css",
];

/// Reviewed source pin shared with the desktop asset loader. It is never
/// refreshed from deployment files at startup.
pub const SOURCE_SHA256: &str = "5fa9e0037ba2e50066d353364748021a951f54a95d05092d1a51ac0f07cb53d0";

fn sorted_names() -> Vec<&'static str> {
    let mut names = NAMES.to_vec();
    names.sort_unstable();
    names
}

fn replace_all(haystack: &[u8], needle: &[u8], replacement: &[u8]) -> Vec<u8> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return haystack.to_vec();
    }
    let mut output = Vec::with_capacity(haystack.len());
    let mut index = 0;
    while index < haystack.len() {
        if index + needle.len() <= haystack.len()
            && &haystack[index..index + needle.len()] == needle
        {
            output.extend_from_slice(replacement);
            index += needle.len();
        } else {
            output.push(haystack[index]);
            index += 1;
        }
    }
    output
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

pub fn source_digest(files: &[(&str, &[u8])]) -> String {
    let mut names: Vec<&str> = files.iter().map(|(name, _)| *name).collect();
    names.sort_unstable();
    let mut hasher = Sha256::new();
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
    crypto::hex(&hasher.finalize())
}

#[derive(Debug, Clone)]
pub struct Assets {
    files: Vec<(&'static str, Vec<u8>)>,
    complete: bool,
    version: String,
}

impl Assets {
    pub fn load(public: &Path) -> Self {
        Self::load_pinned(public, SOURCE_SHA256)
    }

    pub fn previous(public: &Path) -> Option<Self> {
        let folder = public.parent()?;
        let pin = fs::read_to_string(folder.join("previous-source.sha256")).ok()?;
        let pin = pin.trim();
        if pin.len() != 64 || !pin.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return None;
        }
        let assets = Self::load_pinned(&folder.join("previous-public"), pin);
        assets.is_complete().then_some(assets)
    }

    fn load_pinned(public: &Path, pin: &str) -> Self {
        let mut raw: Vec<(&'static str, Vec<u8>)> = NAMES
            .iter()
            .map(|name| {
                let bytes = fs::read(public.join(name)).unwrap_or_default();
                (*name, bytes)
            })
            .collect();
        let source_entries: Vec<(&str, &[u8])> = raw
            .iter()
            .map(|(name, bytes)| (*name, bytes.as_slice()))
            .collect();
        let complete = source_digest(&source_entries) == pin;

        let order = sorted_names();
        let mut hasher = Sha256::new();
        for name in &order {
            let bytes = raw
                .iter()
                .find(|(candidate, _)| candidate == name)
                .map(|(_, bytes)| bytes.as_slice())
                .unwrap_or(&[]);
            hasher.update(bytes);
        }
        let version = crypto::hex(&hasher.finalize())[..12].to_owned();

        for (_, bytes) in &mut raw {
            let replaced = replace_all(bytes, b"__NXV__", version.as_bytes());
            *bytes = replaced;
        }
        let sri: Vec<(&str, String)> = ["app.js", "tokens.css", "mobile.css"]
            .iter()
            .map(|name| {
                let bytes = raw
                    .iter()
                    .find(|(candidate, _)| candidate == name)
                    .map(|(_, bytes)| bytes.as_slice())
                    .unwrap_or(&[]);
                (*name, crypto::base64_encode(&crypto::sha256(bytes)))
            })
            .collect();
        if let Some((_, index)) = raw.iter_mut().find(|(name, _)| *name == "index.html") {
            let mut text = String::from_utf8_lossy(index).into_owned();
            for (name, hash) in &sri {
                text = text.replace(&format!("__SRI_{name}__"), hash);
                text = text.replace(
                    &format!("\"./{name}?"),
                    &format!("\"/assets/{version}/{name}?"),
                );
            }
            *index = text.into_bytes();
        }
        Self {
            files: raw,
            complete,
            version,
        }
    }

    pub fn is_complete(&self) -> bool {
        self.complete
    }

    pub fn version(&self) -> &str {
        &self.version
    }

    pub fn contains(&self, name: &str) -> bool {
        self.files.iter().any(|(candidate, _)| *candidate == name)
    }

    pub fn get(&self, name: &str) -> Option<&[u8]> {
        self.files
            .iter()
            .find(|(candidate, _)| *candidate == name)
            .map(|(_, bytes)| bytes.as_slice())
    }
}

pub fn public_path(target: &str) -> Option<(&str, &str, Option<&str>)> {
    let (version, resource) = target.strip_prefix("/assets/")?.split_once('/')?;
    if version.len() != 12 || !version.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    let (name, query) = resource
        .split_once('?')
        .map_or((resource, None), |(n, q)| (n, Some(q)));
    (name != "index.html" && NAMES.contains(&name)).then_some((version, name, query))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_assets_fail_closed() {
        let assets = Assets::load(Path::new("__missing_public_fixture__"));
        assert!(!assets.is_complete());
        assert!(assets.contains("index.html"));
        assert_eq!(assets.get("app.js"), Some(&[][..]));
    }
}
