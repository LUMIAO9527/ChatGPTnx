//! Embedded WebView2 host contract and security policy.
//!
//! The desktop panel is served only from the synthetic origin
//! `https://panel.invalid/`. Navigation, subframes, popups, downloads,
//! permissions and remote resources are denied by default. The
//! `window.pywebview.api` adapter is injected only into the main-frame desktop
//! document, never into mobile assets. The native host itself is abstracted
//! behind [`WebViewHost`]; when the WebView2 SDK static loader/headers are not
//! present the dynamic loader reports an explicit `webview2_unavailable`
//! error instead of downloading anything or faking a runtime.

use crate::assets;
use crate::bridge::{self, Bridge, BRIDGE_ADAPTER_MARKER, MAX_REQUEST_BYTES};
use crate::panel_focus::BlurLeases;
use crate::service::{Service, SwitchNoticeSink};
use nx_vault::json::Json;
use std::fmt;
use std::path::PathBuf;
#[cfg(windows)]
mod backdrop;
#[cfg(windows)]
mod com;
#[cfg(windows)]
mod corners;
#[cfg(windows)]
mod material;
#[cfg(windows)]
mod native;
#[cfg(windows)]
mod window;

#[cfg(windows)]
pub(crate) fn wait_for_desktop(interval: std::time::Duration) {
    window::wait_for_desktop(interval);
}

pub const SYNTHETIC_ORIGIN: &str = "https://panel.invalid";
pub const SYNTHETIC_URL: &str = "https://panel.invalid/";
pub const WEBVIEW2_LOADER_DLL: &str = "WebView2Loader.dll";
pub const WEBVIEW2_ENVIRONMENT_ENTRY: &str = "CreateCoreWebView2EnvironmentWithOptions";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebViewError {
    pub code: &'static str,
    pub detail: String,
}

impl WebViewError {
    pub fn new(code: &'static str, detail: impl Into<String>) -> Self {
        Self {
            code,
            detail: detail.into(),
        }
    }

    pub fn webview2_unavailable(detail: impl Into<String>) -> Self {
        Self::new("webview2_unavailable", detail)
    }

    pub fn invalid_config(detail: impl Into<String>) -> Self {
        Self::new("invalid_config", detail)
    }
}

impl fmt::Display for WebViewError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}: {}", self.code, self.detail)
    }
}

impl std::error::Error for WebViewError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebViewConfig {
    pub title: String,
    pub width: i32,
    pub height: i32,
    pub min_width: i32,
    pub min_height: i32,
    pub hidden: bool,
    pub private_mode: bool,
    pub debug: bool,
    pub frameless: bool,
    pub shadow: bool,
    pub resizable: bool,
    pub topmost: bool,
    pub transparent: bool,
    pub easy_drag: bool,
    pub background_color: String,
    pub origin: String,
}

impl Default for WebViewConfig {
    fn default() -> Self {
        Self {
            title: "ChatGPTnx".to_owned(),
            width: 312,
            height: 458,
            min_width: 300,
            min_height: 96,
            hidden: true,
            private_mode: true,
            debug: false,
            frameless: true,
            shadow: false,
            resizable: false,
            topmost: true,
            transparent: false,
            easy_drag: false,
            background_color: "#ffffff".to_owned(),
            origin: SYNTHETIC_ORIGIN.to_owned(),
        }
    }
}

