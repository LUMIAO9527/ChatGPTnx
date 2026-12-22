//! Durable device grants. Tickets, CSRF tokens, challenges and input leases
//! belong to one process and are never part of the encrypted document.
use super::*;
use crate::relay_client::{bounded_read, decode, encode, Slot};
use nx_vault::{atomic, credential};
use std::path::{Path, PathBuf};

const LIMIT_BYTES: u64 = 512 * 1024;

pub(super) struct Store {
    path: PathBuf,
    digest: Option<[u8; 32]>,
    retry_at: u64,
}

fn read(path: &Path) -> Option<Option<Vec<u8>>> {
    atomic::assert_safe_path(path).ok()?;
    if !path.try_exists().ok()? {
        return Some(None);
    }
    Some(Some(bounded_read(path, LIMIT_BYTES)?))
}

impl Session {
    fn document(&self, digest: &[u8; 32]) -> Json {
        Json::object([
            ("digest", Json::from(encode(digest))),
            ("device", Json::from(self.id.as_str())),
            ("name", Json::from(self.name.as_str())),
            (
                "mode",
                Json::from(if self.mode == Mode::Proxy {
                    "proxy"
                } else {
                    self.mode.name()
                }),
            ),
            ("scope", Json::from(self.scope.as_str())),
            ("write", Json::Bool(self.write)),
            ("end", Json::Int(self.end as i64)),
            ("seen", Json::Int(self.seen as i64)),
            ("relay", self.relay.clone().unwrap_or(Json::Null)),
        ])
    }
    fn restore(row: &Json) -> Option<([u8; 32], Self)> {
        let digest = decode(row.str_at("digest")?).ok()?.try_into().ok()?;
        let id = row.str_at("device")?;
        let name = row.str_at("name")?;
        let scope = row.str_at("scope")?;
        if decode(id).ok()?.len() != 32
            || name.is_empty()
            || name.chars().count() > 64
            || name.chars().any(char::is_control)
            || scope.is_empty()
            || scope.len() > 512
        {
            return None;
        }
        let mode = match row.str_at("mode")? {
            "wifi" => Mode::Wifi,
            "tailscale" => Mode::Private,
            "proxy" => Mode::Proxy,
            "relay" => Mode::Relay,
            _ => return None,
        };
        let relay = if mode == Mode::Relay {
            Some(Slot::restore(scope, row.get("relay")?)?.pairing_data())
        } else {
            None
        };
        let seen = u64::try_from(row.int_at("seen")?).ok()?;
        let end = u64::try_from(row.int_at("end")?).ok()?;
        if end <= seen || end - seen > MAX_AGE {
            return None;
        }
        Some((
            digest,
            Self {
                id: id.into(),
                name: name.into(),
                scope: scope.into(),
                mode,
                relay,
                csrf: token::<32>()?,
                write: row.bool_at("write")?,
                end,
                seen,
                saved_seen: seen,
                results: VecDeque::new(),
                channels: BTreeMap::new(),
            },
        ))
    }
}

