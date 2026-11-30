//! SPA pods for the stream's params: `EnumFormat` from a
//! [`FormatOffer`], the picked `Format` back into a [`ChosenFormat`],
//! `Buffers` and `Meta`. Serialization only; no PipeWire connection needed,
//! so all of it is unit-tested.

use std::io::Cursor;

use libspa::{
    pod::{
        ChoiceValue, Object, Pod, Property, PropertyFlags, Value, deserialize::PodDeserializer,
        serialize::PodSerializer,
    },
    utils::{Choice, ChoiceEnum, ChoiceFlags, Fraction, Id, Rectangle},
};
use libspa_sys as spa_sys;

use crate::{
    format::PixelFormat,
    negotiate::{BufferKind, BufferPlan, ChosenFormat, ChosenModifier, FormatOffer, Modifiers},
};

/// Serializes an object pod.
pub fn serialize(object: Object) -> Vec<u8> {
    PodSerializer::serialize(Cursor::new(Vec::new()), &Value::Object(object))
        .expect("serializing a pod into memory")
        .0
        .into_inner()
}

/// The bytes of a pod as a `Pod` reference.
pub fn as_pod(bytes: &[u8]) -> &Pod {
    Pod::from_bytes(bytes).expect("a serialized pod")
}

fn prop(key: u32, value: Value) -> Property {
    Property {
        key,
        flags: PropertyFlags::empty(),
        value,
    }
}

/// One `EnumFormat`: raw video of `offer.format` at `size`, a variable
/// frame rate (0/1) up to `max_fps`.
pub fn enum_format(offer: &FormatOffer, size: (u32, u32), max_fps: u32) -> Vec<u8> {
    let max_fps = max_fps.max(1);
    let mut properties = vec![
        prop(
            spa_sys::SPA_FORMAT_mediaType,
            Value::Id(Id(spa_sys::SPA_MEDIA_TYPE_video)),
        ),
        prop(
            spa_sys::SPA_FORMAT_mediaSubtype,
            Value::Id(Id(spa_sys::SPA_MEDIA_SUBTYPE_raw)),
        ),
        prop(
            spa_sys::SPA_FORMAT_VIDEO_format,
            Value::Id(Id(offer.format.spa())),
        ),
    ];
    match &offer.modifiers {
        None => {}
        Some(Modifiers::Fixed(m)) => properties.push(Property {
            key: spa_sys::SPA_FORMAT_VIDEO_modifier,
            flags: PropertyFlags::MANDATORY,
            value: Value::Long(*m as i64),
        }),
        Some(Modifiers::Choose(list)) => {
            let values: Vec<i64> = list.iter().map(|m| *m as i64).collect();
            properties.push(Property {
                key: spa_sys::SPA_FORMAT_VIDEO_modifier,
                flags: PropertyFlags::MANDATORY | PropertyFlags::DONT_FIXATE,
                value: Value::Choice(ChoiceValue::Long(Choice(
                    ChoiceFlags::empty(),
                    ChoiceEnum::Enum {
                        default: values[0],
                        alternatives: values.clone(),
                    },
                ))),
            });
        }
    }
    properties.push(prop(
        spa_sys::SPA_FORMAT_VIDEO_size,
        Value::Rectangle(Rectangle {
            width: size.0,
            height: size.1,
        }),
    ));
    properties.push(prop(
        spa_sys::SPA_FORMAT_VIDEO_framerate,
        Value::Fraction(Fraction { num: 0, denom: 1 }),
    ));
    properties.push(prop(
        spa_sys::SPA_FORMAT_VIDEO_maxFramerate,
        Value::Choice(ChoiceValue::Fraction(Choice(
            ChoiceFlags::empty(),
            ChoiceEnum::Range {
                default: Fraction {
                    num: max_fps,
                    denom: 1,
                },
                min: Fraction { num: 1, denom: 1 },
                max: Fraction {
                    num: max_fps,
                    denom: 1,
                },
            },
        ))),
    ));
    serialize(Object {
        type_: spa_sys::SPA_TYPE_OBJECT_Format,
        id: spa_sys::SPA_PARAM_EnumFormat,
        properties,
    })
}

/// Why a `Format` param could not be read.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum FormatError {
    #[error("the param is not an object pod")]
    NotAnObject,
    #[error("not raw video")]
    NotRawVideo,
    #[error("video format {0} is not one we offer")]
    UnknownFormat(u32),
    #[error("no video format")]
    NoFormat,
    #[error("no size")]
    NoSize,
}

fn id_of(value: &Value) -> Option<u32> {
    match value {
        Value::Id(Id(v)) => Some(*v),
        Value::Choice(ChoiceValue::Id(Choice(_, ChoiceEnum::None(Id(v))))) => Some(*v),
        Value::Choice(ChoiceValue::Id(Choice(_, ChoiceEnum::Enum { default, .. }))) => {
            Some(default.0)
        }
        _ => None,
    }
}

