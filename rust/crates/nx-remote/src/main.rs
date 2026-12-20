#[cfg(windows)]
use {
    nx_remote::Lifecycle,
    std::{ffi::OsString, io},
};

#[cfg(all(windows, target_pointer_width = "64"))]
fn native(identity: &OsString) -> io::Result<Lifecycle> {
    let mut parts = identity.to_str().unwrap_or_default().split(',');
    let bad = || io::Error::other("expected HWND,PID,creation FILETIME");
    let window = nx_win::WindowId {
        hwnd: parts.next().and_then(|n| n.parse().ok()).ok_or_else(bad)?,
        pid: parts.next().and_then(|n| n.parse().ok()).ok_or_else(bad)?,
        created_filetime: parts.next().and_then(|n| n.parse().ok()).ok_or_else(bad)?,
    };
    if parts.next().is_some() {
        return Err(bad());
    }
    let path = std::env::var_os("NX_CAPTURE_DLL")
        .ok_or_else(|| io::Error::other("NX_CAPTURE_DLL required"))?;
    // SAFETY: native mode requires the operator's trusted absolute ABI 2 helper path.
    let api = unsafe { nx_win::native::Backend::load(std::path::Path::new(&path)) }
        .map_err(|e| io::Error::other(format!("ABI 2 DLL unavailable ({:?})", e.kind())))?;
    if !api.supported() {
        return Err(io::Error::other("WGC unsupported"));
    }
    Ok(Lifecycle::native(api, window))
}

#[cfg(windows)]
fn run() -> io::Result<()> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let mut state = match args.as_slice() {
        [a] if a=="--private-stdio" => Lifecycle::default(),
        [a,b,c] if a=="--private-stdio" && b=="--backend" && c=="synthetic" => Lifecycle::default(),
        #[cfg(target_pointer_width="64")]
        [a,b,c,d,id] if a=="--private-stdio" && b=="--backend" && c=="native" && d=="--window" => native(id)?,
        _ => return Err(io::Error::other("expected --private-stdio [--backend synthetic | --backend native --window HWND,PID,FILETIME (x64)]")),
    };
    let server = nx_remote::pipe::Server::bind(std::time::Duration::from_secs(5))?;
    server.bootstrap()?;
    match server.serve(&mut state) {
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::BrokenPipe | io::ErrorKind::UnexpectedEof
            ) =>
        {
            Ok(())
        }
        result => result,
    }
}

#[cfg(windows)]
fn main() -> std::process::ExitCode {
    if let Err(e) = run() {
        use std::io::Write;
        let detail: String = e
            .to_string()
            .chars()
            .filter(|c| !c.is_control() && !matches!(c, '"' | '\\'))
            .collect();
        let _ = writeln!(
            io::stderr(),
            r#"{{"error":"{:?}","detail":"{}"}}"#,
            e.kind(),
            detail
        );
        return std::process::ExitCode::FAILURE;
    }
    std::process::ExitCode::SUCCESS
}

#[cfg(not(windows))]
fn main() -> std::io::Result<()> {
    Err(std::io::ErrorKind::Unsupported.into())
}
