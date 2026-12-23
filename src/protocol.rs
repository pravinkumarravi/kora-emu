//! Length-prefixed, CRC32-checked wire protocol over QEMU chardev / virtio-serial.
//!
//! Frame header (14 bytes, little-endian):
//! - `0x00..0x04`: `magic` (`b"KEMF"`)
//! - `0x04`:       `version` (`1`)
//! - `0x05`:       `kind` (`1..=5`)
//! - `0x06..0x0A`: `payload_len: u32` (capped at [`MAX_FRAME_LEN`])
//! - `0x0A..0x0E`: `checksum: u32` (IEEE CRC32 over payload bytes)

use vm_isa::crc32;

use crate::error::FrameError;

/// Magic bytes `b"KEMF"`.
pub const FRAME_MAGIC: [u8; 4] = *b"KEMF";
/// Current wire protocol version.
pub const FRAME_VERSION: u8 = 1;
/// Fixed header size in bytes.
pub const FRAME_HEADER_SIZE: usize = 14;
/// Maximum allowed frame payload (4 MiB) to bound memory on malformed input.
pub const MAX_FRAME_LEN: usize = 4 * 1024 * 1024;

/// Messages exchanged between the host emulator and a QEMU guest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WireMessage {
    /// Upload a `.kpk` or `.kbc` payload to the guest.
    LoadBundle(Vec<u8>),
    /// Guest -> Host peripheral callback.
    HostAbiCall {
        host_id: u16,
        arg_i32: Option<i32>,
        arg_str: Option<String>,
    },
    /// Host -> Guest peripheral callback response.
    HostAbiReply {
        ok: bool,
        value_i32: Option<i32>,
        error: Option<String>,
    },
    /// Guest execution metrics summary.
    VmMetrics {
        insns: u64,
        peak_heap_bytes: u64,
        host_calls: u64,
        return_i32: Option<i32>,
    },
    /// Graceful session shutdown.
    Shutdown,
    /// Flatland/Scenic display stub command (kind `6`).
    DisplayCmd {
        op_kind: u8,
        a: u32,
        b: u32,
        c: u32,
        d: u32,
    },
    /// Reply to a [`Self::DisplayCmd`] (kind `7`).
    DisplayAck {
        ok: bool,
        present_count: u64,
        error: Option<String>,
    },
}

impl WireMessage {
    /// Encode this message into a framed byte buffer with CRC32 checksum.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut payload = Vec::new();
        let kind: u8 = match self {
            Self::LoadBundle(bytes) => {
                payload.extend_from_slice(bytes);
                1
            }
            Self::HostAbiCall {
                host_id,
                arg_i32,
                arg_str,
            } => {
                payload.extend_from_slice(&host_id.to_le_bytes());
                write_opt_i32(&mut payload, *arg_i32);
                write_opt_str(&mut payload, arg_str.as_deref());
                2
            }
            Self::HostAbiReply {
                ok,
                value_i32,
                error,
            } => {
                payload.push(u8::from(*ok));
                write_opt_i32(&mut payload, *value_i32);
                write_opt_str(&mut payload, error.as_deref());
                3
            }
            Self::VmMetrics {
                insns,
                peak_heap_bytes,
                host_calls,
                return_i32,
            } => {
                payload.extend_from_slice(&insns.to_le_bytes());
                payload.extend_from_slice(&peak_heap_bytes.to_le_bytes());
                payload.extend_from_slice(&host_calls.to_le_bytes());
                write_opt_i32(&mut payload, *return_i32);
                4
            }
            Self::Shutdown => 5,
            Self::DisplayCmd { op_kind, a, b, c, d } => {
                payload.push(*op_kind);
                payload.extend_from_slice(&a.to_le_bytes());
                payload.extend_from_slice(&b.to_le_bytes());
                payload.extend_from_slice(&c.to_le_bytes());
                payload.extend_from_slice(&d.to_le_bytes());
                6
            }
            Self::DisplayAck {
                ok,
                present_count,
                error,
            } => {
                payload.push(u8::from(*ok));
                payload.extend_from_slice(&present_count.to_le_bytes());
                write_opt_str(&mut payload, error.as_deref());
                7
            }
        };