fn modifier_of(property: &Property) -> Option<ChosenModifier> {
    match &property.value {
        Value::Long(v) => Some(ChosenModifier::Fixed(*v as u64)),
        Value::Choice(ChoiceValue::Long(Choice(_, choice))) => match choice {
            ChoiceEnum::None(v) => Some(ChosenModifier::Fixed(*v as u64)),
            ChoiceEnum::Enum {
                default,
                alternatives,
            } => {
                let mut list: Vec<u64> = Vec::new();
                for v in std::iter::once(default).chain(alternatives) {
                    let v = *v as u64;
                    if !list.contains(&v) {
                        list.push(v);
                    }
                }
                if list.len() == 1 && !property.flags.contains(PropertyFlags::DONT_FIXATE) {
                    Some(ChosenModifier::Fixed(list[0]))
                } else {
                    Some(ChosenModifier::Choose(list))
                }
            }
            _ => None,
        },
        _ => None,
    }
}

/// Reads the `Format` the consumer picked.
pub fn parse_format(pod: &Pod) -> Result<ChosenFormat, FormatError> {
    let (_, value) = PodDeserializer::deserialize_any_from(pod.as_bytes())
        .map_err(|_| FormatError::NotAnObject)?;
    let Value::Object(object) = value else {
        return Err(FormatError::NotAnObject);
    };
    let mut media = (None, None);
    let mut format = None;
    let mut size = None;
    let mut modifier = None;
    for p in &object.properties {
        match p.key {
            spa_sys::SPA_FORMAT_mediaType => media.0 = id_of(&p.value),
            spa_sys::SPA_FORMAT_mediaSubtype => media.1 = id_of(&p.value),
            spa_sys::SPA_FORMAT_VIDEO_format => format = id_of(&p.value),
            spa_sys::SPA_FORMAT_VIDEO_size => {
                if let Value::Rectangle(r) = &p.value {
                    size = Some((r.width, r.height));
                } else if let Value::Choice(ChoiceValue::Rectangle(Choice(_, c))) = &p.value {
                    size = Some(match c {
                        ChoiceEnum::None(r)
                        | ChoiceEnum::Range { default: r, .. }
                        | ChoiceEnum::Step { default: r, .. }
                        | ChoiceEnum::Enum { default: r, .. }
                        | ChoiceEnum::Flags { default: r, .. } => (r.width, r.height),
                    });
                }
            }
            spa_sys::SPA_FORMAT_VIDEO_modifier => modifier = modifier_of(p),
            _ => {}
        }
    }
    if media
        != (
            Some(spa_sys::SPA_MEDIA_TYPE_video),
            Some(spa_sys::SPA_MEDIA_SUBTYPE_raw),
        )
    {
        return Err(FormatError::NotRawVideo);
    }
    let format = format.ok_or(FormatError::NoFormat)?;
    let format = PixelFormat::from_spa(format).ok_or(FormatError::UnknownFormat(format))?;
    Ok(ChosenFormat {
        format,
        size: size.ok_or(FormatError::NoSize)?,
        modifier,
    })
}

/// The most frames a second the consumer's `Format` allows
/// (`maxFramerate`; a variable rate, `framerate` 0/1, is what the portal
/// offers), if it says.
pub fn max_framerate(pod: &Pod) -> Option<f64> {
    let (_, Value::Object(object)) = PodDeserializer::deserialize_any_from(pod.as_bytes()).ok()?
    else {
        return None;
    };
    let fraction = object
        .properties
        .iter()
        .find(|p| p.key == spa_sys::SPA_FORMAT_VIDEO_maxFramerate)
        .and_then(|p| match &p.value {
            Value::Fraction(f) => Some(*f),
            Value::Choice(ChoiceValue::Fraction(Choice(_, c))) => Some(match c {
                ChoiceEnum::None(f)
                | ChoiceEnum::Range { default: f, .. }
                | ChoiceEnum::Step { default: f, .. }
                | ChoiceEnum::Enum { default: f, .. }
                | ChoiceEnum::Flags { default: f, .. } => *f,
            }),
            _ => None,
        })?;
    (fraction.num > 0 && fraction.denom > 0)
        .then(|| f64::from(fraction.num) / f64::from(fraction.denom))
}

/// `1 << SPA_DATA_*` for a buffer kind.
pub fn data_type_mask(kind: BufferKind) -> i32 {
    let bit = match kind {
        BufferKind::MemFd => spa_sys::SPA_DATA_MemFd,
        BufferKind::DmaBuf => spa_sys::SPA_DATA_DmaBuf,
    };
    (1u32 << bit) as i32
}

