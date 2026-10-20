use super::*;
fn geometry() -> Geometry {
    Geometry::for_capacity(1 << 40).unwrap()
}

#[test]
fn repeated_fault_sites_share_recovery_without_merging_guest_pcs() {
    let emission = compile(
        GuestPc(0x10000),
        &[0xf9400020; 64],
        EntryContract::canonical(None),
        geometry(),
    )
    .unwrap();
    assert_eq!(emission.fault_recipes.len(), 64);
    assert_eq!(emission.recovery_states.len(), 1);
    for (index, site) in emission.fault_recipes.iter().enumerate() {
        assert_eq!(site.guest_pc, GuestPc(0x10000 + index as u64 * 4));
        assert_eq!(site.state_index, 0);
    }
    let states = emission.recovery_states.clone();
    let mut rebased = emission.clone();
    rebased.rebase(GuestPc(0x20000));
    assert_eq!(rebased.recovery_states, states);
    assert_eq!(rebased.fault_recipes[63].guest_pc, GuestPc(0x200fc));
    rebased.validate().unwrap();
}

#[test]
fn temporary_logical_sp_does_not_change_shared_mapped_sp_recovery() {
    let emission = compile(
        GuestPc(0x10000),
        &[0xf94003e0, 0x910023e0, 0xf94003e0, 0xd4000001],
        EntryContract::canonical(None),
        geometry(),
    )
    .unwrap();
    let sites: Vec<_> = [0x10000, 0x10004, 0x10008]
        .into_iter()
        .map(|pc| {
            emission
                .fault_recipes
                .iter()
                .find(|site| site.guest_pc == GuestPc(pc))
                .unwrap()
        })
        .collect();
    assert_eq!(sites[0].state_index, sites[2].state_index);
    assert_ne!(sites[0].state_index, sites[1].state_index);
    assert_eq!(
        emission.recovery_states[sites[0].state_index as usize].sp,
        ValueLocation::MappedSp
    );
    assert_eq!(
        emission.recovery_states[sites[1].state_index as usize].sp,
        ValueLocation::HardwareSp
    );
    emission.validate().unwrap();
}

#[test]
fn recovery_interning_compares_colliding_states_exactly() {
    let instruction = isa::decode(0xf9400020, 0x10000);
    let mut compiler = Compiler {
        code: Encoder::new(),
        literals: Vec::new(),
        relocations: Vec::new(),
        recipes: Vec::new(),
        recovery_states: Vec::new(),
        recovery_index: HashMap::new(),
        exits: Vec::new(),
        entry: EntryContract::canonical(None),
        pin: None,
        aliases: Aliases::allocate(instruction.touches, &[instruction]).unwrap(),
        pc: GuestPc(0x10000),
        geometry: geometry(),
        region_end: 0,
        internal: BTreeMap::new(),
        back_targets: BTreeSet::new(),
        cold: Vec::new(),
        tier: CodeTier::Plain,
    };
    let original = compiler.recovery();
    assert_eq!(compiler.intern_recovery(original.clone()), 0);
    assert_eq!(compiler.intern_recovery(original.clone()), 0);
    let mut different = original.clone();
    different.registers[0] = ValueLocation::Constant(0x123456789abcdef0);
    let mut hasher = xxhash_rust::xxh3::Xxh3::new();
    different.hash(&mut hasher);
    // 强制把不相等的状态放进待查 hash 桶,独立于散列算法的碰撞概率。
    compiler.recovery_index.insert(hasher.digest(), vec![0]);
    assert_eq!(compiler.intern_recovery(different.clone()), 1);
    assert_eq!(compiler.intern_recovery(different.clone()), 1);
    assert_eq!(compiler.recovery_states, [original, different]);
}

#[test]
fn zero_register_arithmetic_is_not_an_address_candidate() {
    for word in [0x8b0003ff, 0xcb0003ff, 0x8b5473ff, 0x0b0003ff, 0x4b0003ff] {
        compile(
            GuestPc(0x10000),
            &[word, 0xd4000001],
            EntryContract::canonical(None),
            geometry(),
        )
        .unwrap_or_else(|error| panic!("legal XZR/WZR arithmetic {word:08x}: {error:?}"));
    }
}

#[test]
fn long_exclusive_sequences_poll_without_stores_inside_the_monitor() {
    let pending = 0xb9400000 | ((tlb::PENDING / 4) << 10) | (28 << 5) | 17;
    for count in [1023, 1024, 1025, 1536, 2049] {
        let mut words = vec![0x91000463; count];
        words[0] = 0xc85f7c20;
        words[count - 1] = 0xc8027c20;
        words.push(0xd4000001);
        for checked in [false, true] {
            let compile = if checked { compile_checked } else { compile };
            let emission = compile(
                GuestPc(0x10000),
                &words,
                EntryContract::canonical(None),
                geometry(),
            )
            .unwrap();
            assert_eq!(
                emission
                    .code
                    .iter()
                    .filter(|word| **word == pending)
                    .count(),
                1 + (count - 1) / MAX_UNPOLLED_INSTRUCTIONS as usize
            );
            let actions: Vec<_> = emission
                .code
                .iter()
                .enumerate()
                .map(|(index, word)| isa::decode(*word, index as u64 * 4).action)
                .collect();
            let load = actions
                .iter()
                .position(|action| matches!(action, Action::Memory(m) if m.atomic == Atomic::LoadExclusive))
                .unwrap();
            let store = actions
                .iter()
                .position(|action| matches!(action, Action::Memory(m) if m.atomic == Atomic::StoreExclusive))
                .unwrap();
            assert!(
                actions[load + 1..store]
                    .iter()
                    .all(|action| !matches!(action, Action::Memory(m) if m.write))
            );
        }
    }
}

#[test]
fn forward_exclusive_branch_cannot_skip_the_poll_budget() {
    let mut words = vec![0x91000463; 1536];
    words[0] = 0xc85f7c20;
    words[1000] = 0xb4000004 | (30 << 5); // cbz x4,word1030
    words[1535] = 0xc8027c20;
    let emission = compile(
        GuestPc(0x10000),
        &words,
        EntryContract::canonical(None),
        geometry(),
    )
    .unwrap();
    let pending = 0xb9400000 | ((tlb::PENDING / 4) << 10) | (28 << 5) | 17;
    assert_eq!(
        emission
            .code
            .iter()
            .filter(|word| **word == pending)
            .count(),
        3
    );
    assert!(emission.relocations.iter().any(|relocation| matches!(
        relocation.kind,
        RelocationKind::Const(Constant::GuestRelative(offset)) if offset == 1030 * 4
    )));
}

#[test]
fn checked_exclusive_back_target_also_polls_its_sequential_predecessor() {
    let mut words = vec![0x91000463; 1536];
    words[0] = 0xc85f7c20;
    words[1200] = 0xb4000004 | ((-200_i32 as u32 & 0x7ffff) << 5);
    words[1535] = 0xc8027c20;
    let emission = compile_checked(
        GuestPc(0x10000),
        &words,
        EntryContract::canonical(None),
        geometry(),
    )
    .unwrap();
    let pending = 0xb9400000 | ((tlb::PENDING / 4) << 10) | (28 << 5) | 17;
    assert_eq!(
        emission
            .code
            .iter()
            .filter(|word| **word == pending)
            .count(),
        2
    );
    assert!(emission.relocations.iter().any(|relocation| matches!(
        relocation.kind,
        RelocationKind::Const(Constant::GuestRelative(offset)) if offset == 1000 * 4
    )));
}

