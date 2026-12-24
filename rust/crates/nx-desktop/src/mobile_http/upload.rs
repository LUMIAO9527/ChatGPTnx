use super::{fields, token, Desktop, Dispatch, Mode, Response};
use nx_vault::{atomic::assert_safe_path, json::Json};
use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

pub(crate) const PATH: &str = "/v2/files/upload";
pub(crate) const BODY_LIMIT: usize = 34 * 1024;
const CHUNK: usize = 24 * 1024;
const MAX_FILE: u64 = 25 * 1024 * 1024;
const MAX_ACTIVE: usize = 4;
const IDLE: u64 = 30;

#[derive(Default)]
pub(super) struct Uploads(BTreeMap<[u8; 32], Upload>);

struct Upload {
    id: String,
    mode: Mode,
    scope: String,
    root: PathBuf,
    filename: String,
    path: PathBuf,
    file: Option<File>,
    size: u64,
    received: u64,
    touched: u64,
}

impl Drop for Upload {
    fn drop(&mut self) {
        drop(self.file.take());
        let _ = fs::remove_file(&self.path);
    }
}

fn safe_filename(name: &str) -> bool {
    if name.is_empty()
        || name.encode_utf16().count() > 120
        || name.starts_with([' ', '.'])
        || name.ends_with([' ', '.'])
        || name.contains("..")
        || name.chars().any(|c| {
            c.is_control()
                || r#"<>:"/\|?*"#.contains(c)
                || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
    {
        return false;
    }
    let stem = name
        .split('.')
        .next()
        .unwrap_or(name)
        .trim_end()
        .to_ascii_uppercase();
    if matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) {
        return false;
    }
    !["COM", "LPT"].iter().any(|prefix| {
        stem.strip_prefix(prefix).is_some_and(|suffix| {
            matches!(
                suffix,
                "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
            )
        })
    })
}

// Commit the complete file in one same-directory operation without replacing
// an existing entry, even if another process creates it concurrently.
#[cfg(windows)]
fn publish(from: &Path, to: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    #[link(name = "kernel32")]
    extern "system" {
        fn MoveFileExW(from: *const u16, to: *const u16, flags: u32) -> i32;
    }
    let from: Vec<_> = from.as_os_str().encode_wide().chain([0]).collect();
    let to: Vec<_> = to.as_os_str().encode_wide().chain([0]).collect();
    // Both paths are null-terminated, on the same volume, and replacement is disabled.
    if unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), 0x8) } != 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(not(windows))]
fn publish(from: &Path, to: &Path) -> io::Result<()> {
    // A hard link publishes the finished inode without an overwrite race.
    // The upload guard removes the staging name.
    fs::hard_link(from, to)
}

impl Upload {
    fn commit(mut self) -> Result<Json, &'static str> {
        if self.received != self.size {
            return Err("upload_incomplete");
        }
        let file = self.file.take().ok_or("upload_storage")?;
        file.sync_all().map_err(|_| "upload_storage")?;
        drop(file);
        assert_safe_path(&self.path).map_err(|_| "upload_storage")?;
        let (stem, extension) = self
            .filename
            .rsplit_once('.')
            .unwrap_or((&self.filename, ""));
        for n in 0..=1000 {
            let name = if n == 0 {
                self.filename.clone()
            } else if extension.is_empty() {
                format!("{stem} ({n})")
            } else {
                format!("{stem} ({n}).{extension}")
            };
            let target = self.root.join(&name);
            match publish(&self.path, &target) {
                Ok(()) => {
                    return Ok(Json::object([
                        ("ok", true.into()),
                        ("name", name.into()),
                        ("location", "电脑端数据目录 / 手机收件箱".into()),
                    ]));
                }
                Err(error)
                    if error.kind() == io::ErrorKind::AlreadyExists
                        || fs::symlink_metadata(&target).is_ok() => {}
                Err(_) => return Err("upload_storage"),
            }
        }
        Err("upload_duplicates")
    }
}

