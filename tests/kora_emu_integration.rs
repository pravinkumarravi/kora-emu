use kora_emu_core::{
    EmuError, EmulatorHost, ExecTier, FaultMode, FrameError, MockQemuTransport, QemuArch,
    QemuBackend, QemuConfig, QemuError, QemuProcess, WireMessage, apply_setup, execute_module,
    load_module, parse_scenario, verify_assertions,
};
use vm_core::{Heap, HeapLimits, HostCapability, Trap, Value};
use vm_isa::{
    HOST_GPIO_READ, HOST_GPIO_WRITE, HOST_LOG, HOST_PRINT_INT, HOST_SENSOR_TEMP_C, KpkBundle,
    assemble, verify_module, write_kbc,
};

#[test]
fn wire_protocol_roundtrip_and_malformed_rejection() {
    let samples = [
        WireMessage::LoadBundle(vec![1, 2, 3, 4, 5]),
        WireMessage::HostAbiCall {
            host_id: HOST_LOG,
            arg_i32: None,
            arg_str: Some("hello qemu".into()),
        },
        WireMessage::HostAbiReply {
            ok: true,
            value_i32: Some(42),
            error: None,
        },
        WireMessage::VmMetrics {
            insns: 100,
            peak_heap_bytes: 64,
            host_calls: 2,
            return_i32: Some(0),
        },
        WireMessage::Shutdown,
    ];
    for msg in &samples {
        let enc = msg.encode();
        let (dec, consumed) = WireMessage::decode(&enc).expect("decode valid frame");
        assert_eq!(consumed, enc.len());
        assert_eq!(&dec, msg);
    }

    assert_eq!(WireMessage::decode(&[]), Err(FrameError::TruncatedHeader));
    let mut bad_magic = WireMessage::Shutdown.encode();
    bad_magic[0] = b'X';
    assert_eq!(WireMessage::decode(&bad_magic), Err(FrameError::BadMagic));

    let mut bad_len = WireMessage::Shutdown.encode();
    bad_len[6..10].copy_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
    assert_eq!(
        WireMessage::decode(&bad_len),
        Err(FrameError::LengthTooLarge(0xFFFF_FFFF))
    );

    let mut bad_crc = WireMessage::HostAbiReply {
        ok: true,
        value_i32: Some(7),
        error: None,
    }
    .encode();
    let last = bad_crc.len() - 1;
    bad_crc[last] ^= 0xFF;
    assert!(matches!(
        WireMessage::decode(&bad_crc),
        Err(FrameError::ChecksumMismatch { .. })
    ));
}

#[test]
fn mock_qemu_transport_and_dry_run_args() {
    let mut cfg = QemuConfig::for_arch(QemuArch::Aarch64);
    cfg.chardev_spec = Some("socket,id=kora,host=127.0.0.1,port=4444,server=on,wait=off".into());
    let proc = QemuProcess::new(cfg);
    let args = proc.build_args();
    assert!(args.contains(&"-machine".to_string()));
    assert!(args.contains(&"virt".to_string()));
    assert!(args.contains(&"-nographic".to_string()));
    assert!(args.contains(&"-chardev".to_string()));

    let mut mock = MockQemuTransport::new();
    let call = WireMessage::HostAbiCall {
        host_id: HOST_PRINT_INT,
        arg_i32: Some(99),
        arg_str: None,
    };
    mock.send(&call).expect("mock send");
    mock.push_incoming(&WireMessage::HostAbiReply {
        ok: true,
        value_i32: Some(99),
        error: None,
    });
    assert!(matches!(mock.recv(), Ok(WireMessage::HostAbiReply { ok: true, value_i32: Some(99), .. })));
    // Empty inbox -> UnexpectedEof.
    assert!(matches!(
        mock.recv(),
        Err(EmuError::Qemu(QemuError::UnexpectedEof))
    ));
    // Forced timeout.
    mock.force_timeout = true;
    assert!(matches!(
        mock.send(&WireMessage::Shutdown),
        Err(EmuError::Qemu(QemuError::Timeout { .. }))
    ));
    mock.shutdown().expect("mock shutdown");
    assert!(mock.shutdown_called);
}

