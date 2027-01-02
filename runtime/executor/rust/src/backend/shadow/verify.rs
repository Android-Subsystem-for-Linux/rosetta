//! 发射后机器码上的基址影子必达校验（含共享槽读点与冷路径 Helper 调用点核对）。
use super::{HelperCallSite, Shadows, machine};

const HELPER_SCRATCH_CLOBBERS: u32 =
    (1 << 16) | (1 << 17) | (1 << 18) | (1 << 23) | (1 << 24) | (1 << 25) | (1 << 26);
const BR_X17: u32 = 0xd61f_0220;

fn meet(state: &mut [Option<u8>], pending: &mut Vec<usize>, at: i64, valid: u8) {
    let Some(slot) = usize::try_from(at).ok().and_then(|at| state.get_mut(at)) else {
        return;
    };
    let next = slot.map_or(valid, |old| old & valid);
    if *slot != Some(next) {
        *slot = Some(next);
        pending.push(at as usize);
    }
}

impl Shadows {
    fn verify_helper_sites(&self, words: &[u32], effects: &[machine::Effect]) -> bool {
        let ldr_helpers = 0xf940_0391 | ((crate::state::Frame::HELPERS / 8) << 10);
        self.helper_calls.iter().all(|site| {
            let (adr, br) = (site.adr_word as usize, site.br_word as usize);
            adr < words.len()
                && br > 0
                && br < words.len()
                && words[adr] & 0x9f00_001f == 0x1000_0010
                && effects[adr].address
                    == Some((i64::from(site.returns[0]) - i64::from(site.adr_word)) * 4)
                && words[br - 1] == ldr_helpers
                && words[br] == BR_X17
        })
    }

    fn helper_post_valid(&self, site: &HelperCallSite, mut valid: u8) -> u8 {
        let clobbers = site.gpr_writes | HELPER_SCRATCH_CLOBBERS;
        for (k, base, register) in self.pairs() {
            if clobbers & ((1 << base) | (1 << register)) != 0 {
                valid &= !(1 << k);
            }
        }
        valid
    }

    /// 发射后的机器码中，专用槽全部读取点与共享槽记录的影子读点之前，影子均已在所有路径上
    /// 装入且未被改写。
    pub(in crate::backend) fn verify(&self, code: &[u8], entries: &[u32]) -> bool {
        let regs = self.slots.map(|slot| slot.map(|(_, r)| r));
        let words: Vec<u32> = code
            .as_chunks::<4>()
            .0
            .iter()
            .map(|word| u32::from_le_bytes(*word))
            .collect();
        let effects: Vec<_> = words
            .iter()
            .map(|&word| machine::effect(word, &regs))
            .collect();
        if !self.verify_helper_sites(&words, &effects) {
            return false;
        }
        let active = self.pairs().fold(0u8, |mask, (k, _, _)| mask | 1 << k);
        let dedicated = active & !self.shared_mask;
        let mut state: Vec<Option<u8>> = vec![None; words.len()];
        let mut pending = Vec::new();
        for &entry in entries {
            meet(&mut state, &mut pending, i64::from(entry / 4), 0);
        }
        for (position, effect) in effects.iter().enumerate() {
            if let Some(offset) = effect.address
                && !self
                    .helper_calls
                    .iter()
                    .any(|site| site.adr_word as usize == position)
            {
                meet(&mut state, &mut pending, position as i64 + offset / 4, 0);
            }
        }
        while let Some(position) = pending.pop() {
            let effect = effects[position];
            let mut valid = state[position].expect("reached word");
            if (effect.reads & dedicated) & !valid != 0 {
                return false;
            }
            for (k, base, register) in self.pairs() {
                if words[position] == Self::load_word(self.isa, base, register) {
                    valid |= 1 << k;
                } else if effect.writes & (1 << base | 1 << register) != 0 {
                    valid &= !(1 << k);
                }
            }
            if let Some(site) = self
                .helper_calls
                .iter()
                .find(|site| site.br_word as usize == position)
            {
                let post = self.helper_post_valid(site, valid);
                for &ret in &site.returns[..usize::from(site.return_count)] {
                    meet(&mut state, &mut pending, i64::from(ret), post);
                }
            }
            if effect.falls_through {
                meet(&mut state, &mut pending, position as i64 + 1, valid);
            }
            if let Some(offset) = effect.branch {
                meet(
                    &mut state,
                    &mut pending,
                    position as i64 + offset / 4,
                    valid,
                );
            }
        }
        self.shared_reads.iter().all(|&(word, mask)| {
            state
                .get(word as usize)
                .is_some_and(|reached| reached.is_none_or(|valid| mask & !(valid & active) == 0))
        })
    }
}
