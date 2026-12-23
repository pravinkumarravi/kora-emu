//! `kora-emu-core`: QEMU-backed KoraVM emulator library.

#![forbid(unsafe_code)]

pub mod backend;
pub mod display;
pub mod error;
pub mod hardware;
pub mod protocol;
pub mod runner;
pub mod scenario;
pub mod zircon;

pub use backend::{MockQemuTransport, QemuArch, QemuBackend, QemuConfig, QemuProcess};
pub use display::{
    BufferCollectionStub, DisplayCompositorStub, DisplayError, DisplayHandleId, FlatlandOp,
    MAX_DISPLAY_DIM, PixelFormat, TRACE_DISPLAY_ID, VmoStub,
};
pub use error::{EmuError, FrameError, QemuError};
pub use hardware::{EmulatorHost, FaultMode, Framebuffer, TraceEvent};
pub use protocol::{FRAME_HEADER_SIZE, FRAME_MAGIC, FRAME_VERSION, MAX_FRAME_LEN, WireMessage};
pub use runner::{ExecTier, RunReport, execute_module, load_module};
pub use scenario::{ScenarioStep, apply_setup, parse_scenario, verify_assertions};
pub use zircon::{ZirconCaps, ZirconChannelAdapter};
