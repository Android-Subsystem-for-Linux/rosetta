//! x64 向量（SSE/AVX/AES/SHA/PCMP*STR*）操作码分派表。
use super::super::*;

impl X64 {
    pub(super) fn vector_dispatch(&self) -> Option<Result<Operation, DecodeError>> {
        if let Some(result) = self.vector_fma() {
            return Some(result);
        }
        if let Some(result) = self.vector_gather() {
            return Some(result);
        }
        Some(match self.vector.opcode {
            Opcode::MOVSS | Opcode::MOVSD => self.vector_scalar_move(),
            Opcode::MOVDDUP | Opcode::MOVSHDUP | Opcode::MOVSLDUP => self.vector_duplicate(),
            Opcode::CVTSS2SD | Opcode::CVTSD2SS => self.vector_convert(),
            Opcode::CVTSI2SS | Opcode::CVTSI2SD => self.vector_from_integer(),
            Opcode::CVTSD2SI | Opcode::CVTSS2SI | Opcode::CVTTSD2SI | Opcode::CVTTSS2SI => {
                self.vector_to_integer()
            }
            Opcode::CVTPS2DQ | Opcode::CVTTPS2DQ | Opcode::CVTPD2DQ | Opcode::CVTTPD2DQ => {
                self.vector_to_packed_integer()
            }
            Opcode::CVTDQ2PS
            | Opcode::CVTPS2PD
            | Opcode::CVTDQ2PD
            | Opcode::CVTPD2PS
            | Opcode::VCVTPH2PS => self.vector_packed_convert(),
            Opcode::VCVTPS2PH => self.vector_f16_pack(),
            Opcode::UCOMISS | Opcode::UCOMISD | Opcode::COMISS | Opcode::COMISD => {
                self.vector_compare()
            }
            Opcode::CMPSS | Opcode::CMPSD | Opcode::CMPPS | Opcode::CMPPD => {
                self.vector_predicate()
            }
            Opcode::MINSS | Opcode::MINSD | Opcode::MAXSS | Opcode::MAXSD => self.vector_minmax(),
            Opcode::VPERMILPD if self.vector.immediate.is_some() => self.vector_shuffle(),
            Opcode::VPERM2F128
            | Opcode::VPERM2I128
            | Opcode::VPERMQ
            | Opcode::VPERMPD
            | Opcode::VPERMD
            | Opcode::VPERMPS
            | Opcode::VPERMILPS
            | Opcode::VPERMILPD
            | Opcode::VINSERTF128
            | Opcode::VINSERTI128
            | Opcode::VEXTRACTF128
            | Opcode::VEXTRACTI128 => self.vector_permutation(),
            Opcode::MASKMOVDQU => self.vector_mask_byte_store(),
            Opcode::VMASKMOVPS | Opcode::VMASKMOVPD | Opcode::VPMASKMOVD | Opcode::VPMASKMOVQ => {
                self.vector_mask_memory()
            }
            Opcode::VBROADCASTSS
            | Opcode::VBROADCASTSD
            | Opcode::VBROADCASTF128
            | Opcode::VBROADCASTI128
            | Opcode::VPBROADCASTB
            | Opcode::VPBROADCASTW
            | Opcode::VPBROADCASTD
            | Opcode::VPBROADCASTQ => self.vector_broadcast(),
            Opcode::MOVLPS
            | Opcode::MOVHPS
            | Opcode::MOVLPD
            | Opcode::MOVHPD
            | Opcode::MOVLHPS
            | Opcode::MOVHLPS => self.vector_partial_transfer(),
            Opcode::MOVDQA
            | Opcode::MOVDQU
            | Opcode::LDDQU
            | Opcode::MOVAPS
            | Opcode::MOVUPS
            | Opcode::MOVAPD
            | Opcode::MOVUPD
            | Opcode::MOVNTDQ
            | Opcode::MOVNTDQA
            | Opcode::MOVNTPS
            | Opcode::MOVNTPD => self.vector_transfer(),
            Opcode::MOVD | Opcode::MOVQ => self.vector_scalar(),
            Opcode::PMOVMSKB | Opcode::MOVMSKPS | Opcode::MOVMSKPD => self.vector_mask(),
            Opcode::PSHUFD
            | Opcode::PSHUFHW
            | Opcode::PSHUFLW
            | Opcode::SHUFPS
            | Opcode::SHUFPD => self.vector_shuffle(),
            Opcode::PSLLW
            | Opcode::PSLLD
            | Opcode::PSLLQ
            | Opcode::PSRLW
            | Opcode::PSRLD
            | Opcode::PSRLQ
            | Opcode::PSRAW
            | Opcode::PSRAD
            | Opcode::PSLLDQ
            | Opcode::PSRLDQ
            | Opcode::VPSLLVD
            | Opcode::VPSLLVQ
            | Opcode::VPSRLVD
            | Opcode::VPSRLVQ
            | Opcode::VPSRAVD => self.vector_shift(),
            Opcode::PAND
            | Opcode::PANDN
            | Opcode::POR
            | Opcode::PXOR
            | Opcode::ANDPS
            | Opcode::ANDPD
            | Opcode::ANDNPS
            | Opcode::ANDNPD
            | Opcode::ORPS
            | Opcode::ORPD
            | Opcode::XORPS
            | Opcode::XORPD
            | Opcode::PADDB
            | Opcode::PADDW
            | Opcode::PADDD
            | Opcode::PADDQ
            | Opcode::PSUBB
            | Opcode::PSUBW
            | Opcode::PSUBD
            | Opcode::PSUBQ
            | Opcode::PMULLW
            | Opcode::PMULLD
            | Opcode::PMULHW
            | Opcode::PMULHUW
            | Opcode::PMULDQ
            | Opcode::PMULUDQ
            | Opcode::PMADDWD
            | Opcode::PCMPEQB
            | Opcode::PCMPEQW
            | Opcode::PCMPEQD
            | Opcode::PCMPEQQ
            | Opcode::PCMPGTB
            | Opcode::PCMPGTW
            | Opcode::PCMPGTD
            | Opcode::PCMPGTQ
            | Opcode::PUNPCKLBW
            | Opcode::PUNPCKLWD
            | Opcode::PUNPCKLDQ
            | Opcode::PUNPCKLQDQ
            | Opcode::PUNPCKHBW
            | Opcode::PUNPCKHWD
            | Opcode::PUNPCKHDQ
            | Opcode::PUNPCKHQDQ
            | Opcode::PSHUFB
            | Opcode::PHADDW
            | Opcode::PHADDD
            | Opcode::PHADDSW
            | Opcode::PHSUBW
            | Opcode::PHSUBD
            | Opcode::PHSUBSW
            | Opcode::PMADDUBSW
            | Opcode::PSIGNB
            | Opcode::PSIGNW
            | Opcode::PSIGND
            | Opcode::PMULHRSW
            | Opcode::PACKSSWB
            | Opcode::PACKSSDW
            | Opcode::PACKUSWB
            | Opcode::PACKUSDW
            | Opcode::PADDUSB
            | Opcode::PADDUSW
            | Opcode::PSUBUSB
            | Opcode::PSUBUSW
            | Opcode::PADDSB
            | Opcode::PADDSW
            | Opcode::PSUBSB
            | Opcode::PSUBSW
            | Opcode::PAVGB
            | Opcode::PAVGW
            | Opcode::PSADBW
            | Opcode::UNPCKLPS
            | Opcode::UNPCKHPS
            | Opcode::UNPCKLPD
            | Opcode::UNPCKHPD
            | Opcode::PMINSB
            | Opcode::PMINSW
            | Opcode::PMINSD
            | Opcode::PMINUB
            | Opcode::PMINUW
            | Opcode::PMINUD
            | Opcode::PMAXSB
            | Opcode::PMAXSW
            | Opcode::PMAXSD
            | Opcode::PMAXUB
            | Opcode::PMAXUW
            | Opcode::PMAXUD => self.vector_binary(),
            Opcode::BLENDVPS | Opcode::BLENDVPD | Opcode::PBLENDVB => self.vector_select(),
            Opcode::ADDPS
            | Opcode::ADDPD
            | Opcode::ADDSS
            | Opcode::ADDSD
            | Opcode::SUBPS
            | Opcode::SUBPD
            | Opcode::SUBSS
            | Opcode::SUBSD
            | Opcode::MULPS
            | Opcode::MULPD
            | Opcode::MULSS
            | Opcode::MULSD
            | Opcode::DIVPS
            | Opcode::DIVPD
            | Opcode::DIVSS
            | Opcode::DIVSD
            | Opcode::MINPS
            | Opcode::MINPD
            | Opcode::MAXPS
            | Opcode::MAXPD
            | Opcode::HADDPS
            | Opcode::HADDPD
            | Opcode::HSUBPS
            | Opcode::HSUBPD
            | Opcode::ADDSUBPS
            | Opcode::ADDSUBPD => self.vector_fp_binary(),
            Opcode::VZEROUPPER => Ok(Operation::X64ZeroUpper { all: false }),
            Opcode::VZEROALL => Ok(Operation::X64ZeroUpper { all: true }),
            Opcode::PTEST | Opcode::VTESTPS | Opcode::VTESTPD => self.vector_test(),
            Opcode::ROUNDPS | Opcode::ROUNDPD | Opcode::ROUNDSS | Opcode::ROUNDSD => {
                self.vector_round()
            }
            Opcode::DPPS | Opcode::DPPD => self.vector_dot_product(),
            Opcode::INSERTPS => self.vector_insert_float(),
            Opcode::PCMPESTRI | Opcode::PCMPESTRM | Opcode::PCMPISTRI | Opcode::PCMPISTRM => {
                self.string_compare()
            }
            Opcode::AESENC
            | Opcode::AESENCLAST
            | Opcode::AESDEC
            | Opcode::AESDECLAST
            | Opcode::PCLMULQDQ => self.vector_crypto_binary(),
            Opcode::AESIMC | Opcode::AESKEYGENASSIST => self.vector_crypto_unary(),
            Opcode::SHA1RNDS4
            | Opcode::SHA1MSG1
            | Opcode::SHA1MSG2
            | Opcode::SHA1NEXTE
            | Opcode::SHA256MSG1
            | Opcode::SHA256MSG2
            | Opcode::SHA256RNDS2 => self.vector_hash(),
            Opcode::PINSRB | Opcode::PINSRW | Opcode::PINSRD | Opcode::PINSRQ => {
                self.vector_insert_general()
            }
            Opcode::PEXTRB
            | Opcode::PEXTRW
            | Opcode::PEXTRD
            | Opcode::PEXTRQ
            | Opcode::EXTRACTPS => self.vector_extract_general(),
            Opcode::SQRTPS
            | Opcode::SQRTPD
            | Opcode::SQRTSS
            | Opcode::SQRTSD
            | Opcode::RCPPS
            | Opcode::RCPSS
            | Opcode::RSQRTPS
            | Opcode::RSQRTSS => self.vector_fp_unary(),
            Opcode::PBLENDW
            | Opcode::BLENDPS
            | Opcode::BLENDPD
            | Opcode::VPBLENDD
            | Opcode::PALIGNR
            | Opcode::MPSADBW => self.vector_immediate_binary(),
            Opcode::PMOVSXBW
            | Opcode::PMOVSXBD
            | Opcode::PMOVSXBQ
            | Opcode::PMOVSXWD
            | Opcode::PMOVSXWQ
            | Opcode::PMOVSXDQ
            | Opcode::PMOVZXBW
            | Opcode::PMOVZXBD
            | Opcode::PMOVZXBQ
            | Opcode::PMOVZXWD
            | Opcode::PMOVZXWQ
            | Opcode::PMOVZXDQ => self.vector_widen(),
            Opcode::PABSB | Opcode::PABSW | Opcode::PABSD | Opcode::PHMINPOSUW => {
                self.vector_unary()
            }
            _ => return None,
        })
    }
}