#[test]
fn emulator_host_peripherals_ppm_and_faults() {
    let mut host = EmulatorHost::new();
    let mut heap = Heap::new(HeapLimits::IOT_DEFAULT);
    let msg_ref = heap.alloc_string("temp check").unwrap();

    host.invoke_host_with_heap(&heap, HOST_LOG, &[Value::Obj(msg_ref)])
        .unwrap();
    host.invoke_host(HOST_PRINT_INT, &[Value::I32(42)]).unwrap();
    host.push_temp_c(31);
    assert_eq!(host.invoke_host(HOST_SENSOR_TEMP_C, &[]).unwrap(), Value::I32(31));
    host.invoke_host(HOST_GPIO_WRITE, &[Value::I32(3), Value::I32(1)])
        .unwrap();
    assert_eq!(
        host.invoke_host(HOST_GPIO_READ, &[Value::I32(3)]).unwrap(),
        Value::I32(1)
    );
    assert_eq!(host.gpio_history, vec![(3, 1)]);
    assert_eq!(host.stdout_log, vec!["temp check", "42"]);

    let ppm = host.framebuffer.to_ppm();
    assert!(ppm.starts_with(b"P6\n16 16\n255\n"));

    // Fault injection.
    host.fault = FaultMode::ForceHostInvalidArguments;
    assert_eq!(
        host.invoke_host(HOST_PRINT_INT, &[Value::I32(1)]),
        Err(Trap::HostInvalidArguments)
    );
    host.fault = FaultMode::ForceOom;
    assert!(matches!(
        host.invoke_host(HOST_PRINT_INT, &[Value::I32(1)]),
        Err(Trap::Heap(_))
    ));
}

#[test]
fn dual_tier_execution_scenario_and_trace_roundtrip() {
    let src = r#"
.entry @main
.method @main regs=4 flags=0 () -> I
    const-str v0, "Hello from emulator!"
    invoke-host (v0), #1
    invoke-host (), #4
    move-result v1
    invoke-host (v1), #0
    const/4 v2, 5
    const/4 v3, 1
    invoke-host (v2, v3), #2
    ret v1
.end
"#;
    let m = assemble(src).unwrap();
    verify_module(&m).unwrap();
    let kbc = write_kbc(&m).unwrap();
    let bundle = KpkBundle {
        manifest: String::from("id=emu.demo\nentry=@main\n"),
        bytecode: kbc,
        profile: None,
        aot: None,
        debug: None,
    };
    let kpk = bundle.write_kpk().unwrap();
    let loaded = load_module(&kpk).unwrap();

    let script = "\
        set_sensor 28\n\
        assert_log_contains Hello from emulator!\n\
        assert_log_contains 28\n\
        assert_gpio 5 1\n";
    let steps = parse_scenario(script).unwrap();

    let mut host_i = EmulatorHost::new();
    apply_setup(&steps, &mut host_i);
    let (val_i, rep_i) =
        execute_module(&loaded, ExecTier::Interp, HeapLimits::IOT_DEFAULT, &mut host_i).unwrap();
    verify_assertions(&steps, &host_i).unwrap();

    let mut host_a = EmulatorHost::new();
    apply_setup(&steps, &mut host_a);
    let (val_a, rep_a) =
        execute_module(&loaded, ExecTier::Auto, HeapLimits::IOT_DEFAULT, &mut host_a).unwrap();
    verify_assertions(&steps, &host_a).unwrap();

    assert_eq!(val_i, Value::I32(28));
    assert_eq!(val_a, Value::I32(28));
    assert_eq!(rep_i.logs, rep_a.logs);
    assert_eq!(rep_i.host_calls, rep_a.host_calls);

    // .ktrace record & decode round-trip.
    let trace_bytes = host_i.encode_trace();
    let decoded_trace = EmulatorHost::decode_trace(&trace_bytes).unwrap();
    assert_eq!(decoded_trace, host_i.trace);
}

