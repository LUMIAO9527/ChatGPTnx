#[cfg(windows)]
fn main() -> std::io::Result<()> {
    if std::env::args_os().nth(1).as_deref() != Some(std::ffi::OsStr::new("--private-stdio")) {
        return Err(std::io::ErrorKind::InvalidInput.into());
    }
    let server = nx_remote::pipe::Server::bind(std::time::Duration::from_secs(5))?;
    server.bootstrap()?;
    match server.serve(&mut nx_remote::Lifecycle::default()) {
        Err(e)
            if matches!(
                e.kind(),
                std::io::ErrorKind::BrokenPipe | std::io::ErrorKind::UnexpectedEof
            ) =>
        {
            Ok(())
        }
        result => result,
    }
}
#[cfg(not(windows))]
fn main() -> std::io::Result<()> {
    Err(std::io::ErrorKind::Unsupported.into())
}
