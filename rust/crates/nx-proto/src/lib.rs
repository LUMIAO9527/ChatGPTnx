//! One complete v2 packet per buffer. All integer fields are big endian.
#![forbid(unsafe_code)]
use std::io::Read;
pub const VERSION: u8 = 2;
pub const MAX_FRAME: usize = 8 * 1024 * 1024;
pub const MAX_CONTROL: usize = 4096;
const HEADER: usize = 8;
const META: usize = 37;

#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Truncated,
    TooLarge,
    Version,
    Unknown,
    Invalid,
    Incompatible,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Capabilities {
    pub major: u8,
    pub minor: u8,
    pub codecs: u32,
    pub max_frame: u32,
}
impl Capabilities {
    pub fn negotiate(self, peer: Self) -> Result<Self, Error> {
        if self.major != VERSION || peer.major != VERSION {
            return Err(Error::Version);
        }
        let codecs = self.codecs & peer.codecs;
        let max_frame = self.max_frame.min(peer.max_frame).min(MAX_FRAME as u32);
        if codecs == 0 || max_frame == 0 {
            return Err(Error::Incompatible);
        }
        Ok(Self {
            major: VERSION,
            minor: self.minor.min(peer.minor),
            codecs,
            max_frame,
        })
    }
}

/// TargetSwitch carries the current epoch. Subsequent targets retire that
/// epoch and derive the next one identically at both ends of the stream.
pub fn target_switch_epoch(epoch: u64, target_rev: u64) -> Option<u64> {
    match target_rev {
        0 => None,
        1 => Some(epoch),
        _ => epoch.checked_add(1).filter(|next| *next < u64::MAX),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Proof {
    pub session_epoch: u64,
    pub target_rev: u64,
    pub seq: u64,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    pub proof: Proof,
    pub sample_qpc_us: u64,
    pub config_rev: u32,
    pub is_keyframe: bool,
    pub payload: Vec<u8>,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Input {
    pub request_id: u64,
    pub lease_id: u64,
    pub proof: Proof,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Stage {
    Received = 1,
    Decoded,
    Presented,
    InputExecuted,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Message {
    Hello(Capabilities),
    Capabilities(Capabilities),
    AuthEpoch(u64),
    TargetSwitch { epoch: u64, target_rev: u64 },
    Frame(Frame),
    Ack { proof: Proof, stage: Stage },
    Input(Input),
    Revoke(u64),
    Heartbeat(u64),
}
fn put_proof(out: &mut Vec<u8>, p: Proof) {
    for n in [p.session_epoch, p.target_rev, p.seq] {
        out.extend(n.to_be_bytes())
    }
}
fn take<const N: usize>(src: &mut &[u8]) -> Result<[u8; N], Error> {
    let mut b = [0; N];
    src.read_exact(&mut b).map_err(|_| Error::Truncated)?;
    Ok(b)
}
fn byte(src: &mut &[u8]) -> Result<u8, Error> {
    Ok(take::<1>(src)?[0])
}
fn number(src: &mut &[u8]) -> Result<u64, Error> {
    Ok(u64::from_be_bytes(take(src)?))
}
fn proof(src: &mut &[u8]) -> Result<Proof, Error> {
    Ok(Proof {
        session_epoch: number(src)?,
        target_rev: number(src)?,
        seq: number(src)?,
    })
}

impl Message {
    pub fn encode(&self) -> Result<Vec<u8>, Error> {
        let mut out = vec![VERSION, 0, 0, 0, 0, 0, 0, 0];
        let kind = match self {
            Self::Hello(c) | Self::Capabilities(c) => {
                out.extend([c.major, c.minor]);
                out.extend(c.codecs.to_be_bytes());
                out.extend(c.max_frame.to_be_bytes());
                if matches!(self, Self::Hello(_)) {
                    1
                } else {
                    2
                }
            }
            Self::AuthEpoch(n) => {
                out.extend(n.to_be_bytes());
                3
            }
            Self::TargetSwitch { epoch, target_rev } => {
                out.extend(epoch.to_be_bytes());
                out.extend(target_rev.to_be_bytes());
                4
            }
            Self::Frame(f) => {
                if f.payload.len() > MAX_FRAME {
                    return Err(Error::TooLarge);
                }
                put_proof(&mut out, f.proof);
                out.extend(f.sample_qpc_us.to_be_bytes());
                out.extend(f.config_rev.to_be_bytes());
                out.push(f.is_keyframe.into());
                out.extend_from_slice(&f.payload);
                5
            }
            Self::Ack { proof, stage } => {
                put_proof(&mut out, *proof);
                out.push(*stage as u8);
                6
            }
            Self::Input(i) => {
                put_proof(&mut out, i.proof);
                out.extend(i.request_id.to_be_bytes());
                out.extend(i.lease_id.to_be_bytes());
                7
            }
            Self::Revoke(n) => {
                out.extend(n.to_be_bytes());
                8
            }
            Self::Heartbeat(n) => {
                out.extend(n.to_be_bytes());
                9
            }
        };
        out[1] = kind;
        let size = (out.len() - HEADER) as u32;
        out[4..8].copy_from_slice(&size.to_be_bytes());
        Ok(out)
    }
    pub fn decode(mut src: &[u8]) -> Result<Self, Error> {
        let [version, kind, flags, reserved] = take(&mut src)?;
        if version != VERSION {
            return Err(Error::Version);
        }
        if flags != 0 || reserved != 0 {
            return Err(Error::Unknown);
        }
        let size = u32::from_be_bytes(take(&mut src)?) as usize;
        let cap = if kind == 5 {
            MAX_FRAME + META
        } else {
            MAX_CONTROL
        };
        if size > cap {
            return Err(Error::TooLarge);
        }
        if size > src.len() {
            return Err(Error::Truncated);
        }
        if size != src.len() {
            return Err(Error::Invalid);
        }
        let msg = match kind {
            1 | 2 => {
                let c = Capabilities {
                    major: byte(&mut src)?,
                    minor: byte(&mut src)?,
                    codecs: u32::from_be_bytes(take(&mut src)?),
                    max_frame: u32::from_be_bytes(take(&mut src)?),
                };
                if kind == 1 {
                    Self::Hello(c)
                } else {
                    Self::Capabilities(c)
                }
            }
            3 => Self::AuthEpoch(number(&mut src)?),
            4 => Self::TargetSwitch {
                epoch: number(&mut src)?,
                target_rev: number(&mut src)?,
            },
            5 => {
                return Ok(Self::Frame(Frame {
                    proof: proof(&mut src)?,
                    sample_qpc_us: number(&mut src)?,
                    config_rev: u32::from_be_bytes(take(&mut src)?),
                    is_keyframe: match byte(&mut src)? {
                        0 => false,
                        1 => true,
                        _ => return Err(Error::Unknown),
                    },
                    payload: src.to_vec(),
                }))
            }
            6 => Self::Ack {
                proof: proof(&mut src)?,
                stage: match byte(&mut src)? {
                    1 => Stage::Received,
                    2 => Stage::Decoded,
                    3 => Stage::Presented,
                    4 => Stage::InputExecuted,
                    _ => return Err(Error::Unknown),
                },
            },
            7 => Self::Input(Input {
                proof: proof(&mut src)?,
                request_id: number(&mut src)?,
                lease_id: number(&mut src)?,
            }),
            8 => Self::Revoke(number(&mut src)?),
            9 => Self::Heartbeat(number(&mut src)?),
            _ => return Err(Error::Unknown),
        };
        if !src.is_empty() {
            return Err(Error::Unknown);
        }
        Ok(msg)
    }
}
