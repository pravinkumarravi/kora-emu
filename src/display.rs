//! Capability-gated Zircon display / Flatland-Scenic stub.
//!
//! Models opaque display/view handles, VMO-backed buffer metadata, strict
//! stride/bounds validation, and `Present` fence accounting without any raw
//! pointers or `unsafe` code.

use std::collections::BTreeMap;
use std::fmt;

use crate::hardware::Framebuffer;

/// Maximum stub framebuffer dimension to prevent pathological allocations.
pub const MAX_DISPLAY_DIM: u32 = 4096;

/// Reserved trace pseudo-ID for display audit events in `.ktrace` (does NOT
/// alter or collide with `vm_isa::host_abi` IDs `0..=4`).
pub const TRACE_DISPLAY_ID: u16 = 0x0100;

/// Opaque handle token modeling a Zircon display/coordinator handle.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct DisplayHandleId(pub u32);

/// Supported stub pixel formats.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PixelFormat {
    Rgba8,
}

/// Metadata for a simulated VMO-backed framebuffer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VmoStub {
    pub id: u32,
    pub width: u32,
    pub height: u32,
    pub stride_bytes: u32,
    pub format: PixelFormat,
    pub generation: u16,
}

/// Collection of imported VMO buffer stubs.
#[derive(Debug, Default)]
pub struct BufferCollectionStub {
    pub buffers: BTreeMap<u32, VmoStub>,
    pub next_generation: u16,
}

/// Stubbed Scenic / Flatland compositor lifecycle operations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FlatlandOp {
    CreateView {
        view_id: u32,
    },
    ImportBuffer {
        vmo_id: u32,
        width: u32,
        height: u32,
        stride_bytes: u32,
    },
    SetRegion {
        view_id: u32,
        x: u32,
        y: u32,
        w: u32,
        h: u32,
    },
    Present {
        acquire_fence_id: u32,
        release_fence_id: u32,
    },
}

impl FlatlandOp {
    #[must_use]
    pub const fn denied_tag(self) -> &'static str {
        match self {
            Self::CreateView { .. } => "DENIED:DISPLAY_CREATE_VIEW",
            Self::ImportBuffer { .. } => "DENIED:DISPLAY_IMPORT",
            Self::SetRegion { .. } => "DENIED:DISPLAY_SET_REGION",
            Self::Present { .. } => "DENIED:DISPLAY_PRESENT",
        }
    }

    #[must_use]
    pub const fn ok_tag(self) -> &'static str {
        match self {
            Self::CreateView { .. } => "DISPLAY_CREATE_VIEW",
            Self::ImportBuffer { .. } => "DISPLAY_IMPORT",
            Self::SetRegion { .. } => "DISPLAY_SET_REGION",
            Self::Present { .. } => "DISPLAY_PRESENT",
        }
    }
}

/// Typed errors returned by the display stub on invalid dimensions or handles.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DisplayError {
    CapabilityDenied,
    ZeroDimension,
    DimensionTooLarge,
    InvalidStride,
    StrideOverflow,
    UnknownView(u32),
    NoActiveBuffer,
    RegionOutOfBounds,
}

impl fmt::Display for DisplayError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::CapabilityDenied => write!(f, "display capability not routed"),
            Self::ZeroDimension => write!(f, "display buffer dimensions must be non-zero"),
            Self::DimensionTooLarge => write!(f, "display dimension exceeds max {MAX_DISPLAY_DIM}"),
            Self::InvalidStride => write!(f, "stride_bytes smaller than width * 4"),
            Self::StrideOverflow => write!(f, "width/stride multiplication overflowed"),
            Self::UnknownView(v) => write!(f, "unknown Flatland view id {v}"),
            Self::NoActiveBuffer => write!(f, "no imported buffer available for region check"),
            Self::RegionOutOfBounds => write!(f, "display region exceeds imported buffer bounds"),
        }
    }
}

impl std::error::Error for DisplayError {}

/// Stubbed Flatland compositor state.
#[derive(Debug, Default)]
pub struct DisplayCompositorStub {
    pub handle: Option<DisplayHandleId>,
    pub views: Vec<u32>,
    pub active_view: Option<u32>,
    pub active_buffer: Option<u32>,
    pub buffers: BufferCollectionStub,
    pub last_region: Option<(u32, u32, u32, u32)>,
    pub present_count: u64,
    pub last_acquire_fence: Option<u32>,
    pub last_release_fence: Option<u32>,
}

impl DisplayCompositorStub {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Apply a [`FlatlandOp`] with strict checked bounds and overflow validation.
    pub fn apply(
        &mut self,
        op: FlatlandOp,
        fb: Option<&mut Framebuffer>,
    ) -> Result<(), DisplayError> {
        match op {
            FlatlandOp::CreateView { view_id } => {
                if !self.views.contains(&view_id) {
                    self.views.push(view_id);
                }
                self.active_view = Some(view_id);
                Ok(())
            }
            FlatlandOp::ImportBuffer {
                vmo_id,
                width,
                height,
                stride_bytes,
            } => {
                if width == 0 || height == 0 {
                    return Err(DisplayError::ZeroDimension);
                }
                if width > MAX_DISPLAY_DIM || height > MAX_DISPLAY_DIM {
                    return Err(DisplayError::DimensionTooLarge);
                }
                let min_stride = width.checked_mul(4).ok_or(DisplayError::StrideOverflow)?;
                if stride_bytes < min_stride {
                    return Err(DisplayError::InvalidStride);
                }
                let _total_bytes = stride_bytes
                    .checked_mul(height)
                    .ok_or(DisplayError::StrideOverflow)?;

                let generation = self.buffers.next_generation;
                self.buffers.next_generation = self.buffers.next_generation.wrapping_add(1);
                self.buffers.buffers.insert(
                    vmo_id,
                    VmoStub {
                        id: vmo_id,
                        width,
                        height,
                        stride_bytes,
                        format: PixelFormat::Rgba8,
                        generation,
                    },
                );
                self.active_buffer = Some(vmo_id);
                Ok(())
            }
            FlatlandOp::SetRegion {
                view_id,
                x,
                y,
                w,
                h,
            } => {
                if !self.views.contains(&view_id) {
                    return Err(DisplayError::UnknownView(view_id));
                }
                let buf_id = self.active_buffer.ok_or(DisplayError::NoActiveBuffer)?;
                let buf = self
                    .buffers
                    .buffers
                    .get(&buf_id)
                    .ok_or(DisplayError::NoActiveBuffer)?;
                let x_end = x.checked_add(w).ok_or(DisplayError::RegionOutOfBounds)?;
                let y_end = y.checked_add(h).ok_or(DisplayError::RegionOutOfBounds)?;
                if x_end > buf.width || y_end > buf.height {
                    return Err(DisplayError::RegionOutOfBounds);
                }
                self.last_region = Some((x, y, w, h));
                Ok(())
            }
            FlatlandOp::Present {
                acquire_fence_id,
                release_fence_id,
            } => {
                self.present_count = self.present_count.saturating_add(1);
                self.last_acquire_fence = Some(acquire_fence_id);
                self.last_release_fence = Some(release_fence_id);
                if let Some(target_fb) = fb
                    && let Some((rx, ry, rw, rh)) = self.last_region
                {
                    let x_max = rx.saturating_add(rw).min(target_fb.width);
                    let y_max = ry.saturating_add(rh).min(target_fb.height);
                    for py in ry.min(target_fb.height)..y_max {
                        for px in rx.min(target_fb.width)..x_max {
                            target_fb.set_pixel(px, py, 34, 197, 94, 255);
                        }
                    }
                }
                Ok(())
            }
        }
    }
}