#[test]
fn ordinary_blocks_and_unrolled_loops_share_the_poll_budget() {
    let pending = 0xb9400000 | ((tlb::PENDING / 4) << 10) | (28 << 5) | 17;
    for count in [512, 513, 768, 1024, 1025, 1536, 2049] {
        let mut words = vec![0x91000400; count];
        words[count - 1] = 0xd4000001;
        for checked in [false, true] {
            let compile = if checked { compile_checked } else { compile };
            let emission = compile(
                GuestPc(0x10000),
                &words,
                EntryContract::canonical(None),
                geometry(),
            )
            .unwrap();
            assert_eq!(
                emission
                    .code
                    .iter()
                    .filter(|word| **word == pending)
                    .count(),
                1 + (count - 1) / MAX_UNPOLLED_INSTRUCTIONS as usize
            );
        }
        words[count - 1] = 0x54000001 | ((-(count as i32 - 1) as u32 & 0x7ffff) << 5);
        let emission = compile(
            GuestPc(0x10000),
            &words,
            EntryContract::canonical(None),
            geometry(),
        )
        .unwrap();
        if count <= MAX_UNPOLLED_INSTRUCTIONS as usize {
            assert!(emission.instruction_budget <= MAX_UNPOLLED_INSTRUCTIONS);
            assert_eq!(
                emission.instruction_budget as usize,
                if count == 512 { 1024 } else { count }
            );
        }
        assert_eq!(
            emission
                .code
                .iter()
                .filter(|word| **word == pending)
                .count(),
            2 + (count - 1) / MAX_UNPOLLED_INSTRUCTIONS as usize
        );
    }
}

#[test]
fn address_only_writeback_loop_keeps_a_mapped_base_and_rejects_numeric_uses() {
    for base in [3_u32, 16, 17, 28] {
        let load = 0xf8408402 | (base << 5);
        let words = [load, 0x8b020000, 0xf1000421, 0x54ffffa1];
        let emission = compile(
            GuestPc(0x10000),
            &words,
            EntryContract::canonical(None),
            geometry(),
        )
        .unwrap();
        let reads: Vec<_> = emission
            .fault_recipes
            .iter()
            .filter(|site| site.guest_pc == GuestPc(0x10000))
            .collect();
        assert_eq!(reads.len(), 16);
        for site in reads {
            let ValueLocation::Mapped(native) =
                emission.recovery_states[site.state_index as usize].registers[base as usize]
            else {
                panic!("writeback base must remain mapped in the loop")
            };
            let emitted = emission.code[site.start as usize / 4];
            assert_eq!((emitted >> 5) & 31, native.bits());
            assert_eq!(emitted & !(31 << 5), load & !(31 << 5));
            assert_ne!(native, Reg::X16);
        }
        let words = [load, 0x2a0003e4 | (base << 16), 0xf1000421, 0x54ffffa1];
        let emission = compile(
            GuestPc(0x10000),
            &words,
            EntryContract::canonical(None),
            geometry(),
        )
        .unwrap();
        assert!(
            emission
                .fault_recipes
                .iter()
                .filter(|site| site.guest_pc == GuestPc(0x10000))
                .all(
                    |site| emission.recovery_states[site.state_index as usize].registers
                        [base as usize]
                        == ValueLocation::Mapped(Reg::X16)
                )
        );
    }
}

#[test]
fn mapped_scope_projects_copies_and_keeps_the_pointer_in_each_fault_recipe() {
    for base in [3_u32, 16, 17, 28] {
        let words = [
            0xaa0003e4 | (base << 16),
            0xf8408400 | (base << 5),
            0xaa0003e6 | (base << 16),
            0xf8408402 | (base << 5),
            0xd4000001,
        ];
        let emission = compile(
            GuestPc(0x10000),
            &words,
            EntryContract::canonical(None),
            geometry(),
        )
        .unwrap();
        for site in &emission.fault_recipes {
            if site.guest_pc.0 >= 0x10010 {
                continue;
            }
            let ValueLocation::Mapped(native) =
                emission.recovery_states[site.state_index as usize].registers[base as usize]
            else {
                panic!("scoped pointer must stay mapped");
            };
            if site.guest_pc.0 == 0x10000 || site.guest_pc.0 == 0x10008 {
                let dst = if site.guest_pc.0 == 0x10000 { 4 } else { 6 };
                let mut expected = Encoder::new();
                expected.sub(Reg::new(dst).unwrap(), native, Reg::X17);
                assert_eq!(
                    emission.code[site.end as usize / 4 - 1],
                    expected.finish().unwrap()[0]
                );
            }
        }
    }
}

#[test]
fn syscall_requests_the_canonical_contract_with_a_zero_store() {
    let emission = compile(
        GuestPc(0x10000),
        &[0xd4000001],
        EntryContract::canonical(None),
        geometry(),
    )
    .unwrap();
    let mut expected = Encoder::new();
    expected.store32(Reg::ZERO, Base::Gpr(ANCHOR), tlb::CONTRACT);
    assert!(emission.code.contains(&expected.finish().unwrap()[0]));
    let mut redundant = Encoder::new();
    redundant.small(Reg::X17, 0);
    assert!(!emission.code.contains(&redundant.finish().unwrap()[0]));
    assert_eq!(
        emission.exits[0].target,
        ExitTarget::Syscall(GuestPc(0x10004))
    );
}

#[test]
fn literal_base_hoists_only_addresses_and_keeps_every_guest_read_fault_site() {
    let words = [0x58000110, 0x58000131, 0x5800015c, 0x58000160, 0xd4000001];
    let emission = compile(
        GuestPc(0x10000),
        &words,
        EntryContract::canonical(None),
        geometry(),
    )
    .unwrap();
    assert_eq!(
        emission
            .relocations
            .iter()
            .filter(|relocation| matches!(relocation.kind, RelocationKind::MapAddress(_)))
            .count(),
        1
    );
    assert_eq!(
        emission
            .fault_recipes
            .iter()
            .filter(|recipe| !recipe.instruction_fetch)
            .map(|recipe| recipe.guest_pc.0)
            .collect::<Vec<_>>(),
        vec![0x10000, 0x10004, 0x10008, 0x1000c]
    );
    assert_eq!(emission.source_words, words);
}

#[test]
fn backward_conditional_loop_keeps_auxiliary_sources_and_precise_faults() {
    let pc = GuestPc(0x10000);
    let words = [
        0xf8408410, 0x8b100231, 0xf1000421, 0xb4000061, 0x3607ff81, 0x17fffffb, 0xaa1103e0,
        0xd4000001,
    ];
    let back = DecodedBlock::new(GuestPc(pc.0 + 16), &words[4..]);
    assert!(back.has_backward_condition());
    let sources = [SourceRange::new(pc, words.to_vec())];
    let RegionCompilation::Ready(emission) = compile_region(
        back.pc,
        back.words(),
        &sources,
        RegionGoal::Loop,
        EntryContract::canonical(None),
        geometry(),
        false,
    )
    .unwrap() else {
        panic!("multi-block loop must form a bounded region")
    };
    assert_eq!(emission.tier, CodeTier::Region);
    assert!(emission.root_loop);
    assert_eq!(emission.source_word_count(), words.len());
    assert!(emission.source_overlaps(GuestPc(pc.0 + 24), 8));
    assert!(
        emission
            .exits
            .iter()
            .any(|exit| exit.target == ExitTarget::Syscall(GuestPc(pc.0 + 32)))
    );
    assert!(
        emission
            .additional_sources
            .iter()
            .any(|source| source.pc == pc)
    );
    assert!(
        emission
            .fault_recipes
            .iter()
            .any(|recipe| recipe.guest_pc == pc && !recipe.instruction_fetch)
    );
    assert!(emission.relocations.iter().any(|relocation| relocation.kind
        == RelocationKind::Const(Constant::Runtime(RuntimeSymbol::Safepoint))));
    let RegionCompilation::Ready(checked) = compile_region(
        back.pc,
        back.words(),
        &sources,
        RegionGoal::Trace(None),
        EntryContract::canonical(None),
        geometry(),
        true,
    )
    .unwrap() else {
        panic!("checked loop must retain its source-check entry")
    };
    assert!(checked.source_check_resume.is_some());
    assert!(checked.relocations.iter().any(|relocation| relocation.kind
        == RelocationKind::Const(Constant::Runtime(RuntimeSymbol::SourceCheck))));
}

