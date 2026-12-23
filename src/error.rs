//! Explicit typed errors for `kora-emu-core`. Never panics on untrusted input.

use std::fmt;

use crate::display::DisplayError;
use vm_core::Trap;
use vm_isa::{KbcError, KpkError, VerifyError};

/// Top-level emulator error type.
#[derive(Debug)]
pub enum EmuError {
    Io(std::io::Error),
    Frame(FrameError),
    Qemu(QemuError),
    Display(DisplayError),
    Scenario(String),
    Trace(String),
    Kbc(KbcError),
    Kpk(KpkError),
    Verify(VerifyError),
    Trap(Trap),
    InvalidArg(String),
}

impl From<std::io::Error> for EmuError {
    fn from(e: std::io::Error) -> Self {
        Self::Io(e)
    }
}
impl From<FrameError> for EmuError {
    fn from(e: FrameError) -> Self {
        Self::Frame(e)
    }
}
impl From<QemuError> for EmuError {
    fn from(e: QemuError) -> Self {
        Self::Qemu(e)
    }
}
impl From<DisplayError> for EmuError {
    fn from(e: DisplayError) -> Self {
        Self::Display(e)
    }
}
impl From<KbcError> for EmuError {
    fn from(e: KbcError) -> Self {
        Self::Kbc(e)
    }
}
impl From<KpkError> for EmuError {
    fn from(e: KpkError) -> Self {
        Self::Kpk(e)
    }
}
impl From<VerifyError> for EmuError {
    fn from(e: VerifyError) -> Self {
        Self::Verify(e)
    }
}
impl From<Trap> for EmuError {
    fn from(e: Trap) -> Self {
        Self::Trap(e)
    }
}

impl fmt::Display for EmuError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(e) => write!(f, "io error: {e}"),
            Self::Frame(e) => write!(f, "wire frame error: {e}"),
            Self::Qemu(e) => write!(f, "qemu error: {e}"),
            Self::Display(e) => write!(f, "display error: {e}"),
            Self::Scenario(m) => write!(f, "scenario error: {m}"),
            Self::Trace(m) => write!(f, "trace error: {m}"),
            Self::Kbc(e) => write!(f, ".kbc error: {e}"),
            Self::Kpk(e) => write!(f, ".kpk error: {e}"),
            Self::Verify(e) => write!(f, "verify error: {e}"),
            Self::Trap(e) => write!(f, "vm trap: {e}"),
            Self::InvalidArg(m) => write!(f, "{m}"),
        }
    }
}

impl std::error::Error for EmuError {}

/// Errors produced when decoding framed chardev/virtio-serial messages.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameError {
    TruncatedHeader,
    BadMagic,
    UnsupportedVersion(u8),
    UnknownKind(u8),
    LengthTooLarge(u32),
    TruncatedPayload,
    ChecksumMismatch { expected: u32, actual: u32 },
    InvalidUtf8,
}

impl fmt::Display for FrameError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TruncatedHeader => write!(f, "truncated frame header"),
            Self::BadMagic => write!(f, "invalid frame magic, expected KEMF"),
            Self::UnsupportedVersion(v) => write!(f, "unsupported frame version {v}"),
            Self::UnknownKind(k) => write!(f, "unknown frame kind {k}"),
            Self::LengthTooLarge(l) => write!(f, "frame payload length {l} exceeds limit"),
            Self::TruncatedPayload => write!(f, "truncated frame payload"),
            Self::ChecksumMismatch { expected, actual } => {
                write!(f, "frame CRC32 mismatch: expected 0x{expected:08x}, got 0x{actual:08x}")
            }
            Self::InvalidUtf8 => write!(f, "invalid UTF-8 in frame string"),
        }
    }
}

impl std::error::Error for FrameError {}

/// Errors produced by QEMU process management or transport operations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QemuError {
    NotFound(String),
    SpawnFailed(String),
    Timeout { timeout_ms: u64 },
    UnexpectedEof,
    FaultInjected(&'static str),
}

impl fmt::Display for QemuError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound(b) => write!(f, "QEMU binary not found: {b}"),
            Self::SpawnFailed(m) => write!(f, "failed to spawn QEMU: {m}"),
            Self::Timeout { timeout_ms } => write!(f, "QEMU transport timed out after {timeout_ms}ms"),
            Self::UnexpectedEof => write!(f, "unexpected EOF on QEMU transport"),
            Self::FaultInjected(kind) => write!(f, "injected transport fault: {kind}"),
        }
    }
}

impl std::error::Error for QemuError {}
