use super::*;
use crate::lifecycle::LOCATION_MARKER;
use crate::panel_focus::{BlurLease, BlurReason};
use std::io::Write;
pub(super) struct Setup {
    root: PathBuf,
    exe: PathBuf,
    recommended: PathBuf,
    restart: Option<PathBuf>,
    _blur: BlurLease,
}
impl Service {
    pub fn for_setup(root: PathBuf, exe: PathBuf) -> Self {
        let mut ports = crate::ports::Ports::headless();
        ports.process = Box::new(crate::ports::NativeProcess);
        let mut service = Self::with_ports(ports);
        let recommended = root.join("ChatGPTnx");
        service.extra.setup = Some(Setup {
            root,
            exe,
            recommended,
            restart: None,
            _blur: service.blur_leases.acquire(BlurReason::Setup),
        });
        service
    }
    pub(crate) fn setup_data(&self) -> Option<Json> {
        let setup = self.extra.setup.as_ref()?;
        Some(Json::object([
            ("current", setup.root.to_string_lossy().to_string().into()),
            (
                "recommended",
                setup.recommended.to_string_lossy().to_string().into(),
            ),
            ("can_relocate", true.into()),
        ]))
    }
    pub(crate) fn restart_path(&self) -> Option<PathBuf> {
        self.extra.setup.as_ref()?.restart.clone()
    }
    pub(super) fn location(&mut self, m: &str, target: &str) -> Result<Json> {
        let setup = self.extra.setup.as_mut().ok_or("当前不在首次设置流程中")?;
        if setup.restart.is_some() {
            return Err("已完成设置");
        }
        let mut out = ok();
        if m == "choose_program_folder" {
            let _blur = self.blur_leases.acquire(BlurReason::NativeDialog);
            let selected = self
                .ports
                .process
                .choose_paths("folder", "")
                .map_err(|_| "无法选择目录")?
                .pop();
            out.set(
                "path",
                selected
                    .as_ref()
                    .map(|p| p.to_string_lossy().to_string())
                    .into(),
            );
            self.extra.folder = selected;
            return Ok(out);
        }
        let marker = setup.root.join(LOCATION_MARKER);
        let install = m == "install_location";
        let destination = Path::new(target);
        if !install || destination == setup.root {
            nx_vault::atomic::atomic_replace(&marker, b"{}", false).map_err(|_| "无法保存位置")?;
            setup.restart = Some(setup.exe.clone())
        } else {
            if !destination.is_absolute()
                || !(self.extra.folder.as_deref() == Some(destination)
                    || destination == setup.recommended)
            {
                return Err("请重新选择目录");
            }
            nx_vault::atomic::assert_safe_path(destination).map_err(|_| "unsafe_path")?;
            let created = !destination.exists();
            if created {
                fs::create_dir(destination).map_err(|_| "无法创建目录")?;
            }
            let exe = destination.join("ChatGPTnx.exe");
            let confirmed = destination.join(LOCATION_MARKER);
            #[cfg(not(nx_static_webview))]
            let mut copied_loader = false;
            let mut copied = false;
            let mut marked = false;
            let result = (|| {
                if fs::read_dir(destination)
                    .map_err(|_| "无法读取目录")?
                    .next()
                    .is_some()
                {
                    return Err("请选择空目录");
                }
                let mut input = fs::File::open(&setup.exe).map_err(|_| "无法读取程序")?;
                let mut output = fs::File::create_new(&exe).map_err(|_| "目标已存在")?;
                copied = true;
                std::io::copy(&mut input, &mut output)
                    .and_then(|_| output.sync_all())
                    .map_err(|_| "复制失败")?;
                let mut file = fs::File::create_new(&confirmed).map_err(|_| "无法保存位置")?;
                marked = true;
                file.write_all(b"{}")
                    .and_then(|_| file.sync_all())
                    .map_err(|_| "无法保存位置")?;
                #[cfg(not(nx_static_webview))]
                {
                    let loader = setup
                        .exe
                        .with_file_name(crate::webview_host::WEBVIEW2_LOADER_DLL);
                    nx_vault::atomic::assert_safe_path(&loader).map_err(|_| "unsafe_loader")?;
                    let mut source =
                        fs::File::open(loader).map_err(|_| "缺少 WebView2Loader.dll")?;
                    let mut output = fs::File::create_new(
                        destination.join(crate::webview_host::WEBVIEW2_LOADER_DLL),
                    )
                    .map_err(|_| "无法复制 WebView2Loader.dll")?;
                    copied_loader = true;
                    std::io::copy(&mut source, &mut output)
                        .and_then(|_| output.sync_all())
                        .map_err(|_| "复制失败")?;
                }
                Ok(())
            })();
            if let Err(e) = result {
                #[cfg(not(nx_static_webview))]
                if copied_loader {
                    let _ =
                        fs::remove_file(destination.join(crate::webview_host::WEBVIEW2_LOADER_DLL));
                }
                if marked {
                    let _ = fs::remove_file(confirmed);
                }
                if copied {
                    let _ = fs::remove_file(&exe);
                }
                if created {
                    let _ = fs::remove_dir(destination);
                }
                return Err(e);
            }
            setup.restart = Some(exe)
        }
        self.quitting = true;
        Ok(out)
    }
}
