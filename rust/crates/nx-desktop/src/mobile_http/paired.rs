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
            (
                "receipt",
                self.receipt.as_ref().map_or(Json::Null, |receipt| {
                    Json::object([
                        ("id", Json::from(receipt.id.as_str())),
                        ("ticket", Json::from(receipt.ticket.as_str())),
                        ("proof", Json::from(receipt.proof.as_str())),
                        ("secret", Json::from(receipt.secret.as_str())),
                        ("until", Json::Int(receipt.until as i64)),
                    ])
                }),
            ),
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
        let receipt = match row.get("receipt") {
            None | Some(Json::Null) => None,
            Some(row) => {
                let id = row.str_at("id")?;
                let ticket = row.str_at("ticket")?;
                let proof = row.str_at("proof")?;
                let secret = row.str_at("secret")?;
                let until = u64::try_from(row.int_at("until")?).ok()?;
                if decode(id).ok()?.len() != 8
                    || decode(secret).ok()?.len() != 32
                    || sha256(secret.as_bytes()) != digest
                    || [ticket, proof].iter().any(|hash| {
                        hash.len() != 64 || !hash.bytes().all(|byte| byte.is_ascii_hexdigit())
                    })
                    || until > end
                {
                    return None;
                }
                Some(PairReceipt {
                    id: id.into(),
                    ticket: ticket.into(),
                    proof: proof.into(),
                    secret: secret.into(),
                    until,
                })
            }
        };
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
                receipt,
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
    fn pairing_replays_one_grant_across_tabs_delivery_loss_and_restore() {
        let origin = "http://127.0.0.1:8767";
        let mut mobile = Mobile::new([1; 32]);
        mobile.enabled = true;
        let ticket = mobile.issue(Mode::Wifi, origin, None, 1).unwrap();
        let begin = Json::object([
            ("ticket", Json::from(ticket)),
            ("proof", Json::from("a".repeat(64))),
        ]);
        let call = |mobile: &mut Mobile, data: &Json, secret: Option<&str>, now| {
            dispatch(
                mobile,
                &mut NoDesktop,
                Dispatch {
                    mode: Mode::Wifi,
                    origin,
                    path: "/v2/pair",
                    post: true,
                    data,
                    secret,
                    csrf: None,
                    peer: "fixture",
                    ua: "Android",
                },
                now,
            )
        };
        let first = call(&mut mobile, &begin, None, 2);
        assert_eq!(first.code, 202);
        let poll = Json::parse_bytes(&first.body).unwrap();
        assert_eq!(call(&mut mobile, &begin, None, 3).body, first.body);
        assert_eq!(mobile.pending.len(), 1);
        assert!(mobile.decide(poll.str_at("id").unwrap(), true, false, 4));
        let delivered = call(&mut mobile, &poll, None, 5);
        assert_eq!(delivered.code, 200);
        assert_eq!(call(&mut mobile, &poll, None, 6).secret, delivered.secret);
        assert_eq!(call(&mut mobile, &begin, None, 7).secret, delivered.secret);
        assert_eq!(mobile.sessions.len(), 1);
        let (digest, row) = mobile.sessions.first_key_value().unwrap();
        let document = row.document(digest);
        let (digest, restored) = Session::restore(&document).unwrap();
        let id = restored.id.clone();
        assert!(!restored.write);
        mobile.sessions = BTreeMap::from([(digest, restored)]);
        assert_eq!(call(&mut mobile, &poll, None, 8).secret, delivered.secret);
        let secret = delivered.secret.as_deref().unwrap();
        assert_eq!(call(&mut mobile, &object(), Some(secret), 9).code, 200);
        let other_port = Dispatch {
            mode: Mode::Wifi,
            origin: "http://127.0.0.1:8768",
            path: "/v2/session",
            post: false,
            data: &Json::Null,
            secret: Some(secret),
            csrf: None,
            peer: "fixture",
            ua: "",
        };
        assert_eq!(
            dispatch(&mut mobile, &mut NoDesktop, other_port, 10).code,
            200
        );
        assert_eq!(mobile.sessions.len(), 1);
        assert!(mobile.revoke(&id));
        assert_eq!(call(&mut mobile, &poll, None, 11).code, 403);
    }

    #[test]
    fn legacy_grant_without_receipt_keeps_the_same_identity_and_scope() {
        let token = token::<32>().unwrap();
        let mut legacy = Json::object([
            ("digest", Json::from(encode(&sha256(token.as_bytes())))),
            ("device", Json::from(&*token)),
            ("name", Json::from("手机")),
            ("mode", Json::from("wifi")),
            ("scope", Json::from("http://127.0.0.1:8767")),
            ("write", Json::Bool(false)),
            ("seen", Json::Int(1)),
            ("end", Json::Int(100)),
        ]);
        let (_, row) = Session::restore(&legacy).unwrap();
        assert_eq!(row.id, token);
        assert!(row.receipt.is_none());
        legacy.set("receipt", Json::Null);
        assert_eq!(Session::restore(&legacy).unwrap().1.scope, row.scope);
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
                receipt: None,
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
