//! ABI v2 packed 扩展验收：`EXECUTION_VIEW_VOLATILE_YMM` 零搬运与冷退保全、
//! `FTW == 0xffff` 浮点头恒同步 + 128 B 零搬运 + `x64_dirty` 传播、`native_code_va_limit` 上界裁决。
use super::*;

const FCW_SLOT: u64 = STATE + 0x640;

#[test]
fn packed_volatile_ymm_skips_guest_ymm_io_clears_frame_and_preserves_cold_exit() {
    let mut fixture = PackedFixture::new();
    fixture.map_native_bitmap();
    let packed = fixture.publish_entry(EXECUTION_ENTER_PACKED);
    let features = AtomicU32::new(u32::from(Frame::X64_FEATURE_YMM));

    // 1. VOLATILE_YMM 入场零读客体高 128 位，且在 NativeTarget 退场免写回高 128 位并置 dirty_ymm：
    //    `vextractf128 xmm1, ymm0, 1; vinsertf128 ymm0, ymm0, xmm0, 1; jmp rcx`
    let pc_native = CALLEE;
    fixture.publish_x64(
        pc_native,
        &[
            0xc4, 0xe3, 0x7d, 0x19, 0xc1, 0x01, // vextractf128 xmm1, ymm0, 1
            0xc4, 0xe3, 0x7d, 0x18, 0xc0, 0x01, // vinsertf128 ymm0, ymm0, xmm0, 1
            0xff, 0xe1, // jmp rcx
        ],
    );
    // 2. VOLATILE_YMM 下冷退（SYSCALL）仍须完整写回实时 YMM 高半部：
    //    `vinsertf128 ymm0, ymm0, xmm0, 1; syscall`
    let pc_cold = CALLEE + 0x40;
    fixture.publish_x64(
        pc_cold,
        &[
            0xc4, 0xe3, 0x7d, 0x18, 0xc0, 0x01, // vinsertf128 ymm0, ymm0, xmm0, 1
            0x0f, 0x05, // syscall
        ],
    );

    let mut view = PackedFixture::default_view();
    view.flags = EXECUTION_VIEW_VOLATILE_YMM;
    fixture.write(VIEW, view.as_bytes());
    let mut regs = ExecutionRegisters::default();
    regs.vectors[16] = [0xaa; 16];
    fixture.write(REGISTERS, regs.as_bytes());

    // 首次入场：客体 vectors[16] 为 0xaa，但 Frame.q[16] 须被本地清零（xmm1 == 0）；
    // 退场前指令将 xmm0(0x33) 写入 ymm0.hi，NativeTarget 免写回客体（仍为 0xaa）但置 dirty_ymm。
    let mut state = fixture.packed_caller(pc_native, &features);
    state.q[16] = [0xdd; 16];
    let Stop::Fault(fault) = fixture.execute(&packed, &mut state) else {
        panic!("VOLATILE_YMM NativeTarget must reach caller BRK");
    };
    assert_eq!(
        (fault.signal(), state.gpr[19], state.q[1]),
        (libc::SIGTRAP, ExecutionExit::NativeTarget as u64, [0; 16])
    );
    assert_eq!(
        fixture.read::<ExecutionRegisters>(REGISTERS).vectors[16],
        [0xaa; 16],
        "VOLATILE_YMM NativeTarget must not write back YMM high halves"
    );
    assert_ne!(
        state.x64_dirty & u32::from(Frame::X64_DIRTY_YMM),
        0,
        "FEATURE_YMM must keep dirty_ymm set after VOLATILE_YMM NativeTarget skip"
    );

    // 复跑同一 Frame：上轮遗留的 Frame.q[16] == 0x33 须在本次 VOLATILE_YMM 入场再次清零（xmm1 == 0）。
    state.pc = IMAGE + EXECUTION_ENTER_PACKED as u64;
    state.gpr[20] = pc_native;
    state.q[1] = [0xee; 16];
    let Stop::Fault(fault) = fixture.execute(&packed, &mut state) else {
        panic!("second VOLATILE_YMM NativeTarget must reach caller BRK");
    };
    assert_eq!(
        (fault.signal(), state.gpr[19], state.q[1]),
        (libc::SIGTRAP, ExecutionExit::NativeTarget as u64, [0; 16])
    );

    // 冷退（SYSCALL）须把实时 Frame.q[16] == [0x33; 16] 写回客体视图。
    let mut cold_state = fixture.packed_caller(pc_cold, &features);
    let Stop::Fault(fault) = fixture.execute(&packed, &mut cold_state) else {
        panic!("VOLATILE_YMM cold SYSCALL must reach caller BRK");
    };
    assert_eq!(
        (fault.signal(), cold_state.gpr[19]),
        (libc::SIGTRAP, ExecutionExit::Syscall as u64)
    );
    assert_eq!(
        fixture.read::<ExecutionRegisters>(REGISTERS).vectors[16],
        [0x33; 16],
        "VOLATILE_YMM cold exit must write back live YMM high halves"
    );
}