impl Uploads {
    pub(super) fn clear(&mut self) {
        self.0.clear();
    }

    pub(super) fn revoke_route(&mut self, mode: Mode) {
        self.0.retain(|_, upload| upload.mode != mode);
    }

    pub(super) fn expire(&mut self, now: u64, live: impl Fn(&[u8; 32]) -> bool) {
        self.0
            .retain(|key, upload| live(key) && now.saturating_sub(upload.touched) < IDLE);
    }

    pub(super) fn dispatch(
        &mut self,
        desktop: &mut impl Desktop,
        input: Dispatch<'_>,
        owner: [u8; 32],
        now: u64,
    ) -> Response {
        let result = self
            .handle(desktop, input, owner, now)
            .unwrap_or_else(|error| Json::object([("ok", false.into()), ("error", error.into())]));
        Response::json(200, result)
    }

    fn handle(
        &mut self,
        desktop: &mut impl Desktop,
        input: Dispatch<'_>,
        owner: [u8; 32],
        now: u64,
    ) -> Result<Json, &'static str> {
        let root = desktop.file_inbox().ok_or("upload_storage")?;
        let data = input.data;
        let id = data
            .str_at("id")
            .filter(|id| id.len() == 32 && id.bytes().all(|c| c.is_ascii_hexdigit()))
            .ok_or("upload_request")?;
        let matches_upload = |upload: &Upload| {
            upload.id == id && upload.mode == input.mode && upload.scope == input.scope()
        };
        let action = data.str_at("action").ok_or("upload_request")?;
        if action == "start" && fields(data, 4) {
            let name = data
                .str_at("name")
                .filter(|name| safe_filename(name))
                .ok_or("upload_name")?;
            let size = data
                .int_at("size")
                .and_then(|n| u64::try_from(n).ok())
                .filter(|size| *size <= MAX_FILE)
                .ok_or("upload_size")?;
            if self.0.contains_key(&owner) || self.0.len() >= MAX_ACTIVE {
                return Err("upload_busy");
            }
            let root = assert_safe_path(&root).map_err(|_| "upload_storage")?;
            fs::create_dir_all(&root).map_err(|_| "upload_storage")?;
            assert_safe_path(&root).map_err(|_| "upload_storage")?;
            let random = token::<16>().ok_or("upload_storage")?;
            let path = root.join(format!(".nx-upload-{random}.part"));
            let file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)
                .map_err(|_| "upload_storage")?;
            self.0.insert(
                owner,
                Upload {
                    id: id.into(),
                    mode: input.mode,
                    scope: input.scope().into(),
                    root,
                    filename: name.into(),
                    path,
                    file: Some(file),
                    size,
                    received: 0,
                    touched: now,
                },
            );
        } else if action == "cancel" && fields(data, 2) {
            if self.0.get(&owner).is_some_and(matches_upload) {
                self.0.remove(&owner);
            }
        } else if action == "finish" && fields(data, 2) {
            self.0
                .get(&owner)
                .filter(|upload| matches_upload(upload))
                .ok_or("upload_gone")?;
            return self.0.remove(&owner).unwrap().commit();
        } else if action == "chunk" && fields(data, 4) {
            let upload = self
                .0
                .get_mut(&owner)
                .filter(|upload| matches_upload(upload))
                .ok_or("upload_gone")?;
            if data.int_at("offset") != Some(upload.received as i64) {
                return Err("upload_offset");
            }
            let bytes = data
                .str_at("bytes")
                .filter(|s| !s.is_empty() && s.len() <= CHUNK / 3 * 4)
                .and_then(|s| crate::relay_client::decode(s).ok())
                .filter(|bytes| {
                    !bytes.is_empty() && upload.received + bytes.len() as u64 <= upload.size
                })
                .ok_or("upload_size")?;
            if upload
                .file
                .as_mut()
                .ok_or("upload_storage")?
                .write_all(&bytes)
                .is_err()
            {
                self.0.remove(&owner);
                return Err("upload_storage");
            }
            upload.received += bytes.len() as u64;
            upload.touched = now;
            return Ok(Json::object([
                ("ok", true.into()),
                ("received", (upload.received as i64).into()),
            ]));
        } else {
            return Err("upload_request");
        }
        Ok(Json::object([("ok", true.into())]))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mobile_http::{dispatch, Mobile, Session};
    use nx_vault::sha256::sha256;

    const ORIGIN: &str = "http://127.0.0.1:8767";
    const ID: &str = "aaabcd89000000000000000000000001";

    struct Fixture {
        root: PathBuf,
        mobile: Mobile,
    }

    struct Computer(PathBuf);

    impl Desktop for Computer {
        fn file_inbox(&self) -> Option<PathBuf> {
            Some(self.0.clone())
        }
        fn snapshot(&mut self) -> Json {
            Json::Null
        }
        fn switch(&mut self, _: &str) -> Json {
            unreachable!()
        }
        fn set_resume(&mut self, _: bool) -> Option<bool> {
            unreachable!()
        }
    }

    impl Fixture {
        fn new() -> Self {
            let root =
                std::env::temp_dir().join(format!("nx-upload-test-{}", token::<16>().unwrap()));
            fs::create_dir(&root).unwrap();
            let mut mobile = Mobile::new([1; 32]);
            mobile.enabled = true;
            for (secret, write) in [("owner", true), ("other", true), ("readonly", false)] {
                mobile.sessions.insert(
                    sha256(secret.as_bytes()),
                    Session {
                        relay: None,
                        saved_seen: 100,
                        id: secret.into(),
                        name: secret.into(),
                        mode: Mode::Wifi,
                        csrf: "csrf".into(),
                        write,
                        scope: ORIGIN.into(),
                        end: 300,
                        seen: 100,
                        results: Default::default(),
                        channels: Default::default(),
                        receipt: None,
                    },
                );
            }
            Self { root, mobile }
        }

        fn call(&mut self, secret: Option<&str>, csrf: &str, body: Json) -> Response {
            dispatch(
                &mut self.mobile,
                &mut Computer(self.root.clone()),
                Dispatch {
                    mode: Mode::Wifi,
                    origin: ORIGIN,
                    path: PATH,
                    post: true,
                    data: &body,
                    secret,
                    csrf: Some(csrf),
                    peer: "",
                    ua: "",
                },
                100,
            )
        }

        fn send(&mut self, body: Json) -> Json {
            let response = self.call(Some("owner"), "csrf", body);
            assert_eq!(response.code, 200);
            Json::parse_bytes(&response.body).unwrap()
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            self.mobile.revoke_control();
            for entry in fs::read_dir(&self.root).unwrap() {
                fs::remove_file(entry.unwrap().path()).unwrap();
            }
            fs::remove_dir(&self.root).unwrap();
        }
    }

    fn start(name: &str, size: u64) -> Json {
        Json::object([
            ("id", ID.into()),
            ("action", "start".into()),
            ("name", name.into()),
            ("size", (size as i64).into()),
        ])
    }

    fn action(action: &str) -> Json {
        Json::object([("id", ID.into()), ("action", action.into())])
    }

    fn chunk(bytes: &[u8], offset: i64) -> Json {
        Json::object([
            ("id", ID.into()),
            ("action", "chunk".into()),
            ("bytes", crate::relay_client::encode(bytes).into()),
            ("offset", offset.into()),
        ])
    }

    #[test]
    fn upload_checks_filename_limits_and_original_write_session() {
        let mut fixture = Fixture::new();
        for name in [
            "../escape",
            "..\\escape",
            "/file.txt",
            "C:\\file.txt",
            "C:relative",
            "file.txt:alternate",
            "NUL",
            "con.txt",
            "COM¹.log",
            "LPT² ",
            "bad?",
            "extra..txt",
            ".hidden",
            "trailing.",
            "line\nfeed",
        ] {
            assert_eq!(
                fixture.send(start(name, 0)).str_at("error"),
                Some("upload_name"),
                "{name}"
            );
        }
        assert_eq!(
            fixture.send(start(&"长".repeat(121), 1)).str_at("error"),
            Some("upload_name")
        );
        assert_eq!(
            fixture
                .send(start("文件.txt", MAX_FILE + 1))
                .str_at("error"),
            Some("upload_size")
        );
        for (user, csrf) in [
            (None, "csrf"),
            (Some("readonly"), "csrf"),
            (Some("owner"), "wrong"),
        ] {
            assert_eq!(fixture.call(user, csrf, start("test.txt", 1)).code, 403);
        }
        fixture.mobile.test_locked = true;
        assert_eq!(
            fixture.call(Some("owner"), "csrf", start("test.txt", 1)).code,
            403
        );
        assert_eq!(fs::read_dir(&fixture.root).unwrap().count(), 0);
    }

    #[test]
    fn upload_commits_verified_bytes_without_overwriting() {
        let mut fixture = Fixture::new();
        fs::write(fixture.root.join("bytes.dat"), b"existing").unwrap();
        fs::write(fixture.root.join("bytes (1).dat"), b"second").unwrap();
        let payload = [0x5a; CHUNK + 9];
        assert_eq!(
            fixture
                .send(start("bytes.dat", payload.len() as u64))
                .bool_at("ok"),
            Some(true)
        );
        let denied = fixture.call(Some("other"), "csrf", chunk(&payload[..CHUNK], 0));
        assert_eq!(
            Json::parse_bytes(&denied.body).unwrap().str_at("error"),
            Some("upload_gone")
        );
        assert_eq!(
            fixture.send(chunk(b"late", 5)).str_at("error"),
            Some("upload_offset")
        );
        assert_eq!(
            fixture.send(chunk(&payload[..CHUNK], 0)).int_at("received"),
            Some(CHUNK as i64)
        );
        assert_eq!(
            fixture
                .send(chunk(&payload[CHUNK..], CHUNK as i64))
                .int_at("received"),
            Some(payload.len() as i64)
        );
        let done = fixture.send(action("finish"));
        assert_eq!(done.str_at("name"), Some("bytes (2).dat"));
        assert_eq!(
            sha256(&fs::read(fixture.root.join("bytes (2).dat")).unwrap()),
            sha256(&payload)
        );
        assert_eq!(
            fs::read(fixture.root.join("bytes.dat")).unwrap(),
            b"existing"
        );
        assert_eq!(
            fs::read(fixture.root.join("bytes (1).dat")).unwrap(),
            b"second"
        );
        assert_eq!(fs::read_dir(&fixture.root).unwrap().count(), 3);
    }

    #[test]
    fn cancelled_expired_or_revoked_uploads_leave_no_partial_files() {
        let mut fixture = Fixture::new();
        for action_name in ["cancel", "idle", "revoke", "finish"] {
            assert_eq!(
                fixture.send(start("partial.dat", 9)).bool_at("ok"),
                Some(true)
            );
            assert_eq!(fixture.send(chunk(b"some", 0)).int_at("received"), Some(4));
            assert_eq!(fs::read_dir(&fixture.root).unwrap().count(), 1);
            match action_name {
                "cancel" => {
                    assert_eq!(fixture.send(action("cancel")).bool_at("ok"), Some(true));
                }
                "idle" => fixture.mobile.expire(100 + IDLE),
                "revoke" => fixture.mobile.revoke_control(),
                "finish" => {
                    assert_eq!(
                        fixture.send(action("finish")).str_at("error"),
                        Some("upload_incomplete")
                    );
                }
                _ => unreachable!(),
            }
            assert_eq!(fs::read_dir(&fixture.root).unwrap().count(), 0);
        }
    }
}
