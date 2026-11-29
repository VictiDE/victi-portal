//! Format and modifier negotiation between limen's buffer constraints and
//! a PipeWire consumer. Pure logic; `pods` turns it into SPA pods and
//! `stream` drives it.
//!
//! This follows what xdg-desktop-portal-wlr and xdg-desktop-portal-gnome do,
//! since that is what consumers (browsers, OBS, GStreamer) are written
//! against:
//!
//! 1. The stream offers one `EnumFormat` per pixel format the compositor can
//!    fill into a dmabuf, each with the compositor's modifiers as a choice
//!    marked `MANDATORY | DONT_FIXATE`, then one per format it can fill into
//!    shared memory, without a modifier. A consumer that can import dmabufs
//!    keeps the modifier property and intersects the list with its own; one
//!    that cannot drops those formats (a mandatory property it does not
//!    know) and takes a shared-memory format.
//! 2. If the format the consumer picked still carries a list of modifiers
//!    (it is not fixated, because of `DONT_FIXATE`), the producer fixates:
//!    it allocates a test buffer with the whole list and lets the allocator
//!    choose. The chosen modifier is offered again as the only one of that
//!    format (with the shared-memory formats behind it), and the consumer
//!    answers with a fixated format.
//! 3. A modifier the allocator could not use is never offered again; when
//!    none is left for a format, the format is offered for shared memory
//!    only. Allocation failing later (when PipeWire asks for buffers) does
//!    the same and renegotiates.

use std::collections::BTreeSet;

use crate::format::PixelFormat;

/// The implicit modifier: never offered, Vulkan cannot import it.
pub const MOD_INVALID: u64 = 0x00ff_ffff_ffff_ffff;
pub const MOD_LINEAR: u64 = 0;

/// What the compositor accepts for one capture session
/// (`ext_image_copy_capture_session_v1` constraints).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Constraints {
    /// Buffer size in pixels.
    pub size: (u32, u32),
    /// Formats for `wl_shm` buffers.
    pub shm: Vec<PixelFormat>,
    /// The device dmabufs must be allocated on (`dev_t`), if any.
    pub dmabuf_device: Option<u64>,
    /// Formats for dmabufs, each with its modifiers.
    pub dmabuf: Vec<(PixelFormat, Vec<u64>)>,
}

impl Constraints {
    pub fn modifiers(&self, format: PixelFormat) -> &[u64] {
        self.dmabuf
            .iter()
            .find(|(f, _)| *f == format)
            .map(|(_, m)| m.as_slice())
            .unwrap_or(&[])
    }
}

/// How an offered format carries its modifiers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Modifiers {
    /// A list for the consumer to intersect with its own
    /// (`MANDATORY | DONT_FIXATE`).
    Choose(Vec<u64>),
    /// The one modifier the producer fixated (`MANDATORY`).
    Fixed(u64),
}

/// One `EnumFormat` of the stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FormatOffer {
    pub format: PixelFormat,
    /// `None`: shared memory.
    pub modifiers: Option<Modifiers>,
}

/// The modifier part of the format the consumer picked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChosenModifier {
    Fixed(u64),
    /// Still a list: the producer must fixate.
    Choose(Vec<u64>),
}

/// The format the consumer picked (`param_changed` with `Format`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChosenFormat {
    pub format: PixelFormat,
    pub size: (u32, u32),
    pub modifier: Option<ChosenModifier>,
}

/// What the stream does next.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    /// Buffers in shared memory of this format.
    Shm(PixelFormat),
    /// dmabufs of this format and modifier.
    Dmabuf(PixelFormat, u64),
    /// Offer [`Negotiator::offers`] again and wait for the consumer.
    Renegotiate,
    /// Nothing we offer fits what the consumer picked.
    Fail(String),
}

/// Allocates a test dmabuf of `format` with one of `modifiers` and returns
/// the modifier the allocator chose, or `None` if none works.
pub trait TestAllocate {
    fn test_allocate(
        &mut self,
        format: PixelFormat,
        size: (u32, u32),
        modifiers: &[u64],
    ) -> Option<u64>;
}