#[test]
fn packed_volatile_ymm_doorbell_and_flag_validation() {
    let mut fixture = PackedFixture::new();
    fixture.map_native_bitmap();
    let packed = fixture.publish_entry(EXECUTION_ENTER_PACKED);
    let features = AtomicU32::new(u32::from(Frame::X64_FEATURE_YMM));
    fixture.publish_x64(CALLEE, &[0xff, 0xe1]);

    // 1. 门铃早退时 VOLATILE_YMM 清零客体高半部，防止后续以 flags=0 重入读到陈旧 YMM。
    let mut view = PackedFixture::default_view();
    view.flags = EXECUTION_VIEW_VOLATILE_YMM;
    fixture.write(VIEW, view.as_bytes());
    let mut regs = ExecutionRegisters::default();
    regs.vectors[16] = [0xaa; 16];
    fixture.write(REGISTERS, regs.as_bytes());
    fixture.write(DOORBELL, &1u32.to_le_bytes());
    let mut db = fixture.packed_caller(CALLEE, &features);
    let Stop::Fault(fault) = fixture.execute(&packed, &mut db) else {
        panic!("VOLATILE_YMM doorbell Retry must reach caller BRK");
    };
    assert_eq!(
        (fault.signal(), db.gpr[19]),
        (libc::SIGTRAP, ExecutionExit::Retry as u64)
    );
    assert_eq!(
        fixture.read::<ExecutionRegisters>(REGISTERS).vectors[16],
        [0; 16]
    );
    fixture.write(DOORBELL, &0u32.to_le_bytes());

    // 2. VOLATILE_YMM | ZERO_YMM 互斥组合在快路径与冷路径均被拒绝；Enter/Call 拒绝 VOLATILE_YMM。
    let mut bad_view = PackedFixture::default_view();
    bad_view.flags = EXECUTION_VIEW_VOLATILE_YMM | EXECUTION_VIEW_ZERO_YMM;
    fixture.write(VIEW, bad_view.as_bytes());
    let mut bad = fixture.packed_caller(CALLEE, &features);
    assert_eq!(
        fixture.execute(&packed, &mut bad),
        Stop::Boundary(ExitKind::ExecutionEnterPacked)
    );
    bad.window_base = fixture.base();
    // SAFETY: 线程已安装信号处置并持有窗口。
    assert_eq!(
        unsafe { Gate::enter_packed(&mut bad) }.unwrap_err().kind(),
        std::io::ErrorKind::InvalidInput
    );

    bad_view.flags = EXECUTION_VIEW_VOLATILE_YMM;
    fixture.write(VIEW, bad_view.as_bytes());
    let mut enter_frame = frame(Isa::A64);
    enter_frame.gpr[0] = VIEW;
    enter_frame.window_base = fixture.base();
    enter_frame.window_size = CAPACITY as u64;
    enter_frame.allowed_isa = EXECUTION_ISA_X64;
    // SAFETY: 同上。
    assert_eq!(
        unsafe { Gate::enter(&mut enter_frame) }.unwrap_err().kind(),
        std::io::ErrorKind::InvalidInput
    );
    enter_frame.gpr[0] = CALLEE;
    enter_frame.gpr[1] = VIEW;
    // SAFETY: 同上。
    assert_eq!(
        unsafe { Gate::callback_call(&mut enter_frame) }
            .unwrap_err()
            .kind(),
        std::io::ErrorKind::InvalidInput
    );
}

