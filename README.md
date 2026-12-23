# `kora-emu` — QEMU-Backed & Bare-Metal KoraVM Emulator

A zero-unsafe (`#![forbid(unsafe_code)]`), zero-external-dependency Rust emulator for running and testing **KoraVM `.kbc` v1** and **`.kpk` v1.0** workloads with capability-scoped Zircon IPC stubs, virtual peripherals, an `RGBA8` framebuffer with PPM export, `.ktrace` record/replay, and framed `KEMF` transport for QEMU chardev / virtio-serial.

## Features

- **QEMU Backend (`src/backend.rs`):** `QemuBackend` abstraction with `QemuProcess` (`x86_64`, `aarch64`, `riscv64` discovery across `KORA_EMU_QEMU_BIN`, `PATH`, and `C:\Program Files\qemu\`) and deterministic offline `MockQemuTransport`.
- **Framed Wire Protocol (`src/protocol.rs`):** Length-prefixed, CRC32-checked `KEMF` frames (`LoadBundle`, `HostAbiCall`, `HostAbiReply`, `VmMetrics`, `Shutdown`, `DisplayCmd`, `DisplayAck`).
- **Capability-Scoped Zircon Adapter (`src/zircon.rs`):** Least-privilege `ZirconCaps::default()` permits console/log only (`HOST_PRINT_INT = 0`, `HOST_LOG = 1`) and denies GPIO, sensors, and display unless explicitly granted. All denials emit `DENIED:*` entries in `.ktrace`.
- **Display / Flatland Stub (`src/display.rs`):** Checked `VmoStub`, `BufferCollectionStub`, and `FlatlandOp` (`CreateView`, `ImportBuffer`, `SetRegion`, `Present`).
- **Bare-Metal 2D Framebuffer (`src/hardware.rs`):** `RGBA8` framebuffer with `clear_rgb`, `fill_rect_rgb`, `fill_circle_rgb`, `draw_line_rgb`, `draw_text_rgb` (built-in 5×7 ASCII bitmap font), and binary PPM (`P6`) export.
- **Scenario Runner & Trace Codec (`src/scenario.rs`):** Scripted `set_sensor`, `press_gpio`, `assert_log_contains`, `assert_gpio`, plus CRC32-checked `.ktrace` record/replay.

## Host ABI Table (Single Source of Truth in `vm-isa`)

| ID | Constant | Capability |
| :--- | :--- | :--- |
| `0` | `HOST_PRINT_INT` | Console (allowed by default) |
| `1` | `HOST_LOG` | Console (allowed by default) |
| `2` | `HOST_GPIO_WRITE` | GPIO (denied by default) |
| `3` | `HOST_GPIO_READ` | GPIO (denied by default) |
| `4` | `HOST_SENSOR_TEMP_C` | Sensors (denied by default) |
| `0x0101..=0x0103` | `HOST_DISPLAY_*` | Display (denied by default; `--allow-display`) |
| `0x0110..=0x0114` | `HOST_GFX_*` | Display (denied by default; `--allow-display`) |

## Prerequisites

- Rust `1.85+` (`edition = "2024"`)
- Sibling `KoraVM` checkout at `../KoraVM`
- Optional: QEMU (`winget install SoftwareFreedomConservancy.QEMU` on Windows, or `sudo apt install qemu-system-x86 qemu-system-arm qemu-system-misc` on WSL2/Linux)

## Build & Test

```bash
# Offline unit & integration tests (zero warnings)
RUSTFLAGS="-Dwarnings" cargo test

# Release CLI build (~498 KiB)
RUSTFLAGS="-Dwarnings" cargo build --release

# Opt-in live QEMU smoke test (when QEMU is installed)
KORA_EMU_QEMU_BIN=qemu-system-x86_64 cargo test -- --ignored
```

## CLI Usage

```bash
# Probe QEMU binaries and print canonical host ABI IDs
kora-emu-cli doctor

# Execute a .kpk or .kbc bundle (interpreter or tiered auto)
kora-emu-cli run app.kpk --tier interp
kora-emu-cli run app.kpk --tier auto --allow-display --ppm frame.ppm --json-report report.json

# Run with a scripted peripheral scenario
kora-emu-cli run app.kpk --script scenario.txt

# Record and replay CRC32-checked .ktrace audit logs
kora-emu-cli record app.kpk --allow-display -o run.ktrace
kora-emu-cli replay run.ktrace
```

## Benchmarks

See [BENCHMARKS.md](BENCHMARKS.md).

## License

Dual-licensed under Apache-2.0 or MIT.
