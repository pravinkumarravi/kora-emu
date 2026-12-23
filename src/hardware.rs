//! Virtual hardware peripherals, `EmulatorHost` (canonical `vm_isa::host_abi`),
//! framebuffer with PPM export, fault injection, and `.ktrace` recording.

use std::collections::{BTreeMap, VecDeque};

use vm_core::{Heap, HostCapability, Trap, Value};
use vm_isa::{
    HOST_DISPLAY_CREATE_VIEW, HOST_DISPLAY_IMPORT_BUFFER, HOST_DISPLAY_PRESENT, HOST_GFX_CLEAR,
    HOST_GFX_DRAW_LINE, HOST_GFX_DRAW_TEXT, HOST_GFX_FILL_CIRCLE, HOST_GFX_FILL_RECT,
    HOST_GPIO_READ, HOST_GPIO_WRITE, HOST_LOG, HOST_PRINT_INT, HOST_SENSOR_TEMP_C, crc32,
};

use crate::display::{DisplayCompositorStub, FlatlandOp, TRACE_DISPLAY_ID};
use crate::error::EmuError;
use crate::protocol::WireMessage;

/// Deterministic fault injection modes for resilience testing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FaultMode {
    #[default]
    None,
    ForceHostInvalidArguments,
    ForceOom,
    DeoptStorm,
    TruncatedFrame,
}

/// Recorded peripheral event inside a `.ktrace` trace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TraceEvent {
    pub host_id: u16,
    pub arg_i32: Option<i32>,
    pub arg_str: Option<String>,
    pub result_i32: Option<i32>,
}

/// In-memory RGBA8 framebuffer with PPM (`P6`) export.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Framebuffer {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>, // width * height * 4 (RGBA8)
}

impl Framebuffer {
    #[must_use]
    pub fn new(width: u32, height: u32) -> Self {
        let count = (width as usize) * (height as usize) * 4;
        Self {
            width,
            height,
            pixels: vec![0u8; count],
        }
    }

    pub fn set_pixel(&mut self, x: u32, y: u32, r: u8, g: u8, b: u8, a: u8) {
        if x < self.width && y < self.height {
            let idx = ((y * self.width + x) * 4) as usize;
            self.pixels[idx] = r;
            self.pixels[idx + 1] = g;
            self.pixels[idx + 2] = b;
            self.pixels[idx + 3] = a;
        }
    }

    pub fn clear_rgb(&mut self, rgb: u32) {
        let (r, g, b) = unpack_rgb(rgb);
        for px in self.pixels.chunks_exact_mut(4) {
            px[0] = r;
            px[1] = g;
            px[2] = b;
            px[3] = 255;
        }
    }

    pub fn fill_rect_rgb(&mut self, x0: i32, y0: i32, w: i32, h: i32, rgb: u32) {
        if w <= 0 || h <= 0 {
            return;
        }
        let (r, g, b) = unpack_rgb(rgb);
        let sx = x0.max(0) as u32;
        let sy = y0.max(0) as u32;
        let ex = x0.saturating_add(w).max(0).min(self.width as i32) as u32;
        let ey = y0.saturating_add(h).max(0).min(self.height as i32) as u32;
        for y in sy..ey {
            for x in sx..ex {
                self.set_pixel(x, y, r, g, b, 255);
            }
        }
    }

    pub fn fill_circle_rgb(&mut self, cx: i32, cy: i32, radius: i32, rgb: u32) {
        if radius <= 0 {
            return;
        }
        let (r, g, b) = unpack_rgb(rgb);
        let r2 = (radius as i64) * (radius as i64);
        for dy in -radius..=radius {
            for dx in -radius..=radius {
                if (dx as i64) * (dx as i64) + (dy as i64) * (dy as i64) <= r2 {
                    let x = cx.saturating_add(dx);
                    let y = cy.saturating_add(dy);
                    if x >= 0 && y >= 0 && (x as u32) < self.width && (y as u32) < self.height {
                        self.set_pixel(x as u32, y as u32, r, g, b, 255);
                    }
                }
            }
        }
    }

