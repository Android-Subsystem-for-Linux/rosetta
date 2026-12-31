//! VEX 操作码映射与 `VEX.L` 合法性/忽略表。
use super::super::Opcode;

/// 标量 VEX 指令遵循 `VEX.LIG`：`VEX.L=1` 忽略且仍按 128 位窄形式执行。
pub(super) const fn is_vex_lig(opcode: Opcode) -> bool {
    matches!(
        opcode,
        Opcode::VMOVSS
            | Opcode::VMOVSD
            | Opcode::VCVTSS2SD
            | Opcode::VCVTSD2SS
            | Opcode::VCVTSI2SS
            | Opcode::VCVTSI2SD
            | Opcode::VCVTSD2SI
            | Opcode::VCVTSS2SI
            | Opcode::VCVTTSD2SI
            | Opcode::VCVTTSS2SI
            | Opcode::VUCOMISS
            | Opcode::VUCOMISD
            | Opcode::VCOMISS
            | Opcode::VCOMISD
            | Opcode::VCMPSS
            | Opcode::VCMPSD
            | Opcode::VMINSS
            | Opcode::VMINSD
            | Opcode::VMAXSS
            | Opcode::VMAXSD
            | Opcode::VADDSS
            | Opcode::VADDSD
            | Opcode::VSUBSS
            | Opcode::VSUBSD
            | Opcode::VMULSS
            | Opcode::VMULSD
            | Opcode::VDIVSS
            | Opcode::VDIVSD
            | Opcode::VSQRTSS
            | Opcode::VSQRTSD
            | Opcode::VRSQRTSS
            | Opcode::VRCPSS
            | Opcode::VROUNDSS
            | Opcode::VROUNDSD
            | Opcode::VFMADD132SS
            | Opcode::VFMADD132SD
            | Opcode::VFMADD213SS
            | Opcode::VFMADD213SD
            | Opcode::VFMADD231SS
            | Opcode::VFMADD231SD
            | Opcode::VFMSUB132SS
            | Opcode::VFMSUB132SD
            | Opcode::VFMSUB213SS
            | Opcode::VFMSUB213SD
            | Opcode::VFMSUB231SS
            | Opcode::VFMSUB231SD
            | Opcode::VFNMADD132SS
            | Opcode::VFNMADD132SD
            | Opcode::VFNMADD213SS
            | Opcode::VFNMADD213SD
            | Opcode::VFNMADD231SS
            | Opcode::VFNMADD231SD
            | Opcode::VFNMSUB132SS
            | Opcode::VFNMSUB132SD
            | Opcode::VFNMSUB213SS
            | Opcode::VFNMSUB213SD
            | Opcode::VFNMSUB231SS
            | Opcode::VFNMSUB231SD
    )
}

/// 严格要求 `VEX.L=0` 的指令（`VEX.L=1` 须触发 `#UD`）。
pub(super) const fn is_vex_128_only(opcode: Opcode) -> bool {
    matches!(
        opcode,
        Opcode::VLDMXCSR
            | Opcode::VSTMXCSR
            | Opcode::VMASKMOVDQU
            | Opcode::VINSERTPS
            | Opcode::VEXTRACTPS
            | Opcode::VDPPD
            | Opcode::VPHMINPOSUW
            | Opcode::VAESENC
            | Opcode::VAESENCLAST
            | Opcode::VAESDEC
            | Opcode::VAESDECLAST
            | Opcode::VAESIMC
            | Opcode::VAESKEYGENASSIST
            | Opcode::VPCLMULQDQ
            | Opcode::VPCMPESTRI
            | Opcode::VPCMPESTRM
            | Opcode::VPCMPISTRI
            | Opcode::VPCMPISTRM
            | Opcode::VMOVD
            | Opcode::VMOVQ
            | Opcode::VMOVLPS
            | Opcode::VMOVHPS
            | Opcode::VMOVLPD
            | Opcode::VMOVHPD
            | Opcode::VMOVLHPS
            | Opcode::VMOVHLPS
            | Opcode::VPINSRB
            | Opcode::VPINSRW
            | Opcode::VPINSRD
            | Opcode::VPINSRQ
            | Opcode::VPEXTRB
            | Opcode::VPEXTRW
            | Opcode::VPEXTRD
            | Opcode::VPEXTRQ
            | Opcode::ANDN
            | Opcode::BEXTR
            | Opcode::BLSI
            | Opcode::BLSMSK
            | Opcode::BLSR
            | Opcode::BZHI
            | Opcode::MULX
            | Opcode::PDEP
            | Opcode::PEXT
            | Opcode::RORX
            | Opcode::SARX
            | Opcode::SHLX
            | Opcode::SHRX
    )
}

