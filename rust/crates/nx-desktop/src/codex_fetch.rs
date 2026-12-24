//! Fetch the native Windows Codex CLI only after an explicit login-panel
//! request. The official GitHub release asset is verified by SHA-256 and PE
//! architecture before it is published under `_data/codex/codex.exe`.
use crate::ports::HttpRequest;
use crate::updater::ReleaseSource;
use nx_vault::json::Json;
use nx_vault::{atomic, sha256};
use std::fmt;
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

mod inflate;

pub const RELEASE: &str = "https://api.github.com/repos/openai/codex/releases/latest";
pub const METADATA_LIMIT: usize = 1024 * 1024;
pub const DOWNLOAD_LIMIT: usize = 150 * 1024 * 1024;
pub const EXE_LIMIT: usize = 512 * 1024 * 1024;
pub const TRANSFER_SECONDS: u64 = 30 * 60;
const RETRY_LIMIT: u32 = 2;
const RETRY_DELAY_SECONDS: u64 = 1;
const METADATA_OFFSET_LIMIT: u32 = 1024 * 1024;
const HOSTS: [&str; 4] = [
    "api.github.com",
    "github.com",
    "objects.githubusercontent.com",
    "release-assets.githubusercontent.com",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CodexArch {
    X64,
    Arm64,
}

impl CodexArch {
    pub fn current() -> Self {
        #[cfg(target_arch = "aarch64")]
        {
            Self::Arm64
        }
        #[cfg(not(target_arch = "aarch64"))]
        {
            Self::X64
        }
    }

    fn asset_arch(self) -> &'static str {
        match self {
            Self::X64 => "x86_64",
            Self::Arm64 => "aarch64",
        }
    }

    fn machine(self) -> u16 {
        match self {
            Self::X64 => 0x8664,
            Self::Arm64 => 0xaa64,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FetchError {
    pub code: &'static str,
    pub category: &'static str,
    pub message: String,
}

impl FetchError {
    fn new(category: &'static str, message: &str) -> Self {
        Self {
            code: "codex_download",
            category,
            message: message.to_owned(),
        }
    }

    pub(crate) fn cancelled() -> Self {
        Self {
            code: "codex_download_cancelled",
            category: "cancelled",
            message: "已取消下载官方登录组件".to_owned(),
        }
    }

    fn format() -> Self {
        Self::new("verification", "组件格式无效，请重新下载")
    }

    pub fn to_json(&self) -> Json {
        Json::object([
            ("ok", Json::Bool(false)),
            ("error", Json::from(self.message.clone())),
            ("error_code", Json::from(self.code)),
            ("failure_category", Json::from(self.category)),
        ])
    }
}

impl fmt::Display for FetchError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for FetchError {}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Asset {
    pub url: String,
    pub size: usize,
    pub digest: String,
    pub executable: String,
    pub suffix: String,
}

pub(crate) struct DownloadCommit<'a> {
    pub lock: &'a std::sync::Mutex<()>,
    pub cancel: &'a AtomicBool,
    pub committed: &'a AtomicBool,
}

/// Serialize cancellation with the publish critical section. Returns false
/// when the download already committed, so cancellation must be refused.
pub(crate) fn cancel_download(
    lock: &std::sync::Mutex<()>,
    cancel: &AtomicBool,
    committed: &AtomicBool,
) -> bool {
    let _guard = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    if committed.load(Ordering::SeqCst) {
        return false;
    }
    cancel.store(true, Ordering::SeqCst);
    true
}

struct StageGuard(PathBuf);

impl Drop for StageGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn check_cancel(deadline: Instant, cancel: &AtomicBool) -> Result<(), FetchError> {
    if cancel.load(Ordering::Acquire) {
        return Err(FetchError::cancelled());
    }
    if Instant::now() >= deadline {
        return Err(FetchError::new("timeout", "下载超时，请重试"));
    }
    Ok(())
}

fn check_url(url: &str) -> Result<(), FetchError> {
    if !url.is_ascii()
        || url.bytes().any(|byte| byte <= b' ' || byte == b'\\')
        || url.contains('#')
        || !url.starts_with("https://")
    {
        return Err(FetchError::new("release", "下载地址无效，请稍后重试"));
    }
    let rest = &url["https://".len()..];
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if !HOSTS.contains(&authority) {
        return Err(FetchError::new("release", "下载地址无效，请稍后重试"));
    }
    Ok(())
}

fn crc32(data: &[u8]) -> u32 {
    static TABLE: std::sync::OnceLock<[u32; 256]> = std::sync::OnceLock::new();
    let table = TABLE.get_or_init(|| {
        let mut table = [0u32; 256];
        for (index, slot) in table.iter_mut().enumerate() {
            let mut value = index as u32;
            for _ in 0..8 {
                value = if value & 1 != 0 {
                    (value >> 1) ^ 0xedb8_8320
                } else {
                    value >> 1
                };
            }
            *slot = value;
        }
        table
    });
    let mut crc = 0xffff_ffffu32;
    for &byte in data {
        crc = table[((crc ^ u32::from(byte)) & 0xff) as usize] ^ (crc >> 8);
    }
    !crc
}

/// Validate a PE32+ native executable and its architecture. Anything that is
/// not a regular file or carries unexpected layout is rejected fail-closed.
pub fn valid_executable(path: &Path, machine: u16) -> bool {
    let Ok(safe) = atomic::assert_safe_path(path) else {
        return false;
    };
    let Ok(metadata) = fs::metadata(&safe) else {
        return false;
    };
    if !metadata.is_file() {
        return false;
    }
    let length = metadata.len();
    if length < 64 || length > EXE_LIMIT as u64 {
        return false;
    }
    let Ok(mut file) = File::open(&safe) else {
        return false;
    };
    let mut dos = [0u8; 64];
    if file.read_exact(&mut dos).is_err() || &dos[..2] != b"MZ" {
        return false;
    }
    let offset = u32::from_le_bytes([dos[60], dos[61], dos[62], dos[63]]);
    if !(64..=METADATA_OFFSET_LIMIT).contains(&offset) {
        return false;
    }
    if file.seek(SeekFrom::Start(u64::from(offset))).is_err() {
        return false;
    }
    let mut pe = [0u8; 26];
    if file.read_exact(&mut pe).is_err() || &pe[..4] != b"PE\0\0" {
        return false;
    }
    let arch = u16::from_le_bytes([pe[4], pe[5]]);
    let sections = u16::from_le_bytes([pe[6], pe[7]]);
    let optional = u16::from_le_bytes([pe[20], pe[21]]);
    let flags = u16::from_le_bytes([pe[22], pe[23]]);
    let magic = u16::from_le_bytes([pe[24], pe[25]]);
    let headers_end = u64::from(offset)
        .saturating_add(24)
        .saturating_add(u64::from(optional))
        .saturating_add(u64::from(sections) * 40);
    arch == machine
        && (1..=96).contains(&sections)
        && optional >= 112
        && flags & 2 != 0
        && flags & 0x2000 == 0
        && magic == 0x20b
        && headers_end <= length
}

pub fn cached_codex_for(data_dir: &Path, arch: CodexArch) -> Option<PathBuf> {
    let path = data_dir.join("codex").join("codex.exe");
    valid_executable(&path, arch.machine()).then_some(path)
}

pub fn cached_codex(data_dir: &Path) -> Option<PathBuf> {
    cached_codex_for(data_dir, CodexArch::current())
}

fn valid_tag(tag: &str) -> bool {
    !tag.is_empty()
        && tag != "."
        && tag != ".."
        && tag
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
}

fn valid_digest(value: &str) -> Option<String> {
    let hash = value.strip_prefix("sha256:")?;
    (hash.len() == 64 && hash.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .then(|| hash.to_ascii_lowercase())
}

pub(crate) fn select_asset(release: &Json, arch: CodexArch) -> Result<Asset, FetchError> {
    let tag = release
        .str_at("tag_name")
        .filter(|tag| valid_tag(tag))
        .ok_or_else(|| FetchError::new("release", "发布信息无效，请稍后重试"))?;
    let assets = release
        .get("assets")
        .and_then(Json::as_array)
        .ok_or_else(|| FetchError::new("release", "发布信息无效，请稍后重试"))?;
    let executable = format!("codex-{}-pc-windows-msvc.exe", arch.asset_arch());
    for suffix in [".tar.gz", ".zip", ""] {
        let name = format!("{executable}{suffix}");
        let Some(asset) = assets
            .iter()
            .filter(|item| item.str_at("name") == Some(name.as_str()))
            .last()
        else {
            continue;
        };
        let Some(size) = asset
            .int_at("size")
            .and_then(|value| usize::try_from(value).ok())
        else {
            continue;
        };
        if size == 0 || size > DOWNLOAD_LIMIT {
            continue;
        }
        let url = format!("https://github.com/openai/codex/releases/download/{tag}/{name}");
        if asset.str_at("browser_download_url") != Some(url.as_str()) {
            return Err(FetchError::new("release", "下载地址无效，请稍后重试"));
        }
        let digest = asset
            .str_at("digest")
            .and_then(valid_digest)
            .ok_or_else(|| FetchError::new("verification", "校验信息无效，请稍后重试"))?;
        return Ok(Asset {
            url,
            size,
            digest,
            executable,
            suffix: suffix.to_owned(),
        });
    }
    Err(FetchError::new("release", "暂无适用组件，请稍后重试"))
}

fn is_timeout(error: &std::io::Error) -> bool {
    let text = error.to_string();
    error.kind() == std::io::ErrorKind::TimedOut
        || text.contains("Timeout")
        || text.contains("timeout")
        || text.contains("timed out")
}

fn wait_retry(deadline: Instant, cancel: &AtomicBool, seconds: u64) -> Result<(), FetchError> {
    let until = (Instant::now() + Duration::from_secs(seconds)).min(deadline);
    loop {
        check_cancel(deadline, cancel)?;
        let now = Instant::now();
        if now >= until {
            return Ok(());
        }
        std::thread::sleep((until - now).min(Duration::from_millis(25)));
    }
}

fn receive(
    source: &dyn ReleaseSource,
    start: &str,
    cap: usize,
    cancel: &AtomicBool,
    deadline: Instant,
) -> Result<Vec<u8>, FetchError> {
    let mut url = start.to_owned();
    for _ in 0..6 {
        check_url(&url)?;
        let mut attempt = 0u32;
        let response = loop {
            check_cancel(deadline, cancel)?;
            let request = HttpRequest {
                method: "GET".into(),
                url: url.clone(),
                headers: vec![
                    ("User-Agent".into(), "ChatGPTnx".into()),
                    ("Accept-Encoding".into(), "identity".into()),
                ],
                body: Vec::new(),
            };
            match source.get(&request, cap, cancel) {
                Ok(response) => {
                    if cancel.load(Ordering::Acquire) {
                        return Err(FetchError::cancelled());
                    }
                    break response;
                }
                Err(error) => {
                    if cancel.load(Ordering::Acquire) {
                        return Err(FetchError::cancelled());
                    }
                    if Instant::now() >= deadline {
                        return Err(FetchError::new("timeout", "下载超时，请重试"));
                    }
                    if !is_timeout(&error) {
                        return Err(FetchError::new("network", "无法连接 GitHub，请检查网络"));
                    }
                    if attempt >= RETRY_LIMIT {
                        return Err(FetchError::new("timeout", "连接 GitHub 超时，请重试"));
                    }
                    attempt += 1;
                    wait_retry(deadline, cancel, RETRY_DELAY_SECONDS * u64::from(attempt))?;
                }
            }
        };
        if response.body.len() > cap {
            return Err(FetchError::new("size", "组件超过大小限制，请稍后重试"));
        }
        for (name, value) in &response.headers {
            if name.eq_ignore_ascii_case("content-length")
                && value
                    .trim()
                    .parse::<usize>()
                    .is_ok_and(|length| length > cap)
            {
                return Err(FetchError::new("size", "组件超过大小限制，请稍后重试"));
            }
        }
        match response.status {
            200 => return Ok(response.body),
            301 | 302 | 303 | 307 | 308 => {
                let mut locations = response
                    .headers
                    .iter()
                    .filter(|(name, _)| name.eq_ignore_ascii_case("location"));
                let next = locations
                    .next()
                    .filter(|_| locations.next().is_none())
                    .map(|(_, value)| value.trim().to_owned())
                    .ok_or_else(|| FetchError::new("release", "下载地址无效，请稍后重试"))?;
                check_url(&next)?;
                url = next;
            }
            _ => return Err(FetchError::new("network", "无法连接 GitHub，请检查网络")),
        }
    }
    Err(FetchError::new("network", "无法连接 GitHub，请检查网络"))
}

fn write_new(path: &Path, bytes: &[u8]) -> Result<(), FetchError> {
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(|_| FetchError::new("disk", "无法保存组件，请检查空间和权限"))?;
    file.write_all(bytes)
        .and_then(|_| file.flush())
        .map_err(|_| FetchError::new("disk", "无法保存组件，请检查空间和权限"))
}

fn gunzip(input: &[u8], limit: usize) -> Result<Vec<u8>, FetchError> {
    if input.len() < 18 || input[0] != 0x1f || input[1] != 0x8b || input[2] != 8 {
        return Err(FetchError::format());
    }
    let flags = input[3];
    if flags & 0xe0 != 0 {
        return Err(FetchError::format());
    }
    let mut pos = 10usize;
    if flags & 0x04 != 0 {
        let extra = input.get(pos..pos + 2).ok_or_else(FetchError::format)?;
        pos += 2 + u16::from_le_bytes([extra[0], extra[1]]) as usize;
        if pos > input.len() {
            return Err(FetchError::format());
        }
    }
    for flag in [0x08u8, 0x10u8] {
        if flags & flag != 0 {
            while input.get(pos).is_some_and(|byte| *byte != 0) {
                pos += 1;
            }
            if input.get(pos).is_none() {
                return Err(FetchError::format());
            }
            pos += 1;
        }
    }
    if flags & 0x02 != 0 {
        if pos + 2 > input.len() {
            return Err(FetchError::format());
        }
        pos += 2;
    }
    let (output, consumed) =
        inflate::inflate(&input[pos..], limit).map_err(|_| FetchError::format())?;
    let trailer = pos + consumed;
    if trailer + 8 != input.len() {
        return Err(FetchError::format());
    }
    let tail = &input[trailer..];
    let crc = u32::from_le_bytes([tail[0], tail[1], tail[2], tail[3]]);
    let size = u32::from_le_bytes([tail[4], tail[5], tail[6], tail[7]]);
    if crc32(&output) != crc || output.len() as u32 != size {
        return Err(FetchError::format());
    }
    Ok(output)
}

fn parse_octal(field: &[u8]) -> Result<usize, FetchError> {
    let text = std::str::from_utf8(field).map_err(|_| FetchError::format())?;
    let text = text.trim_matches(|ch: char| ch == '\0' || ch == ' ');
    if text.is_empty() {
        return Ok(0);
    }
    usize::from_str_radix(text, 8).map_err(|_| FetchError::format())
}

fn allowed_names(executable: &str) -> [String; 4] {
    [
        "codex.exe".to_owned(),
        executable.to_owned(),
        "./codex.exe".to_owned(),
        format!("./{executable}"),
    ]
}

fn extract_tar_gz(
    archive: &[u8],
    target: &Path,
    executable: &str,
    check: &dyn Fn() -> Result<(), FetchError>,
) -> Result<(), FetchError> {
    let tar = gunzip(archive, EXE_LIMIT.saturating_add(20 * 1024))?;
    if tar.len() < 512 {
        return Err(FetchError::format());
    }
    let header = &tar[..512];
    let stored = parse_octal(&header[148..156])?;
    let mut sum = 0usize;
    for (index, &byte) in header.iter().enumerate() {
        sum += if (148..156).contains(&index) {
            usize::from(b' ')
        } else {
            usize::from(byte)
        };
    }
    if sum != stored {
        return Err(FetchError::format());
    }
    let name_end = header[..100].iter().position(|&b| b == 0).unwrap_or(100);
    let name = std::str::from_utf8(&header[..name_end]).map_err(|_| FetchError::format())?;
    let prefix_end = header[345..500].iter().position(|&b| b == 0).unwrap_or(155);
    let prefix =
        std::str::from_utf8(&header[345..345 + prefix_end]).map_err(|_| FetchError::format())?;
    let full_name = if prefix.is_empty() {
        name.to_owned()
    } else {
        format!("{prefix}/{name}")
    };
    if !allowed_names(executable)
        .iter()
        .any(|item| item == &full_name)
    {
        return Err(FetchError::format());
    }
    if !matches!(header[156], b'0' | 0) {
        return Err(FetchError::format());
    }
    let size = parse_octal(&header[124..136])?;
    if size == 0 || size > EXE_LIMIT {
        return Err(FetchError::format());
    }
    let end = 512usize.checked_add(size).ok_or_else(FetchError::format)?;
    let data = tar.get(512..end).ok_or_else(FetchError::format)?;
    let rest = &tar[end..];
    let minimum = (512 - (size % 512)) % 512 + 1024;
    if rest.len() < minimum
        || rest.len() > 20 * 1024
        || (size + rest.len()) % 512 != 0
        || rest.iter().any(|&byte| byte != 0)
    {
        return Err(FetchError::format());
    }
    check()?;
    write_new(target, data)
}

fn le16(bytes: &[u8], at: usize) -> Option<u16> {
    let slice = bytes.get(at..at + 2)?;
    Some(u16::from_le_bytes([slice[0], slice[1]]))
}

fn le32(bytes: &[u8], at: usize) -> Option<u32> {
    let slice = bytes.get(at..at + 4)?;
    Some(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn extract_zip(
    archive: &[u8],
    target: &Path,
    executable: &str,
    check: &dyn Fn() -> Result<(), FetchError>,
) -> Result<(), FetchError> {
    if archive.len() < 22 {
        return Err(FetchError::format());
    }
    let search_start = archive.len().saturating_sub(22 + 0xffff);
    let eocd = (search_start..=archive.len() - 22)
        .rev()
        .find(|&pos| archive.get(pos..pos + 4) == Some(b"PK\x05\x06"))
        .ok_or_else(FetchError::format)?;
    if le16(archive, eocd + 4) != Some(0)
        || le16(archive, eocd + 6) != Some(0)
        || le16(archive, eocd + 8) != Some(1)
        || le16(archive, eocd + 10) != Some(1)
    {
        return Err(FetchError::format());
    }
    let comment = le16(archive, eocd + 20).ok_or_else(FetchError::format)? as usize;
    if eocd + 22 + comment != archive.len() {
        return Err(FetchError::format());
    }
    let directory_size = le32(archive, eocd + 12).ok_or_else(FetchError::format)? as usize;
    let directory_offset = le32(archive, eocd + 16).ok_or_else(FetchError::format)? as usize;
    if directory_offset
        .checked_add(directory_size)
        .is_none_or(|end| end > eocd)
    {
        return Err(FetchError::format());
    }
    let entry = archive
        .get(directory_offset..directory_offset + 46)
        .ok_or_else(FetchError::format)?;
    if &entry[..4] != b"PK\x01\x02" {
        return Err(FetchError::format());
    }
    let flags = le16(entry, 8).ok_or_else(FetchError::format)?;
    let method = le16(entry, 10).ok_or_else(FetchError::format)?;
    let checksum = le32(entry, 16).ok_or_else(FetchError::format)?;
    let compressed_size = le32(entry, 20).ok_or_else(FetchError::format)? as usize;
    let uncompressed_size = le32(entry, 24).ok_or_else(FetchError::format)? as usize;
    let name_length = le16(entry, 28).ok_or_else(FetchError::format)? as usize;
    let extra_length = le16(entry, 30).ok_or_else(FetchError::format)? as usize;
    let comment_length = le16(entry, 32).ok_or_else(FetchError::format)? as usize;
    let external = le32(entry, 38).ok_or_else(FetchError::format)?;
    let local_offset = le32(entry, 42).ok_or_else(FetchError::format)? as usize;
    if flags & 0x41 != 0
        || external & 0x450 != 0
        || !matches!((external >> 16) & 0xf000, 0 | 0x8000)
        || uncompressed_size == 0
        || uncompressed_size > EXE_LIMIT
        || compressed_size == 0
        || compressed_size > EXE_LIMIT
        || !matches!(method, 0 | 8)
    {
        return Err(FetchError::format());
    }
    let name_bytes = archive
        .get(directory_offset + 46..directory_offset + 46 + name_length)
        .ok_or_else(FetchError::format)?;
    let name = std::str::from_utf8(name_bytes).map_err(|_| FetchError::format())?;
    if !allowed_names(executable).iter().any(|item| item == name)
        || 46 + name_length + extra_length + comment_length != directory_size
    {
        return Err(FetchError::format());
    }
    let local = archive
        .get(local_offset..local_offset + 30)
        .ok_or_else(FetchError::format)?;
    if &local[..4] != b"PK\x03\x04" {
        return Err(FetchError::format());
    }
    let local_flags = le16(local, 6).ok_or_else(FetchError::format)?;
    let local_method = le16(local, 8).ok_or_else(FetchError::format)?;
    let local_name_length = le16(local, 26).ok_or_else(FetchError::format)? as usize;
    let local_extra_length = le16(local, 28).ok_or_else(FetchError::format)? as usize;
    if local_flags & 0x41 != 0 || local_method != method {
        return Err(FetchError::format());
    }
    let local_name = archive
        .get(local_offset + 30..local_offset + 30 + local_name_length)
        .ok_or_else(FetchError::format)?;
    if local_name != name_bytes {
        return Err(FetchError::format());
    }
    let data_start = local_offset + 30 + local_name_length + local_extra_length;
    let data_end = data_start
        .checked_add(compressed_size)
        .ok_or_else(FetchError::format)?;
    if data_end > directory_offset {
        return Err(FetchError::format());
    }
    let compressed = &archive[data_start..data_end];
    check()?;
    let bytes = if method == 0 {
        if compressed_size != uncompressed_size {
            return Err(FetchError::format());
        }
        compressed.to_vec()
    } else {
        let (output, _) =
            inflate::inflate(compressed, uncompressed_size).map_err(|_| FetchError::format())?;
        output
    };
    if bytes.len() != uncompressed_size || crc32(&bytes) != checksum {
        return Err(FetchError::format());
    }
    write_new(target, &bytes)
}

fn extract_archive(
    archive: &[u8],
    target: &Path,
    executable: &str,
    suffix: &str,
    check: &dyn Fn() -> Result<(), FetchError>,
) -> Result<(), FetchError> {
    if archive.len() > DOWNLOAD_LIMIT {
        return Err(FetchError::new("size", "组件超过大小限制，请稍后重试"));
    }
    match suffix {
        ".tar.gz" => extract_tar_gz(archive, target, executable, check),
        ".zip" => extract_zip(archive, target, executable, check),
        "" => {
            if archive.is_empty() || archive.len() > EXE_LIMIT {
                return Err(FetchError::format());
            }
            check()?;
            write_new(target, archive)
        }
        _ => Err(FetchError::format()),
    }
}

fn download_inner(
    data_dir: &Path,
    source: &dyn ReleaseSource,
    cancel: &AtomicBool,
    arch: CodexArch,
    deadline: Instant,
    commit: Option<&DownloadCommit<'_>>,
) -> Result<PathBuf, FetchError> {
    check_cancel(deadline, cancel)?;
    let destination = atomic::assert_safe_path(&data_dir.join("codex").join("codex.exe"))
        .map_err(|_| FetchError::new("disk", "无法保存组件，请检查空间和权限"))?;
    let parent = destination
        .parent()
        .ok_or_else(|| FetchError::new("disk", "无法保存组件，请检查空间和权限"))?;
    fs::create_dir_all(parent)
        .map_err(|_| FetchError::new("disk", "无法保存组件，请检查空间和权限"))?;
    let _ = crate::vault_store::secure_private_path(parent);
    let stage = parent.join(format!(".download-{}", nx_vault::random_hex(12)));
    fs::create_dir(&stage)
        .map_err(|_| FetchError::new("disk", "无法保存组件，请检查空间和权限"))?;
    let _ = crate::vault_store::secure_private_path(&stage);
    let _guard = StageGuard(stage.clone());
    let metadata = receive(source, RELEASE, METADATA_LIMIT, cancel, deadline)?;
    let release = Json::parse_bytes(&metadata)
        .map_err(|_| FetchError::new("release", "发布信息无效，请稍后重试"))?;
    let asset = select_asset(&release, arch)?;
    let archive = receive(source, &asset.url, asset.size, cancel, deadline)?;
    if archive.len() != asset.size {
        return Err(FetchError::new("verification", "SHA-256 校验失败，请重试"));
    }
    if sha256::digest_hex(&archive) != asset.digest {
        return Err(FetchError::new("verification", "SHA-256 校验失败，请重试"));
    }
    let target = stage.join("codex.exe");
    let check = || check_cancel(deadline, cancel);
    extract_archive(&archive, &target, &asset.executable, &asset.suffix, &check)?;
    if !valid_executable(&target, arch.machine()) {
        return Err(FetchError::new(
            "verification",
            "组件无有效程序，请重新下载",
        ));
    }
    if let Some(gate) = commit {
        let _guard = gate
            .lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if cancel.load(Ordering::Acquire) || gate.cancel.load(Ordering::Acquire) {
            return Err(FetchError::cancelled());
        }
        check_cancel(deadline, cancel)?;
        fs::rename(&target, &destination)
            .map_err(|_| FetchError::new("disk", "无法保存组件，请检查空间和权限"))?;
        gate.committed.store(true, Ordering::SeqCst);
    } else {
        check_cancel(deadline, cancel)?;
        fs::rename(&target, &destination)
            .map_err(|_| FetchError::new("disk", "无法保存组件，请检查空间和权限"))?;
    }
    Ok(destination)
}

/// Download and verify the official Codex CLI into `<data>/codex/codex.exe`.
pub fn download_codex(
    data_dir: &Path,
    source: &dyn ReleaseSource,
    cancel: &AtomicBool,
    arch: CodexArch,
) -> Result<PathBuf, FetchError> {
    download_codex_with_commit(data_dir, source, cancel, arch, None)
}

pub(crate) fn download_codex_with_commit(
    data_dir: &Path,
    source: &dyn ReleaseSource,
    cancel: &AtomicBool,
    arch: CodexArch,
    commit: Option<&DownloadCommit<'_>>,
) -> Result<PathBuf, FetchError> {
    let deadline = Instant::now() + Duration::from_secs(TRANSFER_SECONDS);
    download_inner(data_dir, source, cancel, arch, deadline, commit)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ports::HttpResponse;
    use std::collections::VecDeque;
    use std::sync::atomic::Ordering;
    use std::sync::{Arc, Mutex};

    const TAR_GZ_HEX: &str = "1f8b080090a92c6b02ffedcdb10ac23010c6f1b36b5fc21788b42406471747c1b98b4892c1415b8cda3c81cf6d6817751475f1ff83e33b3e38ceb53e249516766b8dea9ceaf747dff6511de2d5cd420af20155668d19327bcdfa611ffb5acfb59669253f7089e7dd29bf97ffb46edebf5de6d9ac44fc6df2d4775248590800000000000000000000000000e08bee0a12a19300280000";
    const ZIP_HEX: &str = "504b03041400000008007669985d699d8b2c1e0000000002000020000000636f6465782d7838365f36342d70632d77696e646f77732d6d7376632e657865f38d62201b380071802b03434a1b238a78010313033713f9e68e02fa0100504b010214001400000008007669985d699d8b2c1e00000000020000200000000000000000000000800100000000636f6465782d7838365f36342d70632d77696e646f77732d6d7376632e657865504b050600000000010001004e0000005c0000000000";
    const ASSET: &str = "codex-x86_64-pc-windows-msvc.exe";
    const URL: &str = "https://github.com/openai/codex/releases/download/rust-v0.1.0/";

    struct MockSource {
        responses: Mutex<VecDeque<Result<HttpResponse, std::io::Error>>>,
        requests: Mutex<Vec<HttpRequest>>,
    }

    impl MockSource {
        fn new(responses: Vec<Result<HttpResponse, std::io::Error>>) -> Self {
            Self {
                responses: Mutex::new(responses.into()),
                requests: Mutex::new(Vec::new()),
            }
        }

        fn request_urls(&self) -> Vec<String> {
            self.requests
                .lock()
                .unwrap()
                .iter()
                .map(|request| request.url.clone())
                .collect()
        }
    }

    impl ReleaseSource for MockSource {
        fn get(
            &self,
            request: &HttpRequest,
            _limit: usize,
            _cancel: &AtomicBool,
        ) -> std::io::Result<HttpResponse> {
            self.requests.lock().unwrap().push(request.clone());
            self.responses
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or_else(|| Err(std::io::Error::other("unexpected request")))
        }
    }

    fn decode_hex(text: &str) -> Vec<u8> {
        (0..text.len())
            .step_by(2)
            .map(|index| u8::from_str_radix(&text[index..index + 2], 16).unwrap())
            .collect()
    }

    fn exe_bytes() -> Vec<u8> {
        let mut bytes = vec![0u8; 512];
        bytes[..2].copy_from_slice(b"MZ");
        bytes[60..64].copy_from_slice(&64u32.to_le_bytes());
        bytes[64..68].copy_from_slice(b"PE\0\0");
        bytes[68..70].copy_from_slice(&0x8664u16.to_le_bytes());
        bytes[70..72].copy_from_slice(&1u16.to_le_bytes());
        bytes[84..86].copy_from_slice(&112u16.to_le_bytes());
        bytes[86..88].copy_from_slice(&0x0002u16.to_le_bytes());
        bytes[88..90].copy_from_slice(&0x20bu16.to_le_bytes());
        bytes
    }

    fn response(_url: &str, body: Vec<u8>) -> HttpResponse {
        HttpResponse {
            status: 200,
            headers: vec![("Content-Length".into(), body.len().to_string())],
            body,
        }
    }

    fn release_json(suffix: &str, body: &[u8], digest: Option<String>) -> Vec<u8> {
        let name = format!("{ASSET}{suffix}");
        let digest = digest.unwrap_or_else(|| format!("sha256:{}", sha256::digest_hex(body)));
        Json::object([
            ("tag_name", Json::from("rust-v0.1.0")),
            (
                "assets",
                Json::Array(vec![Json::object([
                    ("name", Json::from(name.clone())),
                    ("size", Json::Int(body.len() as i64)),
                    ("browser_download_url", Json::from(format!("{URL}{name}"))),
                    ("digest", Json::from(digest)),
                ])]),
            ),
        ])
        .to_compact()
        .unwrap()
        .into_bytes()
    }

    fn source_for(suffix: &str, body: &[u8], digest: Option<String>) -> MockSource {
        let metadata = release_json(suffix, body, digest);
        let name = format!("{ASSET}{suffix}");
        MockSource::new(vec![
            Ok(response(RELEASE, metadata)),
            Ok(response(&format!("{URL}{name}"), body.to_vec())),
        ])
    }

    fn data_dir(name: &str) -> PathBuf {
        let root =
            std::env::temp_dir().join(format!("nx-codex-fetch-{name}-{}", nx_vault::random_hex(8)));
        fs::create_dir_all(&root).unwrap();
        root
    }

    #[test]
    fn pe_validation_checks_arch_magic_and_size() {
        let dir = data_dir("pe");
        let path = dir.join("codex.exe");
        fs::write(&path, exe_bytes()).unwrap();
        assert!(valid_executable(&path, 0x8664));
        assert!(!valid_executable(&path, 0xaa64));
        let mut wrong = exe_bytes();
        wrong[0] = b'X';
        fs::write(&path, wrong).unwrap();
        assert!(!valid_executable(&path, 0x8664));
        assert!(!valid_executable(&dir.join("missing.exe"), 0x8664));
        assert_eq!(cached_codex_for(&dir.join("_data"), CodexArch::X64), None);
        let cache = dir.join("_data").join("codex").join("codex.exe");
        fs::create_dir_all(cache.parent().unwrap()).unwrap();
        fs::write(&cache, exe_bytes()).unwrap();
        assert_eq!(
            cached_codex_for(&dir.join("_data"), CodexArch::X64),
            Some(cache)
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn asset_selection_prefers_archive_and_handles_arm64() {
        let tag = "rust-v0.1.0";
        let assets = Json::Array(vec![
            Json::object([
                ("name", Json::from(format!("{ASSET}.tar.gz"))),
                ("size", Json::Int(150)),
                (
                    "browser_download_url",
                    Json::from(format!("{URL}{ASSET}.tar.gz")),
                ),
                ("digest", Json::from(format!("sha256:{}", "a".repeat(64)))),
            ]),
            Json::object([
                ("name", Json::from(format!("{ASSET}.zip"))),
                ("size", Json::Int(150)),
                (
                    "browser_download_url",
                    Json::from(format!("{URL}{ASSET}.zip")),
                ),
                ("digest", Json::from(format!("sha256:{}", "b".repeat(64)))),
            ]),
        ]);
        let release = Json::object([("tag_name", Json::from(tag)), ("assets", assets)]);
        let chosen = select_asset(&release, CodexArch::X64).unwrap();
        assert_eq!(chosen.suffix, ".tar.gz");
        assert_eq!(chosen.digest, "a".repeat(64));

        let arm_name = "codex-aarch64-pc-windows-msvc.exe.tar.gz";
        let arm = Json::object([
            ("tag_name", Json::from(tag)),
            (
                "assets",
                Json::Array(vec![Json::object([
                    ("name", Json::from(arm_name)),
                    ("size", Json::Int(1024)),
                    (
                        "browser_download_url",
                        Json::from(format!("{URL}{arm_name}")),
                    ),
                    ("digest", Json::from(format!("sha256:{}", "f".repeat(64)))),
                ])]),
            ),
        ]);
        let chosen = select_asset(&arm, CodexArch::Arm64).unwrap();
        assert_eq!(chosen.executable, "codex-aarch64-pc-windows-msvc.exe");
        assert_eq!(chosen.suffix, ".tar.gz");
        assert!(select_asset(&release, CodexArch::Arm64).is_err());
    }

    #[test]
    fn download_tar_gz_zip_and_raw_publish_verified_cache() {
        for (suffix, body) in [
            (".tar.gz", decode_hex(TAR_GZ_HEX)),
            (".zip", decode_hex(ZIP_HEX)),
            ("", exe_bytes()),
        ] {
            let dir = data_dir("success");
            fs::create_dir_all(dir.join("codex")).unwrap();
            fs::write(
                dir.join("codex").join("codex.exe"),
                b"invalid existing cache",
            )
            .unwrap();
            let source = source_for(suffix, &body, None);
            let cancel = AtomicBool::new(false);
            let destination = download_codex(&dir, &source, &cancel, CodexArch::X64).unwrap();
            assert_eq!(destination, dir.join("codex").join("codex.exe"));
            assert_eq!(fs::read(&destination).unwrap(), exe_bytes());
            assert_eq!(
                source.request_urls(),
                vec![RELEASE.to_owned(), format!("{URL}{ASSET}{suffix}")]
            );
            let entries: Vec<_> = fs::read_dir(destination.parent().unwrap())
                .unwrap()
                .map(|entry| entry.unwrap().file_name())
                .collect();
            assert_eq!(entries, vec![std::ffi::OsString::from("codex.exe")]);
            let _ = fs::remove_dir_all(dir);
        }
    }

    #[test]
    fn digest_and_format_failures_preserve_existing_cache_and_clean_staging() {
        let dir = data_dir("failure");
        let cache_dir = dir.join("codex");
        fs::create_dir_all(&cache_dir).unwrap();
        let destination = cache_dir.join("codex.exe");
        fs::write(&destination, b"previous").unwrap();

        let body = decode_hex(TAR_GZ_HEX);
        let source = source_for(".tar.gz", &body, Some(format!("sha256:{}", "0".repeat(64))));
        let error = download_codex(&dir, &source, &AtomicBool::new(false), CodexArch::X64)
            .expect_err("bad digest");
        assert!(error.message.contains("SHA-256"));
        assert_eq!(fs::read(&destination).unwrap(), b"previous");
        let entries: Vec<_> = fs::read_dir(&cache_dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(entries, vec![std::ffi::OsString::from("codex.exe")]);

        let mut invalid = decode_hex(TAR_GZ_HEX);
        let last = invalid.len() - 5;
        invalid[last] ^= 0xff;
        let source = source_for(".tar.gz", &invalid, None);
        let error = download_codex(&dir, &source, &AtomicBool::new(false), CodexArch::X64)
            .expect_err("corrupt archive");
        assert!(error.message.contains("格式无效"));
        assert_eq!(fs::read(&destination).unwrap(), b"previous");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn oversized_and_invalid_urls_and_cancel_are_rejected() {
        let dir = data_dir("limits");
        let cancel = AtomicBool::new(false);
        let oversized =
            MockSource::new(vec![Ok(response(RELEASE, vec![b' '; METADATA_LIMIT + 1]))]);
        let error =
            download_codex(&dir, &oversized, &cancel, CodexArch::X64).expect_err("oversized");
        assert!(error.message.contains("超过大小限制"));

        let redirect = MockSource::new(vec![Ok(HttpResponse {
            status: 302,
            headers: vec![("Location".into(), "https://example.com/file".into())],
            body: Vec::new(),
        })]);
        let error = download_codex(&dir, &redirect, &cancel, CodexArch::X64).expect_err("redirect");
        assert!(error.message.contains("地址无效"));

        let cancelled = AtomicBool::new(true);
        let source = MockSource::new(Vec::new());
        let error = download_codex(&dir, &source, &cancelled, CodexArch::X64).expect_err("cancel");
        assert_eq!(error.code, "codex_download_cancelled");
        assert!(source.request_urls().is_empty());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn timeout_is_sanitized_and_retried_then_reported() {
        let dir = data_dir("timeout");
        let source = MockSource::new(vec![
            Err(std::io::Error::new(std::io::ErrorKind::TimedOut, "inner")),
            Err(std::io::Error::new(std::io::ErrorKind::TimedOut, "inner")),
            Err(std::io::Error::new(std::io::ErrorKind::TimedOut, "inner")),
        ]);
        let deadline = Instant::now() + Duration::from_secs(10);
        let error = download_inner(
            &dir,
            &source,
            &AtomicBool::new(false),
            CodexArch::X64,
            deadline,
            None,
        )
        .expect_err("timeout");
        assert!(error.message.contains("连接 GitHub 超时"));
        assert_eq!(source.request_urls().len(), 3);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn archive_traversal_and_links_are_rejected() {
        let dir = data_dir("archive");
        let target = dir.join("target.exe");
        let check = || Ok(());

        for name in ["../codex.exe", "other.exe"] {
            let archive = stored_gzip(tar_bytes(name, b'0', &exe_bytes()));
            let error = extract_tar_gz(&archive, &target, ASSET, &check).expect_err("tar name");
            assert!(error.message.contains("格式无效"));
        }
        let link = stored_gzip(tar_bytes(ASSET, b'2', &exe_bytes()));
        assert!(extract_tar_gz(&link, &target, ASSET, &check).is_err());

        let slip = stored_zip("../codex.exe", &exe_bytes());
        assert!(extract_zip(&slip, &target, ASSET, &check).is_err());
        let stored = stored_zip(ASSET, &exe_bytes());
        extract_zip(&stored, &target, ASSET, &check).unwrap();
        assert_eq!(fs::read(&target).unwrap(), exe_bytes());
        let _ = fs::remove_dir_all(dir);
    }

    fn tar_bytes(name: &str, kind: u8, bytes: &[u8]) -> Vec<u8> {
        let mut tar = vec![0u8; 512 + bytes.len().div_ceil(512) * 512 + 1024];
        let header = &mut tar[..512];
        header[..name.len()].copy_from_slice(name.as_bytes());
        header[100..108].copy_from_slice(b"0000644\0");
        header[108..116].copy_from_slice(b"0000000\0");
        header[116..124].copy_from_slice(b"0000000\0");
        header[124..136].copy_from_slice(format!("{:011o}\0", bytes.len()).as_bytes());
        header[136..148].copy_from_slice(b"00000000000\0");
        header[148..156].fill(b' ');
        header[156] = kind;
        header[257..263].copy_from_slice(b"ustar\0");
        header[263..265].copy_from_slice(b"00");
        let sum: usize = header.iter().map(|byte| usize::from(*byte)).sum();
        header[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
        tar[512..512 + bytes.len()].copy_from_slice(bytes);
        tar
    }

    fn stored_gzip(tar: Vec<u8>) -> Vec<u8> {
        let mut output = vec![0x1f, 0x8b, 8, 0, 0, 0, 0, 0, 0, 255];
        output.push(0x01);
        let length = tar.len() as u16;
        output.extend_from_slice(&length.to_le_bytes());
        output.extend_from_slice(&(!length).to_le_bytes());
        output.extend_from_slice(&tar);
        output.extend_from_slice(&crc32(&tar).to_le_bytes());
        output.extend_from_slice(&(tar.len() as u32).to_le_bytes());
        output
    }

    fn stored_zip(name: &str, bytes: &[u8]) -> Vec<u8> {
        let checksum = crc32(bytes);
        let size = bytes.len() as u32;
        let name = name.as_bytes();
        let mut output = Vec::new();
        output.extend_from_slice(b"PK\x03\x04");
        output.extend_from_slice(&20u16.to_le_bytes());
        output.extend_from_slice(&0u16.to_le_bytes());
        output.extend_from_slice(&0u16.to_le_bytes());
        output.extend_from_slice(&0u16.to_le_bytes());
        output.extend_from_slice(&0u16.to_le_bytes());
        output.extend_from_slice(&checksum.to_le_bytes());
        output.extend_from_slice(&size.to_le_bytes());
        output.extend_from_slice(&size.to_le_bytes());
        output.extend_from_slice(&(name.len() as u16).to_le_bytes());
        output.extend_from_slice(&0u16.to_le_bytes());
        output.extend_from_slice(name);
        output.extend_from_slice(bytes);
        let central_offset = output.len() as u32;
        output.extend_from_slice(b"PK\x01\x02");
        output.extend_from_slice(&0u16.to_le_bytes());
        output.extend_from_slice(&20u16.to_le_bytes());
        output.extend_from_slice(&0u16.to_le_bytes());
        output.extend_from_slice(&0u16.to_le_bytes());
        output.extend_from_slice(&0u16.to_le_bytes());
        output.extend_from_slice(&0u16.to_le_bytes());
        output.extend_from_slice(&checksum.to_le_bytes());
        output.extend_from_slice(&size.to_le_bytes());
        output.extend_from_slice(&size.to_le_bytes());
        output.extend_from_slice(&(name.len() as u16).to_le_bytes());
        output.extend_from_slice(&0u16.to_le_bytes());
        output.extend_from_slice(&0u16.to_le_bytes());
        output.extend_from_slice(&0u16.to_le_bytes());
        output.extend_from_slice(&0u16.to_le_bytes());
        output.extend_from_slice(&0u32.to_le_bytes());
        output.extend_from_slice(&0u32.to_le_bytes());
        output.extend_from_slice(name);
        let central_size = output.len() as u32 - central_offset;
        output.extend_from_slice(b"PK\x05\x06");
        output.extend_from_slice(&0u16.to_le_bytes());
        output.extend_from_slice(&0u16.to_le_bytes());
        output.extend_from_slice(&1u16.to_le_bytes());
        output.extend_from_slice(&1u16.to_le_bytes());
        output.extend_from_slice(&central_size.to_le_bytes());
        output.extend_from_slice(&central_offset.to_le_bytes());
        output.extend_from_slice(&0u16.to_le_bytes());
        output
    }

    fn wait_for_staging_executable(data_dir: &Path) -> bool {
        let parent = data_dir.join("codex");
        for _ in 0..200 {
            if let Ok(entries) = fs::read_dir(&parent) {
                for entry in entries.flatten() {
                    if entry
                        .file_name()
                        .to_string_lossy()
                        .starts_with(".download-")
                        && entry.path().join("codex.exe").is_file()
                    {
                        return true;
                    }
                }
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        false
    }

    #[test]
    fn publish_and_cancel_share_one_critical_section() {
        let dir = data_dir("commit-race");
        let body = decode_hex(TAR_GZ_HEX);
        let source = Arc::new(source_for(".tar.gz", &body, None));
        let cancel = Arc::new(AtomicBool::new(false));
        let committed = Arc::new(AtomicBool::new(false));
        let lock = Arc::new(Mutex::new(()));
        let guard = lock.lock().unwrap();
        let worker = {
            let dir = dir.clone();
            let source = source.clone();
            let cancel = cancel.clone();
            let committed = committed.clone();
            let lock = lock.clone();
            std::thread::spawn(move || {
                let gate = DownloadCommit {
                    lock: &lock,
                    cancel: &cancel,
                    committed: &committed,
                };
                download_codex_with_commit(
                    &dir,
                    source.as_ref(),
                    &cancel,
                    CodexArch::X64,
                    Some(&gate),
                )
            })
        };
        assert!(
            wait_for_staging_executable(&dir),
            "worker must finish staged extraction before publication"
        );
        assert!(!committed.load(Ordering::SeqCst));
        cancel.store(true, Ordering::SeqCst);
        drop(guard);
        let error = worker
            .join()
            .unwrap()
            .expect_err("accepted cancel must prevent publication");
        assert_eq!(error.code, "codex_download_cancelled");
        assert!(!committed.load(Ordering::SeqCst));
        assert!(!dir.join("codex").join("codex.exe").exists());
        let entries: Vec<_> = fs::read_dir(dir.join("codex"))
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert!(entries.is_empty(), "staging must be removed");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn cancel_helper_refuses_after_commit_and_accepts_before() {
        let lock = Mutex::new(());
        let cancel = AtomicBool::new(false);
        let committed = AtomicBool::new(false);
        assert!(cancel_download(&lock, &cancel, &committed));
        assert!(cancel.load(Ordering::SeqCst));

        let cancel = AtomicBool::new(false);
        let committed = AtomicBool::new(true);
        assert!(!cancel_download(&lock, &cancel, &committed));
        assert!(!cancel.load(Ordering::SeqCst));
    }

    #[test]
    fn commit_gate_publishes_and_marks_committed() {
        let dir = data_dir("commit-ok");
        let body = decode_hex(TAR_GZ_HEX);
        let source = Arc::new(source_for(".tar.gz", &body, None));
        let cancel = Arc::new(AtomicBool::new(false));
        let committed = Arc::new(AtomicBool::new(false));
        let lock = Arc::new(Mutex::new(()));
        let worker = {
            let dir = dir.clone();
            let source = source.clone();
            let cancel = cancel.clone();
            let committed = committed.clone();
            let lock = lock.clone();
            std::thread::spawn(move || {
                let gate = DownloadCommit {
                    lock: &lock,
                    cancel: &cancel,
                    committed: &committed,
                };
                download_codex_with_commit(
                    &dir,
                    source.as_ref(),
                    &cancel,
                    CodexArch::X64,
                    Some(&gate),
                )
            })
        };
        let destination = worker.join().unwrap().expect("committed download");
        assert!(committed.load(Ordering::SeqCst));
        assert_eq!(fs::read(destination).unwrap(), exe_bytes());
        assert!(!cancel_download(&lock, &cancel, &committed));
        assert!(!cancel.load(Ordering::SeqCst));
        let _ = fs::remove_dir_all(dir);
    }
}