#[test]
fn static_loop_goal_rejects_a_backward_path_that_ends_at_a_syscall() {
    let pc = GuestPc(0x10000);
    // SVC; SUBS x1,x1,#1; B.NE SVC; MOV x0,x1; SVC.
    // The branch is backwards, but no execution path returns to the root
    // without crossing the syscall boundary.
    let words = [0xd4000001, 0xf1000421, 0x54ffffc1, 0xaa0103e0, 0xd4000001];
    let root = DecodedBlock::new(GuestPc(pc.0 + 4), &words[1..]);
    assert!(root.has_backward_condition());
    let sources = [SourceRange::new(pc, words.to_vec())];
    let RegionCompilation::NoRegion(dependencies) = compile_region(
        root.pc,
        root.words(),
        &sources,
        RegionGoal::Loop,
        EntryContract::canonical(None),
        geometry(),
        false,
    )
    .unwrap() else {
        panic!("syscall boundary cannot close the static loop");
    };
    assert!(dependencies.iter().any(|source| source.pc == pc));
    let RegionCompilation::Ready(trace) = compile_region(
        root.pc,
        root.words(),
        &sources,
        RegionGoal::Trace(None),
        EntryContract::canonical(None),
        geometry(),
        false,
    )
    .unwrap() else {
        panic!("explicit trace formation may still merge the acyclic paths");
    };
    assert!(!trace.root_loop);
    assert_eq!(trace.source_word_count(), words.len());
}

#[test]
fn ordinary_source_decodes_once_across_analysis_and_emission() {
    for count in [1, 16, 64, 256] {
        let mut words = vec![0xd503201f; count];
        words[count - 1] = 0xd4000001;
        let source = DecodedBlock::new(GuestPc(0x10000), words);
        assert_eq!(source.decode_count, count);
        assert_eq!(source.available_words(), count);
        for checked in [false, true] {
            let emission = source
                .compile(EntryContract::canonical(None), geometry(), checked)
                .unwrap();
            assert_eq!(emission.source_words, source.words());
            assert_eq!(source.decode_count, count);
        }
    }
}

#[test]
fn expanded_snapshot_reuses_only_unchanged_reachable_instructions() {
    let mut words = vec![0xffff_ffff; 1025];
    words[..3].copy_from_slice(&[0xc85f7c20, 0xb4000003 | (1023 << 5), 0xc8027c20]);
    words[1024] = 0xc8027c20;
    let mut source = DecodedBlock::new(GuestPc(0x10000), words[..256].to_vec());
    assert_eq!(source.required_words(), Some(1025));
    assert_eq!(source.decode_count, 3);
    source.replace(words.clone());
    assert_eq!(source.required_words(), None);
    assert_eq!(source.decode_count, 4);
    assert_eq!(source.words().len(), 1025);
    source
        .compile(EntryContract::canonical(None), geometry(), false)
        .unwrap();
    assert_eq!(source.decode_count, 4);

    // 扩取期间前缀也可能改变：新控制流只到近处的 STXR。
    words[1] = 0x14000001;
    source.replace(words);
    assert_eq!(source.decode_count, 6);
    let emission = source
        .compile(EntryContract::canonical(None), geometry(), false)
        .unwrap();
    assert_eq!(emission.source_words, [0xc85f7c20, 0x14000001, 0xc8027c20]);
}

#[test]
fn shortened_source_reuses_decoding_but_rebuilds_control_flow() {
    let words = [0x10000085, 0xc85f7c20, 0xd61f00a0, 0xffffffff, 0xc8027c20];
    let mut source = DecodedBlock::new(GuestPc(0x10000), words.as_slice());
    assert!(source.region.exclusive);
    let decoded = source.decode_count;
    source.truncate(3);
    assert!(!source.region.exclusive);
    assert_eq!(source.required_words(), Some(5));
    assert_eq!(source.decode_count, decoded);
    let emission = source
        .compile(EntryContract::canonical(None), geometry(), false)
        .unwrap();
    assert_eq!(emission.source_words, words[..3]);
}

#[test]
fn known_targets_preserve_guest_values_and_do_not_round_unaligned_addresses() {
    for offset in [32u32, 33] {
        let words = [
            0x10000009 | ((offset & 3) << 29) | ((offset >> 2) << 5),
            0x8b010120,
            0xd61f0120,
        ];
        let emission = compile(
            GuestPc(0x10000),
            &words,
            EntryContract::canonical(None),
            geometry(),
        )
        .unwrap();
        assert_eq!(emission.source_words, words);
        assert_eq!(
            emission.exits[0].target,
            if offset == 32 {
                ExitTarget::Direct(GuestPc(0x10020))
            } else {
                ExitTarget::Indirect(Reg::new(9).unwrap())
            }
        );
    }
    let emission = compile(
        GuestPc(0x10000),
        &[0xd61f03e0],
        EntryContract::canonical(None),
        geometry(),
    )
    .unwrap();
    assert_eq!(emission.exits[0].target, ExitTarget::Indirect(Reg::ZERO));
}

#[test]
fn exclusive_source_extent_keeps_both_near_and_next_page_store_paths() {
    let mut words = vec![0xffff_ffff; 1025];
    words[..3].copy_from_slice(&[0xc85f7c20, 0xb4000003 | (1023 << 5), 0xc8027c20]);
    words[1024] = 0xc8027c20;
    assert_eq!(
        DecodedBlock::new(GuestPc(0x10000), &words[..256]).required_words(),
        Some(1025)
    );
    assert_eq!(
        DecodedBlock::new(GuestPc(0x10000), &words[..256])
            .words()
            .len(),
        2
    );
    assert_eq!(
        DecodedBlock::new(GuestPc(0x10000), words.as_slice()).required_words(),
        None
    );
    let emission = compile(
        GuestPc(0x10000),
        &words,
        EntryContract::canonical(None),
        geometry(),
    )
    .unwrap();
    assert_eq!(emission.source_words.len(), 1025);
    for pc in [0x10008, 0x11000] {
        assert!(
            emission
                .fault_recipes
                .iter()
                .any(|recipe| recipe.guest_pc == GuestPc(pc) && recipe.write)
        );
    }
    assert!(
        !emission
            .fault_recipes
            .iter()
            .any(|recipe| recipe.guest_pc == GuestPc(0x1000c))
    );
}

#[test]
fn exclusive_source_extent_does_not_fuse_an_unseen_backward_path() {
    let words = [0xc85f7c20, 0xb4ffffc3, 0xc8027c20]; // cbz x3,pc-4
    assert_eq!(
        DecodedBlock::new(GuestPc(0x10000), words.as_slice()).required_words(),
        None
    );
    assert_eq!(
        DecodedBlock::new(GuestPc(0x10000), words.as_slice())
            .words()
            .len(),
        2
    );
}

#[test]
fn instruction_sync_refetches_the_successor_instead_of_fusing_old_words() {
    let emission = compile(
        GuestPc(0x10000),
        &[0xd5033fdf, 0xd2800020, 0xd4000001],
        EntryContract::canonical(None),
        geometry(),
    )
    .unwrap();
    assert_eq!(emission.source_words, [0xd5033fdf]);
    assert!(emission.code.contains(&0xd5033fdf));
    assert_eq!(emission.exits.len(), 1);
    assert_eq!(
        emission.exits[0].target,
        ExitTarget::Direct(GuestPc(0x10004))
    );
    assert!(!emission.exits[0].linkable);
    assert!(emission.relocations.iter().any(|relocation| relocation.kind
        == RelocationKind::Const(Constant::Runtime(RuntimeSymbol::InstructionSync))));
    // ISB 自身属于独占进展保证排除的指令,不能跨越它融合。
    assert_eq!(
        DecodedBlock::new(
            GuestPc(0x10000),
            [0xc85f7c20, 0xd5033fdf, 0xc8027c20].as_slice()
        )
        .words()
        .len(),
        2
    );
    // 数据屏障不引入指令同步的运行时边界。
    assert_eq!(isa::decode(0xd5033f9f, 0).action, Action::Verbatim);
    assert_eq!(isa::decode(0xd5033fbf, 0).action, Action::Verbatim);
}

#[test]
fn nonlink_indirect_hot_walk_defers_private_stores_and_keeps_fault_target() {
    let emission = compile(
        GuestPc(0x10000),
        &[0xc85f7c20, 0x91000400, 0xd61f00a0],
        EntryContract::canonical(None),
        geometry(),
    )
    .unwrap();
    let load = emission
        .fault_recipes
        .iter()
        .find(|recipe| !recipe.instruction_fetch)
        .unwrap();
    let walk = emission
        .fault_recipes
        .iter()
        .find(|recipe| recipe.instruction_fetch)
        .unwrap();
    assert_eq!(walk.fetch_target, Reg::new(5));
    for word in &emission.code[load.end as usize / 4..walk.start as usize / 4] {
        assert!(
            !matches!(isa::decode(*word, 0).action, Action::Memory(memory) if memory.write),
            "热动态出口插入辅助 store: {word:08x}"
        );
    }
}

