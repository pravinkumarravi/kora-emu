#![forbid(unsafe_code)]

use std::env;
use std::fs;
use std::process::ExitCode;

use kora_emu_core::{
    EmuError, EmulatorHost, ExecTier, QemuArch, QemuProcess, apply_setup, execute_module,
    load_module, parse_scenario, verify_assertions,
};
use vm_core::HeapLimits;

fn main() -> ExitCode {
    let args: Vec<String> = env::args().collect();
    let cmd = args.get(1).map(String::as_str).unwrap_or("help");

    let res = match cmd {
        "doctor" => cmd_doctor(),
        "run" => cmd_run(&args[2..]),
        "record" => cmd_record(&args[2..]),
        "replay" => cmd_replay(&args[2..]),
        _ => {
            print_usage();
            return ExitCode::SUCCESS;
        }
    };

    match res {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}

fn print_usage() {
    println!(
        "kora-emu-cli v0.1.0 — QEMU-backed KoraVM emulator\n\
         \n\
         USAGE:\n\
         \tkora-emu-cli doctor\n\
         \tkora-emu-cli run <bundle.kpk|prog.kbc> [--tier interp|auto] [--allow-display] [--script <scenario.txt>] [--ppm <out.ppm>] [--json-report <report.json>]\n\
         \tkora-emu-cli record <bundle.kpk|prog.kbc> [--allow-display] -o <trace.ktrace>\n\
         \tkora-emu-cli replay <trace.ktrace>"
    );
}

fn cmd_doctor() -> Result<(), EmuError> {
    println!("kora-emu doctor:");
    for arch in [QemuArch::X86_64, QemuArch::Aarch64, QemuArch::Riscv64] {
        let bin = arch.binary_name();
        match QemuProcess::find_binary(arch) {
            Some(found) => {
                let ver = QemuProcess::probe_version(&found).unwrap_or_else(|_| "unknown".into());
                println!(
                    "  [OK] {found}: {ver} (default machine: {})",
                    arch.default_machine()
                );
            }
            None => println!("  [--] {bin}: not found in PATH or C:\\Program Files\\qemu (MockQemuTransport available)"),
        }
    }
    println!(
        "  host_abi: PRINT_INT={}, LOG={}, GPIO_WRITE={}, GPIO_READ={}, SENSOR_TEMP_C={}",
        vm_isa::HOST_PRINT_INT,
        vm_isa::HOST_LOG,
        vm_isa::HOST_GPIO_WRITE,
        vm_isa::HOST_GPIO_READ,
        vm_isa::HOST_SENSOR_TEMP_C,
    );
    Ok(())
}

fn cmd_run(args: &[String]) -> Result<(), EmuError> {
    let mut input: Option<&str> = None;
    let mut tier = ExecTier::Interp;
    let mut allow_display = false;
    let mut script_path: Option<&str> = None;
    let mut ppm_path: Option<&str> = None;
    let mut report_path: Option<&str> = None;

    let mut i = 0usize;
    while i < args.len() {
        match args[i].as_str() {
            "--allow-display" => {
                allow_display = true;
                i += 1;
            }
            "--tier" => {
                let v = args
                    .get(i + 1)
                    .ok_or_else(|| EmuError::InvalidArg("missing value for --tier".into()))?;
                tier = match v.as_str() {
                    "interp" => ExecTier::Interp,
                    "auto" => ExecTier::Auto,
                    other => {
                        return Err(EmuError::InvalidArg(format!("invalid --tier '{other}'")));
                    }
                };
                i += 2;
            }
            "--script" => {
                script_path = args.get(i + 1).map(String::as_str);
                i += 2;
            }
            "--ppm" => {
                ppm_path = args.get(i + 1).map(String::as_str);
                i += 2;
            }
            "--json-report" => {
                report_path = args.get(i + 1).map(String::as_str);
                i += 2;
            }
            other if !other.starts_with('-') && input.is_none() => {
                input = Some(other);
                i += 1;
            }
            other => {
                return Err(EmuError::InvalidArg(format!("unexpected arg '{other}'")));
            }
        }
    }

    let path = input.ok_or_else(|| EmuError::InvalidArg("missing input .kpk/.kbc".into()))?;
    let bytes = fs::read(path)?;
    let module = load_module(&bytes)?;

    let mut host = EmulatorHost::new();
    host.allow_display = allow_display;
    let steps = match script_path {
        Some(sp) => {
            let text = fs::read_to_string(sp)?;
            let parsed = parse_scenario(&text)?;
            apply_setup(&parsed, &mut host);
            Some(parsed)
        }
        None => None,
    };

    let (_val, report) = execute_module(&module, tier, HeapLimits::IOT_DEFAULT, &mut host)?;
    for line in &host.stdout_log {
        println!("{line}");
    }

    if let Some(parsed) = &steps {
        verify_assertions(parsed, &host)?;
    }
    if let Some(ppm) = ppm_path {
        fs::write(ppm, host.framebuffer.to_ppm())?;
    }
    if let Some(rp) = report_path {
        fs::write(rp, report.to_json())?;
    }
    println!(
        "return={} insns={} host_calls={} peak_heap={}B time={}us",
        report.return_value,
        report.insns,
        report.host_calls,
        report.peak_heap_bytes,
        report.elapsed_us
    );
    Ok(())
}

fn cmd_record(args: &[String]) -> Result<(), EmuError> {
    let mut input: Option<&str> = None;
    let mut out_path: Option<&str> = None;
    let mut allow_display = false;
    let mut i = 0usize;
    while i < args.len() {
        match args[i].as_str() {
            "--allow-display" => {
                allow_display = true;
                i += 1;
            }
            "-o" => {
                out_path = args.get(i + 1).map(String::as_str);
                i += 2;
            }
            other if !other.starts_with('-') && input.is_none() => {
                input = Some(other);
                i += 1;
            }
            other => return Err(EmuError::InvalidArg(format!("unexpected arg '{other}'"))),
        }
    }
    let inp = input.ok_or_else(|| {
        EmuError::InvalidArg(
            "usage: kora-emu-cli record <bundle.kpk|prog.kbc> [--allow-display] -o <trace.ktrace>"
                .into(),
        )
    })?;
    let out = out_path.ok_or_else(|| EmuError::InvalidArg("missing -o <trace.ktrace>".into()))?;
    let bytes = fs::read(inp)?;
    let module = load_module(&bytes)?;
    let mut host = EmulatorHost::new();
    host.allow_display = allow_display;
    let _ = execute_module(&module, ExecTier::Interp, HeapLimits::IOT_DEFAULT, &mut host);
    let trace_bytes = host.encode_trace();
    fs::write(out, &trace_bytes)?;
    println!(
        "recorded {} event(s) ({}B) -> {out}",
        host.trace.len(),
        trace_bytes.len(),
    );
    Ok(())
}

fn cmd_replay(args: &[String]) -> Result<(), EmuError> {
    let path = args
        .first()
        .ok_or_else(|| EmuError::InvalidArg("usage: kora-emu-cli replay <trace.ktrace>".into()))?;
    let bytes = fs::read(path)?;
    let events = EmulatorHost::decode_trace(&bytes)?;
    println!("replayed {} event(s) from {path}:", events.len());
    for (i, ev) in events.iter().enumerate() {
        println!(
            "  #{i}: host_id={} arg_i32={:?} arg_str={:?} result_i32={:?}",
            ev.host_id, ev.arg_i32, ev.arg_str, ev.result_i32
        );
    }
    Ok(())
}
