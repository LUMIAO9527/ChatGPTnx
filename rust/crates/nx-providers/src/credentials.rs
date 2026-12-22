use crate::{Account, Product, Provider, Region, Status};
use nx_vault::{atomic::assert_safe_path, Json, FORMAT_KEY};
use std::fs;
use std::path::{Path, PathBuf};

pub(crate) enum Stored {
    Bound { generation: String, token: String },
    Revoked { generation: String, reason: Status },
    Missing,
}

impl Stored {
    pub(crate) fn resumable_generation(&self) -> Option<&str> {
        match self {
            Self::Bound { generation, .. }
            | Self::Revoked {
                generation,
                reason: Status::Reauthorize,
            } => Some(generation),
            Self::Revoked { .. } | Self::Missing => None,
        }
    }
}

pub(crate) struct VaultSession {
    path: PathBuf,
    identity: String,
    _lock: nx_vault::FileLock,
}

impl VaultSession {
    pub(crate) fn lock(root: &Path, account: &Account) -> Result<Self, Status> {
        // Fixed storage identifiers stay stable if enum order changes.
        let provider = match account.provider {
            Provider::DeepSeek => "deepseek",
            Provider::Moonshot => "moonshot",
            Provider::GitHub => "github",
            _ => return Err(Status::UnsupportedAccount),
        };
        let product = match account.product {
            Product::Api => "api",
            Product::Copilot => "copilot",
            _ => return Err(Status::UnsupportedAccount),
        };
        let region = match account.region {
            Region::China => "cn",
            Region::International => "intl",
        };
        let key = format!("{provider}/{product}/{region}/{}", account.account_id);
        let identity = nx_vault::sha256::digest_hex(key.as_bytes());
        let base = root.join("provider-credentials-v1");
        let legacy = assert_safe_path(&base.join(&identity)).map_err(|_| Status::Vault)?;
        let (directory, filename) = if legacy.try_exists().map_err(|_| Status::Vault)? {
            (legacy, "grant.json".to_owned())
        } else {
            // Retain a 128-bit lookup key and validate the full digest inside the envelope.
            (
                base.join(&identity[..24]),
                format!("{}.json", &identity[24..32]),
            )
        };
        let directory = assert_safe_path(&directory).map_err(|_| Status::Vault)?;
        let lock = nx_vault::exclusive_store_lock(&directory).map_err(|_| Status::Vault)?;
        let path = assert_safe_path(&directory.join(filename)).map_err(|_| Status::Vault)?;
        Ok(Self {
            path,
            identity,
            _lock: lock,
        })
    }

    pub(crate) fn read(&self) -> Result<Stored, Status> {
        let bytes = match fs::read(&self.path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Stored::Missing)
            }
            Err(_) => return Err(Status::Vault),
        };
        let envelope = Json::parse_bytes(&bytes).map_err(|_| Status::Vault)?;
        if envelope.get(FORMAT_KEY).is_none() {
            return Err(Status::Vault);
        }
        let bytes = nx_vault::decode_credential_bytes(&bytes).map_err(|_| Status::Vault)?;
        let document = Json::parse_bytes(&bytes).map_err(|_| Status::Vault)?;
        if document.int_at("version") != Some(1)
            || document.str_at("binding") != Some(self.identity.as_str())
        {
            return Err(Status::Vault);
        }
        let generation = document
            .str_at("generation")
            .ok_or(Status::Vault)?
            .to_owned();
        match document.get("token") {
            Some(Json::Null) => {
                let reason = match document.str_at("revoked") {
                    Some("unauthorized") => Status::Reauthorize,
                    Some("disconnected") => Status::Disconnected,
                    _ => return Err(Status::Vault),
                };
                Ok(Stored::Revoked { generation, reason })
            }
            Some(Json::Str(token)) if valid_token(token) => Ok(Stored::Bound {
                generation,
                token: token.clone(),
            }),
            _ => Err(Status::Vault),
        }
    }

    pub(crate) fn bind(&self, generation: &str, token: &str) -> Result<(), Status> {
        self.write(generation, Json::from(token), Json::Null)
    }

    pub(crate) fn revoke(&self, generation: &str, reason: Status) -> Result<(), Status> {
        let reason = match reason {
            Status::Reauthorize => "unauthorized",
            Status::Disconnected => "disconnected",
            _ => return Err(Status::Vault),
        };
        self.write(generation, Json::Null, Json::from(reason))
    }

    fn write(&self, generation: &str, token: Json, revoked: Json) -> Result<(), Status> {
        let document = Json::object([
            ("version", Json::Int(1)),
            ("binding", Json::from(&self.identity)),
            ("generation", Json::from(generation)),
            ("token", token),
            ("revoked", revoked),
        ]);
        let bytes = document.to_bytes().map_err(|_| Status::Vault)?;
        nx_vault::write_credential_bytes(&self.path, &bytes, None).map_err(|_| Status::Vault)
    }
}

pub(crate) fn valid_token(token: &str) -> bool {
    !token.is_empty()
        && token.len() <= 1024
        && token.bytes().all(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~' | b'+' | b'/' | b'=')
        })
}
