use super::*;
use nx_vault::vault::{normalize_secret, PutInput};
use std::collections::HashSet;
const BAD: &str = "验证器格式无效或不受支持";
struct Entry {
    label: String,
    issuer: String,
    secret: String,
}
struct Choice {
    id: String,
    email: String,
    secret: String,
}
pub(super) struct Preview {
    token: String,
    expires: i64,
    single: bool,
    enrolled: bool,
    matched: bool,
    choices: Vec<Choice>,
}
fn decode(s: &str) -> Result<String> {
    let mut bytes = vec![];
    let mut input = s.bytes();
    while let Some(b) = input.next() {
        bytes.push(if b == b'%' {
            let mut digit = || {
                input
                    .next()
                    .and_then(|x| (x as char).to_digit(16))
                    .ok_or(BAD)
            };
            (digit()? * 16 + digit()?) as u8
        } else {
            b
        })
    }
    String::from_utf8(bytes).map_err(|_| BAD)
}
fn varint(input: &mut &[u8]) -> Result<u64> {
    let mut value = 0;
    for shift in (0..64).step_by(7) {
        let (&b, rest) = input.split_first().ok_or(BAD)?;
        *input = rest;
        if shift == 63 && b > 1 {
            return Err(BAD);
        }
        value |= u64::from(b & 127) << shift;
        if b < 128 {
            return Ok(value);
        }
    }
    Err(BAD)
}
fn fields(mut data: &[u8]) -> Result<Vec<(u64, u64, &[u8])>> {
    let mut out = vec![];
    while !data.is_empty() {
        let tag = varint(&mut data)?;
        let n = varint(&mut data)?;
        if tag < 8 || out.len() > 512 {
            return Err(BAD);
        }
        let v = match tag & 7 {
            0 => &[][..],
            2 => {
                let (v, rest) = data.split_at_checked(n as usize).ok_or(BAD)?;
                data = rest;
                v
            }
            _ => return Err(BAD),
        };
        out.push((tag, n, v));
    }
    Ok(out)
}
fn base32(bytes: &[u8]) -> String {
    let mut out = String::new();
    let mut acc = 0u32;
    let mut bits = 0;
    let digit = |v: u32| b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567"[(v & 31) as usize] as char;
    for b in bytes {
        acc = (acc << 8) | u32::from(*b);
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            out.push(digit(acc >> bits))
        }
    }
    if bits > 0 {
        out.push(digit(acc << (5 - bits)))
    }
    out
}
fn parse_all(texts: &[&str]) -> Result<Vec<Entry>> {
    let mut entries = vec![];
    let mut groups = HashMap::<(u64, u64), HashSet<u64>>::new();
    for text in texts {
        if text.len() > 65536 {
            return Err(BAD);
        }
        let (uri, query) = text.trim().split_once('?').ok_or(BAD)?;
        let mut params = HashMap::new();
        for part in query.split('&') {
            let (k, v) = part.split_once('=').ok_or(BAD)?;
            if params.insert(k, decode(v)?).is_some() {
                return Err(BAD);
            }
        }
        if let Some(label) = strip_prefix_ignore_case(uri, "otpauth://totp/") {
            entries.push(Entry {
                label: decode(label)?,
                issuer: params.remove("issuer").unwrap_or_default(),
                secret: normalize_secret(text).map_err(|_| BAD)?,
            });
            continue;
        }
        if uri != "otpauth-migration://offline" {
            return Err(BAD);
        }
        let payload = nx_vault::base64::decode_url(
            &params
                .get("data")
                .ok_or(BAD)?
                .replace('+', "-")
                .replace('/', "_"),
        )
        .map_err(|_| BAD)?;
        let mut meta = HashMap::new();
        for (tag, n, raw) in fields(&payload)? {
            if tag == 10 {
                let mut values = HashMap::new();
                for (k, num, v) in fields(raw)? {
                    if values.insert(k, (num, v)).is_some() {
                        return Err(BAD);
                    }
                }
                for (k, v) in [(32, 1), (40, 1), (48, 2)] {
                    if values.get(&k).map(|x| x.0) != Some(v) {
                        return Err(BAD);
                    }
                }
                let string = |k| {
                    String::from_utf8(values.get(&k).map_or(vec![], |x| x.1.to_vec()))
                        .map_err(|_| BAD)
                };
                entries.push(Entry {
                    label: string(18)?,
                    issuer: string(26)?,
                    secret: normalize_secret(&base32(values.get(&10).ok_or(BAD)?.1))
                        .map_err(|_| BAD)?,
                });
            } else if !matches!(tag, 16 | 24 | 32 | 40) || meta.insert(tag, n).is_some() {
                return Err(BAD);
            }
        }
        let size = *meta.get(&24).unwrap_or(&1);
        let index = *meta.get(&32).unwrap_or(&0);
        if !matches!(meta.get(&16), Some(1 | 2)) || size > 50 || index >= size {
            return Err(BAD);
        }
        if size > 1
            && !groups
                .entry((*meta.get(&40).unwrap_or(&0), size))
                .or_default()
                .insert(index)
        {
            return Err(BAD);
        }
    }
    if groups.iter().any(|((_, size), v)| *size != v.len() as u64) {
        return Err("请一次选择全部分组");
    }
    if entries.is_empty() || entries.len() > 200 {
        return Err(BAD);
    }
    Ok(entries)
}