#[test]
fn indirect_slot_instructions_match_ndk_and_preserve_a_live_x17_key() {
    let emission = compile(
        GuestPc(0x10000),
        &[0xd61f00a0], // BR x5.
        EntryContract::canonical(None),
        geometry(),
    )
    .unwrap();
    let offset = emission.exits[0].offset as usize / 4;
    // NDK clang 独立汇编：两次 EOR、ADD 16KiB、BFI #4,#10、LDP、
    // 完整 PC 的 EOR。无截断比较，也没有修改 NZCV 的指令。
    assert_eq!(
        &emission.code[offset..offset + 6],
        &[
            0xca4528b1, 0xca454e31, 0x91401390, 0xb37c2630, 0xa9404610, 0xca050210
        ]
    );
    for reg in [16u32, 17, 28] {
        let emission = compile(
            GuestPc(0x10000),
            &[0xd61f0000 | (reg << 5)],
            EntryContract::canonical(None),
            geometry(),
        )
        .unwrap();
        // x17 仍持有保存槽读出的目标：这五条只能写 x16。
        assert!(
            emission
                .code
                .windows(5)
                .any(|words| words == [0xca512a30, 0xca514e10, 0xd3402610, 0x8b101390, 0x91401210])
        );
    }
}

#[test]
fn exclusive_cfg_skips_embedded_data_and_closes_at_the_actual_store() {
    let words = [
        0xc85f7c20,
        0x14000002,
        0xffff_ffff,
        0x91000400,
        0xc8027c20,
        0xd4000001,
    ];
    let region = DecodedBlock::new(GuestPc(0x10000), words.as_slice()).region;
    assert!(region.exclusive);
    assert_eq!(region.length, 5);
    assert!(!region.reachable.contains(&2));
    let emission = compile(
        GuestPc(0x10000),
        &words,
        EntryContract::canonical(None),
        geometry(),
    )
    .unwrap();
    assert!(
        !emission
            .fault_recipes
            .iter()
            .any(|recipe| recipe.guest_pc == GuestPc(0x10008))
    );
    assert!(
        emission
            .exits
            .iter()
            .any(|exit| exit.target == ExitTarget::Direct(GuestPc(0x10014)))
    );
}

#[test]
fn checked_self_loop_returns_through_the_mandatory_entry() {
    let emission = compile_checked(
        GuestPc(0x10000),
        &[0x91000400, 0x17ffffff],
        EntryContract::canonical(None),
        geometry(),
    )
    .unwrap();
    assert_eq!(emission.instruction_budget, 2);
    assert!(emission.source_check_resume.unwrap() < emission.body_offset);
    assert!(emission.relocations.iter().any(|relocation| relocation.kind
        == RelocationKind::Const(Constant::Runtime(RuntimeSymbol::SourceCheck))));
    assert!(
        emission
            .exits
            .iter()
            .any(|exit| exit.target == ExitTarget::Direct(GuestPc(0x10000)))
    );
}

#[test]
fn adr_br_exclusive_path_is_fused_without_dispatch_or_helper_memory() {
    let words = [
        0x10000085, 0xc85f7c20, 0xd61f00a0, 0xffffffff, 0xc8027c20, 0xd4000001,
    ];
    let region = DecodedBlock::new(GuestPc(0x10000), words.as_slice()).region;
    assert!(region.exclusive);
    assert_eq!(region.resolved.get(&2), Some(&0x10010));
    assert!(!region.reachable.contains(&3));
    let mut emission = compile(
        GuestPc(0x10000),
        &words,
        EntryContract::canonical(None),
        geometry(),
    )
    .unwrap();
    assert!(
        !emission
            .exits
            .iter()
            .any(|exit| matches!(exit.target, ExitTarget::Indirect(_)))
    );
    let first = emission
        .fault_recipes
        .iter()
        .find(|site| site.guest_pc == GuestPc(0x10004))
        .unwrap();
    let last = emission
        .fault_recipes
        .iter()
        .find(|site| site.guest_pc == GuestPc(0x10010))
        .unwrap();
    assert!(
        !emission.code[first.end as usize / 4..last.start as usize / 4]
            .iter()
            .any(|word| matches!(isa::decode(*word, 0).action, Action::Memory(_)))
    );
    emission.rebase(GuestPc(0x21000));
    assert!(
        emission
            .exits
            .iter()
            .any(|exit| exit.target == ExitTarget::Direct(GuestPc(0x21014)))
    );
}

#[test]
fn absolute_or_conflicting_indirect_targets_are_never_folded() {
    let absolute = [
        0xd2800285, 0xf2a00025, 0xc85f7c20, 0xd61f00a0, 0xffffffff, 0xc8027c20,
    ];
    assert!(
        !DecodedBlock::new(GuestPc(0x10000), absolute.as_slice())
            .region
            .exclusive
    );
    let mut first =
        super::super::constants::transfer([None; 31], &isa::decode(0x10000085, 0x10000));
    let second = super::super::constants::transfer([None; 31], &isa::decode(0x100000a5, 0x10000));
    assert!(super::super::constants::merge(&mut first, second));
    assert_eq!(first[5], None);
}

#[test]
fn all_gpr_pressure_does_not_insert_stores_inside_the_exclusive_pair() {
    // 编码由保存的 NDK clang oracle 核对,此测试不执行 guest。
    let mut words = vec![0xc85f7c20]; // ldxr x0,[x1]
    words.extend((0..31).map(|reg| 0x91000000 | (reg << 5) | reg));
    words.extend([0xc8027c20, 0xd4000001]); // stxr w2,x0,[x1];svc
    let emission = compile(
        GuestPc(0x10000),
        &words,
        EntryContract::canonical(None),
        geometry(),
    )
    .unwrap();
    assert_eq!(emission.source_bytes, 33 * 4);
    let first = emission
        .fault_recipes
        .iter()
        .find(|recipe| recipe.guest_pc.0 == 0x10000)
        .unwrap();
    let last = emission
        .fault_recipes
        .iter()
        .find(|recipe| recipe.guest_pc.0 == 0x10080)
        .unwrap();
    let recovery = &emission.recovery_states[first.state_index as usize];
    assert_eq!(recovery.vector_spills.len(), 4);
    assert!(matches!(
        recovery.registers[16],
        ValueLocation::VectorLane { lane: 0, .. }
    ));
    for word in &emission.code[first.end as usize / 4..last.start as usize / 4] {
        assert!(
            !matches!(isa::decode(*word, 0).action, Action::Memory(_)),
            "独占成功路径插入了辅助访存: {word:08x}"
        );
    }
}

#[test]
fn virtual_tls_with_all_gpr_pressure_keeps_the_exclusive_monitor_path_store_free() {
    let mut words = vec![0xc85f7c20];
    words.extend((0..31).map(|reg| 0x91000000 | (reg << 5) | reg));
    words.extend([0xd51bd051, 0xd53bd05c, 0xc8027c20, 0xd4000001]);
    let emission = compile(
        GuestPc(0x10000),
        &words,
        EntryContract::canonical(None),
        geometry(),
    )
    .unwrap();
    let first = emission.fault_recipes.first().unwrap();
    let last = emission
        .fault_recipes
        .iter()
        .find(|recipe| recipe.guest_pc == GuestPc(0x10000 + 34 * 4))
        .unwrap();
    assert!(matches!(
        emission.recovery_states[last.state_index as usize].tpidr,
        ValueLocation::VectorLane { .. }
    ));
    for word in &emission.code[first.end as usize / 4..last.start as usize / 4] {
        assert!(
            !matches!(isa::decode(*word, 0).action, Action::Memory(_)),
            "TLS 或寄存器交接插入了辅助访存: {word:08x}"
        );
    }
}