/// 严格要求 `VEX.L=1` 的指令（`VEX.L=0` 须触发 `#UD`）。
pub(super) const fn is_vex_256_only(opcode: Opcode) -> bool {
    matches!(
        opcode,
        Opcode::VBROADCASTSD
            | Opcode::VBROADCASTF128
            | Opcode::VBROADCASTI128
            | Opcode::VPERM2F128
            | Opcode::VPERM2I128
            | Opcode::VPERMQ
            | Opcode::VPERMPD
            | Opcode::VPERMD
            | Opcode::VPERMPS
            | Opcode::VINSERTF128
            | Opcode::VINSERTI128
            | Opcode::VEXTRACTF128
            | Opcode::VEXTRACTI128
    )
}

/// VEX 指令对应的特性层级（单源映射到 `X64Isa`）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum VexTier {
    /// 128/256 位均属 AVX1（含 F16C、VEX AES/PCLMUL、浮点与 256 位数据搬运）。
    Avx,
    /// 128/256 位均属 AVX2（如 `VPBROADCAST*`/`VPBLENDD`/`VPMASKMOV*`/`VPERM*`）。
    Avx2,
    /// 128 位属 AVX1、256 位（`VEX.L=1`）属 AVX2（整数打包 `VP*`、`VMPSADBW`、`VMOVNTDQA`）。
    Avx2Wide,
    /// 内存源属 AVX1、寄存器源属 AVX2（`VBROADCASTSS`/`VBROADCASTSD`）。
    Avx2Reg,
}