#[test]
fn zircon_channel_enforces_least_privilege_capabilities() {
    use kora_emu_core::{ZirconCaps, ZirconChannelAdapter};

    let mut mock = MockQemuTransport::new();
    mock.push_incoming(&WireMessage::HostAbiCall {
        host_id: HOST_LOG,
        arg_i32: None,
        arg_str: Some("Hello World!".into()),
    });
    mock.push_incoming(&WireMessage::HostAbiCall {
        host_id: HOST_PRINT_INT,
        arg_i32: Some(0),
        arg_str: None,
    });
    mock.push_incoming(&WireMessage::HostAbiCall {
        host_id: HOST_GPIO_WRITE,
        arg_i32: Some(1),
        arg_str: None,
    });
    mock.push_incoming(&WireMessage::HostAbiCall {
        host_id: HOST_SENSOR_TEMP_C,
        arg_i32: None,
        arg_str: None,
    });

    let mut adapter = ZirconChannelAdapter::new(mock, ZirconCaps::default());
    let mut host = EmulatorHost::new();

    // Console capabilities allowed.
    let r1 = adapter.handle_next_call(&mut host).unwrap();
    assert_eq!(
        r1,
        WireMessage::HostAbiReply {
            ok: true,
            value_i32: None,
            error: None,
        }
    );
    let r2 = adapter.handle_next_call(&mut host).unwrap();
    assert_eq!(
        r2,
        WireMessage::HostAbiReply {
            ok: true,
            value_i32: Some(0),
            error: None,
        }
    );
    assert_eq!(adapter.console_log, vec!["Hello World!", "0"]);

    // Hardware capabilities denied by default and recorded in .ktrace.
    let r3 = adapter.handle_next_call(&mut host).unwrap();
    assert!(matches!(r3, WireMessage::HostAbiReply { ok: false, .. }));
    let r4 = adapter.handle_next_call(&mut host).unwrap();
    assert!(matches!(r4, WireMessage::HostAbiReply { ok: false, .. }));

    let trace_bytes = host.encode_trace();
    let decoded = EmulatorHost::decode_trace(&trace_bytes).unwrap();
    assert_eq!(decoded.len(), 4);
    assert!(
        decoded[2]
            .arg_str
            .as_deref()
            .is_some_and(|s| s.starts_with("DENIED:"))
    );
    assert!(
        decoded[3]
            .arg_str
            .as_deref()
            .is_some_and(|s| s.starts_with("DENIED:"))
    );
}

#[test]
fn zircon_channel_rejects_corrupt_and_truncated_frames() {
    use kora_emu_core::{ZirconCaps, ZirconChannelAdapter};

    let mut mock = MockQemuTransport::new();
    // 1. Truncated header
    mock.push_raw_incoming(vec![b'K', b'E', b'M']);
    // 2. Oversized payload length
    let mut oversized = WireMessage::Shutdown.encode();
    oversized[6..10].copy_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
    mock.push_raw_incoming(oversized);
    // 3. CRC32 mismatch
    let mut bad_crc = WireMessage::HostAbiCall {
        host_id: HOST_LOG,
        arg_i32: None,
        arg_str: Some("x".into()),
    }
    .encode();
    let last = bad_crc.len() - 1;
    bad_crc[last] ^= 0xFF;
    mock.push_raw_incoming(bad_crc);

    let mut adapter = ZirconChannelAdapter::new(mock, ZirconCaps::default());
    let mut host = EmulatorHost::new();

    assert!(matches!(
        adapter.handle_next_call(&mut host),
        Err(EmuError::Frame(FrameError::TruncatedHeader))
    ));
    assert!(matches!(
        adapter.handle_next_call(&mut host),
        Err(EmuError::Frame(FrameError::LengthTooLarge(_)))
    ));
    assert!(matches!(
        adapter.handle_next_call(&mut host),
        Err(EmuError::Frame(FrameError::ChecksumMismatch { .. }))
    ));
}

#[test]
fn zircon_display_stub_denies_by_default_and_traces() {
    use kora_emu_core::{DisplayError, FlatlandOp, ZirconCaps, ZirconChannelAdapter};

    let mock = MockQemuTransport::new();
    let mut adapter = ZirconChannelAdapter::new(mock, ZirconCaps::default());
    let mut host = EmulatorHost::new();

    let r_imp = adapter.dispatch_display(
        FlatlandOp::ImportBuffer {
            vmo_id: 1,
            width: 320,
            height: 240,
            stride_bytes: 320 * 4,
        },
        &mut host,
    );
    assert!(matches!(
        r_imp,
        Err(EmuError::Display(DisplayError::CapabilityDenied))
    ));

    let r_pres = adapter.dispatch_display(
        FlatlandOp::Present {
            acquire_fence_id: 1,
            release_fence_id: 2,
        },
        &mut host,
    );
    assert!(matches!(
        r_pres,
        Err(EmuError::Display(DisplayError::CapabilityDenied))
    ));
    assert_eq!(adapter.display.present_count, 0);

    let encoded = host.encode_trace();
    let decoded = EmulatorHost::decode_trace(&encoded).unwrap();
    assert_eq!(decoded.len(), 2);
    assert_eq!(decoded[0].arg_str.as_deref(), Some("DENIED:DISPLAY_IMPORT"));
    assert_eq!(decoded[1].arg_str.as_deref(), Some("DENIED:DISPLAY_PRESENT"));
}

