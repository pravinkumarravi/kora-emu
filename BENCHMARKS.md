# `kora-emu` Benchmarks Template

Record measured numbers here across host and live-QEMU runs:

| Metric | Host / `MockQemuTransport` (`v0.1.0`) | Live QEMU (`x86_64` / `aarch64`) |
| :--- | :--- | :--- |
| `kora-emu-cli.exe` binary size | `492,544 B` (~481.0 KiB) | — |
| `.kpk` load + verify latency | *(fill)* | *(fill)* |
| Framed `KEMF` IPC round-trip (p50 / p99) | *(fill)* | *(fill)* |
| QEMU cold boot + shutdown overhead | N/A (mock) | *(fill)* |
| Peak RSS during `run` | *(fill)* | *(fill)* |