fn strip_prefix_ignore_case<'a>(text: &'a str, prefix: &str) -> Option<&'a str> {
    let (leading, rest) = text.split_at_checked(prefix.len())?;
    leading.eq_ignore_ascii_case(prefix).then_some(rest)
}

fn parse_input(texts: &[&str], single: bool) -> Result<Vec<Entry>> {
    if let (true, [text]) = (single, texts) {
        let text = text.trim();
        if strip_prefix_ignore_case(text, "otpauth://").is_none()
            && !text.starts_with("otpauth-migration://")
        {
            return Ok(vec![Entry {
                label: String::new(),
                issuer: String::new(),
                secret: normalize_secret(text).map_err(|_| BAD)?,
            }]);
        }
    }
    parse_all(texts)
}

#[test]
fn single_pairing_input_dispatches_only_real_authenticator_schemes() {
    let plain = parse_input(&["OTPAUTHAAAAAAAAA"], true).unwrap();
    assert_eq!(plain[0].secret, "OTPAUTHAAAAAAAAA");
    assert!(plain[0].label.is_empty());

    let uri = parse_input(&["OtPaUtH://ToTp/Example?secret=OTPAUTHAAAAAAAAA"], true).unwrap();
    assert_eq!(uri[0].secret, plain[0].secret);
    assert_eq!(uri[0].label, "Example");

    assert!(parse_input(&["https://example.test/accountdashboard"], true).is_err());
}
impl Preview {
    fn snapshot(&self, now: i64) -> Result<Json> {
        let row = self.choices.first().ok_or(BAD)?;
        let remaining = 30 - now.rem_euclid(30);
        let code = crate::vault_store::totp_code(&row.secret, now as f64).map_err(|_| BAD)?;
        Ok(Json::object([
            ("ok", true.into()),
            ("email", Json::from(&row.email)),
            ("token", Json::from(&self.token)),
            ("expires_at", self.expires.into()),
            ("code", code.into()),
            ("account_matched", self.matched.into()),
            ("remain", remaining.into()),
            ("code_expires_at", (now + remaining).into()),
        ]))
    }
}
impl Service {
    pub(in crate::service) fn pending_codes(&self) -> Json {
        let now = self.ports.clock.now_unix();
        Json::Array(
            self.extra
                .otp
                .as_ref()
                .filter(|p| p.single && now < p.expires)
                .and_then(|p| p.snapshot(now).ok())
                .into_iter()
                .collect(),
        )
    }
    pub(super) fn otp_operation(
        &mut self,
        s: &Store,
        m: &str,
        p: &Json,
        email: &str,
    ) -> Result<Json> {
        let now = self.ports.clock.now_unix();
        let single = m.starts_with("mfa_");
        if self.extra.otp.as_ref().is_some_and(|v| now >= v.expires) {
            self.extra.otp = None
        }
        let id = p.str_at("token").or_else(|| p.as_str());
        if m.ends_with("_cancel") {
            if self.extra.otp.as_ref().is_some_and(|v| {
                v.single == single
                    && id.is_none_or(|id| id == v.token)
                    && (!single || v.choices.first().is_some_and(|x| x.email == email))
            }) {
                self.extra.otp = None
            }
            return Ok(ok());
        }
        let _guard = nx_vault::exclusive_store_lock(s.snapshots_dir()).map_err(|_| "busy")?;
        let accounts = s.read_accounts().map_err(|_| "账号不可用")?;
        let mut vault = s.vault_open().map_err(|_| "vault_unavailable")?;
        let enrolled = m == "mfa_preview"
            || m == "mfa_commit" && self.extra.otp.as_ref().is_some_and(|v| v.enrolled);
        if single
            && (!accounts.iter().any(|a| a == email)
                || enrolled && (self.switching() || s.current_account().as_deref() != Some(email)))
        {
            return Err("请先切换到当前账号");
        }
        if m.ends_with("_commit") {
            let preview = self
                .extra
                .otp
                .as_ref()
                .filter(|v| v.single == single && id == Some(&v.token))
                .ok_or("预览已失效")?;
            let mut changes = vec![];
            if single {
                let row = preview
                    .choices
                    .first()
                    .filter(|r| r.email == email && p.bool_at("confirmed") == Some(true))
                    .ok_or("请确认绑定成功")?;
                changes.push((
                    email.to_owned(),
                    if !preview.enrolled {
                        PutInput {
                            secret: Some(row.secret.clone()),
                            ..Default::default()
                        }
                    } else {
                        PutInput {
                            secret: Some(row.secret.clone()),
                            secret_source: Some("enrolled".to_owned()),
                            migrated_at: Some(now as f64),
                            exchange_code: Some(String::new()),
                            exchange_url: Some(String::new()),
                            recovery_codes: Some(
                                p.str_at("recovery_codes").unwrap_or("").to_owned(),
                            ),
                            ..Default::default()
                        }
                    },
                ))
            } else {
                let mut seen = HashSet::new();
                for sel in p.get("selections").and_then(Json::as_array).ok_or(BAD)? {
                    let row = preview
                        .choices
                        .iter()
                        .find(|r| {
                            sel.str_at("id") == Some(&r.id) && sel.str_at("email") == Some(&r.email)
                        })
                        .ok_or(BAD)?;
                    if !accounts.contains(&row.email) || !seen.insert(&row.email) {
                        return Err("账号已变化或重复");
                    }
                    changes.push((
                        row.email.clone(),
                        PutInput {
                            secret: Some(row.secret.clone()),
                            ..Default::default()
                        },
                    ))
                }
            }
            if changes.is_empty() {
                return Err("请选择账号");
            }
            let mut out = ok();
            out.set("imported", (changes.len() as i64).into());
            vault.put_many(changes).map_err(|_| "未能保存验证器")?;
            self.extra.otp = None;
            return Ok(out);
        }
        self.extra.otp = None;
        let texts: Vec<_> = if let Some(items) = p.get("uris").and_then(Json::as_array) {
            items
                .iter()
                .map(|v| v.as_str().ok_or(BAD))
                .collect::<Result<_>>()?
        } else {
            vec![p
                .str_at("text")
                .or_else(|| p.str_at("secret"))
                .ok_or("请选择二维码")?]
        };
        let entries = parse_input(&texts, single)?;
        if single && entries.len() != 1 {
            return Err("请选择单个账号");
        }
        let mut preview = Preview {
            token: token()?,
            expires: now + 900,
            single,
            enrolled: m == "mfa_preview",
            matched: false,
            choices: vec![],
        };
        let mut rows = vec![];
        for (i, e) in entries.into_iter().enumerate() {
            let names: Vec<_> = e
                .label
                .split(|c: char| c.is_whitespace() || ":<>".contains(c))
                .filter(|s| s.contains('@'))
                .collect();
            let name = if names.len() == 1 {
                accounts.iter().find(|x| x.eq_ignore_ascii_case(names[0]))
            } else if single && names.is_empty() {
                accounts.iter().find(|x| x.as_str() == email)
            } else {
                None
            };
            let id = i.to_string();
            let mut row = Json::object([
                ("id", Json::from(&id)),
                ("source", format!("验证器 {}", i + 1).into()),
            ]);
            if let Some(name) = name.filter(|n| {
                (!single || n.as_str() == email)
                    && matches!(
                        e.issuer.trim().to_ascii_lowercase().as_str(),
                        "" | "openai" | "chatgpt" | "openai.com" | "chatgpt.com"
                    )
            }) {
                if preview.choices.iter().any(|c| &c.email == name) {
                    return Err("同一账号存在多个验证器");
                }
                row.set("email", Json::from(name));
                row.set(
                    "replaces",
                    vault.get(name).is_some_and(|v| !v.secret.is_empty()).into(),
                );
                preview.matched = !names.is_empty();
                preview.choices.push(Choice {
                    id,
                    email: name.clone(),
                    secret: e.secret,
                });
            } else if single {
                return Err("验证器与当前账号不匹配");
            } else {
                row.set("problem", "未匹配已保存账号".into())
            }
            rows.push(row)
        }
        let out = if single {
            preview.snapshot(now)?
        } else {
            Json::object([
                ("ok", true.into()),
                ("token", Json::from(&preview.token)),
                ("rows", Json::Array(rows)),
            ])
        };
        self.extra.otp = Some(preview);
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn migration_groups_require_all_parts() {
        let entry = b"\x0a\x0a0123456789\x12\x0da@example.com\x20\x01\x28\x01\x30\x02";
        let part = |i| {
            let mut raw = vec![10, entry.len() as u8];
            raw.extend(entry);
            raw.extend([16, 1, 24, 2, 32, i, 40, 7]);
            format!(
                "otpauth-migration://offline?data={}",
                nx_vault::base64::encode_url_nopad(&raw)
            )
        };
        assert!(parse_all(&[&part(0)]).is_err());
        assert!(parse_all(&[&part(0), &part(0)]).is_err());
        assert_eq!(parse_all(&[&part(1), &part(0)]).unwrap().len(), 2);
    }
}