impl Mobile {
    #[cfg(windows)]
    pub fn load_devices(&mut self, dir: &Path, now: u64) -> io::Result<()> {
        self.load_grants(dir, now)
            .ok_or_else(|| io::ErrorKind::InvalidData.into())
    }
    #[cfg(windows)]
    fn load_grants(&mut self, dir: &Path, now: u64) -> Option<()> {
        if self.paired.is_some() || !self.sessions.is_empty() {
            return None;
        }
        let path = dir.join("mobile-paired.dat");
        let raw = read(&path)?;
        let mut rows = BTreeMap::new();
        if let Some(data) = raw.as_deref() {
            if Json::parse_bytes(data).ok()?.int_at(credential::FORMAT_KEY) != Some(1) {
                return None;
            }
            let decoded = credential::decode_credential_bytes(data).ok()?;
            let doc = Json::parse_bytes(&decoded).ok()?;
            if doc.str_at("schema") != Some("nx-mobile-grants-v1") {
                return None;
            }
            let devices = doc.get("devices")?.as_array()?;
            if devices.len() > 64 {
                return None;
            }
            for entry in devices {
                let (digest, row) = Session::restore(entry)?;
                if now >= row.end || now.saturating_sub(row.seen) >= IDLE {
                    continue;
                }
                if rows.values().any(|s: &Session| {
                    s.id == row.id
                        || (s.mode == Mode::Relay
                            && row.mode == Mode::Relay
                            && s.scope == row.scope)
                }) || rows.insert(digest, row).is_some()
                {
                    return None;
                }
            }
        }
        self.paired = Some(Store {
            path,
            digest: raw.as_deref().map(sha256),
            retry_at: 0,
        });
        self.sessions = rows;
        Some(())
    }
    fn commit(&mut self) -> Option<()> {
        let Some(store) = self.paired.as_mut() else {
            return Some(());
        };
        // A process that was still shutting down during an update must not
        // overwrite a newer grant or bring back a removed phone.
        let _lock = atomic::exclusive_file_lock(&store.path.with_extension("lock")).ok()?;
        if read(&store.path)?.as_deref().map(sha256) != store.digest {
            return None;
        }
        let doc = Json::object([
            ("schema", Json::from("nx-mobile-grants-v1")),
            (
                "devices",
                Json::Array(
                    self.sessions
                        .iter()
                        .map(|(key, row)| row.document(key))
                        .collect(),
                ),
            ),
        ])
        .to_bytes()
        .ok()?;
        let encoded = credential::encode_credential_bytes(&doc).ok()?;
        if encoded.len() as u64 > LIMIT_BYTES {
            return None;
        }
        match atomic::atomic_replace(&store.path, &encoded, true) {
            Ok(()) | Err(nx_vault::Error::CommittedAcl(_)) => {}
            Err(_) => return None,
        }
        self.pending_removals.clear();
        store.digest = Some(sha256(&encoded));
        for row in self.sessions.values_mut() {
            row.saved_seen = row.seen;
        }
        Some(())
    }
    pub(super) fn save_devices(&mut self) -> bool {
        self.commit().is_some()
    }
    pub(super) fn checkpoint(&mut self, now: u64) {
        if self.paired.as_ref().is_some_and(|s| now >= s.retry_at)
            && (self.removal_pending()
                || self
                    .sessions
                    .values()
                    .any(|row| row.seen.saturating_sub(row.saved_seen) >= 3600))
            && !self.save_devices()
        {
            if let Some(s) = self.paired.as_mut() {
                s.retry_at = now.saturating_add(60);
            }
        }
    }
    #[cfg(windows)]
    pub fn saved_slots(&self, origin: &str, host: &str, now: u64) -> Vec<(Slot, u32)> {
        self.sessions
            .values()
            .filter_map(|s| {
                let end = s.end.min(s.seen.saturating_add(IDLE));
                if end <= now {
                    return None;
                }
                let slot = Slot::restore(&s.scope, s.relay.as_ref()?)?;
                (slot.base() == format!("{origin}/h/{host}/{}/", s.scope))
                    .then_some((slot, (end - now).min(28800) as u32))
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    struct NoDesktop;
    impl Desktop for NoDesktop {
        fn snapshot(&mut self) -> Json {
            panic!()
        }
        fn switch(&mut self, _: &str) -> Json {
            panic!()
        }
        fn set_resume(&mut self, _: bool) -> Option<bool> {
            panic!()
        }
    }
    #[test]
    fn locked_device_retries_only_valid_sessions() {
        let mut mobile = Mobile::new([1; 32]);
        mobile.enabled = true;
        mobile.test_locked = true;
        let origin = "http://127.0.0.1:8767";
        let request = |mobile: &mut Mobile, secret: &str| {
            let raw=format!("GET /v2/session HTTP/1.1\r\nHost: 127.0.0.1:8767\r\nCookie: nx_lan={secret}\r\n\r\n");
            handle(
                mobile,
                &mut NoDesktop,
                &Request::read(&mut raw.as_bytes()).unwrap(),
                Direct {
                    mode: Mode::Wifi,
                    origin,
                    peer: "127.0.0.1",
                },
                2,
            )
            .code
        };
        let secret = token::<32>().unwrap();
        mobile.sessions.insert(
            sha256(secret.as_bytes()),
            Session {
                name: "test".into(),
                id: "one".into(),
                scope: origin.into(),
                mode: Mode::Wifi,
                relay: None,
                csrf: "csrf".into(),
                write: false,
                end: 100,
                seen: 1,
                saved_seen: 1,
                results: VecDeque::new(),
                channels: BTreeMap::new(),
            },
        );
        assert_eq!(request(&mut mobile, &secret), 503);
        assert_eq!(request(&mut mobile, "invalid"), 403);
        mobile.test_locked = false;
        assert_eq!(request(&mut mobile, &secret), 200);
        assert!(mobile.revoke("one"));
        assert_eq!(request(&mut mobile, &secret), 403);
    }
}