#[test]
fn packed_x87_empty_ftw_syncs_32b_header_skips_128b_values_and_tracks_dirty() {
    let mut fixture = PackedFixture::new();
    fixture.map_native_bitmap();
    let packed = fixture.publish_entry(EXECUTION_ENTER_PACKED);
    let features = AtomicU32::new(u32::from(Frame::X64_FEATURE_X87));

    // 1. FTW == 0xffff 且改写 FCW（fldcw [rdi]; jmp rcx）：
    //    32 B 浮点头须同步新 FCW=0x027f，128 B values 免写回（保留哨兵 0xbb）并置 dirty_x87。
    let pc_fldcw = CALLEE;
    fixture.publish_x64(pc_fldcw, &[0xd9, 0x2f, 0xff, 0xe1]);
    // 2. FTW != 0xffff（fld1; jmp rcx）：须写回完整 128 B values 与更新后的 FTW。
    let pc_fld1 = CALLEE + 0x40;
    fixture.publish_x64(pc_fld1, &[0xd9, 0xe8, 0xff, 0xe1]);
    // 3. 栈由非空回到空（fninit; jmp rcx）：32 B 浮点头须同步 FTW=0xffff 与 FCW=0x037f，免写回 values。
    let pc_fninit = CALLEE + 0x80;
    fixture.publish_x64(pc_fninit, &[0xdb, 0xe3, 0xff, 0xe1]);

    let mut view = PackedFixture::default_view();
    view.flags = EXECUTION_VIEW_VOLATILE_YMM;
    fixture.write(VIEW, view.as_bytes());
    fixture.write(FCW_SLOT, &0x027fu16.to_le_bytes());
    let mut fp = ExecutionFloatingPoint::default();
    fp.values = [[0xbb; 16]; 8];
    fixture.write(FLOATING, fp.as_bytes());

    let mut state = fixture.packed_caller(pc_fldcw, &features);
    state.gpr[7] = FCW_SLOT;
    let Stop::Fault(fault) = fixture.execute(&packed, &mut state) else {
        panic!("x87 fldcw NativeTarget must reach caller BRK");
    };
    assert_eq!(
        (fault.signal(), state.gpr[19]),
        (libc::SIGTRAP, ExecutionExit::NativeTarget as u64)
    );
    let after_fldcw: ExecutionFloatingPoint = fixture.read(FLOATING);
    assert_eq!(after_fldcw.status & 0xffff, 0x027f);
    assert_eq!((after_fldcw.status >> 32) & 0xffff, 0xffff);
    assert_eq!(
        after_fldcw.values, [[0xbb; 16]; 8],
        "FTW == 0xffff must skip 128 B x87 values writeback"
    );
    assert_ne!(
        state.x64_dirty & u32::from(Frame::X64_DIRTY_X87),
        0,
        "FEATURE_X87 must keep dirty_x87 set after FTW == 0xffff skip"
    );

    // 2. fld1 使 FTW != 0xffff：128 B values 被写回，不再保留 0xbb 哨兵。
    let mut state2 = fixture.packed_caller(pc_fld1, &features);
    let Stop::Fault(fault) = fixture.execute(&packed, &mut state2) else {
        panic!("x87 fld1 NativeTarget must reach caller BRK");
    };
    assert_eq!(
        (fault.signal(), state2.gpr[19]),
        (libc::SIGTRAP, ExecutionExit::NativeTarget as u64)
    );
    let after_fld1: ExecutionFloatingPoint = fixture.read(FLOATING);
    assert_ne!((after_fld1.status >> 32) & 0xffff, 0xffff);
    assert_ne!(after_fld1.values, [[0xbb; 16]; 8]);

    // 3. 非空栈入场后 fninit 清空回 FTW == 0xffff：32 B 头必须回写 FTW=0xffff & FCW=0x037f。
    let mut sentinel_fp = after_fld1;
    sentinel_fp.values = [[0xcc; 16]; 8];
    fixture.write(FLOATING, sentinel_fp.as_bytes());
    let mut state3 = fixture.packed_caller(pc_fninit, &features);
    let Stop::Fault(fault) = fixture.execute(&packed, &mut state3) else {
        panic!("x87 fninit NativeTarget must reach caller BRK");
    };
    assert_eq!(
        (fault.signal(), state3.gpr[19]),
        (libc::SIGTRAP, ExecutionExit::NativeTarget as u64)
    );
    let after_fninit: ExecutionFloatingPoint = fixture.read(FLOATING);
    assert_eq!(after_fninit.status & 0xffff, 0x037f);
    assert_eq!((after_fninit.status >> 32) & 0xffff, 0xffff);
    assert_eq!(after_fninit.values, [[0xcc; 16]; 8]);
}

#[test]
fn packed_native_code_va_limit_clamps_native_target_lookup() {
    let mut fixture = PackedFixture::new();
    fixture.map_native_bitmap();
    let packed = fixture.publish_entry(EXECUTION_ENTER_PACKED);
    let features = AtomicU32::new(0);
    // jmp rcx
    fixture.publish_x64(CALLEE, &[0xff, 0xe1]);

    // 1. native_code_va_limit == NATIVE_TARGET（排他上界）：即使位图已置位也必须 miss。
    let mut clamped = fixture.packed_caller(CALLEE, &features);
    clamped.native_code_va_limit = NATIVE_TARGET;
    assert_eq!(
        fixture.execute(&packed, &mut clamped),
        Stop::Boundary(ExitKind::Jump)
    );
    assert_eq!((clamped.isa(), clamped.pc), (Isa::X64, NATIVE_TARGET));

    // 2. native_code_va_limit == 0：同样安全 miss。
    let mut zero_limit = fixture.packed_caller(CALLEE, &features);
    zero_limit.native_code_va_limit = 0;
    assert_eq!(
        fixture.execute(&packed, &mut zero_limit),
        Stop::Boundary(ExitKind::Jump)
    );

    // 3. native_code_va_limit == NATIVE_TARGET + PAGE：命中 NativeTarget 快退。
    let mut in_bounds = fixture.packed_caller(CALLEE, &features);
    in_bounds.native_code_va_limit = NATIVE_TARGET + PAGE;
    let Stop::Fault(fault) = fixture.execute(&packed, &mut in_bounds) else {
        panic!("in-bounds NativeTarget must reach caller BRK");
    };
    assert_eq!(
        (fault.signal(), in_bounds.gpr[19], in_bounds.gpr[20]),
        (
            libc::SIGTRAP,
            ExecutionExit::NativeTarget as u64,
            NATIVE_TARGET
        )
    );
}
