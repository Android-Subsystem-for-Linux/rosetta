//! Platform-independent VA-API codec capability model, entrypoint matrix, and config attribute
//! resolution shared between the Linux driver and host unit tests.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Codec {
    H264 = 0,
    Hevc = 1,
    Vp8 = 2,
    Vp9 = 3,
    Av1 = 4,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CodecProfile {
    H264ConstrainedBaseline,
    H264Baseline,
    H264Main,
    H264High,
    HevcMain,
    HevcMain10,
    Vp8,
    Vp9Profile0,
    Vp9Profile2,
    Av1Profile0,
}

impl CodecProfile {
    pub(crate) const ALL_ENUMERABLE: [Self; 9] = [
        Self::H264ConstrainedBaseline,
        Self::H264Main,
        Self::H264High,
        Self::HevcMain,
        Self::HevcMain10,
        Self::Vp8,
        Self::Vp9Profile0,
        Self::Vp9Profile2,
        Self::Av1Profile0,
    ];

    pub(crate) const fn codec(self) -> Codec {
        match self {
            Self::H264ConstrainedBaseline
            | Self::H264Baseline
            | Self::H264Main
            | Self::H264High => Codec::H264,
            Self::HevcMain | Self::HevcMain10 => Codec::Hevc,
            Self::Vp8 => Codec::Vp8,
            Self::Vp9Profile0 | Self::Vp9Profile2 => Codec::Vp9,
            Self::Av1Profile0 => Codec::Av1,
        }
    }

    pub(crate) const fn is_10bit(self) -> bool {
        matches!(self, Self::HevcMain10 | Self::Vp9Profile2)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CodecEntrypoint {
    Decode,
    EncodeSlice,
    EncodeSliceLp,
}

impl CodecEntrypoint {
    pub(crate) const fn is_encode(self) -> bool {
        matches!(self, Self::EncodeSlice | Self::EncodeSliceLp)
    }
}

#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct DecCaps {
    pub codecs: [Option<(u32, u32)>; 5],
    pub has_p010: bool,
}

impl DecCaps {
    pub(crate) fn has(&self, codec: Codec) -> bool {
        self.codecs[codec as usize].is_some()
    }

    pub(crate) fn max_dims(&self, codec: Codec) -> (u32, u32) {
        self.codecs[codec as usize].unwrap_or((3840, 2160))
    }

    pub(crate) fn any(&self) -> bool {
        self.codecs.iter().any(Option::is_some)
    }
}

#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct EncInputFormats {
    pub nv12: bool,
    pub abgr32: bool,
    pub xbgr32: bool,
    pub argb32: bool,
    pub xrgb32: bool,
    pub rgba32: bool,
    pub rgbx32: bool,
}

#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct EncCaps {
    pub h264: Option<(u32, u32)>,
    pub hevc: Option<(u32, u32)>,
    pub inputs: EncInputFormats,
}

impl EncCaps {
    pub(crate) const fn has(&self, codec: Codec) -> bool {
        match codec {
            Codec::H264 => self.h264.is_some(),
            Codec::Hevc => self.hevc.is_some(),
            Codec::Vp8 | Codec::Vp9 | Codec::Av1 => false,
        }
    }

    pub(crate) fn max_dims(&self, codec: Codec) -> (u32, u32) {
        match codec {
            Codec::H264 => self.h264.unwrap_or((3840, 2160)),
            Codec::Hevc => self.hevc.unwrap_or((3840, 2160)),
            Codec::Vp8 | Codec::Vp9 | Codec::Av1 => (3840, 2160),
        }
    }

    pub(crate) const fn any(&self) -> bool {
        self.h264.is_some() || self.hevc.is_some()
    }
}

#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct DriverCaps {
    pub dec: DecCaps,
    pub enc: EncCaps,
}

impl DriverCaps {
    pub(crate) fn any(&self) -> bool {
        self.dec.any() || self.enc.any()
    }

    pub(crate) fn supports_decode(&self, profile: CodecProfile) -> bool {
        match profile {
            CodecProfile::H264ConstrainedBaseline
            | CodecProfile::H264Baseline
            | CodecProfile::H264Main
            | CodecProfile::H264High => self.dec.has(Codec::H264),
            CodecProfile::HevcMain => self.dec.has(Codec::Hevc),
            CodecProfile::HevcMain10 => self.dec.has(Codec::Hevc) && self.dec.has_p010,
            CodecProfile::Vp8 => self.dec.has(Codec::Vp8),
            CodecProfile::Vp9Profile0 => self.dec.has(Codec::Vp9),
            CodecProfile::Vp9Profile2 => self.dec.has(Codec::Vp9) && self.dec.has_p010,
            CodecProfile::Av1Profile0 => self.dec.has(Codec::Av1),
        }
    }