impl<F: FnMut(PixelFormat, (u32, u32), &[u64]) -> Option<u64>> TestAllocate for F {
    fn test_allocate(
        &mut self,
        format: PixelFormat,
        size: (u32, u32),
        modifiers: &[u64],
    ) -> Option<u64> {
        self(format, size, modifiers)
    }
}

/// The negotiation state of one stream.
#[derive(Debug, Clone)]
pub struct Negotiator {
    constraints: Constraints,
    /// dmabufs may be used at all (a device exists, an allocator opened,
    /// not switched off).
    dmabuf: bool,
    /// Pairs the allocator could not use.
    rejected: BTreeSet<(PixelFormat, u64)>,
    fixated: Option<(PixelFormat, u64)>,
}

impl Negotiator {
    pub fn new(constraints: Constraints, dmabuf: bool) -> Self {
        let dmabuf = dmabuf && constraints.dmabuf_device.is_some();
        Self {
            constraints,
            dmabuf,
            rejected: BTreeSet::new(),
            fixated: None,
        }
    }

    pub fn constraints(&self) -> &Constraints {
        &self.constraints
    }

    pub fn size(&self) -> (u32, u32) {
        self.constraints.size
    }

    /// New constraints from the compositor. Returns whether the offers
    /// changed (and so must be announced again).
    pub fn set_constraints(&mut self, constraints: Constraints) -> bool {
        if constraints == self.constraints {
            return false;
        }
        let before = self.offers();
        let resized = constraints.size != self.constraints.size;
        let dmabuf_was_possible = self.dmabuf || self.constraints.dmabuf_device.is_some();
        self.dmabuf = dmabuf_was_possible && constraints.dmabuf_device.is_some();
        if constraints.size != self.constraints.size {
            // A fixation was made for the old size.
            self.fixated = None;
        }
        self.constraints = constraints;
        if let Some((format, modifier)) = self.fixated
            && !self.constraints.modifiers(format).contains(&modifier)
        {
            self.fixated = None;
        }
        resized || before != self.offers()
    }

    /// The modifiers of `format` that may be offered.
    fn usable_modifiers(&self, format: PixelFormat) -> Vec<u64> {
        if !self.dmabuf {
            return Vec::new();
        }
        let mut out: Vec<u64> = Vec::new();
        for &m in self.constraints.modifiers(format) {
            if m != MOD_INVALID && !self.rejected.contains(&(format, m)) && !out.contains(&m) {
                out.push(m);
            }
        }
        out
    }

    /// The `EnumFormat` params, in order of preference.
    pub fn offers(&self) -> Vec<FormatOffer> {
        let mut out = Vec::new();
        if let Some((format, modifier)) = self.fixated {
            out.push(FormatOffer {
                format,
                modifiers: Some(Modifiers::Fixed(modifier)),
            });
        } else {
            for format in PixelFormat::ALL {
                let modifiers = self.usable_modifiers(format);
                if !modifiers.is_empty() {
                    out.push(FormatOffer {
                        format,
                        modifiers: Some(Modifiers::Choose(modifiers)),
                    });
                }
            }
        }
        for format in PixelFormat::ALL {
            if self.constraints.shm.contains(&format) {
                out.push(FormatOffer {
                    format,
                    modifiers: None,
                });
            }
        }
        out
    }