    pub fn draw_line_rgb(&mut self, mut x0: i32, mut y0: i32, x1: i32, y1: i32, rgb: u32) {
        let (r, g, b) = unpack_rgb(rgb);
        let dx = (x1.saturating_sub(x0)).abs();
        let sx = if x0 < x1 { 1 } else { -1 };
        let dy = -(y1.saturating_sub(y0)).abs();
        let sy = if y0 < y1 { 1 } else { -1 };
        let mut err = dx + dy;
        let mut steps = 0u32;
        while steps < 2048 {
            if x0 >= 0 && y0 >= 0 && (x0 as u32) < self.width && (y0 as u32) < self.height {
                self.set_pixel(x0 as u32, y0 as u32, r, g, b, 255);
            }
            if x0 == x1 && y0 == y1 {
                break;
            }
            let e2 = 2 * err;
            if e2 >= dy {
                err += dy;
                x0 += sx;
            }
            if e2 <= dx {
                err += dx;
                y0 += sy;
            }
            steps += 1;
        }
    }

    pub fn draw_text_rgb(&mut self, x0: i32, y0: i32, text: &str, rgb: u32, scale: i32) {
        let sc = scale.clamp(1, 12);
        let (r, g, b) = unpack_rgb(rgb);
        let mut cx = x0;
        for ch in text.chars() {
            let rows = glyph_5x7(ch);
            for (ry, row) in rows.iter().enumerate() {
                for rx in 0..5i32 {
                    if (row & (1 << (4 - rx))) != 0 {
                        for sy in 0..sc {
                            for sx in 0..sc {
                                let px = cx.saturating_add(rx * sc + sx);
                                let py = y0.saturating_add((ry as i32) * sc + sy);
                                if px >= 0
                                    && py >= 0
                                    && (px as u32) < self.width
                                    && (py as u32) < self.height
                                {
                                    self.set_pixel(px as u32, py as u32, r, g, b, 255);
                                }
                            }
                        }
                    }
                }
            }
            cx = cx.saturating_add(6 * sc);
        }
    }

    /// Encode framebuffer as binary PPM (`P6`, RGB24).
    #[must_use]
    pub fn to_ppm(&self) -> Vec<u8> {
        let header = format!("P6\n{} {}\n255\n", self.width, self.height);
        let mut out = Vec::with_capacity(header.len() + (self.width * self.height * 3) as usize);
        out.extend_from_slice(header.as_bytes());
        for chunk in self.pixels.chunks_exact(4) {
            out.push(chunk[0]);
            out.push(chunk[1]);
            out.push(chunk[2]);
        }
        out
    }
}

/// Virtual peripheral host implementing KoraVM's canonical `vm_isa::host_abi`.
#[derive(Debug)]
pub struct EmulatorHost {
    pub stdout_log: Vec<String>,
    pub gpio_pins: BTreeMap<i32, i32>,
    pub gpio_history: Vec<(i32, i32)>,
    pub temp_queue: VecDeque<i32>,
    pub default_temp_c: i32,
    pub calls: u64,
    pub fault: FaultMode,
    pub trace: Vec<TraceEvent>,
    pub framebuffer: Framebuffer,
    /// Least-privilege default: `false` (matches `ZirconCaps::default().allow_display`).
    pub allow_display: bool,
    /// Stubbed Flatland/Scenic compositor state backing `HOST_DISPLAY_*`.
    pub display: DisplayCompositorStub,
}

impl Default for EmulatorHost {
    fn default() -> Self {
        Self::new()
    }
}

impl EmulatorHost {
    #[must_use]
    pub fn new() -> Self {
        Self {
            stdout_log: Vec::new(),
            gpio_pins: BTreeMap::new(),
            gpio_history: Vec::new(),
            temp_queue: VecDeque::new(),
            default_temp_c: 25,
            calls: 0,
            fault: FaultMode::None,
            trace: Vec::new(),
            framebuffer: Framebuffer::new(16, 16),
            allow_display: false,
            display: DisplayCompositorStub::new(),
        }
    }

    /// Enqueue a deterministic temperature reading (Celsius).
    pub fn push_temp_c(&mut self, value: i32) {
        self.temp_queue.push_back(value);
    }

