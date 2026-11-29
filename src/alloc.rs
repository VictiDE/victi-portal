//! dmabufs for PipeWire buffers, allocated with GBM on the device limen
//! names in a capture session's `dmabuf_device`.

use std::{fs::File, os::unix::fs::MetadataExt, path::PathBuf};

use anyhow::Context;
use drm_fourcc::{DrmFourcc, DrmModifier};
use gbm::{BufferObject, BufferObjectFlags};

use crate::{capture::Plane, format::PixelFormat};

/// A dmabuf just allocated.
pub struct Allocated {
    pub modifier: u64,
    pub planes: Vec<Plane>,
    /// Kept for the buffer's life; the planes' fds hold the memory anyway.
    pub _bo: BufferObject<()>,
}

pub struct DmabufAllocator {
    device: gbm::Device<File>,
    pub dev: u64,
    pub path: PathBuf,
}

impl std::fmt::Debug for DmabufAllocator {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DmabufAllocator")
            .field("path", &self.path)
            .finish()
    }
}

impl DmabufAllocator {
    /// Opens the DRM node whose device number is `dev`: the render node
    /// if `dev` is one, else the node itself.
    pub fn open(dev: u64) -> anyhow::Result<Self> {
        let mut nodes: Vec<PathBuf> = std::fs::read_dir("/dev/dri")
            .context("listing /dev/dri")?
            .filter_map(|e| e.ok().map(|e| e.path()))
            .collect();
        nodes.sort();
        let path = nodes
            .into_iter()
            .find(|p| std::fs::metadata(p).is_ok_and(|m| m.rdev() == dev))
            .with_context(|| format!("no DRM node with device number {dev:#x}"))?;
        let file = File::options()
            .read(true)
            .write(true)
            .open(&path)
            .with_context(|| format!("opening {}", path.display()))?;
        let device = gbm::Device::new(file).context("creating a GBM device")?;
        Ok(Self { device, dev, path })
    }

    /// Allocates a buffer the compositor can render into, with one of
    /// `modifiers` (GBM chooses).
    pub fn allocate(
        &self,
        format: PixelFormat,
        size: (u32, u32),
        modifiers: &[u64],
    ) -> anyhow::Result<Allocated> {
        let fourcc = DrmFourcc::try_from(format.drm())
            .map_err(|_| anyhow::anyhow!("{} has no DRM fourcc", format.name()))?;
        let flags = if modifiers == [crate::negotiate::MOD_LINEAR] {
            BufferObjectFlags::RENDERING | BufferObjectFlags::LINEAR
        } else {
            BufferObjectFlags::RENDERING
        };
        let bo = self
            .device
            .create_buffer_object_with_modifiers2::<()>(
                size.0,
                size.1,
                fourcc,
                modifiers.iter().map(|m| DrmModifier::from(*m)),
                flags,
            )
            .with_context(|| {
                format!(
                    "allocating {}x{} {} with modifiers {modifiers:x?}",
                    size.0,
                    size.1,
                    format.name()
                )
            })?;
        let modifier = u64::from(bo.modifier());
        let mut planes = Vec::new();
        for i in 0..bo.plane_count() as i32 {
            planes.push(Plane {
                fd: bo.fd_for_plane(i).context("exporting a plane")?,
                offset: bo.offset(i),
                stride: bo.stride_for_plane(i),
            });
        }
        Ok(Allocated {
            modifier,
            planes,
            _bo: bo,
        })
    }

    /// The modifier GBM picks from `modifiers`, by allocating and dropping
    /// a test buffer.
    pub fn test_allocate(
        &self,
        format: PixelFormat,
        size: (u32, u32),
        modifiers: &[u64],
    ) -> Option<u64> {
        match self.allocate(format, size, modifiers) {
            Ok(a) => Some(a.modifier),
            Err(err) => {
                tracing::info!("test allocation failed: {err:#}");
                None
            }
        }
    }

    /// Memory planes of a buffer with this format and modifier.
    pub fn plane_count(&self, format: PixelFormat, size: (u32, u32), modifier: u64) -> Option<u32> {
        self.allocate(format, size, &[modifier])
            .ok()
            .map(|a| a.planes.len() as u32)
    }
}
