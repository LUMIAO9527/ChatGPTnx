//! WebView2 single-document host. Only the synthetic top-level URL receives
//! the embedded panel; no development server, local file mapping or remote UI.
use super::{
    com::*,
    win32,
    window::{messages, Bounds, Window},
    DocumentKind, HostedDocument, IncomingWebMessage, WebMessageReply, WebViewConfig,
    MAX_REQUEST_BYTES, SYNTHETIC_ORIGIN, SYNTHETIC_URL,
};
use crate::{
    service::{Service, SwitchNotice},
    shell::PanelView,
};
use nx_vault::json::Json;
use std::{
    cell::{Cell, RefCell},
    collections::VecDeque,
    path::Path,
    ptr::null_mut,
    rc::{Rc, Weak},
    time::{Duration, Instant},
};
#[link(name = "shlwapi")]
extern "system" {
    fn SHCreateMemStream(bytes: *const u8, len: u32) -> Ptr;
}
pub(super) struct Loader(pub(super) Ptr);
impl Drop for Loader {
    fn drop(&mut self) {
        if self.0.is_null() {
            return;
        }
        unsafe {
            win32::FreeLibrary(self.0);
        }
    }
}

fn wait_object(id: u128, start: impl FnOnce(Ptr) -> i32) -> Result<Com> {
    let result = Rc::new(RefCell::new(None));
    let out = result.clone();
    let cb = Handler::completion(id, move |hr, p| {
        *out.borrow_mut() = Some(check(hr).and_then(|_| Com::retain(p)));
        Ok(())
    });
    check(start(cb.0))?;
    let end = Instant::now() + Duration::from_secs(20);
    loop {
        if let Some(v) = result.borrow_mut().take() {
            return v;
        }
        if Instant::now() >= end || !messages() {
            return Err(error("WebView2 initialization timeout"));
        }
    }
}
fn environment(name: &str, dir: &Path) -> Result<(Loader, Com)> {
    if !dir.is_absolute() {
        return Err(error("Private directory must be absolute"));
    }
    nx_vault::atomic::assert_safe_path(dir).map_err(|_| error("Unsafe profile directory"))?;
    std::fs::create_dir_all(dir).map_err(|_| error("Cannot create private directory"))?;
    let folder = wide(dir.to_str().ok_or_else(|| error("Invalid profile path"))?);
    #[cfg(nx_static_webview)]
    if name == super::WEBVIEW2_LOADER_DLL {
        extern "system" {
            fn CreateCoreWebView2EnvironmentWithOptions(
                browser: *const u16,
                folder: *const u16,
                options: Ptr,
                callback: Ptr,
            ) -> i32;
        }
        let env = wait_object(0x4e8a3389_c9d8_4bd2_b6b5_124fee6cc14d, |cb| unsafe {
            CreateCoreWebView2EnvironmentWithOptions(
                std::ptr::null(),
                folder.as_ptr(),
                null_mut(),
                cb,
            )
        })?;
        return Ok((Loader(null_mut()), env));
    }
    // SAFETY: the module stays live through all interface releases. The export
    // signature is CreateCoreWebView2EnvironmentWithOptions from WebView2.h.
    let raw = unsafe { win32::LoadLibraryExW(wide(name).as_ptr(), null_mut(), 0xa00) };
    if raw.is_null() {
        return Err(error("Cannot load WebView2 runtime loader"));
    }
    let module = Loader(raw);
    let export =
        unsafe { win32::GetProcAddress(raw, c"CreateCoreWebView2EnvironmentWithOptions".as_ptr()) }
            .ok_or_else(|| error("Missing WebView2 export"))?;
    let create: unsafe extern "system" fn(*const u16, *const u16, Ptr, Ptr) -> i32 =
        unsafe { std::mem::transmute(export) };
    let env = wait_object(0x4e8a3389_c9d8_4bd2_b6b5_124fee6cc14d, |cb| unsafe {
        create(std::ptr::null(), folder.as_ptr(), null_mut(), cb)
    })?;
    Ok((module, env))
}

