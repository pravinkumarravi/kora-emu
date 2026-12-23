//! Capability-scoped Zircon IPC channel adapter over `KEMF` framed transport.
//!
//! Maps `HOST_PRINT_INT` (0) and `HOST_LOG` (1) to a scoped log/console channel
//! capability, and explicitly rejects `HOST_GPIO_WRITE` (2), `HOST_GPIO_READ` (3),
//! and `HOST_SENSOR_TEMP_C` (4) unless the corresponding hardware handle
//! capability is granted.

use vm_isa::{
    HOST_GPIO_READ, HOST_GPIO_WRITE, HOST_LOG, HOST_PRINT_INT, HOST_SENSOR_TEMP_C,
};

use crate::backend::QemuBackend;
use crate::display::{DisplayCompositorStub, DisplayError, FlatlandOp, TRACE_DISPLAY_ID};
use crate::error::EmuError;
use crate::hardware::EmulatorHost;
use crate::protocol::WireMessage;

/// Capability mask controlling which `vm_isa::host_abi` calls are routed over
/// a Zircon channel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ZirconCaps {
    pub allow_console: bool,
    pub allow_gpio: bool,
    pub allow_sensors: bool,
    pub allow_display: bool,
}

impl Default for ZirconCaps {
    /// Default least-privilege profile: console/log only, no hardware/display handles.
    fn default() -> Self {
        Self {
            allow_console: true,
            allow_gpio: false,
            allow_sensors: false,
            allow_display: false,
        }
    }
}

/// Bridges `KEMF` wire messages to a capability-scoped Zircon channel / host.
#[derive(Debug)]
pub struct ZirconChannelAdapter<B: QemuBackend> {
    pub transport: B,
    pub caps: ZirconCaps,
    pub console_log: Vec<String>,
    pub display: DisplayCompositorStub,
}

impl<B: QemuBackend> ZirconChannelAdapter<B> {
    #[must_use]
    pub fn new(transport: B, caps: ZirconCaps) -> Self {
        Self {
            transport,
            caps,
            console_log: Vec::new(),
            display: DisplayCompositorStub::new(),
        }
    }

    /// Dispatch a capability-gated Flatland/Scenic display stub operation.
    ///
    /// - When `!self.caps.allow_display`: records a `DENIED:DISPLAY_*` entry in
    ///   `host.trace` and returns `Err(EmuError::Display(DisplayError::CapabilityDenied))`.
    /// - When allowed: updates [`Self::display`] (and blits on `Present`), records
    ///   an audit trace entry, and returns [`WireMessage::DisplayAck`].
    pub fn dispatch_display(
        &mut self,
        op: FlatlandOp,
        host: &mut EmulatorHost,
    ) -> Result<WireMessage, EmuError> {
        if !self.caps.allow_display {
            host.trace.push(crate::hardware::TraceEvent {
                host_id: TRACE_DISPLAY_ID,
                arg_i32: None,
                arg_str: Some(op.denied_tag().to_string()),
                result_i32: None,
            });
            return Err(DisplayError::CapabilityDenied.into());
        }

        self.display.apply(op, Some(&mut host.framebuffer))?;
        host.trace.push(crate::hardware::TraceEvent {
            host_id: TRACE_DISPLAY_ID,
            arg_i32: Some(self.display.present_count as i32),
            arg_str: Some(op.ok_tag().to_string()),
            result_i32: Some(0),
        });
        Ok(WireMessage::DisplayAck {
            ok: true,
            present_count: self.display.present_count,
            error: None,
        })
    }

    /// Process a single incoming `KEMF` [`WireMessage::HostAbiCall`] according
    /// to `self.caps` and send the [`WireMessage::HostAbiReply`] back.
    pub fn handle_next_call(&mut self, host: &mut EmulatorHost) -> Result<WireMessage, EmuError> {
        let msg = self.transport.recv()?;
        let reply = match &msg {
            WireMessage::HostAbiCall {
                host_id,
                arg_i32,
                arg_str,
            } => self.dispatch_abi(*host_id, *arg_i32, arg_str.as_deref(), host),
            _ => WireMessage::HostAbiReply {
                ok: false,
                value_i32: None,
                error: Some("expected HostAbiCall".into()),
            },
        };
        self.transport.send(&reply)?;
        Ok(reply)
    }

    fn dispatch_abi(
        &mut self,
        host_id: u16,
        arg_i32: Option<i32>,
        arg_str: Option<&str>,
        host: &mut EmulatorHost,
    ) -> WireMessage {
        let mut deny_traced = |reason: &str| {
            host.trace.push(crate::hardware::TraceEvent {
                host_id,
                arg_i32,
                arg_str: Some(format!("DENIED: {reason}")),
                result_i32: None,
            });
            deny(reason)
        };

        match host_id {
            HOST_PRINT_INT => {
                if !self.caps.allow_console {
                    return deny_traced("console capability denied for HOST_PRINT_INT");
                }
                match arg_i32 {
                    Some(v) => {
                        self.console_log.push(v.to_string());
                        host.stdout_log.push(v.to_string());
                        host.trace.push(crate::hardware::TraceEvent {
                            host_id: HOST_PRINT_INT,
                            arg_i32: Some(v),
                            arg_str: None,
                            result_i32: Some(v),
                        });
                        WireMessage::HostAbiReply {
                            ok: true,
                            value_i32: Some(v),
                            error: None,
                        }
                    }
                    None => deny_traced("missing i32 argument for HOST_PRINT_INT"),
                }
            }
            HOST_LOG => {
                if !self.caps.allow_console {
                    return deny_traced("console capability denied for HOST_LOG");
                }
                match arg_str {
                    Some(s) => {
                        self.console_log.push(s.to_string());
                        host.stdout_log.push(s.to_string());
                        host.trace.push(crate::hardware::TraceEvent {
                            host_id: HOST_LOG,
                            arg_i32: None,
                            arg_str: Some(s.to_string()),
                            result_i32: None,
                        });
                        WireMessage::HostAbiReply {
                            ok: true,
                            value_i32: None,
                            error: None,
                        }
                    }
                    None => deny_traced("missing string argument for HOST_LOG"),
                }
            }
            HOST_GPIO_WRITE | HOST_GPIO_READ => {
                if !self.caps.allow_gpio {
                    return deny_traced("gpio capability not routed");
                }
                WireMessage::HostAbiReply {
                    ok: true,
                    value_i32: arg_i32,
                    error: None,
                }
            }
            HOST_SENSOR_TEMP_C => {
                if !self.caps.allow_sensors {
                    return deny_traced("sensor capability not routed");
                }
                let temp = host.temp_queue.pop_front().unwrap_or(host.default_temp_c);
                WireMessage::HostAbiReply {
                    ok: true,
                    value_i32: Some(temp),
                    error: None,
                }
            }
            other => deny_traced(&format!("unknown host_id {other}")),
        }
    }
}

fn deny(reason: &str) -> WireMessage {
    WireMessage::HostAbiReply {
        ok: false,
        value_i32: None,
        error: Some(reason.to_string()),
    }
}