    /// Set a GPIO pin state directly (e.g., simulated button press).
    pub fn set_gpio(&mut self, pin: i32, val: i32) {
        self.gpio_pins.insert(pin, val);
    }

    /// Serialize recorded trace events to a compact CRC32-checked `.ktrace` blob.
    #[must_use]
    pub fn encode_trace(&self) -> Vec<u8> {
        let mut body = Vec::new();
        body.extend_from_slice(&(self.trace.len() as u32).to_le_bytes());
        for ev in &self.trace {
            body.extend_from_slice(&ev.host_id.to_le_bytes());
            match ev.arg_i32 {
                Some(v) => {
                    body.push(1);
                    body.extend_from_slice(&v.to_le_bytes());
                }
                None => body.push(0),
            }
            match &ev.arg_str {
                Some(s) => {
                    body.push(1);
                    body.extend_from_slice(&(s.len() as u32).to_le_bytes());
                    body.extend_from_slice(s.as_bytes());
                }
                None => body.push(0),
            }
            match ev.result_i32 {
                Some(v) => {
                    body.push(1);
                    body.extend_from_slice(&v.to_le_bytes());
                }
                None => body.push(0),
            }
        }

        let mut out = Vec::with_capacity(12 + body.len());
        out.extend_from_slice(b"KTRC");
        out.extend_from_slice(&(body.len() as u32).to_le_bytes());
        out.extend_from_slice(&crc32(&body).to_le_bytes());
        out.extend_from_slice(&body);
        out
    }

    /// Decode and validate a `.ktrace` blob without panicking.
    pub fn decode_trace(bytes: &[u8]) -> Result<Vec<TraceEvent>, EmuError> {
        if bytes.len() < 12 || &bytes[0..4] != b"KTRC" {
            return Err(EmuError::Trace("invalid .ktrace header".into()));
        }
        let body_len = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]) as usize;
        let expected_crc = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
        if 12 + body_len != bytes.len() {
            return Err(EmuError::Trace(".ktrace length mismatch".into()));
        }
        let body = &bytes[12..];
        if crc32(body) != expected_crc {
            return Err(EmuError::Trace(".ktrace CRC32 mismatch".into()));
        }
        let mut cur = 0usize;
        let count = read_u32(body, &mut cur)? as usize;
        let mut out = Vec::with_capacity(count);
        for _ in 0..count {
            let host_id = read_u16(body, &mut cur)?;
            let arg_i32 = if read_u8(body, &mut cur)? != 0 {
                Some(read_u32(body, &mut cur)? as i32)
            } else {
                None
            };
            let arg_str = if read_u8(body, &mut cur)? != 0 {
                let slen = read_u32(body, &mut cur)? as usize;
                let end = cur
                    .checked_add(slen)
                    .ok_or_else(|| EmuError::Trace("truncated string".into()))?;
                let slice = body
                    .get(cur..end)
                    .ok_or_else(|| EmuError::Trace("truncated string".into()))?;
                cur = end;
                Some(
                    core::str::from_utf8(slice)
                        .map_err(|_| EmuError::Trace("invalid UTF-8 in trace".into()))?
                        .to_string(),
                )
            } else {
                None
            };
            let result_i32 = if read_u8(body, &mut cur)? != 0 {
                Some(read_u32(body, &mut cur)? as i32)
            } else {
                None
            };
            out.push(TraceEvent {
                host_id,
                arg_i32,
                arg_str,
                result_i32,
            });
        }
        Ok(out)
    }

    fn apply_fault(&self) -> Result<(), Trap> {
        match self.fault {
            FaultMode::ForceHostInvalidArguments => Err(Trap::HostInvalidArguments),
            FaultMode::ForceOom => Err(Trap::Heap(vm_core::HeapError::OutOfMemory {
                requested: 1,
                used: 0,
                limit: 0,
            })),
            _ => Ok(()),
        }
    }
}

