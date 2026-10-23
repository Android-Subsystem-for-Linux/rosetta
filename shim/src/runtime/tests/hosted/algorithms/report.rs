//! 仅包含固定标签、数值和十六进制身份的JSONL；测量期间不输出。

use super::*;
use crate::runtime::hosted::CodeObservation;

impl Case {
    pub(super) fn report(
        &self,
        samples: &[Sample],
        warmups: usize,
        native_tid: i32,
        versions: &CodeObservation,
    ) -> String {
        let fingerprint = |bytes: &[u8]| {
            bytes.iter().fold(0xcbf2_9ce4_8422_2325u64, |hash, byte| {
                (hash ^ u64::from(*byte)).wrapping_mul(0x100_0000_01b3)
            })
        };
        let source = self.kernel.source();
        let indexed_bytes: usize = versions.entries.iter().map(|entry| entry.2).sum();
        let dependency_bytes: usize = versions.entries.iter().map(|entry| entry.3).sum();
        let mut rows = format!(
            concat!(
                "{{\"suite\":\"shim_algorithm_metadata\",\"kernel\":\"{}\",",
                "\"nodes\":{},\"repeats\":{},\"cpu\":{},\"native_tid\":{},\"engine_tid\":{},",
                "\"native_pc\":{},\"native_data\":{},\"native_stack\":{},\"shared_data_stack\":true,",
                "\"guest_sp\":{},\"stack_offset\":{},\"layout_diagnostic\":{},",
                "\"source_words\":{},\"source_fnv64\":\"{:016x}\",\"data_fnv64\":\"{:016x}\",",
                "\"compiler_fingerprint\":\"{}\",\"debug_assertions\":{},",
                "\"executor_initialization_ns\":{},\"other_preparation_ns\":{},",
                "\"warmups\":{},\"stable_batches\":64,\"contract_scope\":\"all-published\",",
                "\"indexed_entries\":{},\"indexed_code_bytes\":{},\"source_dependency_bytes\":{},",
                "\"arena_remaining_bytes\":{},\"publication_epoch\":{},\"native_cache_and_source_guards\":true,",
                "\"queue_fast_path_disabled\":true,\"tc_sentry_fast_path\":0,\"entry_mode\":\"actual_slow_queue\",",
                "\"empty_includes_enqueue_futex\":true,\"first_input_includes_test_only_point_checks\":true,",
                "\"lifecycle\":\"one-input-per-process\",\"queue_handoff_in_timing\":true}}\n"
            ),
            self.kernel.name(),
            self.nodes,
            self.repeats,
            self.cpu,
            native_tid,
            self.tid,
            case::CODE,
            self.base + self.input.gpr[0],
            self.base + self.input.sp,
            self.input.sp,
            self.input.sp - case::STACK,
            self.input.sp - case::STACK != 4096,
            source.len() / 4,
            fingerprint(source),
            fingerprint(&self.data),
            crate::backend::Compiler::FINGERPRINT,
            cfg!(debug_assertions),
            self.initialization_ns,
            self.preparation_ns,
            warmups,
            versions.entries.len(),
            indexed_bytes,
            dependency_bytes,
            versions.arena_remaining_bytes,
            versions.publication_epoch,
        );
        for sample in samples {
            rows.push_str(&format!(
                concat!(
                    "{{\"suite\":\"shim_algorithms\",\"kernel\":\"{}\",\"nodes\":{},",
                    "\"repeats\":{},\"cpu\":{},\"side\":\"{}\",\"phase\":\"{}\",\"pass\":{},",
                    "\"ns\":{},\"cpu_ns\":{},\"checksum\":{},\"cpu_before\":{},\"cpu_after\":{}}}\n"
                ),
                self.kernel.name(),
                self.nodes,
                self.repeats,
                self.cpu,
                if sample.engine { "engine" } else { "native" },
                sample.phase,
                sample.pass,
                sample.ns,
                sample.cpu_ns,
                sample.checksum,
                sample.cpu_before,
                sample.cpu_after,
            ));
        }
        rows
    }
}