/// The `Buffers` param.
pub fn buffers(plan: &BufferPlan) -> Vec<u8> {
    let (default, min, max) = plan.buffers;
    let data_type = data_type_mask(plan.kind);
    let mut properties = vec![
        prop(
            spa_sys::SPA_PARAM_BUFFERS_buffers,
            Value::Choice(ChoiceValue::Int(Choice(
                ChoiceFlags::empty(),
                ChoiceEnum::Range {
                    default: default as i32,
                    min: min as i32,
                    max: max as i32,
                },
            ))),
        ),
        prop(
            spa_sys::SPA_PARAM_BUFFERS_blocks,
            Value::Int(plan.blocks as i32),
        ),
    ];
    if plan.kind == BufferKind::MemFd {
        properties.push(prop(
            spa_sys::SPA_PARAM_BUFFERS_size,
            Value::Int(plan.size as i32),
        ));
        properties.push(prop(
            spa_sys::SPA_PARAM_BUFFERS_stride,
            Value::Int(plan.stride as i32),
        ));
        properties.push(prop(spa_sys::SPA_PARAM_BUFFERS_align, Value::Int(16)));
    }
    properties.push(prop(
        spa_sys::SPA_PARAM_BUFFERS_dataType,
        Value::Choice(ChoiceValue::Int(Choice(
            ChoiceFlags::empty(),
            ChoiceEnum::Flags {
                default: data_type,
                flags: vec![],
            },
        ))),
    ));
    serialize(Object {
        type_: spa_sys::SPA_TYPE_OBJECT_ParamBuffers,
        id: spa_sys::SPA_PARAM_Buffers,
        properties,
    })
}

/// Most damage rectangles a buffer carries.
pub const MAX_DAMAGE_REGIONS: usize = 16;

/// The `Meta` params: a header (timestamps, sequence) and video damage.
/// The largest cursor image the cursor meta carries, a side.
pub const CURSOR_MAX: u32 = 64;

/// The cursor meta's size: the cursor, its bitmap's header, and a
/// [`CURSOR_MAX`]² RGBA image.
pub fn cursor_meta_size() -> usize {
    std::mem::size_of::<spa_sys::spa_meta_cursor>()
        + std::mem::size_of::<spa_sys::spa_meta_bitmap>()
        + (CURSOR_MAX * CURSOR_MAX * 4) as usize
}

/// `SPA_META_Cursor` (cursor mode "metadata"): the pointer's position and
/// image in each buffer.
pub fn cursor_meta() -> Vec<u8> {
    serialize(Object {
        type_: spa_sys::SPA_TYPE_OBJECT_ParamMeta,
        id: spa_sys::SPA_PARAM_Meta,
        properties: vec![
            prop(
                spa_sys::SPA_PARAM_META_type,
                Value::Id(Id(spa_sys::SPA_META_Cursor)),
            ),
            prop(
                spa_sys::SPA_PARAM_META_size,
                Value::Int(cursor_meta_size() as i32),
            ),
        ],
    })
}