type Inbox = Rc<RefCell<VecDeque<IncomingWebMessage>>>;
thread_local! {
    // WebView2 must only be called on its owning UI thread.
    static SWITCH_VIEW: RefCell<Weak<Com>> = const { RefCell::new(Weak::new()) };
}

fn post_switch_notice(notice: SwitchNotice) {
    let view = SWITCH_VIEW.with(|view| view.borrow().upgrade());
    let Some(view) = view else { return };
    let message = Json::object([
        ("event", "switch_notice".into()),
        ("start", notice.begins().into()),
        ("active", notice.in_progress().into()),
        ("tone", notice.tone().into()),
        ("text", notice.text().into()),
    ]);
    if let Ok(json) = message.to_compact() {
        let _ = invoke!(view.0,32,i32,*const u16=>wide(&json).as_ptr());
    }
}

pub(super) struct Panel {
    view: Rc<Com>,
    controller: Com,
    appearance: Option<(bool, bool)>,
    env: Rc<Com>,
    backdrop: Option<super::backdrop::Backdrop>,
    window: Window,
    switch_popup: Option<super::switch_popup::Popup>,
    inbox: Inbox,
    loaded: bool,
    pub ready: bool,
    delivered: bool,
    confirmed: Rc<Cell<bool>>,
    visible: bool,
    _module: Loader,
    _sta: Apartment,
}
impl Panel {
    pub fn new(name: &str, dir: &Path, config: &WebViewConfig) -> Result<Self> {
        let sta = Apartment::new()?;
        let mut window = Window::new()?;
        window.visible = !config.hidden;
        let (module, env) = environment(name, dir)?;
        let env10 = env.query(iid(0xee0eb9df_6f12_46ce_b53f_3f47b9c928e0))?;
        let options = env10.object(20)?;
        options.flag(6, 1)?; // InPrivate; never share normal Edge cookies.
        let controller = wait_object(
            0x6c4819f3_c9b7_4260_8127_c9f5bde7f68c,
            |cb| invoke!(env10.0,21,i32,Ptr=>window.hwnd,Ptr=>options.0,Ptr=>cb),
        )?;
        let view = Rc::new(controller.object(25)?);
        let switch_popup = super::switch_popup::Popup::start(window.hwnd as isize);
        let mut panel = Self {
            view,
            controller,
            appearance: None,
            env: Rc::new(env),
            backdrop: None,
            window,
            switch_popup,
            inbox: Rc::default(),
            loaded: false,
            ready: false,
            delivered: false,
            confirmed: Rc::default(),
            visible: false,
            _module: module,
            _sta: sta,
        };
        let settings = panel.view.object(3)?;
        for slot in [8, 10, 12, 14, 16, 18, 20] {
            settings.flag(slot, 0)?
        }
        panel.bounds()?;
        panel.controller.flag(4, 1)?;
        Ok(panel)
    }
    fn bounds(&mut self) -> Result<()> {
        let rect = self.window.position();
        let (w, h) = (rect.2, rect.3);
        check(invoke!(self.controller.0,6,i32,Bounds=>rect))?;
        self.window.restyle = false;
        if let Some((dark, glass)) = self.appearance {
            let mode = super::material::apply(
                &mut self.backdrop,
                self.window.hwnd,
                &self.controller,
                w,
                h,
                dark,
                glass,
            );
            self.window.shape(w, h, dark, mode == "blur");
            self.script(&format!(
                "window.nxNativeBackdrop?.('{mode}',{{width:{w},height:{h}}})"
            ))?;
        }
        Ok(())
    }
    #[cfg(test)]
    pub fn verify_edges(&mut self) {
        assert!(self.backdrop.is_some(), "no backdrop");
        self.window.visible = true;
        self.bounds().unwrap();
        self.window.reveal();
        self.window.check_layers(true);
        self.pump().unwrap();
        self.window.hide();
        self.window.check_layers(false);
        self.notify_visibility(false).unwrap();
    }
    pub fn load(&mut self, generation: u64, doc: &HostedDocument) -> Result<()> {
        if self.loaded || doc.kind != DocumentKind::Desktop || doc.url != SYNTHETIC_URL {
            return Err(error("Untrusted or repeated navigation"));
        }
        self.loaded = true;
        let view = &self.view;
        let navigation = Cell::new(false);
        view.listen(7, 0x9adbe429_f36d_432b_9ddc_f8881fbd76e3, move |args| {
            if navigation.replace(true) || string(args, 3).as_deref() != Ok(SYNTHETIC_URL) {
                set(args, 8, 1)?
            }
            Ok(())
        })?;
        view.listen(17, 0x9adbe429_f36d_432b_9ddc_f8881fbd76e3, |a| set(a, 8, 1))?;
        view.listen(44, 0xd4c185fe_c81c_4989_97af_2d3fa7ab5651, |a| set(a, 6, 1))?;
        view.listen(23, 0x15e1c6a3_c72a_4df3_91d7_d097fbec6bfd, |a| set(a, 7, 2))?;
        view.query(iid(0x20d02d59_6df2_42dc_bd06_f98a694b1302))?
            .listen(75, 0xefedc989_c396_41ca_83f7_07f845a55724, |a| set(a, 5, 1))?;
        let inbox = self.inbox.clone();
        let confirmed = self.confirmed.clone();
        // CoreWebView2.WebMessageReceived is top-level only. No frame handlers.
        view.listen(34, 0x57213f19_00e6_49fa_8e07_898ea01ecbd2, move |args| {
            if string(args, 3)? != SYNTHETIC_URL {
                return Ok(());
            }
            let payload = string(args, 5)?.into_bytes();
            if payload == b"nx-panel-ready" {
                confirmed.set(true);
                return Ok(());
            }
            let mut q = inbox.borrow_mut();
            if q.len() < 64 && payload.len() <= MAX_REQUEST_BYTES {
                q.push_back(IncomingWebMessage {
                    origin: SYNTHETIC_ORIGIN.into(),
                    is_main_frame: true,
                    document_kind: DocumentKind::Desktop,
                    navigation_generation: generation,
                    payload,
                });
            }
            Ok(())
        })?;
        let env = self.env.clone();
        let body = doc.body.clone();
        let served = Rc::new(Cell::new(false));
        let once = served.clone();
        view.listen(55, 0xab00b74c_15f1_4646_80e8_e76341d25d71, move |args| {
            let request = object(args, 3)?;
            let allow = string(request.0, 3)? == SYNTHETIC_URL
                && string(request.0, 5)? == "GET" && !once.replace(true);
            let bytes = if allow { body.as_slice() } else { b"Denied" };
            // SHCreateMemStream copies the embedded data and returns an owned IStream.
            let stream = Com::owned(unsafe { SHCreateMemStream(bytes.as_ptr(), bytes.len() as u32) })?;
            let reason = wide(if allow { "OK" } else { "Forbidden" });
            let headers = wide(concat!(
                "Content-Type: text/html; charset=utf-8\r\nCache-Control: no-store\r\n",
                "X-Content-Type-Options: nosniff\r\n",
                "Content-Security-Policy: default-src 'none'; script-src 'unsafe-inline'; ",
                "style-src 'unsafe-inline'; img-src data: blob:; font-src data:; ",
                "frame-ancestors 'none'; form-action 'none'; base-uri 'none'\r\n"
            ));
            let mut response = null_mut();
            check(invoke!(env.0, 4, i32, Ptr => stream.0, i32 => if allow {200} else {403},
                *const u16 => reason.as_ptr(), *const u16 => headers.as_ptr(), *mut Ptr => &mut response))?;
            let response = Com::owned(response)?;
            check(invoke!(args, 5, i32, Ptr => response.0))
        })?;
        check(invoke!(view.0,57,i32,*const u16=>wide("*").as_ptr(),i32=>0))?;
        let finished = Rc::new(Cell::new(None));
        let status = finished.clone();
        view.listen(15, 0xd33a35bf_1c49_4f98_93ab_006e0533fe1c, move |a| {
            let mut ok = 0;
            check(invoke!(a,3,i32,*mut i32=>&mut ok))?;
            status.set(Some(ok != 0));
            Ok(())
        })?;
        check(invoke!(view.0,5,i32,*const u16=>wide(SYNTHETIC_URL).as_ptr()))?;
        let end = Instant::now() + Duration::from_secs(15);
        while finished.get().is_none() {
            if Instant::now() >= end || !messages() {
                return Err(error("Panel navigation timeout"));
            }
        }
        if finished.get() != Some(true) || !served.get() || string(view.0, 4)? != SYNTHETIC_URL {
            return Err(error("Embedded page unavailable"));
        }
        Ok(())
    }
    pub fn script(&self, code: &str) -> Result<()> {
        check(invoke!(self.view.0,29,i32,*const u16=>wide(code).as_ptr(),Ptr=>null_mut()))
    }
    pub fn take(&self) -> Option<IncomingWebMessage> {
        self.inbox.borrow_mut().pop_front()
    }
    pub fn reply(
        &mut self,
        reply: &WebMessageReply,
        service: &Service,
        method: &str,
    ) -> Result<()> {
        check(invoke!(self.view.0,32,i32,*const u16=>wide(&reply.text()).as_ptr()))?;
        let Some(result) = reply.json().and_then(|r| r.get("result").cloned()) else {
            return Ok(());
        };
        if method == "get_data" && result.get("accounts").and_then(|a| a.as_array()).is_some() {
            self.delivered = true
        }
        if method == "hide" && result.bool_at("ok") == Some(true) {
            self.window.hide();
            self.notify_visibility(false)?;
        }
        if method == "native_appearance" && result.bool_at("ok") == Some(true) {
            let (theme, material) = service.appearance();
            self.appearance = Some((theme == "dark", material == "glass"));
            self.bounds()?;
        }
        let guard = service.focus_guard();
        self.window.pinned =
            guard.add_account_open || guard.credentials_expanded || guard.remote_open;
        if let Some(view) = PanelView::parse(service.view()) {
            if view != self.window.view {
                self.window.view = view;
                self.bounds()?
            }
        }
        Ok(())
    }
    pub(super) fn notify_visibility(&mut self, visible: bool) -> Result<()> {
        if self.visible != visible {
            self.script(if visible {
                "window.nxShown()"
            } else {
                "window.nxHidden()"
            })?;
            self.visible = visible;
        }
        Ok(())
    }
    pub fn notify(&mut self, message: &str) -> bool {
        self.window.notify(message)
    }
    pub fn switch_notice_sink(&self) -> crate::service::SwitchNoticeSink {
        SWITCH_VIEW.with(|view| *view.borrow_mut() = Rc::downgrade(&self.view));
        let popup = self
            .switch_popup
            .as_ref()
            .map(super::switch_popup::Popup::sink);
        std::sync::Arc::new(move |notice, theme| {
            super::window::on_switch_notice(notice);
            post_switch_notice(notice);
            if let Some(popup) = &popup {
                popup(notice, theme);
            }
        })
    }
    pub fn pump(&mut self) -> Result<bool> {
        if !self.window.update() {
            return Ok(false);
        }
        self.ready = self.delivered && self.confirmed.get();
        if self.ready && self.window.visible && (!self.visible || self.window.restyle) {
            self.bounds()?;
            if !self.visible {
                self.window.reveal();
                check(invoke!(self.controller.0,12,i32,i32=>0))?;
            }
        }
        self.notify_visibility(self.window.visible && self.ready)?;
        Ok(true)
    }
}
impl Drop for Panel {
    fn drop(&mut self) {
        invoke!(self.controller.0, 24, i32);
    }
}
