use std::net::Ipv4Addr;

use nx_vault::json::Json;

#[derive(Clone)]
pub(crate) struct Adapter {
    pub ip: Ipv4Addr,
    pub prefix: u32,
    pub id: String,
    pub name: String,
}

impl Adapter {
    pub fn network(&self) -> Ipv4Addr {
        Ipv4Addr::from(u32::from(self.ip) & mask(self.prefix))
    }
    pub fn json(&self) -> Json {
        Json::object([
            ("ip", Json::from(self.ip.to_string())),
            ("id", Json::from(self.id.as_str())),
            ("name", Json::from(self.name.as_str())),
            (
                "network",
                Json::from(format!("{}/{}", self.network(), self.prefix)),
            ),
        ])
    }
}

pub(crate) fn mask(prefix: u32) -> u32 {
    if (1..=32).contains(&prefix) {
        u32::MAX << (32 - prefix)
    } else {
        0
    }
}

pub(crate) fn private_network(ip: Ipv4Addr, prefix: u32) -> bool {
    [
        (Ipv4Addr::new(10, 0, 0, 0), 8),
        (Ipv4Addr::new(172, 16, 0, 0), 12),
        (Ipv4Addr::new(192, 168, 0, 0), 16),
        (Ipv4Addr::new(100, 64, 0, 0), 10),
    ]
    .iter()
    .any(|(bound, bits)| prefix >= *bits && u32::from(ip) & mask(*bits) == u32::from(*bound))
}

#[cfg(not(windows))]
pub(crate) fn adapters() -> Vec<Adapter> {
    Vec::new()
}
#[cfg(not(windows))]
pub(crate) fn wifi() -> Option<Adapter> {
    None
}

#[cfg(windows)]
pub(crate) use windows::{adapters, wifi};

#[cfg(windows)]
mod windows {
    use super::{mask, private_network, Adapter};
    use std::ffi::c_void;
    use std::net::Ipv4Addr;
    use std::ptr::null_mut;

    type ReadTable = unsafe extern "system" fn(*mut c_void, *mut u32, i32) -> u32;
    #[link(name = "iphlpapi")]
    unsafe extern "system" {
        fn GetIpAddrTable(table: *mut c_void, size: *mut u32, sorted: i32) -> u32;
        fn GetIpForwardTable(table: *mut c_void, size: *mut u32, sorted: i32) -> u32;
        fn GetIfEntry2(row: *mut c_void) -> u32;
    }

    fn table<const N: usize>(read: ReadTable) -> Vec<[u32; N]> {
        let mut size = 0u32;
        // SAFETY: the query accepts null to determine the required byte count.
        if unsafe { read(null_mut(), &mut size, 0) } != 122 || !(4..=1024 * 1024).contains(&size) {
            return Vec::new();
        }
        let mut words = vec![0u32; (size as usize).div_ceil(4)];
        // SAFETY: the aligned allocation covers at least the byte count passed to the API.
        if unsafe { read(words.as_mut_ptr().cast(), &mut size, 0) } != 0 {
            return Vec::new();
        }
        let count = words[0] as usize;
        if count > (words.len() - 1) / N {
            return Vec::new();
        }
        words[1..].as_chunks::<N>().0[..count].to_vec()
    }

    fn ip(word: u32) -> Ipv4Addr {
        Ipv4Addr::from(word.to_ne_bytes())
    }

    fn ipv4_addresses() -> impl Iterator<Item = (u32, Ipv4Addr, u32)> {
        table::<6>(GetIpAddrTable).into_iter().filter_map(|row| {
            let addr = ip(row[0]);
            let bits = u32::from(ip(row[2]));
            let prefix = bits.leading_ones();
            (bits == mask(prefix) && prefix > 0 && !addr.is_loopback() && !addr.is_unspecified())
                .then_some((row[1], addr, prefix))
        })
    }

    fn describe(index: u32, ip: Ipv4Addr, prefix: u32, physical: bool) -> Option<Adapter> {
        // MIB_IF_ROW2 begins with an eight-byte aligned NET_LUID. The SDK
        // layout fixes InterfaceIndex, InterfaceGuid, Alias, Type,
        // InterfaceAndOperStatusFlags, OperStatus and NetworkGuid offsets.
        #[repr(align(8))]
        struct InterfaceRow([u8; 2048]);
        let mut row = InterfaceRow([0; 2048]);
        row.0[8..12].copy_from_slice(&index.to_ne_bytes());
        // SAFETY: the buffer has the documented alignment, contains the index,
        // and exceeds the size of MIB_IF_ROW2.
        if unsafe { GetIfEntry2(row.0.as_mut_ptr().cast()) } != 0 {
            return None;
        }
        let word = |offset| u32::from_ne_bytes(row.0[offset..offset + 4].try_into().unwrap());
        let flags = row.0[1152];
        if word(1156) != 1
            || (physical && (!matches!(word(1128), 6 | 71) || flags & 1 == 0 || flags & 0x1a != 0))
        {
            return None;
        }
        let alias: Vec<_> = row.0[28..542]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| u16::from_ne_bytes(*pair))
            .take_while(|unit| *unit != 0)
            .collect();
        let id = format!(
            "{}{}{ip}/{prefix}",
            nx_vault::sha256::hex(&row.0[12..28]),
            nx_vault::sha256::hex(&row.0[1168..1184])
        );
        Some(Adapter {
            ip,
            prefix,
            id,
            name: String::from_utf16_lossy(&alias),
        })
    }

    pub(crate) fn adapters() -> Vec<Adapter> {
        ipv4_addresses()
            .filter(|(_, ip, prefix)| private_network(*ip, *prefix))
            .filter_map(|(index, ip, prefix)| describe(index, ip, prefix, false))
            .collect()
    }

    pub(crate) fn wifi() -> Option<Adapter> {
        let routes = table::<14>(GetIpForwardTable);
        let mut candidates = Vec::new();
        for (index, ip, prefix) in ipv4_addresses() {
            let bits = u32::from(ip);
            let netmask = mask(prefix);
            let first = ip.octets()[0];
            if !(8..=30).contains(&prefix)
                || matches!(first, 0 | 224..=255)
                || ip.is_link_local()
                || bits & !netmask == 0
                || bits & !netmask == !netmask
                || bits & mask(10) == u32::from(Ipv4Addr::new(100, 64, 0, 0))
                || bits & mask(15) == u32::from(Ipv4Addr::new(198, 18, 0, 0))
            {
                continue;
            }
            let metric = routes
                .iter()
                .filter(|row| {
                    row[0] == 0
                        && row[1] == 0
                        && row[3] != 0
                        && row[4] == index
                        && u32::from(super::windows::ip(row[3])) & netmask == bits & netmask
                })
                .map(|row| row[9])
                .min();
            if let Some(metric) = metric {
                candidates.push((metric, index, ip, prefix));
            }
        }
        candidates.sort_unstable();
        candidates.dedup();
        let &(metric, index, ip, prefix) = candidates.first()?;
        if candidates.get(1).is_some_and(|next| next.0 == metric) {
            return None;
        }
        describe(index, ip, prefix, true)
    }
}