#[test]
fn zircon_display_stub_allows_with_cap_and_validates_bounds() {
    use kora_emu_core::{DisplayError, FlatlandOp, ZirconCaps, ZirconChannelAdapter};

    let caps = ZirconCaps {
        allow_display: true,
        ..ZirconCaps::default()
    };
    let mut adapter = ZirconChannelAdapter::new(MockQemuTransport::new(), caps);
    let mut host = EmulatorHost::new();

    adapter
        .dispatch_display(FlatlandOp::CreateView { view_id: 7 }, &mut host)
        .unwrap();
    adapter
        .dispatch_display(
            FlatlandOp::ImportBuffer {
                vmo_id: 10,
                width: 16,
                height: 16,
                stride_bytes: 64,
            },
            &mut host,
        )
        .unwrap();
    adapter
        .dispatch_display(
            FlatlandOp::SetRegion {
                view_id: 7,
                x: 2,
                y: 2,
                w: 4,
                h: 4,
            },
            &mut host,
        )
        .unwrap();
    let ack = adapter
        .dispatch_display(
            FlatlandOp::Present {
                acquire_fence_id: 11,
                release_fence_id: 12,
            },
            &mut host,
        )
        .unwrap();
    assert_eq!(
        ack,
        WireMessage::DisplayAck {
            ok: true,
            present_count: 1,
            error: None,
        }
    );
    assert_eq!(adapter.display.present_count, 1);

    // Reject zero dimensions, short stride, overflowing stride, and OOB region.
    assert!(matches!(
        adapter.dispatch_display(
            FlatlandOp::ImportBuffer {
                vmo_id: 11,
                width: 0,
                height: 16,
                stride_bytes: 64,
            },
            &mut host,
        ),
        Err(EmuError::Display(DisplayError::ZeroDimension))
    ));
    assert!(matches!(
        adapter.dispatch_display(
            FlatlandOp::ImportBuffer {
                vmo_id: 12,
                width: 16,
                height: 16,
                stride_bytes: 12,
            },
            &mut host,
        ),
        Err(EmuError::Display(DisplayError::InvalidStride))
    ));
    assert!(matches!(
        adapter.dispatch_display(
            FlatlandOp::ImportBuffer {
                vmo_id: 13,
                width: 16,
                height: 16,
                stride_bytes: u32::MAX,
            },
            &mut host,
        ),
        Err(EmuError::Display(DisplayError::StrideOverflow))
    ));
    assert!(matches!(
        adapter.dispatch_display(
            FlatlandOp::SetRegion {
                view_id: 7,
                x: 14,
                y: 0,
                w: 4,
                h: 4,
            },
            &mut host,
        ),
        Err(EmuError::Display(DisplayError::RegionOutOfBounds))
    ));

    // Verify KEMF DisplayCmd / DisplayAck framing round-trip.
    let cmd = WireMessage::DisplayCmd {
        op_kind: 4,
        a: 11,
        b: 12,
        c: 0,
        d: 0,
    };
    let enc = cmd.encode();
    let (dec, consumed) = WireMessage::decode(&enc).unwrap();
    assert_eq!(consumed, enc.len());
    assert_eq!(dec, cmd);
}

#[test]
fn zircon_display_stub_replay_does_not_reapply_denials() {
    use kora_emu_core::{FlatlandOp, ZirconCaps, ZirconChannelAdapter};

    let mut adapter = ZirconChannelAdapter::new(MockQemuTransport::new(), ZirconCaps::default());
    let mut host = EmulatorHost::new();

    let _ = adapter.dispatch_display(
        FlatlandOp::Present {
            acquire_fence_id: 1,
            release_fence_id: 2,
        },
        &mut host,
    );
    let trace_bytes = host.encode_trace();
    let replayed = EmulatorHost::decode_trace(&trace_bytes).unwrap();
    assert_eq!(replayed.len(), 1);
    assert_eq!(replayed[0].arg_str.as_deref(), Some("DENIED:DISPLAY_PRESENT"));
    // Decoding/replaying must not mutate compositor state.
    assert_eq!(adapter.display.present_count, 0);
}

#[test]
#[ignore = "requires QEMU binary via KORA_EMU_QEMU_BIN"]
fn qemu_live_smoke_test() {
    let bin = std::env::var("KORA_EMU_QEMU_BIN").expect("set KORA_EMU_QEMU_BIN");
    let ver = QemuProcess::probe_version(&bin).expect("probe QEMU version");
    assert!(!ver.is_empty());
}