pub fn metas() -> Vec<Vec<u8>> {
    let header = serialize(Object {
        type_: spa_sys::SPA_TYPE_OBJECT_ParamMeta,
        id: spa_sys::SPA_PARAM_Meta,
        properties: vec![
            prop(
                spa_sys::SPA_PARAM_META_type,
                Value::Id(Id(spa_sys::SPA_META_Header)),
            ),
            prop(
                spa_sys::SPA_PARAM_META_size,
                Value::Int(std::mem::size_of::<spa_sys::spa_meta_header>() as i32),
            ),
        ],
    });
    let region = std::mem::size_of::<spa_sys::spa_meta_region>() as i32;
    let damage = serialize(Object {
        type_: spa_sys::SPA_TYPE_OBJECT_ParamMeta,
        id: spa_sys::SPA_PARAM_Meta,
        properties: vec![
            prop(
                spa_sys::SPA_PARAM_META_type,
                Value::Id(Id(spa_sys::SPA_META_VideoDamage)),
            ),
            prop(
                spa_sys::SPA_PARAM_META_size,
                Value::Choice(ChoiceValue::Int(Choice(
                    ChoiceFlags::empty(),
                    ChoiceEnum::Range {
                        default: region * MAX_DAMAGE_REGIONS as i32,
                        min: region,
                        max: region * MAX_DAMAGE_REGIONS as i32,
                    },
                ))),
            ),
        ],
    });
    vec![header, damage]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::negotiate::{dmabuf_plan, shm_plan};

    fn round_trip(offer: FormatOffer) -> ChosenFormat {
        let bytes = enum_format(&offer, (640, 480), 60);
        parse_format(as_pod(&bytes)).unwrap()
    }

    #[test]
    fn shm_offer_reads_back_without_modifier() {
        let chosen = round_trip(FormatOffer {
            format: PixelFormat::Xbgr8888,
            modifiers: None,
        });
        assert_eq!(
            chosen,
            ChosenFormat {
                format: PixelFormat::Xbgr8888,
                size: (640, 480),
                modifier: None
            }
        );
    }

    #[test]
    fn the_offered_frame_rate_reads_back() {
        let offer = FormatOffer {
            format: PixelFormat::Xrgb8888,
            modifiers: None,
        };
        let bytes = enum_format(&offer, (640, 480), 30);
        assert_eq!(max_framerate(as_pod(&bytes)), Some(30.0));
    }

    #[test]
    fn modifier_choice_reads_back_as_a_list_to_fixate() {
        let chosen = round_trip(FormatOffer {
            format: PixelFormat::Xrgb8888,
            modifiers: Some(Modifiers::Choose(vec![0x0300_0000_0060_6014, 0])),
        });
        assert_eq!(
            chosen.modifier,
            Some(ChosenModifier::Choose(vec![0x0300_0000_0060_6014, 0]))
        );
        // Even a list of one stays a list while DONT_FIXATE is set.
        let chosen = round_trip(FormatOffer {
            format: PixelFormat::Xrgb8888,
            modifiers: Some(Modifiers::Choose(vec![0])),
        });
        assert_eq!(chosen.modifier, Some(ChosenModifier::Choose(vec![0])));
    }

    #[test]
    fn fixed_modifier_reads_back_fixed() {
        let chosen = round_trip(FormatOffer {
            format: PixelFormat::Argb8888,
            modifiers: Some(Modifiers::Fixed(u64::MAX >> 8)),
        });
        assert_eq!(chosen.modifier, Some(ChosenModifier::Fixed(u64::MAX >> 8)));
        assert_eq!(chosen.format, PixelFormat::Argb8888);
    }

    #[test]
    fn enum_format_has_the_flags_consumers_look_for() {
        let bytes = enum_format(
            &FormatOffer {
                format: PixelFormat::Xrgb8888,
                modifiers: Some(Modifiers::Choose(vec![1, 2])),
            },
            (100, 50),
            30,
        );
        let (_, Value::Object(object)) = PodDeserializer::deserialize_any_from(&bytes).unwrap()
        else {
            panic!("not an object")
        };
        assert_eq!(object.id, spa_sys::SPA_PARAM_EnumFormat);
        let modifier = object
            .properties
            .iter()
            .find(|p| p.key == spa_sys::SPA_FORMAT_VIDEO_modifier)
            .unwrap();
        assert!(modifier.flags.contains(PropertyFlags::MANDATORY));
        assert!(modifier.flags.contains(PropertyFlags::DONT_FIXATE));
        let rate = object
            .properties
            .iter()
            .find(|p| p.key == spa_sys::SPA_FORMAT_VIDEO_framerate)
            .unwrap();
        assert!(matches!(
            rate.value,
            Value::Fraction(Fraction { num: 0, denom: 1 })
        ));
    }

    #[test]
    fn other_media_is_rejected() {
        let bytes = serialize(Object {
            type_: spa_sys::SPA_TYPE_OBJECT_Format,
            id: spa_sys::SPA_PARAM_Format,
            properties: vec![prop(
                spa_sys::SPA_FORMAT_mediaType,
                Value::Id(Id(spa_sys::SPA_MEDIA_TYPE_audio)),
            )],
        });
        assert_eq!(parse_format(as_pod(&bytes)), Err(FormatError::NotRawVideo));
    }

    #[test]
    fn buffer_params_name_the_data_type() {
        for plan in [shm_plan(PixelFormat::Xrgb8888, (10, 10)), dmabuf_plan(1)] {
            let bytes = buffers(&plan);
            let (_, Value::Object(object)) = PodDeserializer::deserialize_any_from(&bytes).unwrap()
            else {
                panic!("not an object")
            };
            let data_type = object
                .properties
                .iter()
                .find(|p| p.key == spa_sys::SPA_PARAM_BUFFERS_dataType)
                .unwrap();
            let expected = data_type_mask(plan.kind);
            match &data_type.value {
                Value::Choice(ChoiceValue::Int(Choice(_, ChoiceEnum::Flags { default, .. }))) => {
                    assert_eq!(*default, expected)
                }
                other => panic!("dataType is {other:?}"),
            }
        }
        assert_eq!(metas().len(), 2);
        let cursor = cursor_meta();
        assert!(Pod::from_bytes(&cursor).is_some());
        assert_eq!(cursor_meta_size(), 28 + 20 + 64 * 64 * 4);
    }
}