    /// The consumer picked `chosen`.
    pub fn choose(&mut self, chosen: &ChosenFormat, alloc: &mut dyn TestAllocate) -> Step {
        if chosen.size != self.constraints.size {
            // Picked from offers of an older size.
            return Step::Renegotiate;
        }
        match &chosen.modifier {
            None => {
                if self.constraints.shm.contains(&chosen.format) {
                    Step::Shm(chosen.format)
                } else {
                    Step::Fail(format!(
                        "{} is not offered for shared memory",
                        chosen.format.name()
                    ))
                }
            }
            Some(ChosenModifier::Fixed(m)) => {
                if self.fixated == Some((chosen.format, *m))
                    || self.usable_modifiers(chosen.format).contains(m)
                {
                    self.fixated = Some((chosen.format, *m));
                    Step::Dmabuf(chosen.format, *m)
                } else {
                    // Not one we offer (any more): start over.
                    self.fixated = None;
                    Step::Renegotiate
                }
            }
            Some(ChosenModifier::Choose(list)) => {
                let ours = self.usable_modifiers(chosen.format);
                let candidates: Vec<u64> =
                    list.iter().copied().filter(|m| ours.contains(m)).collect();
                if candidates.is_empty() {
                    // Nothing in common: drop dmabufs of this format.
                    for m in ours {
                        self.rejected.insert((chosen.format, m));
                    }
                    self.fixated = None;
                    return Step::Renegotiate;
                }
                match alloc.test_allocate(chosen.format, self.constraints.size, &candidates) {
                    Some(m) if candidates.contains(&m) => {
                        self.fixated = Some((chosen.format, m));
                    }
                    Some(m) => {
                        // The allocator went its own way; treat as failure
                        // of the list except that one.
                        tracing::warn!(
                            modifier = m,
                            "the allocator chose a modifier not asked for"
                        );
                        for c in candidates {
                            self.rejected.insert((chosen.format, c));
                        }
                        self.fixated = None;
                    }
                    None => {
                        for c in candidates {
                            self.rejected.insert((chosen.format, c));
                        }
                        self.fixated = None;
                    }
                }
                Step::Renegotiate
            }
        }
    }

    /// Allocating the stream's buffers with this pair failed: never offer
    /// it again.
    pub fn allocation_failed(&mut self, format: PixelFormat, modifier: u64) {
        self.rejected.insert((format, modifier));
        if self.fixated == Some((format, modifier)) {
            self.fixated = None;
        }
    }

    /// Whether dmabufs may still be offered.
    pub fn dmabuf_possible(&self) -> bool {
        PixelFormat::ALL
            .into_iter()
            .any(|f| !self.usable_modifiers(f).is_empty())
    }
}

/// The kind of memory PipeWire buffers are made of.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BufferKind {
    /// `SPA_DATA_MemFd`: a memfd the producer allocates.
    MemFd,
    /// `SPA_DATA_DmaBuf`.
    DmaBuf,
}

/// The `Buffers` param.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BufferPlan {
    pub kind: BufferKind,
    /// Number of buffers: default, min, max.
    pub buffers: (u32, u32, u32),
    /// Data blocks (planes) per buffer.
    pub blocks: u32,
    /// Size of the shared-memory block in bytes (0 for dmabufs).
    pub size: u32,
    /// Row stride of the shared-memory block (0 for dmabufs).
    pub stride: u32,
}

/// Buffers for shared memory: tight rows of 4-byte pixels.
pub fn shm_plan(format: PixelFormat, size: (u32, u32)) -> BufferPlan {
    let stride = size.0 * format.bytes_per_pixel();
    BufferPlan {
        kind: BufferKind::MemFd,
        buffers: (4, 2, 8),
        blocks: 1,
        size: stride * size.1,
        stride,
    }
}

