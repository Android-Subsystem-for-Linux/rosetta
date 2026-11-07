use super::*;

impl Block {
    /// 通用 Compiler 不受 Hosted 跨度预算限制；片段之间不伪造线性字节。
    pub fn linear(source: Source, features: A64Features) -> Result<Self, DecodeError> {
        if source.execution_entry().is_some() {
            return Ok(Self::execution_entry(source));
        }
        let mut instructions = Vec::new();
        for segment in source.segments() {
            let mut offset = 0;
            while offset < segment.bytes().len() {
                let instruction = decode(
                    source.isa(),
                    &segment.bytes()[offset..],
                    segment.start() + offset as u64,
                    features,
                )?;
                offset += usize::from(instruction.length);
                instructions.push(instruction);
            }
        }
        let entry = source.start();
        if source.isa() == Isa::A64 && instructions.iter().any(Scanner::opens) {
            let mut scanner = Scanner::new(
                entry,
                source.clone(),
                features,
                (source.end() - source.start()) as usize,
                false,
                instructions,
            );
            if let Some(pc) = scanner.run()? {
                return Err(
                    scanner.unsupported(entry, format!("完整 Source 未覆盖独占指令 {pc:#x}"))
                );
            }
            return scanner.finish();
        }
        Ok(Self {
            source,
            entry,
            instructions,
            deferred: Vec::new(),
            continuations: Vec::new(),
        })
    }
}