pub fn validate_webview_config(config: &WebViewConfig) -> Result<(), WebViewError> {
    if config.origin != SYNTHETIC_ORIGIN {
        return Err(WebViewError::invalid_config(
            "webview origin must be the synthetic panel origin",
        ));
    }
    if config.debug {
        return Err(WebViewError::invalid_config("debug mode is disabled"));
    }
    if !config.private_mode {
        return Err(WebViewError::invalid_config("private mode is required"));
    }
    if config.transparent || config.easy_drag || config.resizable || config.shadow {
        return Err(WebViewError::invalid_config(
            "panel window must be opaque, fixed-size, frameless and non-draggable",
        ));
    }
    if config.width < config.min_width || config.height < config.min_height {
        return Err(WebViewError::invalid_config(
            "panel size is below the minimum size",
        ));
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DocumentKind {
    Desktop,
    Mobile,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostedDocument {
    pub kind: DocumentKind,
    pub url: String,
    pub content_type: &'static str,
    pub body: Vec<u8>,
}

/// Native WebView host boundary. Real Win32/WebView2 COM work lives behind
/// this trait; tests and policy checks use a recording host.
pub trait WebViewHost {
    fn set_blur_leases(&mut self, _leases: BlurLeases) {}

    fn panel_visible(&self) -> Option<bool> {
        None
    }

    fn switch_notice_sink(&self) -> Option<SwitchNoticeSink> {
        None
    }

    fn notify(&mut self, _message: &str) -> bool {
        false
    }
    fn create(&mut self, config: &WebViewConfig) -> Result<(), WebViewError>;
    fn load(&mut self, generation: u64, document: &HostedDocument) -> Result<(), WebViewError>;
    fn run_script(&mut self, script: &str) -> Result<(), WebViewError>;
    fn destroy(&mut self) -> Result<(), WebViewError>;

    fn take_message(&mut self) -> Option<IncomingWebMessage> {
        None
    }
    fn reply(
        &mut self,
        _reply: &WebMessageReply,
        _service: &Service,
        _method: &str,
    ) -> Result<(), WebViewError> {
        Ok(())
    }
    fn needs_handshake(&self) -> bool {
        false
    }

    /// Advance the native window message loop once. Returning `false` means
    /// the loop has exited. Hosts without a loop keep the default.
    fn pump(&mut self) -> Result<bool, WebViewError> {
        Ok(false)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostedResponse {
    pub kind: DocumentKind,
    pub url: String,
    pub status: u16,
    pub content_type: &'static str,
    pub body: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResourceKind {
    Document,
    Script,
    Stylesheet,
    Image,
    Font,
    Fetch,
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResourceRequest {
    pub url: String,
    pub kind: ResourceKind,
    pub is_main_frame: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResourceDecision {
    ServeDesktop,
    Deny(&'static str),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NavigationAttempt {
    MainFrame { url: String },
    Subframe { url: String },
    NewWindow { url: String },
    Download { url: String },
    Permission { name: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SecurityDecision {
    AllowDesktopDocument,
    Deny(&'static str),
}

/// Strict synthetic URL parser: only `https://panel.invalid/` (and its
/// `/index.html` entry) is accepted. Userinfo, ports, other hosts, queries,
/// fragments, backslashes and control characters are rejected.
fn synthetic_path(url: &str) -> Option<&str> {
    if url.is_empty()
        || url
            .bytes()
            .any(|byte| byte.is_ascii_control() || byte == b' ' || byte == b'\\')
    {
        return None;
    }
    let (scheme, rest) = url.split_once("://")?;
    if !scheme.eq_ignore_ascii_case("https") {
        return None;
    }
    let (authority, path) = match rest.find('/') {
        Some(index) => (&rest[..index], &rest[index..]),
        None => (rest, "/"),
    };
    if !authority.eq_ignore_ascii_case("panel.invalid") {
        return None;
    }
    if path.contains('?') || path.contains('#') {
        return None;
    }
    Some(path)
}

fn is_desktop_path(path: &str) -> bool {
    matches!(path, "/" | "/index.html")
}

pub fn evaluate_resource_request(request: &ResourceRequest) -> ResourceDecision {
    if !request.is_main_frame {
        return ResourceDecision::Deny("subframe_rejected");
    }
    let Some(path) = synthetic_path(&request.url) else {
        return ResourceDecision::Deny(if matches!(request.kind, ResourceKind::Document) {
            "external_navigation_rejected"
        } else {
            "remote_resource_rejected"
        });
    };
    if !matches!(request.kind, ResourceKind::Document) {
        return ResourceDecision::Deny("remote_resource_rejected");
    }
    if !is_desktop_path(path) {
        return ResourceDecision::Deny("not_found");
    }
    ResourceDecision::ServeDesktop
}

pub fn evaluate_navigation(attempt: &NavigationAttempt) -> SecurityDecision {
    match attempt {
        NavigationAttempt::MainFrame { url } => match synthetic_path(url) {
            Some(path) if is_desktop_path(path) => SecurityDecision::AllowDesktopDocument,
            _ => SecurityDecision::Deny("external_navigation_rejected"),
        },
        NavigationAttempt::Subframe { .. } => SecurityDecision::Deny("subframe_rejected"),
        NavigationAttempt::NewWindow { .. } => SecurityDecision::Deny("popup_rejected"),
        NavigationAttempt::Download { .. } => SecurityDecision::Deny("download_rejected"),
        NavigationAttempt::Permission { .. } => SecurityDecision::Deny("permission_rejected"),
    }
}

/// Inject the Promise adapter only into the trusted desktop document.
pub fn inject_bridge_adapter(html: &str) -> String {
    if html.contains(BRIDGE_ADAPTER_MARKER) {
        return html.to_owned();
    }
    let block = format!(
        "<script>{}</script><script>{}</script>",
        include_str!("../../../../src/ui/vendor/jsQR.js"),
        bridge::bridge_adapter_js()
    );
    match html.find("</head>") {
        Some(index) => {
            let mut output = String::with_capacity(html.len() + block.len());
            output.push_str(&html[..index]);
            output.push_str(&block);
            output.push_str(&html[index..]);
            output
        }
        None => format!("{block}{html}"),
    }
}

pub fn desktop_response(setup: Option<&Json>) -> HostedResponse {
    let base = match setup {
        Some(setup) => assets::desktop_html_with_setup(setup),
        None => assets::desktop_html().to_owned(),
    };
    let html = inject_bridge_adapter(&base);
    HostedResponse {
        kind: DocumentKind::Desktop,
        url: SYNTHETIC_URL.to_owned(),
        status: 200,
        content_type: "text/html; charset=utf-8",
        body: html.into_bytes(),
    }
}

fn mobile_content_type(name: &str) -> &'static str {
    match name.rsplit('.').next().unwrap_or("") {
        "html" => "text/html; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "js" => "application/javascript; charset=utf-8",
        "json" => "application/json; charset=utf-8",
        "png" => "image/png",
        "svg" => "image/svg+xml",
        _ => "application/octet-stream",
    }
}

/// Embedded mobile asset response. Mobile HTML/JS never receives the desktop
/// bridge adapter and is never served from the synthetic desktop origin.
pub fn mobile_response(name: &str) -> Option<HostedResponse> {
    let asset = assets::mobile_asset(name)?;
    Some(HostedResponse {
        kind: DocumentKind::Mobile,
        url: format!("/remote-mobile/{name}"),
        status: 200,
        content_type: mobile_content_type(name),
        body: asset.bytes.to_vec(),
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IncomingWebMessage {
    pub origin: String,
    pub is_main_frame: bool,
    pub document_kind: DocumentKind,
    pub navigation_generation: u64,
    pub payload: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebMessageReply {
    pub bytes: Vec<u8>,
}

impl WebMessageReply {
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.bytes).into_owned()
    }

    pub fn json(&self) -> Option<Json> {
        Json::parse(&self.text()).ok()
    }

    pub fn error_code(&self) -> Option<String> {
        self.json()?
            .get("error")?
            .get("code")?
            .as_str()
            .map(str::to_owned)
    }
}

fn error_envelope(code: &str, message: &str) -> Vec<u8> {
    Json::object([
        ("id", Json::Null),
        (
            "error",
            Json::object([("code", Json::from(code)), ("message", Json::from(message))]),
        ),
    ])
    .to_compact()
    .unwrap_or_else(|_| "{\"id\":null,\"error\":{\"code\":\"host_error\"}}".to_owned())
    .into_bytes()
}

pub fn bridge_destroy_script() -> String {
    "(function(){try{if(typeof window.__nxBridgeDestroy==='function'){window.__nxBridgeDestroy();}else{window.dispatchEvent(new Event('pagehide'));}}catch(_){}})();".to_owned()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DestroyReport {
    pub already_destroyed: bool,
    pub rejected_promises: Vec<String>,
    pub destroy_script_ran: bool,
    pub host_destroyed: bool,
}

/// Runtime controller wiring the policy, bridge and native host together.
pub struct WebViewRuntime<H: WebViewHost> {
    host: H,
    bridge: Bridge,
    generation: u64,
    document: Option<DocumentKind>,
    host_created: bool,
    created_config: Option<WebViewConfig>,
    destroyed: bool,
    pending_promises: Vec<String>,
}

impl<H: WebViewHost> WebViewRuntime<H> {
    fn deliver(&mut self) -> Result<(), WebViewError> {
        for _ in 0..32 {
            if let Some(visible) = self.host.panel_visible() {
                self.bridge.service_mut().set_panel_focus_visible(visible);
            }
            let Some(request) = self.host.take_message() else {
                break;
            };
            let payload = Json::parse_bytes(&request.payload).ok();
            let method = payload
                .as_ref()
                .and_then(|v| v.str_at("method"))
                .unwrap_or_default();
            let reply = self.dispatch_web_message(&request);
            self.host.reply(&reply, self.bridge.service(), method)?;
        }
        Ok(())
    }
    pub fn start_for_cli(
        &mut self,
        config: &WebViewConfig,
        acknowledge: Option<impl FnOnce(&mut H) -> std::io::Result<()>>,
    ) -> Result<i32, WebViewError> {
        let outcome = (|| {
            self.create(config)?;
            let setup = self.bridge.service().setup_data();
            self.navigate_desktop(setup.as_ref())?;
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
            while self.host.needs_handshake() {
                if std::time::Instant::now() >= deadline || !self.host.pump()? {
                    return Err(WebViewError::new(
                        "bridge_timeout",
                        "Desktop panel handshake failed",
                    ));
                }
                self.deliver()?;
            }
            if let Some(acknowledge) = acknowledge {
                acknowledge(self.host_mut())
                    .map_err(|error| WebViewError::new("update_ack_failed", error.to_string()))?;
            }
            self.poll_background();
            while self.host.pump()? {
                self.deliver()?;
                if self.bridge.service().is_quitting() {
                    break;
                }
                self.poll_background();
            }
            Ok(())
        })();
        let clean = self.bridge.service_mut().shutdown();
        self.destroy();
        outcome.map(|()| i32::from(!clean))
    }

    pub fn new(host: H, service: Service) -> Self {
        Self {
            host,
            bridge: Bridge::new(service),
            generation: 1,
            document: None,
            host_created: false,
            created_config: None,
            destroyed: false,
            pending_promises: Vec::new(),
        }
    }

    pub fn host(&self) -> &H {
        &self.host
    }

    pub fn restart_path(&self) -> Option<std::path::PathBuf> {
        self.bridge.service().restart_path()
    }
    pub fn host_mut(&mut self) -> &mut H {
        &mut self.host
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn document(&self) -> Option<DocumentKind> {
        self.document
    }

    pub fn is_destroyed(&self) -> bool {
        self.destroyed
    }

    /// Process queued mobile work on the same thread as bridge commands.
    pub fn poll_background(&mut self) {
        if !self.destroyed {
            #[cfg(windows)]
            {
                let (power, opened) = window::quota_environment();
                let changed = crate::service::take_network_change();
                if power.is_some() || changed || opened {
                    self.bridge
                        .service_mut()
                        .quota_environment(power, changed, opened);
                }
            }
            #[cfg(windows)]
            if let Some(id) = window::take_hotkey() {
                self.bridge.service_mut().handle_hotkey(id)
            }
            self.bridge.service_mut().poll_updates();
            self.bridge.service_mut().poll_agents();
            self.bridge.service_mut().poll_bot_resume();
            self.bridge.service_mut().poll_mobile();
            self.bridge
                .service_mut()
                .deliver_notice(|message| self.host.notify(message));
        }
    }

    pub fn created_config(&self) -> Option<&WebViewConfig> {
        self.created_config.as_ref()
    }

    pub fn pending_promises(&self) -> &[String] {
        &self.pending_promises
    }

    pub fn create(&mut self, config: &WebViewConfig) -> Result<(), WebViewError> {
        if self.destroyed {
            return Err(WebViewError::new(
                "bridge_destroyed",
                "webview host was destroyed",
            ));
        }
        validate_webview_config(config)?;
        self.host
            .set_blur_leases(self.bridge.service().blur_leases().clone());
        self.host.create(config)?;
        self.bridge
            .service_mut()
            .set_switch_notice_sink(self.host.switch_notice_sink());
        self.created_config = Some(config.clone());
        self.host_created = true;
        Ok(())
    }

    fn next_generation(&mut self) -> u64 {
        self.generation = self.bridge.begin_navigation();
        self.generation
    }

    pub fn navigate_desktop(
        &mut self,
        setup: Option<&Json>,
    ) -> Result<HostedResponse, WebViewError> {
        if self.destroyed {
            return Err(WebViewError::new(
                "bridge_destroyed",
                "webview host was destroyed",
            ));
        }
        let generation = self.next_generation();
        let response = desktop_response(setup);
        let document = HostedDocument {
            kind: DocumentKind::Desktop,
            url: response.url.clone(),
            content_type: response.content_type,
            body: response.body.clone(),
        };
        self.host.load(generation, &document)?;
        self.document = Some(DocumentKind::Desktop);
        Ok(response)
    }

    pub fn load_mobile(&mut self, name: &str) -> Result<HostedResponse, WebViewError> {
        if self.destroyed {
            return Err(WebViewError::new(
                "bridge_destroyed",
                "webview host was destroyed",
            ));
        }
        let response = mobile_response(name)
            .ok_or_else(|| WebViewError::new("asset_not_found", "mobile asset not found"))?;
        let generation = self.next_generation();
        let document = HostedDocument {
            kind: DocumentKind::Mobile,
            url: response.url.clone(),
            content_type: response.content_type,
            body: response.body.clone(),
        };
        self.host.load(generation, &document)?;
        self.document = Some(DocumentKind::Mobile);
        Ok(response)
    }

    pub fn serve_resource(&self, request: &ResourceRequest) -> ResourceDecision {
        evaluate_resource_request(request)
    }

    pub fn handle_navigation(&mut self, attempt: &NavigationAttempt) -> SecurityDecision {
        let decision = evaluate_navigation(attempt);
        if matches!(decision, SecurityDecision::AllowDesktopDocument) {
            if let Err(error) = self.navigate_desktop(None) {
                if error.code == "bridge_destroyed" {
                    return SecurityDecision::Deny("bridge_destroyed");
                }
                return SecurityDecision::Deny("navigation_failed");
            }
        }
        decision
    }

    pub fn dispatch_web_message(&mut self, message: &IncomingWebMessage) -> WebMessageReply {
        if self.destroyed {
            return WebMessageReply {
                bytes: error_envelope("bridge_destroyed", "webview host was destroyed"),
            };
        }
        if !message.is_main_frame {
            return WebMessageReply {
                bytes: error_envelope("subframe_rejected", "web messages require the main frame"),
            };
        }
        if message.origin != SYNTHETIC_ORIGIN {
            return WebMessageReply {
                bytes: error_envelope("origin_rejected", "web message origin is not trusted"),
            };
        }
        if message.document_kind != DocumentKind::Desktop
            || self.document != Some(DocumentKind::Desktop)
        {
            return WebMessageReply {
                bytes: error_envelope(
                    "wrong_document",
                    "bridge is only available to the desktop panel",
                ),
            };
        }
        if message.navigation_generation != self.generation
            || message.navigation_generation != self.bridge.navigation_generation()
        {
            return WebMessageReply {
                bytes: error_envelope(
                    "stale_navigation",
                    "web message belongs to a stale navigation generation",
                ),
            };
        }
        if message.payload.len() > MAX_REQUEST_BYTES {
            return WebMessageReply {
                bytes: error_envelope(
                    "request_too_large",
                    "bridge request exceeds the maximum size",
                ),
            };
        }
        let bytes = self
            .bridge
            .dispatch_bytes(message.navigation_generation, &message.payload);
        WebMessageReply { bytes }
    }

    pub fn register_pending(&mut self, id: impl Into<String>) {
        self.pending_promises.push(id.into());
    }

    pub fn complete_pending(&mut self, id: &str) -> bool {
        if let Some(index) = self
            .pending_promises
            .iter()
            .position(|candidate| candidate == id)
        {
            self.pending_promises.remove(index);
            true
        } else {
            false
        }
    }

    /// Destroy the host and reject every unfinished Promise. The injected
    /// adapter's `__nxBridgeDestroy` hook rejects pending JS promises with
    /// `bridge_destroyed`; host-side pending ids are returned to the caller.
    pub fn destroy(&mut self) -> DestroyReport {
        if self.destroyed {
            return DestroyReport {
                already_destroyed: true,
                rejected_promises: Vec::new(),
                destroy_script_ran: false,
                host_destroyed: false,
            };
        }
        self.bridge.service_mut().shutdown();
        self.destroyed = true;
        self.document = None;
        let rejected_promises = std::mem::take(&mut self.pending_promises);
        let mut destroy_script_ran = false;
        let mut host_destroyed = false;
        if self.host_created {
            let script = bridge_destroy_script();
            destroy_script_ran = self.host.run_script(&script).is_ok();
            host_destroyed = self.host.destroy().is_ok();
            self.host_created = false;
        }
        DestroyReport {
            already_destroyed: false,
            rejected_promises,
            destroy_script_ran,
            host_destroyed,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct WebView2Probe {
    pub loader_present: bool,
    pub entrypoint_present: bool,
    pub runtime_present: bool,
}

/// Prefer a pinned static loader when linked. Explicit DLL probes are
/// restricted to the application/system search paths.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DynamicWebView2Loader {
    library_name: String,
}

impl Default for DynamicWebView2Loader {
    fn default() -> Self {
        Self {
            library_name: WEBVIEW2_LOADER_DLL.to_owned(),
        }
    }
}

impl DynamicWebView2Loader {
    pub fn new(library_name: impl Into<String>) -> Self {
        Self {
            library_name: library_name.into(),
        }
    }

    pub fn library_name(&self) -> &str {
        &self.library_name
    }

    pub fn probe(&self) -> WebView2Probe {
        #[cfg(nx_static_webview)]
        if self.library_name == WEBVIEW2_LOADER_DLL {
            return WebView2Probe {
                loader_present: true,
                entrypoint_present: true,
                runtime_present: webview2_runtime_directory_present(),
            };
        }
        let mut probe = probe_dynamic_loader(&self.library_name);
        probe.runtime_present = webview2_runtime_directory_present();
        probe
    }
}

/// Desktop host with an app-local WebView2 SDK loader.
pub struct DynamicWebView2Host {
    loader: DynamicWebView2Loader,
    probe: WebView2Probe,
    #[cfg(windows)]
    panel: Option<native::Panel>,
    profile: Option<PathBuf>,
    blur_leases: BlurLeases,
}

impl Default for DynamicWebView2Host {
    fn default() -> Self {
        Self::new()
    }
}

impl DynamicWebView2Host {
    pub fn new() -> Self {
        let loader = DynamicWebView2Loader::default();
        let probe = loader.probe();
        Self {
            loader,
            probe,
            profile: None,
            blur_leases: BlurLeases::default(),
            #[cfg(windows)]
            panel: None,
        }
    }

    pub fn with_loader_name(library_name: impl Into<String>) -> Self {
        let loader = DynamicWebView2Loader::new(library_name);
        let probe = loader.probe();
        Self {
            loader,
            probe,
            profile: None,
            blur_leases: BlurLeases::default(),
            #[cfg(windows)]
            panel: None,
        }
    }

    pub fn with_profile(mut self, path: PathBuf) -> Self {
        self.profile = Some(path);
        self
    }

    pub fn probe(&self) -> WebView2Probe {
        self.probe
    }

    pub fn loader_name(&self) -> &str {
        self.loader.library_name()
    }
}

impl WebViewHost for DynamicWebView2Host {
    fn set_blur_leases(&mut self, leases: BlurLeases) {
        self.blur_leases = leases;
    }

    #[cfg(windows)]
    fn panel_visible(&self) -> Option<bool> {
        self.panel.as_ref().map(native::Panel::visible)
    }

    #[cfg(windows)]
    fn switch_notice_sink(&self) -> Option<SwitchNoticeSink> {
        self.panel.as_ref().map(|panel| panel.switch_notice_sink())
    }

    fn create(&mut self, config: &WebViewConfig) -> Result<(), WebViewError> {
        validate_webview_config(config)?;
        self.probe = self.loader.probe();
        if !self.probe.loader_present || !self.probe.entrypoint_present {
            return Err(WebViewError::webview2_unavailable(format!(
                "{} could not be loaded or does not export {WEBVIEW2_ENVIRONMENT_ENTRY}; \
                 the WebView2 SDK static loader/headers are not present in this build",
                self.loader.library_name()
            )));
        }
        #[cfg(windows)]
        {
            let dir = self.profile.as_deref().ok_or_else(|| {
                WebViewError::webview2_unavailable("Missing private panel directory")
            })?;
            self.panel = Some(native::Panel::new(
                self.loader_name(),
                dir,
                config,
                self.blur_leases.clone(),
            )?);
            Ok(())
        }
        #[cfg(not(windows))]
        Err(WebViewError::webview2_unavailable("Windows only"))
    }

    fn load(&mut self, _generation: u64, _document: &HostedDocument) -> Result<(), WebViewError> {
        #[cfg(windows)]
        if let Some(panel) = &mut self.panel {
            return panel.load(_generation, _document);
        }
        Err(WebViewError::webview2_unavailable(
            "WebView2 host is unavailable",
        ))
    }

    fn run_script(&mut self, _script: &str) -> Result<(), WebViewError> {
        #[cfg(windows)]
        if let Some(panel) = &mut self.panel {
            return panel.script(_script);
        }
        Err(WebViewError::webview2_unavailable(
            "WebView2 host is unavailable",
        ))
    }

    fn destroy(&mut self) -> Result<(), WebViewError> {
        #[cfg(windows)]
        self.panel.take();
        Ok(())
    }
    #[cfg(windows)]
    fn notify(&mut self, message: &str) -> bool {
        self.panel.as_mut().is_some_and(|p| p.notify(message))
    }
    #[cfg(windows)]
    fn pump(&mut self) -> Result<bool, WebViewError> {
        match &mut self.panel {
            Some(p) => p.pump(),
            None => Ok(false),
        }
    }
    #[cfg(windows)]
    fn take_message(&mut self) -> Option<IncomingWebMessage> {
        self.panel.as_mut()?.take()
    }
    #[cfg(windows)]
    fn reply(
        &mut self,
        reply: &WebMessageReply,
        service: &Service,
        method: &str,
    ) -> Result<(), WebViewError> {
        self.panel
            .as_mut()
            .ok_or_else(|| com::error("Panel closed"))?
            .reply(reply, service, method)
    }
    #[cfg(windows)]
    fn needs_handshake(&self) -> bool {
        self.panel.as_ref().is_some_and(|p| !p.ready)
    }
}

fn webview2_runtime_directory_present() -> bool {
    #[cfg(windows)]
    {
        let root = std::env::var_os("ProgramFiles(x86)")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\Program Files (x86)"));
        root.join("Microsoft")
            .join("EdgeWebView")
            .join("Application")
            .is_dir()
    }
    #[cfg(not(windows))]
    {
        false
    }
}

fn probe_dynamic_loader(library_name: &str) -> WebView2Probe {
    #[cfg(windows)]
    {
        win32::probe_loader(library_name)
    }
    #[cfg(not(windows))]
    {
        let _ = library_name;
        WebView2Probe::default()
    }
}

#[cfg(windows)]
mod win32 {
    use super::{WebView2Probe, WEBVIEW2_ENVIRONMENT_ENTRY};
    use std::ffi::c_void;

    pub(super) type FarProc = Option<unsafe extern "system" fn() -> isize>;

    #[link(name = "kernel32")]
    extern "system" {
        pub(super) fn LoadLibraryExW(
            name: *const u16,
            file: *mut c_void,
            flags: u32,
        ) -> *mut c_void;
        pub(super) fn GetProcAddress(
            module: *mut c_void,
            name: *const std::os::raw::c_char,
        ) -> FarProc;
        pub(super) fn FreeLibrary(module: *mut c_void) -> i32;
    }

    pub fn probe_loader(library_name: &str) -> WebView2Probe {
        const LOAD_LIBRARY_SEARCH_APPLICATION_DIR: u32 = 0x0000_0200;
        const LOAD_LIBRARY_SEARCH_SYSTEM32: u32 = 0x0000_0800;
        let wide: Vec<u16> = library_name
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        // SAFETY: `wide` is a NUL-terminated UTF-16 string; restricted search
        // flags keep the DLL load to the application directory or System32.
        let module = unsafe {
            LoadLibraryExW(
                wide.as_ptr(),
                std::ptr::null_mut(),
                LOAD_LIBRARY_SEARCH_APPLICATION_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32,
            )
        };
        if module.is_null() {
            return WebView2Probe::default();
        }
        let mut entrypoint = Vec::with_capacity(WEBVIEW2_ENVIRONMENT_ENTRY.len() + 1);
        entrypoint.extend_from_slice(WEBVIEW2_ENVIRONMENT_ENTRY.as_bytes());
        entrypoint.push(0);
        // SAFETY: `module` is a loaded HMODULE and `entrypoint` is a
        // NUL-terminated ASCII symbol name.
        let function =
            unsafe { GetProcAddress(module, entrypoint.as_ptr().cast::<std::os::raw::c_char>()) };
        // SAFETY: `module` came from LoadLibraryExW and is released once.
        unsafe {
            let _ = FreeLibrary(module);
        }
        WebView2Probe {
            loader_present: true,
            entrypoint_present: function.is_some(),
            runtime_present: false,
        }
    }
}

impl crate::updater::Readiness for DynamicWebView2Host {
    fn window_ready(&mut self, _timeout: std::time::Duration) -> std::io::Result<bool> {
        #[cfg(windows)]
        return Ok(self.panel.as_ref().is_some_and(|p| p.ready));
        #[cfg(not(windows))]
        Ok(false)
    }
    fn bridge_and_app_ready(&mut self, _timeout: std::time::Duration) -> std::io::Result<bool> {
        self.window_ready(_timeout)
    }
}

#[cfg(all(test, windows))]
#[test]
#[ignore = "Requires an isolated D: profile and a staged Microsoft WebView2 loader"]
fn private_panel_round_trip() {
    use std::time::{Duration, Instant};
    let folder = PathBuf::from(std::env::var_os("NX_PANEL_FIXTURE").expect("fixture directory"));
    assert!(folder.is_absolute() && folder.to_string_lossy().starts_with("D:\\"));
    #[cfg(nx_static_webview)]
    let host = DynamicWebView2Host::new();
    #[cfg(not(nx_static_webview))]
    let host =
        DynamicWebView2Host::with_loader_name(folder.join("WebView2Loader.dll").to_str().unwrap());
    let host = host.with_profile(folder.join("profile"));
    let mut runtime = WebViewRuntime::new(host, Service::new());
    runtime.create(&WebViewConfig::default()).unwrap();
    runtime.navigate_desktop(None).unwrap();
    let end = Instant::now() + Duration::from_secs(10);
    while runtime.host.needs_handshake() {
        assert!(
            Instant::now() < end,
            "embedded app never requested get_data"
        );
        assert!(runtime.host.pump().unwrap());
        runtime.deliver().unwrap();
    }
    if std::env::var_os("NX_VERIFY_GLASS").is_some() {
        assert!(material::allowed());
        runtime
            .host
            .run_script(
                r#"(async()=>{
            const api=window.pywebview.api;
            await api.native_appearance(document.documentElement.dataset.appearance,'glass');
            for(let i=0;i<60;i++){
                if(document.documentElement.dataset.backdrop==='blur'){
                    await api.hide('glass_verified');return;
                }
                await new Promise(resolve=>setTimeout(resolve,25));
            }
        })()"#,
            )
            .unwrap();
        while runtime.bridge.service().hidden_reason() != Some("glass_verified") {
            assert!(Instant::now() < end, "host backdrop did not reach the page");
            assert!(runtime.host.pump().unwrap());
            runtime.deliver().unwrap();
        }
        let panel = runtime.host.panel.as_mut().unwrap();
        panel.verify_edges();
    }
    runtime.host.run_script("window.lifecycle=[];for(const key of ['nxShown','nxHidden']){const old=window[key];window[key]=()=>{window.lifecycle.push(key);old()}}").unwrap();
    let panel = runtime.host.panel.as_mut().unwrap();
    panel.notify_visibility(true).unwrap();
    panel.notify_visibility(false).unwrap();
    runtime
        .host
        .run_script(
            r#"(async()=>{
        if(window.lifecycle.join(',')!=='nxShown,nxHidden')return;
        const api=window.pywebview.api;
        const notification=document.createElement('div');
        notification.innerHTML=NXFeedback.status({tone:'progress'});
        if(!notification.querySelector('.status-text')?.textContent.trim())return;
        const nextFrame=()=>new Promise(resolve=>setTimeout(resolve,60));
        for(const [theme,mode] of [['dark','solid'],['light','glass']]){
            if(!(await api.native_appearance(theme,mode)).ok)return;
            await nextFrame();
            const root=document.documentElement;
            if(!root.style.getPropertyValue('--native-panel-width'))return;
            if(mode==='solid'&&root.dataset.material!=='solid')return;
        }
        const data=await api.get_data(false);
        if(!Array.isArray(data.accounts)||location.origin!=='https://panel.invalid')return;
        const batch=await Promise.allSettled(Array.from({length:65},()=>api.chatgpt_status()));
        if(!batch.some(r=>r.status==='rejected'&&r.reason.message==='bridge_busy'))return;
        if(!batch.some(r=>r.status==='fulfilled'))return;
        await api.hide('round_trip');
    })()"#,
        )
        .unwrap();
    while runtime.bridge.service().hidden_reason() != Some("round_trip") {
        assert!(
            Instant::now() < end,
            "JavaScript did not receive the Rust reply"
        );
        assert!(runtime.host.pump().unwrap());
        runtime.deliver().unwrap();
    }
    assert!(runtime
        .host
        .run_script("location.href='https://outside.invalid/'")
        .is_ok());
    for _ in 0..12 {
        assert!(runtime.host.pump().unwrap());
        runtime.deliver().unwrap();
    }
    runtime
        .host
        .run_script("window.pywebview.api.hide('navigation_blocked')")
        .unwrap();
    while runtime.bridge.service().hidden_reason() != Some("navigation_blocked") {
        assert!(
            Instant::now() < end,
            "external navigation replaced the trusted panel"
        );
        assert!(runtime.host.pump().unwrap());
        runtime.deliver().unwrap();
    }
    assert!(runtime.destroy().host_destroyed);
}