impl HostCapability for EmulatorHost {
    fn invoke_host(&mut self, method_id: u16, args: &[Value]) -> Result<Value, Trap> {
        self.apply_fault()?;
        self.calls += 1;
        match method_id {
            HOST_PRINT_INT => {
                let v = args
                    .first()
                    .and_then(|x| x.as_i32())
                    .ok_or(Trap::HostInvalidArguments)?;
                self.stdout_log.push(v.to_string());
                self.trace.push(TraceEvent {
                    host_id: HOST_PRINT_INT,
                    arg_i32: Some(v),
                    arg_str: None,
                    result_i32: Some(v),
                });
                Ok(Value::I32(v))
            }
            HOST_LOG => Err(Trap::HostInvalidArguments),
            HOST_GPIO_WRITE => {
                let (pin, val) = if args.len() >= 2 {
                    (
                        args[0].as_i32().ok_or(Trap::HostInvalidArguments)?,
                        args[1].as_i32().ok_or(Trap::HostInvalidArguments)?,
                    )
                } else {
                    (0, args.first().and_then(|x| x.as_i32()).ok_or(Trap::HostInvalidArguments)?)
                };
                self.gpio_pins.insert(pin, val);
                self.gpio_history.push((pin, val));
                // Mirror pin state visually into the framebuffer.
                let color = if val != 0 { (0, 220, 80) } else { (40, 40, 40) };
                self.framebuffer
                    .set_pixel((pin.unsigned_abs()) % 16, 0, color.0, color.1, color.2, 255);
                self.trace.push(TraceEvent {
                    host_id: HOST_GPIO_WRITE,
                    arg_i32: Some(val),
                    arg_str: None,
                    result_i32: Some(val),
                });
                Ok(Value::I32(val))
            }
            HOST_GPIO_READ => {
                let pin = args.first().and_then(|x| x.as_i32()).unwrap_or(0);
                let val = self.gpio_pins.get(&pin).copied().unwrap_or(0);
                self.trace.push(TraceEvent {
                    host_id: HOST_GPIO_READ,
                    arg_i32: Some(pin),
                    arg_str: None,
                    result_i32: Some(val),
                });
                Ok(Value::I32(val))
            }
            HOST_SENSOR_TEMP_C => {
                let temp = self.temp_queue.pop_front().unwrap_or(self.default_temp_c);
                self.trace.push(TraceEvent {
                    host_id: HOST_SENSOR_TEMP_C,
                    arg_i32: None,
                    arg_str: None,
                    result_i32: Some(temp),
                });
                Ok(Value::I32(temp))
            }
            HOST_DISPLAY_CREATE_VIEW | HOST_DISPLAY_IMPORT_BUFFER | HOST_DISPLAY_PRESENT => {
                let (op, cmd) = match method_id {
                    HOST_DISPLAY_CREATE_VIEW => {
                        let view_id = args
                            .first()
                            .and_then(|x| x.as_i32())
                            .ok_or(Trap::HostInvalidArguments)? as u32;
                        (
                            FlatlandOp::CreateView { view_id },
                            WireMessage::DisplayCmd {
                                op_kind: 1,
                                a: view_id,
                                b: 0,
                                c: 0,
                                d: 0,
                            },
                        )
                    }
                    HOST_DISPLAY_IMPORT_BUFFER => {
                        if args.len() < 4 {
                            return Err(Trap::HostInvalidArguments);
                        }
                        let vmo_id = args[0].as_i32().ok_or(Trap::HostInvalidArguments)? as u32;
                        let width = args[1].as_i32().ok_or(Trap::HostInvalidArguments)? as u32;
                        let height = args[2].as_i32().ok_or(Trap::HostInvalidArguments)? as u32;
                        let stride_bytes =
                            args[3].as_i32().ok_or(Trap::HostInvalidArguments)? as u32;
                        (
                            FlatlandOp::ImportBuffer {
                                vmo_id,
                                width,
                                height,
                                stride_bytes,
                            },
                            WireMessage::DisplayCmd {
                                op_kind: 2,
                                a: vmo_id,
                                b: width,
                                c: height,
                                d: stride_bytes,
                            },
                        )
                    }
                    _ => {
                        let acq = args.first().and_then(|x| x.as_i32()).unwrap_or(0) as u32;
                        let rel = args.get(1).and_then(|x| x.as_i32()).unwrap_or(0) as u32;
                        (
                            FlatlandOp::Present {
                                acquire_fence_id: acq,
                                release_fence_id: rel,
                            },
                            WireMessage::DisplayCmd {
                                op_kind: 4,
                                a: acq,
                                b: rel,
                                c: 0,
                                d: 0,
                            },
                        )
                    }
                };

                // Round-trip through KEMF DisplayCmd (kind 6) framing check.
                let encoded = cmd.encode();
                let (_decoded, _) =
                    WireMessage::decode(&encoded).map_err(|_| Trap::HostFailed(-1))?;

                if !self.allow_display {
                    self.stdout_log.push(op.denied_tag().to_string());
                    self.trace.push(TraceEvent {
                        host_id: TRACE_DISPLAY_ID,
                        arg_i32: None,
                        arg_str: Some(op.denied_tag().to_string()),
                        result_i32: None,
                    });
                    return Err(Trap::DisplayCapabilityDenied);
                }

                self.display
                    .apply(op, Some(&mut self.framebuffer))
                    .map_err(|_| Trap::HostInvalidArguments)?;

                // Validate KEMF DisplayAck (kind 7) encoding.
                let ack = WireMessage::DisplayAck {
                    ok: true,
                    present_count: self.display.present_count,
                    error: None,
                };
                let ack_enc = ack.encode();
                let _ = WireMessage::decode(&ack_enc).map_err(|_| Trap::HostFailed(-2))?;

                let pc_i32 = self.display.present_count as i32;
                self.trace.push(TraceEvent {
                    host_id: TRACE_DISPLAY_ID,
                    arg_i32: Some(pc_i32),
                    arg_str: Some(op.ok_tag().to_string()),
                    result_i32: Some(0),
                });
                Ok(Value::I32(pc_i32))
            }
            HOST_GFX_CLEAR | HOST_GFX_FILL_RECT | HOST_GFX_FILL_CIRCLE | HOST_GFX_DRAW_LINE => {
                if !self.allow_display {
                    self.stdout_log.push("DENIED:DISPLAY_GFX".into());
                    self.trace.push(TraceEvent {
                        host_id: TRACE_DISPLAY_ID,
                        arg_i32: None,
                        arg_str: Some("DENIED:DISPLAY_GFX".into()),
                        result_i32: None,
                    });
                    return Err(Trap::DisplayCapabilityDenied);
                }
                match method_id {
                    HOST_GFX_CLEAR => {
                        let rgb = args
                            .first()
                            .and_then(|v| v.as_i32())
                            .ok_or(Trap::HostInvalidArguments)? as u32;
                        self.framebuffer.clear_rgb(rgb);
                    }
                    HOST_GFX_FILL_RECT => {
                        if args.len() < 5 {
                            return Err(Trap::HostInvalidArguments);
                        }
                        let x = args[0].as_i32().ok_or(Trap::HostInvalidArguments)?;
                        let y = args[1].as_i32().ok_or(Trap::HostInvalidArguments)?;
                        let w = args[2].as_i32().ok_or(Trap::HostInvalidArguments)?;
                        let h = args[3].as_i32().ok_or(Trap::HostInvalidArguments)?;
                        let rgb = args[4].as_i32().ok_or(Trap::HostInvalidArguments)? as u32;
                        self.framebuffer.fill_rect_rgb(x, y, w, h, rgb);
                    }
                    HOST_GFX_FILL_CIRCLE => {
                        if args.len() < 4 {
                            return Err(Trap::HostInvalidArguments);
                        }
                        let cx = args[0].as_i32().ok_or(Trap::HostInvalidArguments)?;
                        let cy = args[1].as_i32().ok_or(Trap::HostInvalidArguments)?;
                        let rad = args[2].as_i32().ok_or(Trap::HostInvalidArguments)?;
                        let rgb = args[3].as_i32().ok_or(Trap::HostInvalidArguments)? as u32;
                        self.framebuffer.fill_circle_rgb(cx, cy, rad, rgb);
                    }
                    _ => {
                        if args.len() < 5 {
                            return Err(Trap::HostInvalidArguments);
                        }
                        let x0 = args[0].as_i32().ok_or(Trap::HostInvalidArguments)?;
                        let y0 = args[1].as_i32().ok_or(Trap::HostInvalidArguments)?;
                        let x1 = args[2].as_i32().ok_or(Trap::HostInvalidArguments)?;
                        let y1 = args[3].as_i32().ok_or(Trap::HostInvalidArguments)?;
                        let rgb = args[4].as_i32().ok_or(Trap::HostInvalidArguments)? as u32;
                        self.framebuffer.draw_line_rgb(x0, y0, x1, y1, rgb);
                    }
                }
                Ok(Value::Unit)
            }
            _ => Err(Trap::HostUnknownFunction(method_id)),
        }
    }