#[test]
fn both_conditional_exclusive_store_paths_have_complete_fault_metadata() {
    let words = [
        0xc85f7c20, 0xb4000083, 0x91000400, 0xc8027c20, 0x14000003, 0xd1000400, 0xc8027c20,
        0x35ffff22,
    ];
    let emission = compile(
        GuestPc(0x10000),
        &words,
        EntryContract::canonical(None),
        geometry(),
    )
    .unwrap();
    for pc in [0x10000, 0x1000c, 0x10018] {
        assert!(
            emission
                .fault_recipes
                .iter()
                .any(|recipe| recipe.guest_pc == GuestPc(pc))
        );
    }
    for pc in [0x10010, 0x1001c] {
        assert!(
            emission
                .exits
                .iter()
                .any(|exit| exit.target == ExitTarget::Direct(GuestPc(pc)))
        );
    }
}

#[test]
fn exclusive_different_base_and_read_only_tls_do_not_load_private_memory() {
    let emission = compile(
        GuestPc(0x10000),
        &[0xc85f7c20, 0xaa0103e3, 0xd53bd044, 0xc8027c60, 0xd4000001],
        EntryContract::canonical(None),
        geometry(),
    )
    .unwrap();
    let first = emission.fault_recipes.first().unwrap();
    let last = emission
        .fault_recipes
        .iter()
        .find(|site| site.guest_pc == GuestPc(0x1000c))
        .unwrap();
    assert!(matches!(
        emission.recovery_states[last.state_index as usize].tpidr,
        ValueLocation::Hardware(_)
    ));
    for word in &emission.code[first.end as usize / 4..last.start as usize / 4] {
        assert!(
            !matches!(isa::decode(*word, 0).action, Action::Memory(_)),
            "{word:08x}"
        );
    }
}

#[test]
fn four_casp_aliases_temporarily_keep_the_cached_window_in_x17() {
    let mut instructions = vec![isa::decode(0xc85f7c20, 0x10000)];
    instructions.extend(
        (0..31).map(|reg| isa::decode(0x91000000 | (reg << 5) | reg, 0x10004 + reg as u64 * 4)),
    );
    let mut aliases = Aliases::allocate_vectors(&instructions).unwrap();
    let vectors = aliases.vectors.unwrap();
    let mut code = Encoder::new();
    aliases
        .begin_instruction(&mut code, &isa::decode(0x48307c3c, 0))
        .unwrap();
    assert_eq!(aliases.pairs.len(), 4);
    aliases.load_window(&mut code, Reg::X16);
    aliases.finish_instruction(&mut code);
    aliases.load_window(&mut code, Reg::X17);
    let words = code.finish().unwrap();
    let mut expected = Encoder::new();
    expected.vector_to_gpr(Reg::X17, vectors[3], 1);
    assert_eq!(words[0], expected.finish().unwrap()[0]);
    let mut expected = Encoder::new();
    expected.vector_from_gpr(vectors[3], 1, Reg::X17);
    expected.vector_to_gpr(Reg::X17, vectors[3], 1);
    let tail = expected.finish().unwrap();
    assert!(words.ends_with(&tail));
    assert!(
        !words
            .iter()
            .any(|word| matches!(isa::decode(*word, 0).action, Action::Memory(_)))
    );
}

#[test]
fn vector_groups_wrap_and_are_never_borrowed() {
    use yaxpeax_arm::armv8::a64::{Instruction, Operand, SIMDSizeCode};
    let mut raw = Instruction::default();
    raw.operands[0] = Operand::SIMDRegisterGroup(SIMDSizeCode::Q, 30, SIMDSizeCode::D, 4);
    let mut decoded = isa::decode(0x91000000, 0);
    decoded.instruction = Some(raw);
    let aliases = Aliases::allocate_vectors(&[decoded]).unwrap();
    assert!(
        aliases
            .vectors
            .unwrap()
            .iter()
            .all(|vector| ![30, 31, 0, 1].contains(vector))
    );
}

#[test]
fn self_loop_keeps_every_fault_position_and_counts_unrolled_work() {
    let words = [0xf9400020, 0x91000400, 0xf9000020, 0x17fffffd];
    let emission = compile(
        GuestPc(0x10000),
        &words,
        EntryContract::canonical(None),
        geometry(),
    )
    .unwrap();
    assert_eq!(emission.source_bytes, 16);
    assert_eq!(emission.instruction_budget, 64);
    let loads: Vec<_> = emission
        .fault_recipes
        .iter()
        .filter(|recipe| recipe.guest_pc == GuestPc(0x10000))
        .collect();
    assert_eq!(loads.len(), 16);
    assert!(loads.windows(2).all(|pair| pair[0].end < pair[1].start));
}
#[test]
fn stable_loop_computes_the_address_before_its_backedge_target() {
    let emission = compile(
        GuestPc(0x10000),
        &[0xf9400020, 0x91000400, 0xf9000020, 0x17fffffd],
        EntryContract::canonical(None),
        geometry(),
    )
    .unwrap();
    let mut address = Encoder::new();
    address.add(Reg::X16, Reg::new(1).unwrap(), Reg::X17);
    let address = address.finish().unwrap()[0];
    let positions: Vec<_> = emission
        .code
        .iter()
        .enumerate()
        .filter(|(_, word)| **word == address)
        .map(|(index, _)| index)
        .collect();
    assert_eq!(positions.len(), 1);
    let head = emission
        .code
        .iter()
        .enumerate()
        .filter_map(
            |(index, word)| match isa::decode(*word, index as u64 * 4).action {
                Action::Branch(Branch::Direct {
                    target,
                    link: false,
                }) if target < index as u64 * 4 => Some(target as usize / 4),
                _ => None,
            },
        )
        .next_back()
        .unwrap();
    assert!(positions[0] < head, "循环内不能重新计算稳定地址");
}
#[test]
fn calls_and_returns_pair_host_bl_with_host_ret() {
    // BL: 记录返回目标后以宿主 BL 进入调用桩。
    let call = compile(
        GuestPc(0x10000),
        &[0x94000010],
        EntryContract::canonical(None),
        geometry(),
    )
    .unwrap();
    assert!(
        call.code
            .iter()
            .any(|word| word & 0xfc00_0000 == 0x9400_0000)
    );
    // guest LR 在调用桩里改为逻辑返回地址,而不是宿主落点。
    assert!(call.code.contains(&0xaa1103fe)); // mov x30, x17
    // RET x30 的快路径与慢路径都以宿主 RET 离开,不用 BR。
    let ret = compile(
        GuestPc(0x10000),
        &[0xd65f03c0],
        EntryContract::canonical(None),
        geometry(),
    )
    .unwrap();
    assert!(ret.code.contains(&0xd65f0220)); // ret x17
    assert!(!ret.code.contains(&0xd61f0220)); // br x17
    // BR x9 仍用 BR,不扰动宿主返回栈。
    let jump = compile(
        GuestPc(0x10000),
        &[0xd61f0120],
        EntryContract::canonical(None),
        geometry(),
    )
    .unwrap();
    assert!(jump.code.contains(&0xd61f0220));
    assert!(!jump.code.contains(&0xd65f0220));
}

#[test]
fn return_records_keep_logical_addresses_relocatable_and_save_mapped_sp() {
    for pc in [0, 0x103f8, 0x103fc, 0x10ffc, 0x98765400] {
        for word in [0x94000002, 0xd63f00a0, 0xd63f03c0] {
            let mut emission = compile(
                GuestPc(pc),
                &[word],
                EntryContract::canonical(None),
                geometry(),
            )
            .unwrap();
            assert!(emission.code.contains(&0xf900021e)); // str x30,[x16]: 调用时映射后的 SP
            assert!(emission.code.contains(&0x910003fe)); // mov x30,sp
            assert!(
                emission
                    .code
                    .iter()
                    .any(|word| word & 0xfff8001f == 0x37600010)
            ); // tbnz w16,#12,overflow
            let code = emission.code.clone();
            emission.rebase(GuestPc(0));
            emission.rebase(GuestPc(0x3003fc));
            assert_eq!(emission.code, code);
            assert!(
                emission.relocations.iter().any(|relocation| relocation.kind
                    == RelocationKind::Const(Constant::GuestRelative(4)))
            );
            emission.validate().unwrap();
        }
    }
}