        let mut out = Vec::with_capacity(FRAME_HEADER_SIZE + payload.len());
        out.extend_from_slice(&FRAME_MAGIC);
        out.push(FRAME_VERSION);
        out.push(kind);
        out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        out.extend_from_slice(&crc32(&payload).to_le_bytes());
        out.extend_from_slice(&payload);
        out
    }

    /// Decode a single frame from `bytes` without panicking.
    /// Returns `(message, bytes_consumed)`.
    pub fn decode(bytes: &[u8]) -> Result<(Self, usize), FrameError> {
        if bytes.len() < FRAME_HEADER_SIZE {
            return Err(FrameError::TruncatedHeader);
        }
        if bytes[0..4] != FRAME_MAGIC {
            return Err(FrameError::BadMagic);
        }
        let version = bytes[4];
        if version != FRAME_VERSION {
            return Err(FrameError::UnsupportedVersion(version));
        }
        let kind = bytes[5];
        let len_u32 = u32::from_le_bytes([bytes[6], bytes[7], bytes[8], bytes[9]]);
        if len_u32 as usize > MAX_FRAME_LEN {
            return Err(FrameError::LengthTooLarge(len_u32));
        }
        let total = FRAME_HEADER_SIZE
            .checked_add(len_u32 as usize)
            .ok_or(FrameError::TruncatedPayload)?;
        if total > bytes.len() {
            return Err(FrameError::TruncatedPayload);
        }
        let expected_crc = u32::from_le_bytes([bytes[10], bytes[11], bytes[12], bytes[13]]);
        let payload = &bytes[FRAME_HEADER_SIZE..total];
        let actual_crc = crc32(payload);
        if expected_crc != actual_crc {
            return Err(FrameError::ChecksumMismatch {
                expected: expected_crc,
                actual: actual_crc,
            });
        }

        let mut cur = 0usize;
        let msg = match kind {
            1 => Self::LoadBundle(payload.to_vec()),
            2 => {
                let host_id = read_u16(payload, &mut cur)?;
                let arg_i32 = read_opt_i32(payload, &mut cur)?;
                let arg_str = read_opt_str(payload, &mut cur)?;
                Self::HostAbiCall {
                    host_id,
                    arg_i32,
                    arg_str,
                }
            }
            3 => {
                let ok = read_u8(payload, &mut cur)? != 0;
                let value_i32 = read_opt_i32(payload, &mut cur)?;
                let error = read_opt_str(payload, &mut cur)?;
                Self::HostAbiReply {
                    ok,
                    value_i32,
                    error,
                }
            }
            4 => {
                let insns = read_u64(payload, &mut cur)?;
                let peak_heap_bytes = read_u64(payload, &mut cur)?;
                let host_calls = read_u64(payload, &mut cur)?;
                let return_i32 = read_opt_i32(payload, &mut cur)?;
                Self::VmMetrics {
                    insns,
                    peak_heap_bytes,
                    host_calls,
                    return_i32,
                }
            }
            5 => Self::Shutdown,
            6 => {
                let op_kind = read_u8(payload, &mut cur)?;
                let a = read_u32(payload, &mut cur)?;
                let b = read_u32(payload, &mut cur)?;
                let c = read_u32(payload, &mut cur)?;
                let d = read_u32(payload, &mut cur)?;
                Self::DisplayCmd { op_kind, a, b, c, d }
            }
            7 => {
                let ok = read_u8(payload, &mut cur)? != 0;
                let present_count = read_u64(payload, &mut cur)?;
                let error = read_opt_str(payload, &mut cur)?;
                Self::DisplayAck {
                    ok,
                    present_count,
                    error,
                }
            }
            other => return Err(FrameError::UnknownKind(other)),
        };

        Ok((msg, total))
    }
}

fn write_opt_i32(out: &mut Vec<u8>, v: Option<i32>) {
    match v {
        Some(n) => {
            out.push(1);
            out.extend_from_slice(&n.to_le_bytes());
        }
        None => out.push(0),
    }
}

fn write_opt_str(out: &mut Vec<u8>, s: Option<&str>) {
    match s {
        Some(text) => {
            out.push(1);
            out.extend_from_slice(&(text.len() as u32).to_le_bytes());
            out.extend_from_slice(text.as_bytes());
        }
        None => out.push(0),
    }
}

fn read_u8(data: &[u8], cur: &mut usize) -> Result<u8, FrameError> {
    let b = *data.get(*cur).ok_or(FrameError::TruncatedPayload)?;
    *cur += 1;
    Ok(b)
}

fn read_u16(data: &[u8], cur: &mut usize) -> Result<u16, FrameError> {
    let end = cur.checked_add(2).ok_or(FrameError::TruncatedPayload)?;
    let s = data.get(*cur..end).ok_or(FrameError::TruncatedPayload)?;
    *cur = end;
    Ok(u16::from_le_bytes([s[0], s[1]]))
}

fn read_u32(data: &[u8], cur: &mut usize) -> Result<u32, FrameError> {
    let end = cur.checked_add(4).ok_or(FrameError::TruncatedPayload)?;
    let s = data.get(*cur..end).ok_or(FrameError::TruncatedPayload)?;
    *cur = end;
    Ok(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

fn read_u64(data: &[u8], cur: &mut usize) -> Result<u64, FrameError> {
    let end = cur.checked_add(8).ok_or(FrameError::TruncatedPayload)?;
    let s = data.get(*cur..end).ok_or(FrameError::TruncatedPayload)?;
    *cur = end;
    Ok(u64::from_le_bytes([
        s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7],
    ]))
}

fn read_opt_i32(data: &[u8], cur: &mut usize) -> Result<Option<i32>, FrameError> {
    if read_u8(data, cur)? == 0 {
        Ok(None)
    } else {
        Ok(Some(read_u32(data, cur)? as i32))
    }
}

fn read_opt_str(data: &[u8], cur: &mut usize) -> Result<Option<String>, FrameError> {
    if read_u8(data, cur)? == 0 {
        Ok(None)
    } else {
        let len = read_u32(data, cur)? as usize;
        let end = cur.checked_add(len).ok_or(FrameError::TruncatedPayload)?;
        let s = data.get(*cur..end).ok_or(FrameError::TruncatedPayload)?;
        let text = core::str::from_utf8(s).map_err(|_| FrameError::InvalidUtf8)?;
        *cur = end;
        Ok(Some(text.to_string()))
    }
}