    fn invoke_host_with_heap(
        &mut self,
        heap: &Heap,
        method_id: u16,
        args: &[Value],
    ) -> Result<Value, Trap> {
        if method_id == HOST_GFX_DRAW_TEXT {
            if !self.allow_display {
                self.stdout_log.push("DENIED:DISPLAY_GFX".into());
                self.trace.push(TraceEvent {
                    host_id: TRACE_DISPLAY_ID,
                    arg_i32: None,
                    arg_str: Some("DENIED:DISPLAY_GFX".into()),
                    result_i32: None,
                });
                return Err(Trap::DisplayCapabilityDenied);
            }
            if args.len() < 5 {
                return Err(Trap::HostInvalidArguments);
            }
            let x = args[0].as_i32().ok_or(Trap::HostInvalidArguments)?;
            let y = args[1].as_i32().ok_or(Trap::HostInvalidArguments)?;
            let r = args[2].as_ref().ok_or(Trap::HostInvalidArguments)?;
            let rgb = args[3].as_i32().ok_or(Trap::HostInvalidArguments)? as u32;
            let scale = args[4].as_i32().ok_or(Trap::HostInvalidArguments)?;
            let msg = heap.get_string(r)?.to_string();
            self.framebuffer.draw_text_rgb(x, y, &msg, rgb, scale);
            return Ok(Value::Unit);
        }
        if method_id == HOST_LOG {
            self.apply_fault()?;
            self.calls += 1;
            let r = args
                .first()
                .and_then(|x| x.as_ref())
                .ok_or(Trap::HostInvalidArguments)?;
            let msg = heap.get_string(r)?.to_string();
            self.stdout_log.push(msg.clone());
            self.trace.push(TraceEvent {
                host_id: HOST_LOG,
                arg_i32: None,
                arg_str: Some(msg),
                result_i32: None,
            });
            return Ok(Value::Unit);
        }
        self.invoke_host(method_id, args)
    }
}