    pub(crate) fn supports_encode(&self, profile: CodecProfile) -> bool {
        match profile {
            CodecProfile::H264ConstrainedBaseline
            | CodecProfile::H264Baseline
            | CodecProfile::H264Main
            | CodecProfile::H264High => self.enc.has(Codec::H264),
            CodecProfile::HevcMain => self.enc.has(Codec::Hevc),
            CodecProfile::HevcMain10
            | CodecProfile::Vp8
            | CodecProfile::Vp9Profile0
            | CodecProfile::Vp9Profile2
            | CodecProfile::Av1Profile0 => false,
        }
    }

    pub(crate) fn supports_profile(&self, profile: CodecProfile) -> bool {
        self.supports_decode(profile) || self.supports_encode(profile)
    }

    pub(crate) fn supports_entrypoint(&self, profile: CodecProfile, ep: CodecEntrypoint) -> bool {
        match ep {
            CodecEntrypoint::Decode => self.supports_decode(profile),
            CodecEntrypoint::EncodeSlice | CodecEntrypoint::EncodeSliceLp => {
                self.supports_encode(profile)
            }
        }
    }

    pub(crate) fn entrypoints_for(&self, profile: CodecProfile) -> ([CodecEntrypoint; 3], usize) {
        let mut out = [CodecEntrypoint::Decode; 3];
        let mut n = 0usize;
        if self.supports_decode(profile) {
            out[n] = CodecEntrypoint::Decode;
            n += 1;
        }
        if self.supports_encode(profile) {
            out[n] = CodecEntrypoint::EncodeSlice;
            n += 1;
            out[n] = CodecEntrypoint::EncodeSliceLp;
            n += 1;
        }
        (out, n)
    }