/// Buffers for dmabufs with `planes` memory planes.
pub fn dmabuf_plan(planes: u32) -> BufferPlan {
    BufferPlan {
        kind: BufferKind::DmaBuf,
        buffers: (4, 2, 8),
        blocks: planes.max(1),
        size: 0,
        stride: 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NV: u64 = 0x0300_0000_0060_6014;
    const NV2: u64 = 0x0300_0000_0060_6015;

    fn constraints() -> Constraints {
        Constraints {
            size: (640, 480),
            shm: vec![PixelFormat::Xrgb8888, PixelFormat::Argb8888],
            dmabuf_device: Some(0xe280),
            dmabuf: vec![
                (PixelFormat::Argb8888, vec![NV, MOD_LINEAR]),
                (
                    PixelFormat::Xrgb8888,
                    vec![NV, NV2, MOD_LINEAR, MOD_INVALID],
                ),
            ],
        }
    }

    fn chosen(format: PixelFormat, modifier: Option<ChosenModifier>) -> ChosenFormat {
        ChosenFormat {
            format,
            size: (640, 480),
            modifier,
        }
    }

    fn never(_: PixelFormat, _: (u32, u32), _: &[u64]) -> Option<u64> {
        panic!("no allocation expected")
    }

    #[test]
    fn dmabuf_offers_come_first_then_shm_in_preference_order() {
        let n = Negotiator::new(constraints(), true);
        let offers = n.offers();
        assert_eq!(
            offers,
            vec![
                FormatOffer {
                    format: PixelFormat::Xrgb8888,
                    // The implicit modifier is never offered.
                    modifiers: Some(Modifiers::Choose(vec![NV, NV2, MOD_LINEAR])),
                },
                FormatOffer {
                    format: PixelFormat::Argb8888,
                    modifiers: Some(Modifiers::Choose(vec![NV, MOD_LINEAR])),
                },
                FormatOffer {
                    format: PixelFormat::Xrgb8888,
                    modifiers: None,
                },
                FormatOffer {
                    format: PixelFormat::Argb8888,
                    modifiers: None,
                },
            ]
        );
    }

    #[test]
    fn without_a_device_or_allocator_only_shm_is_offered() {
        let mut c = constraints();
        c.dmabuf_device = None;
        let n = Negotiator::new(c, true);
        assert!(n.offers().iter().all(|o| o.modifiers.is_none()));
        let n = Negotiator::new(constraints(), false);
        assert!(n.offers().iter().all(|o| o.modifiers.is_none()));
        assert!(!n.dmabuf_possible());
    }

    #[test]
    fn a_shm_choice_is_taken_as_is() {
        let mut n = Negotiator::new(constraints(), true);
        assert_eq!(
            n.choose(&chosen(PixelFormat::Xrgb8888, None), &mut never),
            Step::Shm(PixelFormat::Xrgb8888)
        );
        assert!(matches!(
            n.choose(&chosen(PixelFormat::Abgr8888, None), &mut never),
            Step::Fail(_)
        ));
    }

    #[test]
    fn a_modifier_list_is_fixated_by_a_test_allocation() {
        let mut n = Negotiator::new(constraints(), true);
        let mut asked = Vec::new();
        let mut alloc = |f: PixelFormat, size: (u32, u32), m: &[u64]| {
            asked.push((f, size, m.to_vec()));
            Some(NV2)
        };
        // The consumer knows NV2 and linear only, and something we do not offer.
        let pick = chosen(
            PixelFormat::Xrgb8888,
            Some(ChosenModifier::Choose(vec![0x1234, NV2, MOD_LINEAR])),
        );
        assert_eq!(n.choose(&pick, &mut alloc), Step::Renegotiate);
        assert_eq!(
            asked,
            vec![(PixelFormat::Xrgb8888, (640, 480), vec![NV2, MOD_LINEAR])]
        );
        // Offered again: the fixated modifier alone, then shared memory.
        let offers = n.offers();
        assert_eq!(
            offers[0],
            FormatOffer {
                format: PixelFormat::Xrgb8888,
                modifiers: Some(Modifiers::Fixed(NV2)),
            }
        );
        assert!(offers[1..].iter().all(|o| o.modifiers.is_none()));
        // The consumer answers with the fixated format.
        let fixed = chosen(PixelFormat::Xrgb8888, Some(ChosenModifier::Fixed(NV2)));
        assert_eq!(
            n.choose(&fixed, &mut never),
            Step::Dmabuf(PixelFormat::Xrgb8888, NV2)
        );
    }

    #[test]
    fn a_failed_test_allocation_drops_those_modifiers() {
        let mut n = Negotiator::new(constraints(), true);
        let mut fail = |_: PixelFormat, _: (u32, u32), _: &[u64]| None;
        let pick = chosen(
            PixelFormat::Xrgb8888,
            Some(ChosenModifier::Choose(vec![NV, NV2, MOD_LINEAR])),
        );
        assert_eq!(n.choose(&pick, &mut fail), Step::Renegotiate);
        let offers = n.offers();
        // XRGB8888 is no longer offered as a dmabuf; ARGB8888 still is.
        assert_eq!(
            offers[0],
            FormatOffer {
                format: PixelFormat::Argb8888,
                modifiers: Some(Modifiers::Choose(vec![NV, MOD_LINEAR])),
            }
        );
        assert_eq!(
            offers
                .iter()
                .filter(|o| o.format == PixelFormat::Xrgb8888)
                .count(),
            1
        );
    }

    #[test]
    fn no_common_modifier_drops_the_format_for_dmabufs() {
        let mut n = Negotiator::new(constraints(), true);
        let pick = chosen(
            PixelFormat::Argb8888,
            Some(ChosenModifier::Choose(vec![0x42])),
        );
        assert_eq!(n.choose(&pick, &mut never), Step::Renegotiate);
        assert!(
            !n.offers()
                .iter()
                .any(|o| o.format == PixelFormat::Argb8888 && o.modifiers.is_some())
        );
    }

    #[test]
    fn a_fixed_modifier_we_do_not_offer_renegotiates() {
        let mut n = Negotiator::new(constraints(), true);
        let pick = chosen(PixelFormat::Xrgb8888, Some(ChosenModifier::Fixed(0x99)));
        assert_eq!(n.choose(&pick, &mut never), Step::Renegotiate);
        // A consumer that fixates by itself on one we offer is fine.
        let pick = chosen(PixelFormat::Xrgb8888, Some(ChosenModifier::Fixed(NV)));
        assert_eq!(
            n.choose(&pick, &mut never),
            Step::Dmabuf(PixelFormat::Xrgb8888, NV)
        );
    }

    #[test]
    fn allocation_failure_later_falls_back() {
        let mut n = Negotiator::new(constraints(), true);
        let pick = chosen(PixelFormat::Argb8888, Some(ChosenModifier::Fixed(NV)));
        assert_eq!(
            n.choose(&pick, &mut never),
            Step::Dmabuf(PixelFormat::Argb8888, NV)
        );
        n.allocation_failed(PixelFormat::Argb8888, NV);
        n.allocation_failed(PixelFormat::Argb8888, MOD_LINEAR);
        for m in [NV, NV2, MOD_LINEAR] {
            n.allocation_failed(PixelFormat::Xrgb8888, m);
        }
        assert!(!n.dmabuf_possible());
        assert!(n.offers().iter().all(|o| o.modifiers.is_none()));
    }

    #[test]
    fn a_stale_size_renegotiates_and_new_constraints_reset_the_fixation() {
        let mut n = Negotiator::new(constraints(), true);
        let mut alloc = |_: PixelFormat, _: (u32, u32), m: &[u64]| Some(m[0]);
        let pick = chosen(
            PixelFormat::Xrgb8888,
            Some(ChosenModifier::Choose(vec![NV])),
        );
        assert_eq!(n.choose(&pick, &mut alloc), Step::Renegotiate);
        let mut bigger = constraints();
        bigger.size = (800, 600);
        assert!(n.set_constraints(bigger.clone()));
        assert!(!n.set_constraints(bigger));
        assert_eq!(
            n.choose(&chosen(PixelFormat::Xrgb8888, None), &mut never),
            Step::Renegotiate
        );
        assert!(matches!(
            n.offers()[0].modifiers,
            Some(Modifiers::Choose(_))
        ));
    }

    #[test]
    fn a_new_size_alone_is_a_change() {
        let mut n = Negotiator::new(constraints(), false);
        let mut smaller = constraints();
        smaller.size = (89, 416);
        assert!(n.set_constraints(smaller));
        assert_eq!(n.size(), (89, 416));
    }

    #[test]
    fn plans() {
        let p = shm_plan(PixelFormat::Xrgb8888, (640, 480));
        assert_eq!((p.stride, p.size, p.blocks), (2560, 2560 * 480, 1));
        assert_eq!(dmabuf_plan(2).blocks, 2);
    }
}
