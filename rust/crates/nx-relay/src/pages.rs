//! Startup markup is shared with the embedded phone page.
use crate::crypto;

pub const OFFLINE: &str = "电脑暂时离线，请在电脑上开启远程连接。电脑恢复后本页会自动重连。";
const INDEX: &str = include_str!("../../../../src/ui/remote-mobile/index.html");

pub fn startup(state: &str, build: &str) -> String {
    let (head, rest) = INDEX.split_once("<body>").unwrap();
    let shell = rest
        .split_once("<!-- nx-startup -->")
        .unwrap()
        .1
        .split_once("<!-- /nx-startup -->")
        .unwrap()
        .0;
    format!(
        "{head}<body>{}</body></html>",
        shell
            .replace("data-state=\"boot\"", &format!("data-state=\"{state}\""))
            .replace("__NXV__", build)
    )
}

pub fn script_policy(html: &[u8]) -> String {
    let script = std::str::from_utf8(html)
        .ok()
        .and_then(|html| html.split_once("<script id=\"nx-bootstrap\">"))
        .and_then(|(_, tail)| tail.split_once("</script>"));
    match script {
        Some((script, _)) => {
            let hash =
                crypto::base64_encode(&crypto::sha256(script.replace("\r\n", "\n").as_bytes()));
            format!("script-src 'self' 'sha256-{hash}'; ")
        }
        None => String::new(),
    }
}

pub fn content_security_policy(origin_wss: &str, scripts: &str) -> String {
    format!(
        "default-src 'self'; {scripts}style-src 'self' 'unsafe-inline'; connect-src 'self' {origin_wss}; object-src 'none'; worker-src 'none'; frame-ancestors 'none'; form-action 'self'; base-uri 'none'"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn startup_uses_the_shared_shell_and_hash() {
        for state in ["missing", "waiting", "assets"] {
            let html = startup(state, "0123456789ab");
            assert!(html.contains(&format!("data-state=\"{state}\"")));
            assert!(html.contains(">重试</button>"));
            assert!(!html.contains("id=\"screen\""));
            assert_eq!(
                script_policy(html.as_bytes()),
                script_policy(INDEX.as_bytes())
            );
        }
    }
}