pub(super) fn avx_legacy(opcode: Opcode) -> Option<(Opcode, VexTier)> {
    use VexTier as T;
    Some(match opcode {
        Opcode::VMOVSS => (Opcode::MOVSS, T::Avx),
        Opcode::VMOVSD => (Opcode::MOVSD, T::Avx),
        Opcode::VMOVDDUP => (Opcode::MOVDDUP, T::Avx),
        Opcode::VMOVSHDUP => (Opcode::MOVSHDUP, T::Avx),
        Opcode::VMOVSLDUP => (Opcode::MOVSLDUP, T::Avx),
        Opcode::VBROADCASTSS => (Opcode::VBROADCASTSS, T::Avx2Reg),
        Opcode::VBROADCASTSD => (Opcode::VBROADCASTSD, T::Avx2Reg),
        Opcode::VBROADCASTF128 => (Opcode::VBROADCASTF128, T::Avx),
        Opcode::VBROADCASTI128 => (Opcode::VBROADCASTI128, T::Avx2),
        Opcode::VPBROADCASTB => (Opcode::VPBROADCASTB, T::Avx2),
        Opcode::VPBROADCASTW => (Opcode::VPBROADCASTW, T::Avx2),
        Opcode::VPBROADCASTD => (Opcode::VPBROADCASTD, T::Avx2),
        Opcode::VPBROADCASTQ => (Opcode::VPBROADCASTQ, T::Avx2),
        Opcode::VPERM2F128 => (Opcode::VPERM2F128, T::Avx),
        Opcode::VPERMQ => (Opcode::VPERMQ, T::Avx2),
        Opcode::VPERMPD => (Opcode::VPERMPD, T::Avx2),
        Opcode::VPERMD => (Opcode::VPERMD, T::Avx2),
        Opcode::VPERMPS => (Opcode::VPERMPS, T::Avx2),
        Opcode::VPERM2I128 => (Opcode::VPERM2I128, T::Avx2),
        Opcode::VINSERTF128 => (Opcode::VINSERTF128, T::Avx),
        Opcode::VINSERTI128 => (Opcode::VINSERTI128, T::Avx2),
        Opcode::VEXTRACTF128 => (Opcode::VEXTRACTF128, T::Avx),
        Opcode::VEXTRACTI128 => (Opcode::VEXTRACTI128, T::Avx2),
        Opcode::VLDMXCSR => (Opcode::LDMXCSR, T::Avx),
        Opcode::VSTMXCSR => (Opcode::STMXCSR, T::Avx),
        Opcode::VCVTPH2PS => (Opcode::VCVTPH2PS, T::Avx),
        Opcode::VCVTPS2PH => (Opcode::VCVTPS2PH, T::Avx),
        Opcode::VCVTSS2SD => (Opcode::CVTSS2SD, T::Avx),
        Opcode::VCVTSD2SS => (Opcode::CVTSD2SS, T::Avx),
        Opcode::VCVTSI2SS => (Opcode::CVTSI2SS, T::Avx),
        Opcode::VCVTSI2SD => (Opcode::CVTSI2SD, T::Avx),
        Opcode::VCVTSD2SI => (Opcode::CVTSD2SI, T::Avx),
        Opcode::VCVTSS2SI => (Opcode::CVTSS2SI, T::Avx),
        Opcode::VCVTTSD2SI => (Opcode::CVTTSD2SI, T::Avx),
        Opcode::VCVTTSS2SI => (Opcode::CVTTSS2SI, T::Avx),
        Opcode::VCVTPS2DQ => (Opcode::CVTPS2DQ, T::Avx),
        Opcode::VCVTPD2DQ => (Opcode::CVTPD2DQ, T::Avx),
        Opcode::VCVTTPD2DQ => (Opcode::CVTTPD2DQ, T::Avx),
        Opcode::VCVTDQ2PS => (Opcode::CVTDQ2PS, T::Avx),
        Opcode::VCVTPS2PD => (Opcode::CVTPS2PD, T::Avx),
        Opcode::VCVTPD2PS => (Opcode::CVTPD2PS, T::Avx),
        Opcode::VCVTDQ2PD => (Opcode::CVTDQ2PD, T::Avx),
        Opcode::VCVTTPS2DQ => (Opcode::CVTTPS2DQ, T::Avx),
        Opcode::VUCOMISS => (Opcode::UCOMISS, T::Avx),
        Opcode::VUCOMISD => (Opcode::UCOMISD, T::Avx),
        Opcode::VCOMISS => (Opcode::COMISS, T::Avx),
        Opcode::VCOMISD => (Opcode::COMISD, T::Avx),
        Opcode::VCMPSS => (Opcode::CMPSS, T::Avx),
        Opcode::VCMPSD => (Opcode::CMPSD, T::Avx),
        Opcode::VCMPPS => (Opcode::CMPPS, T::Avx),
        Opcode::VCMPPD => (Opcode::CMPPD, T::Avx),
        Opcode::VMINSS => (Opcode::MINSS, T::Avx),
        Opcode::VMINSD => (Opcode::MINSD, T::Avx),
        Opcode::VMINPS => (Opcode::MINPS, T::Avx),
        Opcode::VMINPD => (Opcode::MINPD, T::Avx),
        Opcode::VMAXSS => (Opcode::MAXSS, T::Avx),
        Opcode::VMAXSD => (Opcode::MAXSD, T::Avx),
        Opcode::VMAXPS => (Opcode::MAXPS, T::Avx),
        Opcode::VMAXPD => (Opcode::MAXPD, T::Avx),
        Opcode::VMOVLPS => (Opcode::MOVLPS, T::Avx),
        Opcode::VMOVHPS => (Opcode::MOVHPS, T::Avx),
        Opcode::VMOVLPD => (Opcode::MOVLPD, T::Avx),
        Opcode::VMOVHPD => (Opcode::MOVHPD, T::Avx),
        Opcode::VMOVLHPS => (Opcode::MOVLHPS, T::Avx),
        Opcode::VMOVHLPS => (Opcode::MOVHLPS, T::Avx),
        Opcode::VMOVDQA => (Opcode::MOVDQA, T::Avx),
        Opcode::VMOVDQU => (Opcode::MOVDQU, T::Avx),
        Opcode::VLDDQU => (Opcode::LDDQU, T::Avx),
        Opcode::VMOVAPS => (Opcode::MOVAPS, T::Avx),
        Opcode::VMOVUPS => (Opcode::MOVUPS, T::Avx),
        Opcode::VMOVNTDQ => (Opcode::MOVNTDQ, T::Avx),
        Opcode::VMOVNTDQA => (Opcode::MOVNTDQA, T::Avx2Wide),
        Opcode::VMOVNTPS => (Opcode::MOVNTPS, T::Avx),
        Opcode::VMOVNTPD => (Opcode::MOVNTPD, T::Avx),
        Opcode::VMOVAPD => (Opcode::MOVAPD, T::Avx),
        Opcode::VMOVUPD => (Opcode::MOVUPD, T::Avx),
        Opcode::VMOVD => (Opcode::MOVD, T::Avx),
        Opcode::VMOVQ => (Opcode::MOVQ, T::Avx),
        Opcode::VPMOVMSKB => (Opcode::PMOVMSKB, T::Avx2Wide),
        Opcode::VMOVMSKPS => (Opcode::MOVMSKPS, T::Avx),
        Opcode::VMOVMSKPD => (Opcode::MOVMSKPD, T::Avx),
        Opcode::VPSHUFD => (Opcode::PSHUFD, T::Avx2Wide),
        Opcode::VPERMILPS => (Opcode::PSHUFD, T::Avx),
        Opcode::VPSHUFHW => (Opcode::PSHUFHW, T::Avx2Wide),
        Opcode::VPSHUFLW => (Opcode::PSHUFLW, T::Avx2Wide),
        Opcode::VSHUFPS => (Opcode::SHUFPS, T::Avx),
        Opcode::VSHUFPD => (Opcode::SHUFPD, T::Avx),
        Opcode::VPERMILPD => (Opcode::VPERMILPD, T::Avx),
        Opcode::VPSLLW => (Opcode::PSLLW, T::Avx2Wide),
        Opcode::VPSLLD => (Opcode::PSLLD, T::Avx2Wide),
        Opcode::VPSLLQ => (Opcode::PSLLQ, T::Avx2Wide),
        Opcode::VPSRLW => (Opcode::PSRLW, T::Avx2Wide),
        Opcode::VPSRLD => (Opcode::PSRLD, T::Avx2Wide),
        Opcode::VPSRLQ => (Opcode::PSRLQ, T::Avx2Wide),
        Opcode::VPSRAW => (Opcode::PSRAW, T::Avx2Wide),
        Opcode::VPSRAD => (Opcode::PSRAD, T::Avx2Wide),
        Opcode::VPSLLDQ => (Opcode::PSLLDQ, T::Avx2Wide),
        Opcode::VPSLLVD => (Opcode::VPSLLVD, T::Avx2),
        Opcode::VPSLLVQ => (Opcode::VPSLLVQ, T::Avx2),
        Opcode::VPSRLVD => (Opcode::VPSRLVD, T::Avx2),
        Opcode::VPSRLVQ => (Opcode::VPSRLVQ, T::Avx2),
        Opcode::VPSRAVD => (Opcode::VPSRAVD, T::Avx2),
        Opcode::VPSRLDQ => (Opcode::PSRLDQ, T::Avx2Wide),
        Opcode::VPAND => (Opcode::PAND, T::Avx2Wide),
        Opcode::VPANDN => (Opcode::PANDN, T::Avx2Wide),
        Opcode::VPOR => (Opcode::POR, T::Avx2Wide),
        Opcode::VPXOR => (Opcode::PXOR, T::Avx2Wide),
        Opcode::VANDPS => (Opcode::ANDPS, T::Avx),
        Opcode::VANDPD => (Opcode::ANDPD, T::Avx),
        Opcode::VANDNPS => (Opcode::ANDNPS, T::Avx),
        Opcode::VANDNPD => (Opcode::ANDNPD, T::Avx),
        Opcode::VORPS => (Opcode::ORPS, T::Avx),
        Opcode::VORPD => (Opcode::ORPD, T::Avx),
        Opcode::VXORPS => (Opcode::XORPS, T::Avx),
        Opcode::VXORPD => (Opcode::XORPD, T::Avx),
        Opcode::VPADDB => (Opcode::PADDB, T::Avx2Wide),
        Opcode::VPADDW => (Opcode::PADDW, T::Avx2Wide),
        Opcode::VPADDD => (Opcode::PADDD, T::Avx2Wide),
        Opcode::VPADDQ => (Opcode::PADDQ, T::Avx2Wide),
        Opcode::VPSUBB => (Opcode::PSUBB, T::Avx2Wide),
        Opcode::VPSUBW => (Opcode::PSUBW, T::Avx2Wide),
        Opcode::VPSUBD => (Opcode::PSUBD, T::Avx2Wide),
        Opcode::VPSUBQ => (Opcode::PSUBQ, T::Avx2Wide),
        Opcode::VPMULLW => (Opcode::PMULLW, T::Avx2Wide),
        Opcode::VPMULLD => (Opcode::PMULLD, T::Avx2Wide),
        Opcode::VPMULHW => (Opcode::PMULHW, T::Avx2Wide),
        Opcode::VPMULHUW => (Opcode::PMULHUW, T::Avx2Wide),
        Opcode::VPMULDQ => (Opcode::PMULDQ, T::Avx2Wide),
        Opcode::VPMULUDQ => (Opcode::PMULUDQ, T::Avx2Wide),
        Opcode::VPMADDWD => (Opcode::PMADDWD, T::Avx2Wide),
        Opcode::VPCMPEQB => (Opcode::PCMPEQB, T::Avx2Wide),
        Opcode::VPCMPEQW => (Opcode::PCMPEQW, T::Avx2Wide),
        Opcode::VPCMPEQD => (Opcode::PCMPEQD, T::Avx2Wide),
        Opcode::VPCMPEQQ => (Opcode::PCMPEQQ, T::Avx2Wide),
        Opcode::VPCMPGTB => (Opcode::PCMPGTB, T::Avx2Wide),
        Opcode::VPCMPGTW => (Opcode::PCMPGTW, T::Avx2Wide),
        Opcode::VPCMPGTD => (Opcode::PCMPGTD, T::Avx2Wide),
        Opcode::VPCMPGTQ => (Opcode::PCMPGTQ, T::Avx2Wide),
        Opcode::VPCMPESTRI => (Opcode::PCMPESTRI, T::Avx),
        Opcode::VPCMPESTRM => (Opcode::PCMPESTRM, T::Avx),
        Opcode::VPCMPISTRI => (Opcode::PCMPISTRI, T::Avx),
        Opcode::VPCMPISTRM => (Opcode::PCMPISTRM, T::Avx),
        Opcode::VPUNPCKLBW => (Opcode::PUNPCKLBW, T::Avx2Wide),
        Opcode::VPUNPCKLWD => (Opcode::PUNPCKLWD, T::Avx2Wide),
        Opcode::VPUNPCKLDQ => (Opcode::PUNPCKLDQ, T::Avx2Wide),
        Opcode::VPUNPCKLQDQ => (Opcode::PUNPCKLQDQ, T::Avx2Wide),
        Opcode::VPUNPCKHBW => (Opcode::PUNPCKHBW, T::Avx2Wide),
        Opcode::VPUNPCKHWD => (Opcode::PUNPCKHWD, T::Avx2Wide),
        Opcode::VPUNPCKHDQ => (Opcode::PUNPCKHDQ, T::Avx2Wide),
        Opcode::VPUNPCKHQDQ => (Opcode::PUNPCKHQDQ, T::Avx2Wide),
        Opcode::VPSHUFB => (Opcode::PSHUFB, T::Avx2Wide),
        Opcode::VPHADDW => (Opcode::PHADDW, T::Avx2Wide),
        Opcode::VPHADDD => (Opcode::PHADDD, T::Avx2Wide),
        Opcode::VPHADDSW => (Opcode::PHADDSW, T::Avx2Wide),
        Opcode::VPHSUBW => (Opcode::PHSUBW, T::Avx2Wide),
        Opcode::VPHSUBD => (Opcode::PHSUBD, T::Avx2Wide),
        Opcode::VPHSUBSW => (Opcode::PHSUBSW, T::Avx2Wide),
        Opcode::VPHMINPOSUW => (Opcode::PHMINPOSUW, T::Avx),
        Opcode::VPMADDUBSW => (Opcode::PMADDUBSW, T::Avx2Wide),
        Opcode::VPSIGNB => (Opcode::PSIGNB, T::Avx2Wide),
        Opcode::VPSIGNW => (Opcode::PSIGNW, T::Avx2Wide),
        Opcode::VPSIGND => (Opcode::PSIGND, T::Avx2Wide),
        Opcode::VPMULHRSW => (Opcode::PMULHRSW, T::Avx2Wide),
        Opcode::VPACKSSWB => (Opcode::PACKSSWB, T::Avx2Wide),
        Opcode::VPACKSSDW => (Opcode::PACKSSDW, T::Avx2Wide),
        Opcode::VPACKUSWB => (Opcode::PACKUSWB, T::Avx2Wide),
        Opcode::VPACKUSDW => (Opcode::PACKUSDW, T::Avx2Wide),
        Opcode::VPADDUSB => (Opcode::PADDUSB, T::Avx2Wide),
        Opcode::VPADDUSW => (Opcode::PADDUSW, T::Avx2Wide),
        Opcode::VPSUBUSB => (Opcode::PSUBUSB, T::Avx2Wide),
        Opcode::VPSUBUSW => (Opcode::PSUBUSW, T::Avx2Wide),
        Opcode::VPADDSB => (Opcode::PADDSB, T::Avx2Wide),
        Opcode::VPADDSW => (Opcode::PADDSW, T::Avx2Wide),
        Opcode::VPSUBSB => (Opcode::PSUBSB, T::Avx2Wide),
        Opcode::VPSUBSW => (Opcode::PSUBSW, T::Avx2Wide),
        Opcode::VPAVGB => (Opcode::PAVGB, T::Avx2Wide),
        Opcode::VPAVGW => (Opcode::PAVGW, T::Avx2Wide),
        Opcode::VPSADBW => (Opcode::PSADBW, T::Avx2Wide),
        Opcode::VMPSADBW => (Opcode::MPSADBW, T::Avx2Wide),
        Opcode::VUNPCKLPS => (Opcode::UNPCKLPS, T::Avx),
        Opcode::VUNPCKHPS => (Opcode::UNPCKHPS, T::Avx),
        Opcode::VUNPCKLPD => (Opcode::UNPCKLPD, T::Avx),
        Opcode::VUNPCKHPD => (Opcode::UNPCKHPD, T::Avx),
        Opcode::VPMINSB => (Opcode::PMINSB, T::Avx2Wide),
        Opcode::VPMINSW => (Opcode::PMINSW, T::Avx2Wide),
        Opcode::VPMINSD => (Opcode::PMINSD, T::Avx2Wide),
        Opcode::VPMINUB => (Opcode::PMINUB, T::Avx2Wide),
        Opcode::VPMINUW => (Opcode::PMINUW, T::Avx2Wide),
        Opcode::VPMINUD => (Opcode::PMINUD, T::Avx2Wide),
        Opcode::VPMAXSB => (Opcode::PMAXSB, T::Avx2Wide),
        Opcode::VPMAXSW => (Opcode::PMAXSW, T::Avx2Wide),
        Opcode::VPMAXSD => (Opcode::PMAXSD, T::Avx2Wide),
        Opcode::VPMAXUB => (Opcode::PMAXUB, T::Avx2Wide),
        Opcode::VPMAXUW => (Opcode::PMAXUW, T::Avx2Wide),
        Opcode::VPMAXUD => (Opcode::PMAXUD, T::Avx2Wide),
        Opcode::VBLENDVPS => (Opcode::BLENDVPS, T::Avx),
        Opcode::VBLENDVPD => (Opcode::BLENDVPD, T::Avx),
        Opcode::VBLENDPS => (Opcode::BLENDPS, T::Avx),
        Opcode::VBLENDPD => (Opcode::BLENDPD, T::Avx),
        Opcode::VPBLENDD => (Opcode::VPBLENDD, T::Avx2),
        Opcode::VPBLENDVB => (Opcode::PBLENDVB, T::Avx2Wide),
        Opcode::VADDPS => (Opcode::ADDPS, T::Avx),
        Opcode::VADDPD => (Opcode::ADDPD, T::Avx),
        Opcode::VADDSS => (Opcode::ADDSS, T::Avx),
        Opcode::VADDSD => (Opcode::ADDSD, T::Avx),
        Opcode::VSUBPS => (Opcode::SUBPS, T::Avx),
        Opcode::VSUBPD => (Opcode::SUBPD, T::Avx),
        Opcode::VSUBSS => (Opcode::SUBSS, T::Avx),
        Opcode::VSUBSD => (Opcode::SUBSD, T::Avx),
        Opcode::VMULPS => (Opcode::MULPS, T::Avx),
        Opcode::VMULPD => (Opcode::MULPD, T::Avx),
        Opcode::VMULSS => (Opcode::MULSS, T::Avx),
        Opcode::VMULSD => (Opcode::MULSD, T::Avx),
        Opcode::VDIVPS => (Opcode::DIVPS, T::Avx),
        Opcode::VDIVPD => (Opcode::DIVPD, T::Avx),
        Opcode::VDIVSS => (Opcode::DIVSS, T::Avx),
        Opcode::VDIVSD => (Opcode::DIVSD, T::Avx),
        Opcode::VHADDPS => (Opcode::HADDPS, T::Avx),
        Opcode::VHADDPD => (Opcode::HADDPD, T::Avx),
        Opcode::VHSUBPS => (Opcode::HSUBPS, T::Avx),
        Opcode::VHSUBPD => (Opcode::HSUBPD, T::Avx),
        Opcode::VADDSUBPS => (Opcode::ADDSUBPS, T::Avx),
        Opcode::VADDSUBPD => (Opcode::ADDSUBPD, T::Avx),
        Opcode::VPTEST => (Opcode::PTEST, T::Avx),
        Opcode::VTESTPS => (Opcode::VTESTPS, T::Avx),
        Opcode::VTESTPD => (Opcode::VTESTPD, T::Avx),
        Opcode::VROUNDPS => (Opcode::ROUNDPS, T::Avx),
        Opcode::VROUNDPD => (Opcode::ROUNDPD, T::Avx),
        Opcode::VROUNDSS => (Opcode::ROUNDSS, T::Avx),
        Opcode::VROUNDSD => (Opcode::ROUNDSD, T::Avx),
        Opcode::VDPPS => (Opcode::DPPS, T::Avx),
        Opcode::VDPPD => (Opcode::DPPD, T::Avx),
        Opcode::VINSERTPS => (Opcode::INSERTPS, T::Avx),
        Opcode::VEXTRACTPS => (Opcode::EXTRACTPS, T::Avx),
        Opcode::VPINSRB => (Opcode::PINSRB, T::Avx),
        Opcode::VPINSRW => (Opcode::PINSRW, T::Avx),
        Opcode::VPINSRD => (Opcode::PINSRD, T::Avx),
        Opcode::VPINSRQ => (Opcode::PINSRQ, T::Avx),
        Opcode::VPEXTRB => (Opcode::PEXTRB, T::Avx),
        Opcode::VPEXTRW => (Opcode::PEXTRW, T::Avx),
        Opcode::VPEXTRD => (Opcode::PEXTRD, T::Avx),
        Opcode::VPEXTRQ => (Opcode::PEXTRQ, T::Avx),
        Opcode::VSQRTPS => (Opcode::SQRTPS, T::Avx),
        Opcode::VSQRTPD => (Opcode::SQRTPD, T::Avx),
        Opcode::VSQRTSS => (Opcode::SQRTSS, T::Avx),
        Opcode::VSQRTSD => (Opcode::SQRTSD, T::Avx),
        Opcode::VRCPPS => (Opcode::RCPPS, T::Avx),
        Opcode::VRCPSS => (Opcode::RCPSS, T::Avx),
        Opcode::VRSQRTPS => (Opcode::RSQRTPS, T::Avx),
        Opcode::VRSQRTSS => (Opcode::RSQRTSS, T::Avx),
        Opcode::VAESENC => (Opcode::AESENC, T::Avx),
        Opcode::VAESENCLAST => (Opcode::AESENCLAST, T::Avx),
        Opcode::VAESDEC => (Opcode::AESDEC, T::Avx),
        Opcode::VAESDECLAST => (Opcode::AESDECLAST, T::Avx),
        Opcode::VAESIMC => (Opcode::AESIMC, T::Avx),
        Opcode::VAESKEYGENASSIST => (Opcode::AESKEYGENASSIST, T::Avx),
        Opcode::VPCLMULQDQ => (Opcode::PCLMULQDQ, T::Avx),
        Opcode::VPBLENDW => (Opcode::PBLENDW, T::Avx2Wide),
        Opcode::VPALIGNR => (Opcode::PALIGNR, T::Avx2Wide),
        Opcode::VPMOVSXBW => (Opcode::PMOVSXBW, T::Avx2Wide),
        Opcode::VPMOVSXBD => (Opcode::PMOVSXBD, T::Avx2Wide),
        Opcode::VPMOVSXBQ => (Opcode::PMOVSXBQ, T::Avx2Wide),
        Opcode::VPMOVSXWD => (Opcode::PMOVSXWD, T::Avx2Wide),
        Opcode::VPMOVSXWQ => (Opcode::PMOVSXWQ, T::Avx2Wide),
        Opcode::VPMOVSXDQ => (Opcode::PMOVSXDQ, T::Avx2Wide),
        Opcode::VMASKMOVDQU => (Opcode::MASKMOVDQU, T::Avx),
        Opcode::VMASKMOVPS => (Opcode::VMASKMOVPS, T::Avx),
        Opcode::VMASKMOVPD => (Opcode::VMASKMOVPD, T::Avx),
        Opcode::VPMASKMOVD => (Opcode::VPMASKMOVD, T::Avx2),
        Opcode::VPMASKMOVQ => (Opcode::VPMASKMOVQ, T::Avx2),
        Opcode::VPMOVZXBW => (Opcode::PMOVZXBW, T::Avx2Wide),
        Opcode::VPMOVZXBD => (Opcode::PMOVZXBD, T::Avx2Wide),
        Opcode::VPMOVZXBQ => (Opcode::PMOVZXBQ, T::Avx2Wide),
        Opcode::VPMOVZXWD => (Opcode::PMOVZXWD, T::Avx2Wide),
        Opcode::VPMOVZXWQ => (Opcode::PMOVZXWQ, T::Avx2Wide),
        Opcode::VPMOVZXDQ => (Opcode::PMOVZXDQ, T::Avx2Wide),
        Opcode::VPABSB => (Opcode::PABSB, T::Avx2Wide),
        Opcode::VPABSW => (Opcode::PABSW, T::Avx2Wide),
        Opcode::VPABSD => (Opcode::PABSD, T::Avx2Wide),
        _ => return None,
    })
}