#[test]
fn call_continuation_uses_a_replaceable_canonical_slot() {
    let emission = compile(
        GuestPc(0x10000),
        &[0x94000010],
        EntryContract::canonical(Some(Base::Gpr(Reg::LR))),
        geometry(),
    )
    .unwrap();
    assert!(emission.relocations.iter().any(|relocation| matches!(
        relocation.kind,
        RelocationKind::SlotLow {
            target: GuestPc(0x10004),
            contract: ContractId(0)
        }
    )));
    assert!(emission.exits.iter().all(|exit| exit.contract.pin
        != Some(Pin {
            logical_base: Base::Gpr(Reg::LR),
            native_reg: Reg::X16
        })));
}

#[test]
fn ic_address_fault_has_the_original_guest_pc_and_full_recipe() {
    let emission = compile(
        GuestPc(0x10000),
        &[0xd50b7520],
        EntryContract::canonical(None),
        geometry(),
    )
    .unwrap();
    assert_eq!(emission.fault_recipes.len(), 1);
    let site = &emission.fault_recipes[0];
    assert_eq!(site.guest_pc, GuestPc(0x10000));
    assert_eq!(site.end - site.start, 4);
    assert_eq!(emission.code[site.start as usize / 4], 0xd50b7530);
}

#[test]
fn mapped_sp_writeback_invalidates_an_inherited_sp_pin() {
    let words = [0xf81f8fe0]; // str x0,[sp,#-8]!
    let emission = compile(
        GuestPc(0x10000),
        &words,
        EntryContract::canonical(Some(Base::Sp)),
        geometry(),
    )
    .unwrap();
    assert!(
        emission
            .exits
            .iter()
            .all(|exit| exit.contract.pin.is_none())
    );
}

#[test]
fn immediate_base_mirrors_preserve_shift_and_guest_flags() {
    let base_load = 0xf9400000 | (28 << 5) | 17 | ((tlb::WINDOW_BASE / 8) << 10);
    for arithmetic in [
        0x91002000u32,
        0xb1002000,
        0xd1002000,
        0xf1002000,
        0x91400400,
    ] {
        let emission = compile(
            GuestPc(0x10000),
            &[0xf9400002, arithmetic, 0xf9400003, 0xd4000001],
            EntryContract::canonical(None),
            geometry(),
        )
        .unwrap();
        assert_eq!(
            emission
                .code
                .iter()
                .filter(|word| **word == base_load)
                .count(),
            1
        );
        let original = emission
            .code
            .iter()
            .position(|word| *word == arithmetic)
            .unwrap();
        let mirror = (arithmetic & !((1 << 29) | (31 << 5) | 31)) | (16 << 5) | 16;
        assert_eq!(emission.code[original + 1], mirror);
    }
    let emission = compile(
        GuestPc(0x10000),
        &[0xf9400002, 0x11002000, 0xf9400003, 0xd4000001],
        EntryContract::canonical(None),
        geometry(),
    )
    .unwrap();
    assert_eq!(
        emission
            .code
            .iter()
            .filter(|word| **word == base_load)
            .count(),
        2
    );
}

#[test]
fn sp_load_rebuilds_an_inherited_pin_for_its_destination() {
    let emission = compile(
        GuestPc(0x10000),
        &[0xf9400be0, 0xf9400003, 0xd4000001],
        EntryContract::canonical(Some(Base::Gpr(Reg::new(0).unwrap()))),
        geometry(),
    )
    .unwrap();
    let first = emission
        .fault_recipes
        .iter()
        .find(|r| r.guest_pc == GuestPc(0x10000))
        .unwrap();
    let second = emission
        .fault_recipes
        .iter()
        .find(|r| r.guest_pc == GuestPc(0x10004))
        .unwrap();
    assert!(
        second.start > first.end,
        "SP load changed x0 but reused its old pin"
    );
    let rebuilding = &emission.code[first.end as usize / 4..second.start as usize / 4];
    assert!(rebuilding.contains(&0x8b110010)); // add x16,x0,x17
}
#[test]
fn exclusive_path_can_abandon_its_reservation_with_a_guest_call() {
    let words = [0xc85f7c20, 0xb5000062, 0xc8037c20, 0xd65f03c0, 0x94000004];
    let emission = compile(
        GuestPc(0x10000),
        &words,
        EntryContract::canonical(None),
        Geometry::for_capacity(1 << 20).unwrap(),
    )
    .unwrap();
    assert_eq!(emission.source_words, words);
    assert!(
        emission
            .exits
            .iter()
            .any(|exit| exit.target == ExitTarget::Direct(GuestPc(0x10020)))
    );
}

#[test]
fn entry_poll_falls_through_without_a_taken_branch() {
    let emission = compile(
        GuestPc(0x10000),
        &[0x8b010000, 0xd65f03c0],
        EntryContract::canonical(None),
        geometry(),
    )
    .unwrap();
    // bti jc; ldr w17, [x28, #pending]; cbnz w17, <块尾安全点>
    assert_eq!(emission.code[0], 0xd50324df);
    assert_eq!(emission.code[1] & 0xffc0_03ff, 0xb940_0391);
    let poll = emission.code[2];
    assert_eq!(poll & 0xff00_001f, 0x3500_0011, "入口轮询必须是 CBNZ w17");
    let target = ((poll >> 5) & 0x7ffff) as usize;
    assert!(
        2 + target > emission.code.len() / 2,
        "安全点出口应在块尾而不是紧跟入口"
    );
    assert_eq!(emission.body_offset, 12);
    assert_eq!(emission.code[3], 0x8b010000);
}

#[test]
fn finite_profile_is_only_added_to_control_transfer_candidates() {
    let entry = EntryContract::canonical(None);
    for words in [vec![0x94000040], vec![0xd61f0120], vec![0xd63f0120]] {
        let block = DecodedBlock::new(GuestPc(0x10000), words);
        assert!(block.profiling_eligible());
        let emission = block.compile_profiled(entry, geometry(), false).unwrap();
        assert_eq!(emission.tier, CodeTier::Profiling);
        assert!(emission.relocations.iter().any(|relocation|
            relocation.kind == RelocationKind::Const(Constant::BlockIdentity)));
    }
    for word in [0xd65f03c0, 0xd65f0080] {
        let words = [0x91000400, word];
        let source = DecodedBlock::new(GuestPc(0x10000), &words);
        assert!(!source.profiling_eligible());
        let emission = source.compile_profiled(entry, geometry(), false).unwrap();
        assert_eq!(emission.tier, CodeTier::Plain);
        assert!(
            !emission
                .relocations
                .iter()
                .any(|relocation| relocation.kind == RelocationKind::Const(Constant::ProfileIndex))
        );
    }
    let block = DecodedBlock::new(GuestPc(0x10000), [0x91000400, 0xd4000001].as_slice());
    assert!(!block.profiling_eligible());
    let emission = block.compile_profiled(entry, geometry(), false).unwrap();
    assert_eq!(emission.tier, CodeTier::Plain);
    assert!(
        !emission
            .relocations
            .iter()
            .any(|relocation| relocation.kind == RelocationKind::Const(Constant::BlockIdentity))
    );
}

#[test]
fn region_self_loop_keeps_internal_exit_and_precise_copies() {
    let pc = GuestPc(0x10000);
    let load = GuestPc(0x10108);
    let sources = [
        SourceRange::new(
            GuestPc(0x10100),
            vec![
                0xaa1f03e0, 0xaa1303e1, 0xf8408462, 0x8b020000, 0xf1000421, 0x54ffffa1, 0xd65f03c0,
            ],
        ),
        SourceRange::new(GuestPc(0x10004), vec![0xd4000001]),
    ];
    for checked in [false, true] {
        let RegionCompilation::Ready(emission) = compile_region(
            pc,
            &[0x94000040],
            &sources,
            RegionGoal::Trace(None),
            EntryContract::canonical(None),
            geometry(),
            checked,
        )
        .unwrap() else {
            panic!("loop region missing");
        };
        emission.validate().unwrap();
        let copies = emission
            .fault_recipes
            .iter()
            .filter(|r| r.guest_pc == load && !r.instruction_fetch)
            .count();
        assert_eq!(copies, if checked { 2 } else { 17 });
        if !checked {
            assert!(emission.instruction_budget >= emission.source_word_count() as u32 + 60);
        }
        assert_eq!(emission.source_check_resume.is_some(), checked);
        assert!(
            !emission
                .exits
                .iter()
                .any(|e| e.target == ExitTarget::Direct(GuestPc(0x10118)))
        );
    }
}

