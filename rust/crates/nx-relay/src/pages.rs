//! Fixed relay pages and headers. These strings match the reviewed relay
//! protocol byte for byte, including the inline resume script hash.
use crate::crypto;

pub const OFFLINE: &str = "电脑暂时离线，请在电脑上开启远程连接。电脑恢复后本页会自动重连。";

pub const ASSET_ERROR: &str = "<!doctype html><html lang=\"zh-CN\"><meta charset=\"utf-8\">\n\
<meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\n\
<title>ChatGPTnx</title><main id=\"startup\"><p>远控资源不完整，请稍后重试。首次连接请重新扫码。</p>\n\
<a href=\"./\" style=\"display:inline-block;padding:14px\">重新打开远控页</a></main></html>";

pub const RESUME: &str = r#"(() => {
  if (location.hash) return;
  try {
    const route = localStorage.getItem('nx-last-slot');
    if (/^[\w-]{43}$/.test(localStorage.getItem('nx-key:' + location.origin + location.pathname))) return;
    if (!/^\/h\/[\w-]{22}\/[\w-]{22}\/$/.test(route) || route === location.pathname) return;
    if (/^[\w-]{43}$/.test(localStorage.getItem('nx-key:' + location.origin + route)))
      location.replace(route);
  } catch {}
})();"#;

pub fn resume_tag() -> String {
    format!("<script>{RESUME}</script>")
}

pub fn resume_policy() -> String {
    let hash = crypto::base64_encode(&crypto::sha256(RESUME.as_bytes()));
    format!("script-src 'self' 'sha256-{hash}'; ")
}

pub fn landing() -> String {
    format!(
        "<!doctype html><html lang=\"zh-CN\"><meta charset=\"utf-8\">\n\
<meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\n\
<title>ChatGPTnx</title>{}<p>请重新扫码连接</p>",
        resume_tag()
    )
}

pub fn waiting() -> String {
    format!(
        "<!doctype html><meta charset=\"utf-8\">\n\
<meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\n\
<meta http-equiv=\"refresh\" content=\"3\">\n\
<title>ChatGPTnx</title>\n\
{}\n\
<body style=\"font:14px/1.7 system-ui,sans-serif;padding:24px;background:#14161a;color:#eceff4\">\n\
<strong>电脑暂时离线</strong>\n\
<p>正在等待电脑上线，本页每 3 秒自动重试；电脑开机后无需重新扫码。</p>",
        resume_tag()
    )
}

pub fn content_security_policy(origin_wss: &str, scripts: &str) -> String {
    format!(
        "default-src 'self'; {scripts}style-src 'self' 'unsafe-inline'; connect-src 'self' {origin_wss}; object-src 'none'; worker-src 'none'; frame-ancestors 'none'; form-action 'none'; base-uri 'none'"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn script_hash_is_derived_from_exact_script() {
        let policy = resume_policy();
        assert!(policy.starts_with("script-src 'self' 'sha256-"));
        assert!(policy.ends_with("'; "));
        assert!(landing().contains(&resume_tag()));
        assert!(waiting().contains(&resume_tag()));
        assert!(ASSET_ERROR.contains("href=\"./\""));
    }
}
