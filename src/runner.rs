//! Loads `.kpk` / `.kbc` workloads and executes them on KoraVM with `EmulatorHost`.

use std::time::Instant;

use vm_core::{Heap, HeapLimits, Value};
use vm_interp::Interpreter;
use vm_isa::{KbcModule, KpkBundle, read_kbc, verify_module};
use vm_jit::TierEngine;

use crate::error::EmuError;
use crate::hardware::EmulatorHost;

/// Execution tier mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExecTier {
    Interp,
    Auto,
}

/// Summary report returned after running a workload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunReport {
    pub return_value: String,
    pub insns: u64,
    pub host_calls: u64,
    pub peak_heap_bytes: usize,
    pub elapsed_us: u64,
    pub logs: Vec<String>,
}

impl RunReport {
    /// Format as compact JSON without external serde dependency.
    #[must_use]
    pub fn to_json(&self) -> String {
        let logs_json: Vec<String> = self
            .logs
            .iter()
            .map(|l| format!("\"{}\"", l.replace('\\', "\\\\").replace('"', "\\\"")))
            .collect();
        format!(
            "{{\n  \"return_value\": \"{}\",\n  \"insns\": {},\n  \"host_calls\": {},\n  \"peak_heap_bytes\": {},\n  \"elapsed_us\": {},\n  \"logs\": [{}]\n}}",
            self.return_value,
            self.insns,
            self.host_calls,
            self.peak_heap_bytes,
            self.elapsed_us,
            logs_json.join(", ")
        )
    }
}

/// Parse and statically verify a `.kpk` or `.kbc` byte buffer.
pub fn load_module(bytes: &[u8]) -> Result<KbcModule, EmuError> {
    let kbc_bytes = if bytes.starts_with(b"KPK\0") {
        let bundle = KpkBundle::read_kpk(bytes, true)?;
        bundle.bytecode
    } else {
        bytes.to_vec()
    };
    let module = read_kbc(&kbc_bytes)?;
    verify_module(&module)?;
    Ok(module)
}

/// Execute a verified [`KbcModule`] using `host` on the requested [`ExecTier`].
pub fn execute_module(
    module: &KbcModule,
    tier: ExecTier,
    limits: HeapLimits,
    host: &mut EmulatorHost,
) -> Result<(Value, RunReport), EmuError> {
    let mut interp = Interpreter::new(Heap::new(limits));
    let t0 = Instant::now();
    let val = match tier {
        ExecTier::Interp => interp.run_entry(module, host)?,
        ExecTier::Auto => {
            let mut engine = TierEngine::new(1);
            engine.compile_all(module);
            engine.run_entry(module, &mut interp, host)?
        }
    };
    let elapsed_us = t0.elapsed().as_micros() as u64;

    let report = RunReport {
        return_value: format!("{val:?}"),
        insns: interp.instructions_executed,
        host_calls: host.calls,
        peak_heap_bytes: interp.heap.peak_bytes(),
        elapsed_us,
        logs: host.stdout_log.clone(),
    };
    Ok((val, report))
}