#[test]
fn short_call_region_uses_actual_noncontiguous_sources_and_full_return_guard() {
    let pc = GuestPc(0x10000);
    let sources = [
        SourceRange::new(GuestPc(0x10100), vec![0x91000400, 0xd65f03c0]),
        SourceRange::new(GuestPc(0x10004), vec![0xd4000001]),
    ];
    let RegionCompilation::Ready(emission) = compile_region(
        pc,
        &[0x94000040],
        &sources,
        RegionGoal::Trace(None),
        EntryContract::canonical(None),
        geometry(),
        false,
    )
    .unwrap() else {
        panic!("区域未生成")
    };
    assert_eq!(emission.tier, CodeTier::Region);
    assert_eq!(emission.source_word_count(), 4);
    assert_eq!(emission.instruction_budget, 4);
    assert_eq!(emission.additional_sources.len(), 2);
    assert!(emission.source_overlaps(GuestPc(0x10100), 4));
    assert!(!emission.source_overlaps(GuestPc(0x10080), 4));
    assert!(!emission.source_overlaps(GuestPc(0x10000), 0));
    assert!(!emission.source_overlaps(GuestPc(0x10104), 0));
    // EOR x16,x16,x30 比较完整64位逻辑 LR，不按返回表低位比较。
    assert!(emission.code.contains(&0xca1e0210));
    assert!(!emission.code.contains(&0xa9007e1e));
    let mut rebased = emission.clone();
    rebased.rebase(GuestPc(0x20000));
    assert!(rebased.source_overlaps(GuestPc(0x20100), 4));
    assert!(!rebased.source_overlaps(GuestPc(0x10100), 4));
    rebased.validate().unwrap();
}

#[test]
fn call_contexts_keep_two_calls_to_the_same_function_distinct() {
    let pc = GuestPc(0x10000);
    let sources = [
        SourceRange::new(GuestPc(0x10100), vec![0x91000400, 0xd65f03c0]),
        SourceRange::new(GuestPc(0x10004), vec![0x9400003f, 0xd4000001]),
    ];
    let RegionCompilation::Ready(emission) = compile_region(
        pc,
        &[0x94000040],
        &sources,
        RegionGoal::Trace(None),
        EntryContract::canonical(None),
        geometry(),
        false,
    )
    .unwrap() else {
        panic!("区域未生成")
    };
    assert_eq!(emission.source_word_count(), 5);
    assert_eq!(emission.instruction_budget, 7);
    let returns = emission
        .code
        .iter()
        .filter(|word| **word == 0xca1e0210)
        .count();
    assert_eq!(returns, 2);
    assert!(
        emission
            .fault_recipes
            .iter()
            .any(|recipe| recipe.guest_pc == GuestPc(0x10100))
    );
}

#[test]
fn missing_source_requests_only_the_actual_callee() {
    let RegionCompilation::NeedSource(pc) = compile_region(
        GuestPc(0x10000),
        &[0x94000040],
        &[],
        RegionGoal::Trace(None),
        EntryContract::canonical(None),
        geometry(),
        false,
    )
    .unwrap() else {
        panic!("未请求源码")
    };
    assert_eq!(pc, GuestPc(0x10100));
}

#[test]
fn monomorphic_branch_region_keeps_a_full_target_guard_and_generic_miss() {
    let sources = [SourceRange::new(
        GuestPc(0x11000),
        vec![0x91000400, 0xd4000001],
    )];
    let RegionCompilation::Ready(emission) = compile_region(
        GuestPc(0x10000),
        &[0xd61f0120],
        &sources,
        RegionGoal::Trace(Some(GuestPc(0x11000))),
        EntryContract::canonical(None),
        geometry(),
        true,
    )
    .unwrap() else {
        panic!("区域未生成")
    };
    assert!(emission.source_check_resume.is_some());
    assert!(emission.code.contains(&0xca090210));
    assert!(emission.relocations.iter().any(|relocation| relocation.kind
        == RelocationKind::Const(Constant::Runtime(RuntimeSymbol::RegionMissCounter))));
    assert!(
        emission
            .exits
            .iter()
            .any(|exit| matches!(exit.target, ExitTarget::Indirect(reg) if reg.index() == 9))
    );
    let RegionCompilation::NoRegion(dependencies) = compile_region(
        GuestPc(0x10000),
        &[0xd61f0120],
        &sources,
        RegionGoal::Trace(Some(GuestPc(0x11001))),
        EntryContract::canonical(None),
        geometry(),
        false,
    )
    .unwrap() else {
        panic!("未对齐目标不可进入区域")
    };
    assert_eq!(dependencies.len(), 1);
}

#[test]
fn recursion_expansion_and_total_region_size_are_bounded() {
    let sources = [SourceRange::new(GuestPc(0x10004), vec![0xd65f03c0])];
    let RegionCompilation::Ready(emission) = compile_region(
        GuestPc(0x10000),
        &[0x94000000],
        &sources,
        RegionGoal::Trace(None),
        EntryContract::canonical(None),
        geometry(),
        false,
    )
    .unwrap() else {
        panic!("递归区域未生成")
    };
    assert!(emission.instruction_budget as usize <= hot::MAX_INSTRUCTIONS);
    // 有界展开之后仍有真实原生调用，不能把递归无限复制进区域。
    assert!(
        emission
            .code
            .iter()
            .any(|word| word & 0xfc000000 == 0x94000000)
    );
    assert_eq!(emission.source_word_count(), 2);
}

#[test]
fn region_target_and_lower_source_rebase_together() {
    let sources = [SourceRange::new(
        GuestPc(0x8000),
        vec![0x91000400, 0xd4000001],
    )];
    let RegionCompilation::Ready(mut emission) = compile_region(
        GuestPc(0x10000),
        &[0xd61f0120],
        &sources,
        RegionGoal::Trace(Some(GuestPc(0x8000))),
        EntryContract::canonical(None),
        geometry(),
        false,
    )
    .unwrap() else {
        panic!("区域未生成")
    };
    emission.rebase(GuestPc(0));
    emission.validate().unwrap();
    assert_eq!(
        emission.preferred_target,
        Some(GuestPc(0u64.wrapping_sub(0x8000)))
    );
    emission.rebase(GuestPc(0x20000));
    assert_eq!(emission.preferred_target, Some(GuestPc(0x18000)));
    assert_eq!(emission.additional_sources[0].pc, GuestPc(0x18000));
    emission.validate().unwrap();
}

#[test]
fn known_static_branch_does_not_keep_a_profile_without_a_counter() {
    let block = DecodedBlock::new(GuestPc(0x10000), [0x10000049, 0xd61f0120].as_slice());
    assert!(!block.profiling_eligible());
    let emission = block
        .compile_profiled(EntryContract::canonical(None), geometry(), false)
        .unwrap();
    assert_eq!(emission.tier, CodeTier::Plain);
    assert!(
        !emission
            .relocations
            .iter()
            .any(|relocation| relocation.kind == RelocationKind::Const(Constant::BlockIdentity))
    );
}

#[test]
fn conditional_callee_entry_can_merge_without_an_independent_dynamic_sample() {
    let source = [0xb4000800]; // cbz x0,0x10100
    let ranges = [
        SourceRange::new(GuestPc(0x10004), vec![0x91000400, 0xd65f03c0]),
        SourceRange::new(GuestPc(0x10100), vec![0xd65f03c0]),
    ];
    let root = DecodedBlock::new(GuestPc(0x10000), &source);
    assert!(!root.profiling_eligible());
    let RegionCompilation::Ready(region) = compile_region(
        GuestPc(0x10000),
        &source,
        &ranges,
        RegionGoal::Trace(None),
        EntryContract::canonical(None),
        geometry(),
        false,
    )
    .unwrap() else {
        panic!("热 callee 条件入口未合并");
    };
    assert_eq!(region.preferred_target, None);
    assert_eq!(region.source_word_count(), 4);
    assert_eq!(region.instruction_budget, 4);
}

