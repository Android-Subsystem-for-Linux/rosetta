//! 原子访问的读者/写者协调发射。
use super::*;

impl Compiler {
    pub(in crate::backend::control::x64) fn x64_atomic_reader_enter(
        &mut self,
        instruction: &Instruction,
        preserve: u32,
    ) {
        let retry = self.code.new_dynamic_label();
        let done = self.code.new_dynamic_label();
        self.code.dynamic_label(retry);
        self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
        self.x64_atomic_sync_shared(16);
        dynasm!(self.code; .arch aarch64; ldar w17, [x16]);
        self.zero_condition(17, false, true, retry);
        self.x64_atomic_sync_reader(16);
        dynasm!(self.code; .arch aarch64; mov w17, 1; stlr w17, [x16]);
        self.x64_atomic_sync_shared(16);
        dynasm!(self.code; .arch aarch64; ldar w17, [x16]);
        self.zero_condition(17, false, false, done);
        self.x64_atomic_sync_reader(16);
        dynasm!(self.code; .arch aarch64; stlr wzr, [x16]; b =>retry);
        self.code.dynamic_label(done);
        self.known_flags = None;
    }

    pub(in crate::backend::control::x64) fn x64_atomic_reader_exit(&mut self) {
        self.x64_atomic_sync_reader(16);
        dynasm!(self.code; .arch aarch64; stlr wzr, [x16]);
    }

    pub(in crate::backend::control::x64) fn x64_atomic_writer_enter(
        &mut self,
        instruction: &Instruction,
        preserve: u32,
    ) {
        let attempt = self.code.new_dynamic_label();
        let scan = self.code.new_dynamic_label();
        let done = self.code.new_dynamic_label();
        self.code.dynamic_label(attempt);
        self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
        self.x64_atomic_sync_shared(16);
        dynasm!(self.code; .arch aarch64; ldaxr w17, [x16]);
        self.zero_condition(17, false, true, attempt);
        self.load64(25, Frame::CONTROL);
        dynasm!(self.code; .arch aarch64;
            ldr x25, [x25, NativeControl::ATOMIC_OWNER];
            stlxr w17, w25, [x16]
        );
        self.zero_condition(17, false, true, attempt);
        self.x64_atomic_sync_shared(16);
        dynasm!(self.code; .arch aarch64;
            ldr w25, [x16, AtomicSync::HIGH_WATER];
            add x16, x16, AtomicSync::READERS
        );
        self.zero_condition(25, false, false, done);
        self.code.dynamic_label(scan);
        dynasm!(self.code; .arch aarch64; ldar w17, [x16]);
        self.zero_condition(17, false, true, scan);
        dynasm!(self.code; .arch aarch64; add x16, x16, 4; subs w25, w25, 1);
        self.conditional_branch(ConditionalBranch::Flags(1), scan);
        self.code.dynamic_label(done);
        self.known_flags = None;
    }

    pub(in crate::backend::control::x64) fn x64_atomic_writer_exit(&mut self) {
        self.x64_atomic_sync_shared(16);
        dynasm!(self.code; .arch aarch64; stlr wzr, [x16]);
    }

    fn x64_atomic_sync_shared(&mut self, destination: u8) {
        self.load64(destination, Frame::CONTROL);
        dynasm!(self.code; .arch aarch64;
            ldr X(destination), [X(destination), NativeControl::ATOMIC_SHARED]
        );
    }

    fn x64_atomic_sync_reader(&mut self, destination: u8) {
        self.load64(destination, Frame::CONTROL);
        dynasm!(self.code; .arch aarch64;
            ldr X(destination), [X(destination), NativeControl::ATOMIC_READER]
        );
    }
}
