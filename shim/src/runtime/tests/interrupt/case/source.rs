use super::*;

impl Case {
    pub fn compile(self) -> Arc<Executable> {
        let bytes = match (self.isa, self.segment) {
            (Isa::A64, Segment::Artifact) => 0x1400_0000u32.to_le_bytes().to_vec(),
            (Isa::X64, Segment::Artifact) => vec![0xeb, 0xfe],
            (Isa::A64, _) => {
                let mut words = vec![0x9100_1c00u32, 0xd53b_d042];
                if let Mode::Dit { guest, .. } = self.mode {
                    // 真 guest 改写 DIT；离场不能只碰巧返回入口位。
                    words.push(0xd503_405f | (u32::from(!guest) << 8));
                }
                words.push(0xd400_0001);
                words.into_iter().flat_map(u32::to_le_bytes).collect()
            }
            (Isa::X64, _) => vec![0x90, 0x0f, 0x05],
        };
        let code = self.build(0x1000, &bytes);
        self.emit(&code, "first");
        code
    }

    pub fn nop(self) -> Arc<Executable> {
        let bytes = if self.isa == Isa::A64 {
            0xd503_201fu32.to_le_bytes().to_vec()
        } else {
            vec![0x90]
        };
        let code = self.build(0x2000, &bytes);
        self.emit(&code, "nop");
        code
    }

    fn build(self, pc: u64, bytes: &[u8]) -> Arc<Executable> {
        let features =
            crate::target::A64Features::new(matches!(self.mode, Mode::Dit { .. }), false);
        let target = crate::target::Target::new(features, features)
            .unwrap()
            .with_x64_address_width(crate::target::X64AddressWidth::Bits48);
        let artifact =
            Compiler::compile(Source::new(self.isa, pc, bytes).unwrap(), target).unwrap();
        Arena::new(65536)
            .unwrap()
            .publish(Arc::new(artifact))
            .unwrap()
    }

    fn emit(self, code: &Executable, label: &str) {
        if let Ok(directory) = std::env::var("SHIM_EMIT_DIR") {
            let path = std::path::Path::new(&directory);
            std::fs::create_dir_all(path).unwrap();
            let stem = format!(
                "interrupt-{}-{}-{label}",
                std::process::id(),
                self.file_tag()
            );
            capture_source(code.artifact().source(), &path.join(&stem));
            std::fs::write(path.join(format!("{stem}.code")), code.artifact().code()).unwrap();
            std::fs::write(
                path.join(format!("{stem}.points")),
                format!(
                    "target={:?}\n{:#?}",
                    code.artifact().target(),
                    code.artifact().state_points()
                ),
            )
            .unwrap();
        }
    }

    pub fn capture(self, label: &str, body: std::fmt::Arguments<'_>) {
        if let Ok(directory) = std::env::var("SHIM_EMIT_DIR") {
            let name = format!(
                "interrupt-{}-{}.{label}",
                std::process::id(),
                self.file_tag()
            );
            std::fs::write(
                std::path::Path::new(&directory).join(name),
                body.to_string(),
            )
            .unwrap();
        }
    }
}