#[test]
fn unsuccessful_region_keeps_code_examined_before_rejecting_an_inline() {
    let target = SourceRange::new(GuestPc(0x10100), vec![0xd503201f; hot::MAX_INSTRUCTIONS]);
    let next = SourceRange::new(GuestPc(0x10004), vec![0xd4000001]);
    let RegionCompilation::NoRegion(dependencies) = compile_region(
        GuestPc(0x10000),
        &[0x94000040],
        &[target.clone(), next.clone()],
        RegionGoal::Trace(None),
        EntryContract::canonical(None),
        geometry(),
        true,
    )
    .unwrap() else {
        panic!("超预算 callee 不应生成区域");
    };
    assert_eq!(dependencies.len(), 2);
    assert!(dependencies.contains(&target));
}

#[test]
fn external_call_resumes_inside_only_an_unchecked_region() {
    let pc = GuestPc(0x10000);
    let target = SourceRange::new(GuestPc(0x10100), vec![0xd503201f; hot::MAX_INSTRUCTIONS]);
    let next = SourceRange::new(GuestPc(0x10004), vec![0x91000400, 0xd4000001]);
    for checked in [false, true] {
        let result = compile_region(
            pc,
            &[0x94000040],
            &[target.clone(), next.clone()],
            RegionGoal::Trace(None),
            EntryContract::canonical(None),
            geometry(),
            checked,
        )
        .unwrap();
        if checked {
            assert!(matches!(result, RegionCompilation::NoRegion(_)));
        } else {
            let RegionCompilation::Ready(emission) = result else {
                panic!("缺少原生续点区域")
            };
            assert_eq!(emission.instruction_budget, 3);
            assert!(emission.source_overlaps(next.pc, 8));
            assert!(!emission.source_overlaps(target.pc, 4));
            assert!(
                !emission
                    .relocations
                    .iter()
                    .any(|relocation| matches!(relocation.kind,
                RelocationKind::SlotLow { target, .. } if target == next.pc))
            );
            assert!(
                emission
                    .relocations
                    .iter()
                    .any(|relocation| matches!(relocation.kind,
                RelocationKind::SlotLow { target: address, .. } if address == target.pc))
            );
            emission.validate().unwrap();
        }
    }
}

#[test]
fn layout_keeps_a_backward_single_instruction_block() {
    let words = [
        0x14000001, 0x91000400, 0xd1000421, 0xb4000041, 0x17fffffd, 0xd4000001,
    ];
    let RegionCompilation::Ready(emission) = compile_region(
        GuestPc(0x10000),
        &words[..1],
        &[SourceRange::new(GuestPc(0x10004), words[1..].to_vec())],
        RegionGoal::Trace(None),
        EntryContract::canonical(None),
        geometry(),
        false,
    )
    .unwrap() else {
        panic!("循环区域未生成")
    };
    assert!(emission.code.iter().enumerate().any(|(index, word)| {
        matches!(isa::decode(*word, index as u64 * 4).action,
            Action::Branch(Branch::Direct { target, link: false }) if target < index as u64 * 4)
    }));
    assert_eq!(emission.instruction_budget, 6);
    emission.validate().unwrap();
}

#[test]
fn static_loops_stop_at_calls_and_observed_traces_keep_call_inlining() {
    let pc = GuestPc(0x10000);
    let entry = EntryContract::canonical(None);
    for indirect in [true, false] {
        let words = [
            if indirect { 0xd63f0120 } else { 0x94000040 },
            0xf1000421,
            0x54ffffc1,
            0xd4000001,
        ];
        let root = DecodedBlock::new(GuestPc(pc.0 + 4), &words[1..]);
        let sources = [
            SourceRange::new(pc, words.to_vec()),
            SourceRange::new(GuestPc(0x10100), vec![0x91000400, 0xd65f03c0]),
        ];
        let RegionCompilation::NoRegion(deps) = compile_region(
            GuestPc(pc.0 + 4),
            root.words(),
            &sources,
            RegionGoal::Loop,
            entry,
            geometry(),
            false,
        )
        .unwrap() else {
            panic!("static backedge must not cross a call without call-site evidence");
        };
        assert!(deps.iter().any(|s| s.pc == pc));
        assert!(matches!(
            compile_region(
                GuestPc(pc.0 + 4),
                root.words(),
                &sources,
                RegionGoal::Trace(None),
                entry,
                geometry(),
                false
            )
            .unwrap(),
            RegionCompilation::Ready(_)
        ));
    }
}

#[test]
fn a_static_loop_keeps_local_exits_but_stops_before_call_continuations() {
    let pc = GuestPc(0x10000);
    let words = [
        0xb4000062, 0xd63f0120, 0x14000001, 0xf1000421, 0x54ffff81, 0xd4000001,
    ];
    let root = DecodedBlock::new(GuestPc(pc.0 + 12), &words[3..]);
    let RegionCompilation::Ready(emission) = compile_region(
        GuestPc(pc.0 + 12),
        root.words(),
        &[SourceRange::new(pc, words.to_vec())],
        RegionGoal::Loop,
        EntryContract::canonical(None),
        geometry(),
        false,
    )
    .unwrap() else {
        panic!("the path bypassing the call must retain its loop");
    };
    assert!(emission.root_loop);
    // Keep the local branch and SVC exit in the same alias scope. The BLR
    // itself executes normally, but its continuation/callee are not inlined.
    assert_eq!(emission.source_word_count(), 5);
    assert!(emission.source_overlaps(pc, 8));
    assert!(!emission.source_overlaps(GuestPc(pc.0 + 8), 4));
    assert!(emission.source_overlaps(GuestPc(pc.0 + 20), 4));
    assert!(
        emission
            .exits
            .iter()
            .any(|e| e.target == ExitTarget::Indirect(Reg::new(9).unwrap()))
    );
    assert!(
        emission
            .exits
            .iter()
            .any(|e| e.target == ExitTarget::Syscall(GuestPc(pc.0 + 24)))
    );
}

#[test]
fn callee_return_trace_keeps_a_full_target_guard_and_the_caller_source() {
    let pc = GuestPc(0x10000);
    let caller = GuestPc(0x20000);
    for reg in [Reg::LR, Reg::X17, Reg::X16, Reg::new(28).unwrap()] {
        let ret = 0xd65f0000 | (reg.bits() << 5);
        let RegionCompilation::Ready(mut emission) = compile_region(
            pc,
            &[0xf9400020, ret],
            &[SourceRange::new(caller, vec![0x91000400, 0xd4000001])],
            RegionGoal::Return(caller),
            EntryContract::canonical(None),
            geometry(),
            false,
        )
        .unwrap() else {
            panic!("return trace absent")
        };
        assert_eq!(emission.preferred_target, Some(caller));
        assert!(emission.source_overlaps(caller, 8));
        assert!(emission.fault_recipes.iter().any(|r| r.guest_pc == pc));
        let mut clear = Encoder::new();
        clear.store32(Reg::ZERO, Base::Gpr(ANCHOR), tlb::RETURN_DEPTH);
        assert!(emission.code.contains(&clear.finish().unwrap()[0]));
        assert!(
            emission
                .exits
                .iter()
                .any(|e| e.target == ExitTarget::Direct(GuestPc(pc.0 + 4)))
        );
        assert!(!emission.relocations.iter().any(|r| r.kind
            == RelocationKind::Const(Constant::Runtime(RuntimeSymbol::RegionMissCounter))));
        emission.rebase(GuestPc(0x30000));
        emission.validate().unwrap();
        assert_eq!(emission.preferred_target, Some(GuestPc(0x40000)));
        assert!(emission.source_overlaps(GuestPc(0x40000), 8));
    }
}

#[test]
fn return_trace_never_replaces_its_own_single_ret_fallback() {
    let pc = GuestPc(0x10000);
    assert!(matches!(
        compile_region(
            pc,
            &[0xd65f03c0],
            &[],
            RegionGoal::Return(GuestPc(0x20000)),
            EntryContract::canonical(None),
            geometry(),
            false
        )
        .unwrap(),
        RegionCompilation::NoRegion(_)
    ));
}
