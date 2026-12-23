//! QEMU backend abstraction: `QemuProcess` and deterministic `MockQemuTransport`.

use std::collections::VecDeque;
use std::process::{Child, Command, Stdio};

use crate::error::{EmuError, QemuError};
use crate::protocol::WireMessage;

/// Target QEMU machine architecture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QemuArch {
    X86_64,
    Aarch64,
    Riscv64,
}

impl QemuArch {
    #[must_use]
    pub const fn binary_name(self) -> &'static str {
        match self {
            Self::X86_64 => "qemu-system-x86_64",
            Self::Aarch64 => "qemu-system-aarch64",
            Self::Riscv64 => "qemu-system-riscv64",
        }
    }

    #[must_use]
    pub const fn default_machine(self) -> &'static str {
        match self {
            Self::X86_64 => "q35",
            Self::Aarch64 => "virt",
            Self::Riscv64 => "virt",
        }
    }
}

/// Configuration for spawning a QEMU guest process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QemuConfig {
    pub bin: String,
    pub machine: String,
    pub memory_mb: u32,
    pub nographic: bool,
    pub chardev_spec: Option<String>,
    pub timeout_ms: u64,
}

impl QemuConfig {
    #[must_use]
    pub fn for_arch(arch: QemuArch) -> Self {
        Self {
            bin: arch.binary_name().to_string(),
            machine: arch.default_machine().to_string(),
            memory_mb: 128,
            nographic: true,
            chardev_spec: None,
            timeout_ms: 5_000,
        }
    }
}

/// Abstract bidirectional framed transport to a QEMU guest or mock.
pub trait QemuBackend {
    fn send(&mut self, msg: &WireMessage) -> Result<(), EmuError>;
    fn recv(&mut self) -> Result<WireMessage, EmuError>;
    fn shutdown(&mut self) -> Result<(), EmuError>;
}

/// Real QEMU process wrapper with dry-run CLI construction and graceful teardown.
#[derive(Debug)]
pub struct QemuProcess {
    pub config: QemuConfig,
    child: Option<Child>,
}

impl QemuProcess {
    #[must_use]
    pub fn new(config: QemuConfig) -> Self {
        Self {
            config,
            child: None,
        }
    }

    /// Construct QEMU CLI arguments without spawning (safe for dry-run tests).
    #[must_use]
    pub fn build_args(&self) -> Vec<String> {
        let mut args = vec![
            "-machine".to_string(),
            self.config.machine.clone(),
            "-m".to_string(),
            format!("{}M", self.config.memory_mb),
        ];
        if self.config.nographic {
            args.push("-nographic".to_string());
        }
        if let Some(cd) = &self.config.chardev_spec {
            args.push("-chardev".to_string());
            args.push(cd.clone());
        }
        args
    }

    /// Spawn the configured QEMU binary with piped stdin/stdout/stderr.
    pub fn spawn(&mut self) -> Result<(), EmuError> {
        let args = self.build_args();
        let child = Command::new(&self.config.bin)
            .args(&args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| QemuError::SpawnFailed(format!("{}: {e}", self.config.bin)))?;
        self.child = Some(child);
        Ok(())
    }

    /// Locate a QEMU binary checking `KORA_EMU_QEMU_BIN`, `PATH`, and standard
    /// Windows install paths (`C:\Program Files\qemu\<bin>.exe`).
    #[must_use]
    pub fn find_binary(arch: QemuArch) -> Option<String> {
        if let Ok(env_bin) = std::env::var("KORA_EMU_QEMU_BIN")
            && !env_bin.trim().is_empty()
            && std::path::Path::new(&env_bin).exists()
        {
            return Some(env_bin);
        }
        let name = arch.binary_name();
        if Self::probe_version(name).is_ok() {
            return Some(name.to_string());
        }
        #[cfg(target_os = "windows")]
        {
            let win_path = format!(r"C:\Program Files\qemu\{name}.exe");
            if std::path::Path::new(&win_path).exists() {
                return Some(win_path);
            }
        }
        None
    }

    /// Construct QEMU CLI arguments for a native GUI window (`-display sdl` or `-display gtk`).
    #[must_use]
    pub fn build_gui_args(&self, display: &str) -> Vec<String> {
        let mut args = vec![
            "-machine".to_string(),
            self.config.machine.clone(),
            "-m".to_string(),
            format!("{}M", self.config.memory_mb),
            "-display".to_string(),
            display.to_string(),
        ];
        if let Some(cd) = &self.config.chardev_spec {
            args.push("-chardev".to_string());
            args.push(cd.clone());
        }
        args
    }

    /// Query `--version` from a QEMU binary path.
    pub fn probe_version(bin: &str) -> Result<String, QemuError> {
        let out = Command::new(bin)
            .arg("--version")
            .output()
            .map_err(|_| QemuError::NotFound(bin.to_string()))?;
        let text = String::from_utf8_lossy(&out.stdout);
        let first_line = text.lines().next().unwrap_or("unknown").trim().to_string();
        Ok(first_line)
    }

    /// Gracefully stop the running QEMU child process if active.
    pub fn terminate(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl Drop for QemuProcess {
    fn drop(&mut self) {
        self.terminate();
    }
}

/// Deterministic in-memory framed transport for offline testing when QEMU is absent.
#[derive(Debug, Default)]
pub struct MockQemuTransport {
    pub sent_frames: Vec<Vec<u8>>,
    pub inbox_frames: VecDeque<Vec<u8>>,
    pub force_timeout: bool,
    pub shutdown_called: bool,
}

impl MockQemuTransport {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Enqueue a valid wire message to be returned by the next [`Self::recv`].
    pub fn push_incoming(&mut self, msg: &WireMessage) {
        self.inbox_frames.push_back(msg.encode());
    }

    /// Enqueue raw (possibly malformed/truncated) bytes for fault testing.
    pub fn push_raw_incoming(&mut self, raw: Vec<u8>) {
        self.inbox_frames.push_back(raw);
    }
}

impl QemuBackend for MockQemuTransport {
    fn send(&mut self, msg: &WireMessage) -> Result<(), EmuError> {
        if self.force_timeout {
            return Err(QemuError::Timeout { timeout_ms: 0 }.into());
        }
        self.sent_frames.push(msg.encode());
        Ok(())
    }

    fn recv(&mut self) -> Result<WireMessage, EmuError> {
        if self.force_timeout {
            return Err(QemuError::Timeout { timeout_ms: 0 }.into());
        }
        let raw = self.inbox_frames.pop_front().ok_or(QemuError::UnexpectedEof)?;
        let (msg, _) = WireMessage::decode(&raw)?;
        Ok(msg)
    }

    fn shutdown(&mut self) -> Result<(), EmuError> {
        self.shutdown_called = true;
        Ok(())
    }
}
