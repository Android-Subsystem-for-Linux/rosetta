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

pub(super) fn avx_legacy(opcode: Opcode) -> Option<Opcode> {
    Some(match opcode {
        Opcode::VMOVSS => Opcode::MOVSS,
        Opcode::VMOVSD => Opcode::MOVSD,
        Opcode::VMOVDDUP => Opcode::MOVDDUP,
        Opcode::VMOVSHDUP => Opcode::MOVSHDUP,
        Opcode::VMOVSLDUP => Opcode::MOVSLDUP,
        Opcode::VBROADCASTSS => Opcode::VBROADCASTSS,
        Opcode::VBROADCASTSD => Opcode::VBROADCASTSD,
        Opcode::VBROADCASTF128 => Opcode::VBROADCASTF128,
        Opcode::VBROADCASTI128 => Opcode::VBROADCASTI128,
        Opcode::VPBROADCASTB => Opcode::VPBROADCASTB,
        Opcode::VPBROADCASTW => Opcode::VPBROADCASTW,
        Opcode::VPBROADCASTD => Opcode::VPBROADCASTD,
        Opcode::VPBROADCASTQ => Opcode::VPBROADCASTQ,
        Opcode::VPERM2F128 => Opcode::VPERM2F128,
        Opcode::VPERMQ => Opcode::VPERMQ,
        Opcode::VPERMPD => Opcode::VPERMPD,
        Opcode::VPERMD => Opcode::VPERMD,
        Opcode::VPERMPS => Opcode::VPERMPS,
        Opcode::VPERM2I128 => Opcode::VPERM2I128,
        Opcode::VINSERTF128 => Opcode::VINSERTF128,
        Opcode::VINSERTI128 => Opcode::VINSERTI128,
        Opcode::VEXTRACTF128 => Opcode::VEXTRACTF128,
        Opcode::VEXTRACTI128 => Opcode::VEXTRACTI128,
        Opcode::VLDMXCSR => Opcode::LDMXCSR,
        Opcode::VSTMXCSR => Opcode::STMXCSR,
        Opcode::VCVTPH2PS => Opcode::VCVTPH2PS,
        Opcode::VCVTPS2PH => Opcode::VCVTPS2PH,
        Opcode::VCVTSS2SD => Opcode::CVTSS2SD,
        Opcode::VCVTSD2SS => Opcode::CVTSD2SS,
        Opcode::VCVTSI2SS => Opcode::CVTSI2SS,
        Opcode::VCVTSI2SD => Opcode::CVTSI2SD,
        Opcode::VCVTSD2SI => Opcode::CVTSD2SI,
        Opcode::VCVTSS2SI => Opcode::CVTSS2SI,
        Opcode::VCVTTSD2SI => Opcode::CVTTSD2SI,
        Opcode::VCVTTSS2SI => Opcode::CVTTSS2SI,
        Opcode::VCVTPS2DQ => Opcode::CVTPS2DQ,
        Opcode::VCVTPD2DQ => Opcode::CVTPD2DQ,
        Opcode::VCVTTPD2DQ => Opcode::CVTTPD2DQ,
        Opcode::VCVTDQ2PS => Opcode::CVTDQ2PS,
        Opcode::VCVTPS2PD => Opcode::CVTPS2PD,
        Opcode::VCVTPD2PS => Opcode::CVTPD2PS,
        Opcode::VCVTDQ2PD => Opcode::CVTDQ2PD,
        Opcode::VCVTTPS2DQ => Opcode::CVTTPS2DQ,
        Opcode::VUCOMISS => Opcode::UCOMISS,
        Opcode::VUCOMISD => Opcode::UCOMISD,
        Opcode::VCOMISS => Opcode::COMISS,
        Opcode::VCOMISD => Opcode::COMISD,
        Opcode::VCMPSS => Opcode::CMPSS,
        Opcode::VCMPSD => Opcode::CMPSD,
        Opcode::VCMPPS => Opcode::CMPPS,
        Opcode::VCMPPD => Opcode::CMPPD,
        Opcode::VMINSS => Opcode::MINSS,
        Opcode::VMINSD => Opcode::MINSD,
        Opcode::VMINPS => Opcode::MINPS,
        Opcode::VMINPD => Opcode::MINPD,
        Opcode::VMAXSS => Opcode::MAXSS,
        Opcode::VMAXSD => Opcode::MAXSD,
        Opcode::VMAXPS => Opcode::MAXPS,
        Opcode::VMAXPD => Opcode::MAXPD,
        Opcode::VMOVLPS => Opcode::MOVLPS,
        Opcode::VMOVHPS => Opcode::MOVHPS,
        Opcode::VMOVLPD => Opcode::MOVLPD,
        Opcode::VMOVHPD => Opcode::MOVHPD,
        Opcode::VMOVLHPS => Opcode::MOVLHPS,
        Opcode::VMOVHLPS => Opcode::MOVHLPS,
        Opcode::VMOVDQA => Opcode::MOVDQA,
        Opcode::VMOVDQU => Opcode::MOVDQU,
        Opcode::VLDDQU => Opcode::LDDQU,
        Opcode::VMOVAPS => Opcode::MOVAPS,
        Opcode::VMOVUPS => Opcode::MOVUPS,
        Opcode::VMOVNTDQ => Opcode::MOVNTDQ,
        Opcode::VMOVNTDQA => Opcode::MOVNTDQA,
        Opcode::VMOVNTPS => Opcode::MOVNTPS,
        Opcode::VMOVNTPD => Opcode::MOVNTPD,
        Opcode::VMOVAPD => Opcode::MOVAPD,
        Opcode::VMOVUPD => Opcode::MOVUPD,
        Opcode::VMOVD => Opcode::MOVD,
        Opcode::VMOVQ => Opcode::MOVQ,
        Opcode::VPMOVMSKB => Opcode::PMOVMSKB,
        Opcode::VMOVMSKPS => Opcode::MOVMSKPS,
        Opcode::VMOVMSKPD => Opcode::MOVMSKPD,
        Opcode::VPSHUFD | Opcode::VPERMILPS => Opcode::PSHUFD,
        Opcode::VPSHUFHW => Opcode::PSHUFHW,
        Opcode::VPSHUFLW => Opcode::PSHUFLW,
        Opcode::VSHUFPS => Opcode::SHUFPS,
        Opcode::VSHUFPD => Opcode::SHUFPD,
        Opcode::VPERMILPD => Opcode::VPERMILPD,
        Opcode::VPSLLW => Opcode::PSLLW,
        Opcode::VPSLLD => Opcode::PSLLD,
        Opcode::VPSLLQ => Opcode::PSLLQ,
        Opcode::VPSRLW => Opcode::PSRLW,
        Opcode::VPSRLD => Opcode::PSRLD,
        Opcode::VPSRLQ => Opcode::PSRLQ,
        Opcode::VPSRAW => Opcode::PSRAW,
        Opcode::VPSRAD => Opcode::PSRAD,
        Opcode::VPSLLDQ => Opcode::PSLLDQ,
        Opcode::VPSLLVD => Opcode::VPSLLVD,
        Opcode::VPSLLVQ => Opcode::VPSLLVQ,
        Opcode::VPSRLVD => Opcode::VPSRLVD,
        Opcode::VPSRLVQ => Opcode::VPSRLVQ,
        Opcode::VPSRAVD => Opcode::VPSRAVD,
        Opcode::VPSRLDQ => Opcode::PSRLDQ,
        Opcode::VPAND => Opcode::PAND,
        Opcode::VPANDN => Opcode::PANDN,
        Opcode::VPOR => Opcode::POR,
        Opcode::VPXOR => Opcode::PXOR,
        Opcode::VANDPS => Opcode::ANDPS,
        Opcode::VANDPD => Opcode::ANDPD,
        Opcode::VANDNPS => Opcode::ANDNPS,
        Opcode::VANDNPD => Opcode::ANDNPD,
        Opcode::VORPS => Opcode::ORPS,
        Opcode::VORPD => Opcode::ORPD,
        Opcode::VXORPS => Opcode::XORPS,
        Opcode::VXORPD => Opcode::XORPD,
        Opcode::VPADDB => Opcode::PADDB,
        Opcode::VPADDW => Opcode::PADDW,
        Opcode::VPADDD => Opcode::PADDD,
        Opcode::VPADDQ => Opcode::PADDQ,
        Opcode::VPSUBB => Opcode::PSUBB,
        Opcode::VPSUBW => Opcode::PSUBW,
        Opcode::VPSUBD => Opcode::PSUBD,
        Opcode::VPSUBQ => Opcode::PSUBQ,
        Opcode::VPMULLW => Opcode::PMULLW,
        Opcode::VPMULLD => Opcode::PMULLD,
        Opcode::VPMULHW => Opcode::PMULHW,
        Opcode::VPMULHUW => Opcode::PMULHUW,
        Opcode::VPMULDQ => Opcode::PMULDQ,
        Opcode::VPMULUDQ => Opcode::PMULUDQ,
        Opcode::VPMADDWD => Opcode::PMADDWD,
        Opcode::VPCMPEQB => Opcode::PCMPEQB,
        Opcode::VPCMPEQW => Opcode::PCMPEQW,
        Opcode::VPCMPEQD => Opcode::PCMPEQD,
        Opcode::VPCMPEQQ => Opcode::PCMPEQQ,
        Opcode::VPCMPGTB => Opcode::PCMPGTB,
        Opcode::VPCMPGTW => Opcode::PCMPGTW,
        Opcode::VPCMPGTD => Opcode::PCMPGTD,
        Opcode::VPCMPGTQ => Opcode::PCMPGTQ,
        Opcode::VPCMPESTRI => Opcode::PCMPESTRI,
        Opcode::VPCMPESTRM => Opcode::PCMPESTRM,
        Opcode::VPCMPISTRI => Opcode::PCMPISTRI,
        Opcode::VPCMPISTRM => Opcode::PCMPISTRM,
        Opcode::VPUNPCKLBW => Opcode::PUNPCKLBW,
        Opcode::VPUNPCKLWD => Opcode::PUNPCKLWD,
        Opcode::VPUNPCKLDQ => Opcode::PUNPCKLDQ,
        Opcode::VPUNPCKLQDQ => Opcode::PUNPCKLQDQ,
        Opcode::VPUNPCKHBW => Opcode::PUNPCKHBW,
        Opcode::VPUNPCKHWD => Opcode::PUNPCKHWD,
        Opcode::VPUNPCKHDQ => Opcode::PUNPCKHDQ,
        Opcode::VPUNPCKHQDQ => Opcode::PUNPCKHQDQ,
        Opcode::VPSHUFB => Opcode::PSHUFB,
        Opcode::VPHADDW => Opcode::PHADDW,
        Opcode::VPHADDD => Opcode::PHADDD,
        Opcode::VPHADDSW => Opcode::PHADDSW,
        Opcode::VPHSUBW => Opcode::PHSUBW,
        Opcode::VPHSUBD => Opcode::PHSUBD,
        Opcode::VPHSUBSW => Opcode::PHSUBSW,
        Opcode::VPHMINPOSUW => Opcode::PHMINPOSUW,
        Opcode::VPMADDUBSW => Opcode::PMADDUBSW,
        Opcode::VPSIGNB => Opcode::PSIGNB,
        Opcode::VPSIGNW => Opcode::PSIGNW,
        Opcode::VPSIGND => Opcode::PSIGND,
        Opcode::VPMULHRSW => Opcode::PMULHRSW,
        Opcode::VPACKSSWB => Opcode::PACKSSWB,
        Opcode::VPACKSSDW => Opcode::PACKSSDW,
        Opcode::VPACKUSWB => Opcode::PACKUSWB,
        Opcode::VPACKUSDW => Opcode::PACKUSDW,
        Opcode::VPADDUSB => Opcode::PADDUSB,
        Opcode::VPADDUSW => Opcode::PADDUSW,
        Opcode::VPSUBUSB => Opcode::PSUBUSB,
        Opcode::VPSUBUSW => Opcode::PSUBUSW,
        Opcode::VPADDSB => Opcode::PADDSB,
        Opcode::VPADDSW => Opcode::PADDSW,
        Opcode::VPSUBSB => Opcode::PSUBSB,
        Opcode::VPSUBSW => Opcode::PSUBSW,
        Opcode::VPAVGB => Opcode::PAVGB,
        Opcode::VPAVGW => Opcode::PAVGW,
        Opcode::VPSADBW => Opcode::PSADBW,
        Opcode::VMPSADBW => Opcode::MPSADBW,
        Opcode::VUNPCKLPS => Opcode::UNPCKLPS,
        Opcode::VUNPCKHPS => Opcode::UNPCKHPS,
        Opcode::VUNPCKLPD => Opcode::UNPCKLPD,
        Opcode::VUNPCKHPD => Opcode::UNPCKHPD,
        Opcode::VPMINSB => Opcode::PMINSB,
        Opcode::VPMINSW => Opcode::PMINSW,
        Opcode::VPMINSD => Opcode::PMINSD,
        Opcode::VPMINUB => Opcode::PMINUB,
        Opcode::VPMINUW => Opcode::PMINUW,
        Opcode::VPMINUD => Opcode::PMINUD,
        Opcode::VPMAXSB => Opcode::PMAXSB,
        Opcode::VPMAXSW => Opcode::PMAXSW,
        Opcode::VPMAXSD => Opcode::PMAXSD,
        Opcode::VPMAXUB => Opcode::PMAXUB,
        Opcode::VPMAXUW => Opcode::PMAXUW,
        Opcode::VPMAXUD => Opcode::PMAXUD,
        Opcode::VBLENDVPS => Opcode::BLENDVPS,
        Opcode::VBLENDVPD => Opcode::BLENDVPD,
        Opcode::VBLENDPS => Opcode::BLENDPS,
        Opcode::VBLENDPD => Opcode::BLENDPD,
        Opcode::VPBLENDD => Opcode::VPBLENDD,
        Opcode::VPBLENDVB => Opcode::PBLENDVB,
        Opcode::VADDPS => Opcode::ADDPS,
        Opcode::VADDPD => Opcode::ADDPD,
        Opcode::VADDSS => Opcode::ADDSS,
        Opcode::VADDSD => Opcode::ADDSD,
        Opcode::VSUBPS => Opcode::SUBPS,
        Opcode::VSUBPD => Opcode::SUBPD,
        Opcode::VSUBSS => Opcode::SUBSS,
        Opcode::VSUBSD => Opcode::SUBSD,
        Opcode::VMULPS => Opcode::MULPS,
        Opcode::VMULPD => Opcode::MULPD,
        Opcode::VMULSS => Opcode::MULSS,
        Opcode::VMULSD => Opcode::MULSD,
        Opcode::VDIVPS => Opcode::DIVPS,
        Opcode::VDIVPD => Opcode::DIVPD,
        Opcode::VDIVSS => Opcode::DIVSS,
        Opcode::VDIVSD => Opcode::DIVSD,
        Opcode::VHADDPS => Opcode::HADDPS,
        Opcode::VHADDPD => Opcode::HADDPD,
        Opcode::VHSUBPS => Opcode::HSUBPS,
        Opcode::VHSUBPD => Opcode::HSUBPD,
        Opcode::VADDSUBPS => Opcode::ADDSUBPS,
        Opcode::VADDSUBPD => Opcode::ADDSUBPD,
        Opcode::VPTEST => Opcode::PTEST,
        Opcode::VTESTPS => Opcode::VTESTPS,
        Opcode::VTESTPD => Opcode::VTESTPD,
        Opcode::VROUNDPS => Opcode::ROUNDPS,
        Opcode::VROUNDPD => Opcode::ROUNDPD,
        Opcode::VROUNDSS => Opcode::ROUNDSS,
        Opcode::VROUNDSD => Opcode::ROUNDSD,
        Opcode::VDPPS => Opcode::DPPS,
        Opcode::VDPPD => Opcode::DPPD,
        Opcode::VINSERTPS => Opcode::INSERTPS,
        Opcode::VEXTRACTPS => Opcode::EXTRACTPS,
        Opcode::VPINSRB => Opcode::PINSRB,
        Opcode::VPINSRW => Opcode::PINSRW,
        Opcode::VPINSRD => Opcode::PINSRD,
        Opcode::VPINSRQ => Opcode::PINSRQ,
        Opcode::VPEXTRB => Opcode::PEXTRB,
        Opcode::VPEXTRW => Opcode::PEXTRW,
        Opcode::VPEXTRD => Opcode::PEXTRD,
        Opcode::VPEXTRQ => Opcode::PEXTRQ,
        Opcode::VSQRTPS => Opcode::SQRTPS,
        Opcode::VSQRTPD => Opcode::SQRTPD,
        Opcode::VSQRTSS => Opcode::SQRTSS,
        Opcode::VSQRTSD => Opcode::SQRTSD,
        Opcode::VRCPPS => Opcode::RCPPS,
        Opcode::VRCPSS => Opcode::RCPSS,
        Opcode::VRSQRTPS => Opcode::RSQRTPS,
        Opcode::VRSQRTSS => Opcode::RSQRTSS,
        Opcode::VAESENC => Opcode::AESENC,
        Opcode::VAESENCLAST => Opcode::AESENCLAST,
        Opcode::VAESDEC => Opcode::AESDEC,
        Opcode::VAESDECLAST => Opcode::AESDECLAST,
        Opcode::VAESIMC => Opcode::AESIMC,
        Opcode::VAESKEYGENASSIST => Opcode::AESKEYGENASSIST,
        Opcode::VPCLMULQDQ => Opcode::PCLMULQDQ,
        Opcode::VPBLENDW => Opcode::PBLENDW,
        Opcode::VPALIGNR => Opcode::PALIGNR,
        Opcode::VPMOVSXBW => Opcode::PMOVSXBW,
        Opcode::VPMOVSXBD => Opcode::PMOVSXBD,
        Opcode::VPMOVSXBQ => Opcode::PMOVSXBQ,
        Opcode::VPMOVSXWD => Opcode::PMOVSXWD,
        Opcode::VPMOVSXWQ => Opcode::PMOVSXWQ,
        Opcode::VPMOVSXDQ => Opcode::PMOVSXDQ,
        Opcode::VMASKMOVDQU => Opcode::MASKMOVDQU,
        Opcode::VMASKMOVPS => Opcode::VMASKMOVPS,
        Opcode::VMASKMOVPD => Opcode::VMASKMOVPD,
        Opcode::VPMASKMOVD => Opcode::VPMASKMOVD,
        Opcode::VPMASKMOVQ => Opcode::VPMASKMOVQ,
        Opcode::VPMOVZXBW => Opcode::PMOVZXBW,
        Opcode::VPMOVZXBD => Opcode::PMOVZXBD,
        Opcode::VPMOVZXBQ => Opcode::PMOVZXBQ,
        Opcode::VPMOVZXWD => Opcode::PMOVZXWD,
        Opcode::VPMOVZXWQ => Opcode::PMOVZXWQ,
        Opcode::VPMOVZXDQ => Opcode::PMOVZXDQ,
        Opcode::VPABSB => Opcode::PABSB,
        Opcode::VPABSW => Opcode::PABSW,
        Opcode::VPABSD => Opcode::PABSD,
        _ => return None,
    })
}