    pub(crate) fn max_dims_for(&self, profile: CodecProfile, ep: CodecEntrypoint) -> (u32, u32) {
        let codec = profile.codec();
        if ep.is_encode() {
            self.enc.max_dims(codec)
        } else {
            self.dec.max_dims(codec)
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ConfigAttribQuery {
    RtFormat,
    RateControl,
    EncPackedHeaders,
    EncMaxRefFrames,
    EncMaxSlices,
    EncInterlaced,
    EncSliceStructure,
    MaxPictureWidth,
    MaxPictureHeight,
    Unsupported,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ConfigAttribVal {
    RtFormatYuv420,
    RtFormatYuv420_10,
    RateControlCbrVbr,
    EncPackedHeaderNone,
    EncMaxRefFramesL0Only(u32),
    EncMaxSlices(u32),
    EncInterlacedNone,
    EncSliceStructureArbitraryRows,
    U32(u32),
    NotSupported,
}

pub(crate) fn resolve_config_attrib(
    caps: &DriverCaps,
    profile: CodecProfile,
    ep: CodecEntrypoint,
    query: ConfigAttribQuery,
) -> ConfigAttribVal {
    let (max_w, max_h) = caps.max_dims_for(profile, ep);
    if ep.is_encode() {
        return match query {
            ConfigAttribQuery::RtFormat => ConfigAttribVal::RtFormatYuv420,
            ConfigAttribQuery::RateControl => ConfigAttribVal::RateControlCbrVbr,
            ConfigAttribQuery::EncPackedHeaders => ConfigAttribVal::EncPackedHeaderNone,
            ConfigAttribQuery::EncMaxRefFrames => ConfigAttribVal::EncMaxRefFramesL0Only(1),
            ConfigAttribQuery::EncMaxSlices => ConfigAttribVal::EncMaxSlices(1),
            ConfigAttribQuery::EncInterlaced => ConfigAttribVal::EncInterlacedNone,
            ConfigAttribQuery::EncSliceStructure => ConfigAttribVal::EncSliceStructureArbitraryRows,
            ConfigAttribQuery::MaxPictureWidth => ConfigAttribVal::U32(max_w),
            ConfigAttribQuery::MaxPictureHeight => ConfigAttribVal::U32(max_h),
            ConfigAttribQuery::Unsupported => ConfigAttribVal::NotSupported,
        };
    }
    match query {
        ConfigAttribQuery::RtFormat => {
            if profile.is_10bit() {
                ConfigAttribVal::RtFormatYuv420_10
            } else {
                ConfigAttribVal::RtFormatYuv420
            }
        }
        ConfigAttribQuery::MaxPictureWidth => ConfigAttribVal::U32(max_w),
        ConfigAttribQuery::MaxPictureHeight => ConfigAttribVal::U32(max_h),
        _ => ConfigAttribVal::NotSupported,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decode_only_or_encode_only_init_succeeds() {
        let empty = DriverCaps::default();
        assert!(!empty.any());

        let mut dec_only = DriverCaps::default();
        dec_only.dec.codecs[Codec::H264 as usize] = Some((3840, 2160));
        assert!(dec_only.any());
        assert!(dec_only.supports_entrypoint(CodecProfile::H264High, CodecEntrypoint::Decode));
        assert!(
            !dec_only.supports_entrypoint(CodecProfile::H264High, CodecEntrypoint::EncodeSlice)
        );
        let (eps, n) = dec_only.entrypoints_for(CodecProfile::H264High);
        assert_eq!(&eps[..n], &[CodecEntrypoint::Decode]);

        let mut enc_only = DriverCaps::default();
        enc_only.enc.h264 = Some((1920, 1080));
        enc_only.enc.hevc = Some((3840, 2160));
        enc_only.enc.inputs.nv12 = true;
        enc_only.enc.inputs.abgr32 = true;
        assert!(enc_only.any());
        assert!(enc_only.supports_profile(CodecProfile::H264Baseline));
        assert!(enc_only.supports_profile(CodecProfile::H264Main));
        assert!(enc_only.supports_profile(CodecProfile::HevcMain));
        assert!(!enc_only.supports_profile(CodecProfile::HevcMain10));
        assert!(!enc_only.supports_profile(CodecProfile::Vp9Profile0));
        let (eps, n) = enc_only.entrypoints_for(CodecProfile::H264Main);
        assert_eq!(
            &eps[..n],
            &[CodecEntrypoint::EncodeSlice, CodecEntrypoint::EncodeSliceLp]
        );
    }

    #[test]
    fn dual_caps_lists_decode_and_encode_entrypoints_within_limit() {
        let mut caps = DriverCaps::default();
        caps.dec.codecs[Codec::H264 as usize] = Some((4096, 2160));
        caps.dec.codecs[Codec::Hevc as usize] = Some((4096, 2160));
        caps.dec.has_p010 = true;
        caps.enc.h264 = Some((1920, 1080));
        caps.enc.hevc = Some((3840, 2160));

        let (eps, n) = caps.entrypoints_for(CodecProfile::H264ConstrainedBaseline);
        assert_eq!(n, 3);
        assert_eq!(
            &eps[..n],
            &[
                CodecEntrypoint::Decode,
                CodecEntrypoint::EncodeSlice,
                CodecEntrypoint::EncodeSliceLp,
            ]
        );
        let (eps10, n10) = caps.entrypoints_for(CodecProfile::HevcMain10);
        assert_eq!(&eps10[..n10], &[CodecEntrypoint::Decode]);

        let listed: Vec<CodecProfile> = CodecProfile::ALL_ENUMERABLE
            .into_iter()
            .filter(|&p| caps.supports_profile(p))
            .collect();
        assert!(listed.contains(&CodecProfile::H264High));
        assert!(listed.contains(&CodecProfile::HevcMain));
        assert!(listed.contains(&CodecProfile::HevcMain10));
        assert!(!listed.contains(&CodecProfile::Av1Profile0));
    }

    #[test]
    fn encoder_config_attributes_match_vaapi_contract() {
        use ConfigAttribQuery as Q;
        use ConfigAttribVal as V;

        let mut caps = DriverCaps::default();
        caps.dec.codecs[Codec::H264 as usize] = Some((4096, 2160));
        caps.enc.h264 = Some((1920, 1080));
        caps.enc.hevc = Some((3840, 2160));

        let expected = [
            (Q::RtFormat, V::RtFormatYuv420),
            (Q::RateControl, V::RateControlCbrVbr),
            (Q::EncPackedHeaders, V::EncPackedHeaderNone),
            (Q::EncMaxRefFrames, V::EncMaxRefFramesL0Only(1)),
            (Q::EncMaxSlices, V::EncMaxSlices(1)),
            (Q::EncInterlaced, V::EncInterlacedNone),
            (Q::EncSliceStructure, V::EncSliceStructureArbitraryRows),
            (Q::MaxPictureWidth, V::U32(1920)),
            (Q::MaxPictureHeight, V::U32(1080)),
            (Q::Unsupported, V::NotSupported),
        ];
        for ep in [CodecEntrypoint::EncodeSlice, CodecEntrypoint::EncodeSliceLp] {
            for (q, want) in expected {
                assert_eq!(
                    resolve_config_attrib(&caps, CodecProfile::H264High, ep, q),
                    want
                );
            }
            assert_eq!(
                resolve_config_attrib(&caps, CodecProfile::HevcMain, ep, Q::MaxPictureHeight),
                V::U32(2160)
            );
        }
        assert_eq!(
            resolve_config_attrib(
                &caps,
                CodecProfile::H264High,
                CodecEntrypoint::Decode,
                Q::MaxPictureWidth
            ),
            V::U32(4096)
        );
        assert_eq!(
            resolve_config_attrib(
                &caps,
                CodecProfile::H264High,
                CodecEntrypoint::Decode,
                Q::RateControl
            ),
            V::NotSupported
        );
    }
}