fn unpack_rgb(rgb: u32) -> (u8, u8, u8) {
    (((rgb >> 16) & 0xFF) as u8, ((rgb >> 8) & 0xFF) as u8, (rgb & 0xFF) as u8)
}

fn glyph_5x7(ch: char) -> [u8; 7] {
    match ch {
        'A' | 'a' => [0x0E, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        'B' | 'b' => [0x1E, 0x11, 0x11, 0x1E, 0x11, 0x11, 0x1E],
        'C' | 'c' => [0x0E, 0x11, 0x10, 0x10, 0x10, 0x11, 0x0E],
        'D' | 'd' => [0x1C, 0x12, 0x11, 0x11, 0x11, 0x12, 0x1C],
        'E' | 'e' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x1F],
        'F' | 'f' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x10],
        'G' | 'g' => [0x0E, 0x11, 0x10, 0x17, 0x11, 0x11, 0x0F],
        'H' | 'h' => [0x11, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        'I' | 'i' => [0x0E, 0x04, 0x04, 0x04, 0x04, 0x04, 0x0E],
        'J' | 'j' => [0x07, 0x02, 0x02, 0x02, 0x12, 0x12, 0x0C],
        'K' | 'k' => [0x11, 0x12, 0x14, 0x18, 0x14, 0x12, 0x11],
        'L' | 'l' => [0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x1F],
        'M' | 'm' => [0x11, 0x1B, 0x15, 0x15, 0x11, 0x11, 0x11],
        'N' | 'n' => [0x11, 0x19, 0x15, 0x13, 0x11, 0x11, 0x11],
        'O' | 'o' => [0x0E, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        'P' | 'p' => [0x1E, 0x11, 0x11, 0x1E, 0x10, 0x10, 0x10],
        'Q' | 'q' => [0x0E, 0x11, 0x11, 0x11, 0x15, 0x12, 0x0D],
        'R' | 'r' => [0x1E, 0x11, 0x11, 0x1E, 0x14, 0x12, 0x11],
        'S' | 's' => [0x0F, 0x10, 0x10, 0x0E, 0x01, 0x01, 0x1E],
        'T' | 't' => [0x1F, 0x04, 0x04, 0x04, 0x04, 0x04, 0x04],
        'U' | 'u' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        'V' | 'v' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x0A, 0x04],
        'W' | 'w' => [0x11, 0x11, 0x11, 0x15, 0x15, 0x1B, 0x11],
        'X' | 'x' => [0x11, 0x11, 0x0A, 0x04, 0x0A, 0x11, 0x11],
        'Y' | 'y' => [0x11, 0x11, 0x0A, 0x04, 0x04, 0x04, 0x04],
        'Z' | 'z' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x10, 0x1F],
        '0' => [0x0E, 0x11, 0x13, 0x15, 0x19, 0x11, 0x0E],
        '1' => [0x04, 0x0C, 0x04, 0x04, 0x04, 0x04, 0x0E],
        '2' => [0x0E, 0x11, 0x01, 0x02, 0x04, 0x08, 0x1F],
        '3' => [0x1E, 0x01, 0x01, 0x0E, 0x01, 0x01, 0x1E],
        '4' => [0x02, 0x06, 0x0A, 0x12, 0x1F, 0x02, 0x02],
        '5' => [0x1F, 0x10, 0x1E, 0x01, 0x01, 0x11, 0x0E],
        '6' => [0x06, 0x08, 0x10, 0x1E, 0x11, 0x11, 0x0E],
        '7' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x08, 0x08],
        '8' => [0x0E, 0x11, 0x11, 0x0E, 0x11, 0x11, 0x0E],
        '9' => [0x0E, 0x11, 0x11, 0x0F, 0x01, 0x02, 0x0C],
        ':' => [0x00, 0x04, 0x04, 0x00, 0x04, 0x04, 0x00],
        ',' => [0x00, 0x00, 0x00, 0x00, 0x04, 0x04, 0x08],
        '.' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x0C, 0x0C],
        '+' => [0x00, 0x04, 0x04, 0x1F, 0x04, 0x04, 0x00],
        '-' => [0x00, 0x00, 0x00, 0x1F, 0x00, 0x00, 0x00],
        '%' => [0x19, 0x19, 0x02, 0x04, 0x08, 0x13, 0x13],
        '<' => [0x02, 0x04, 0x08, 0x10, 0x08, 0x04, 0x02],
        '>' => [0x08, 0x04, 0x02, 0x01, 0x02, 0x04, 0x08],
        '_' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x1F],
        '/' => [0x01, 0x02, 0x02, 0x04, 0x08, 0x08, 0x10],
        '#' => [0x0A, 0x0A, 0x1F, 0x0A, 0x1F, 0x0A, 0x0A],
        '!' => [0x04, 0x04, 0x04, 0x04, 0x04, 0x00, 0x04],
        _ => [0x00; 7],
    }
}

fn read_u8(data: &[u8], cur: &mut usize) -> Result<u8, EmuError> {
    let b = *data.get(*cur).ok_or_else(|| EmuError::Trace("unexpected EOF".into()))?;
    *cur += 1;
    Ok(b)
}

fn read_u16(data: &[u8], cur: &mut usize) -> Result<u16, EmuError> {
    let end = cur.checked_add(2).ok_or_else(|| EmuError::Trace("unexpected EOF".into()))?;
    let s = data.get(*cur..end).ok_or_else(|| EmuError::Trace("unexpected EOF".into()))?;
    *cur = end;
    Ok(u16::from_le_bytes([s[0], s[1]]))
}

fn read_u32(data: &[u8], cur: &mut usize) -> Result<u32, EmuError> {
    let end = cur.checked_add(4).ok_or_else(|| EmuError::Trace("unexpected EOF".into()))?;
    let s = data.get(*cur..end).ok_or_else(|| EmuError::Trace("unexpected EOF".into()))?;
    *cur = end;
    Ok(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}
