use super::*;

impl Probe<'_> {
    pub(super) fn method(&self, context: &Context<'_, '_>) -> String {
        format!(
            "{{\"record\":\"method\",\"scope\":\"real_Queue_Context_Native_API_NOP_diagnostic\",\"ordinary_program_ratio_supported\":false,\"pure_translation_ratio_supported\":false,\"box64_reference\":false,\"artifact\":\"standalone_native_test\",\"debug_assertions\":{},\"compiler_fingerprint\":\"{}\",\"expected_cpu\":{},\"isa\":\"A64\",\"seed\":\"{SEED:016x}\",\"input_x1\":0,\"input_flags\":0,\"source_pc\":{},\"source_bytes\":{},\"samples_per_layer\":{SAMPLES},\"repetitions\":{REPETITIONS},\"same_Context_token\":true,\"context_id\":{CID},\"thread_id\":{TID},\"frame_address\":\"{:#018x}\",\"window_base\":\"{:#018x}\",\"timer\":\"Instant_per_batch_no_subtraction\",\"order\":\"four_layer_rotation_then_reverse_rotation\",\"engine_reset_included\":\"Frame_x0_x1_flags_pc_each_call_same_across_three_engine_layers\",\"native_input\":\"same_x0_seed_x1_0_as_CABI_arguments_no_Frame_API\",\"collection_included\":\"same_value_and_boundary_record_native_constant_true_engine_Result_classification\",\"Msg_gate\":\"Context_execute_real_Msg_None0_to_Prep2_in_Native_raw_run_no_Msg\",\"gate_observation\":\"complete_real_Msg_bytes_before_and_after_each_batch_not_inside_native_span\",\"interrupt_check\":\"real_Context_execute_acknowledge_then_TC_Interrupt_swap\",\"pipe\":\"bound_layer_owns_nonblocking_FASYNC_receiver_writer_held_idle_no_notifications\",\"outside_timing\":\"compile_publish_mapping_queue_claim_pipe_execution_creation_binding_warmup_output_allocation_first_touch_CPU_checks_full_Msg_capture_Frame_check_checksum_export\",\"aslr_layout_fixed\":false}}\n",
            cfg!(debug_assertions),
            Compiler::FINGERPRINT,
            self.cpu,
            self.code.artifact().source().start(),
            self.code.artifact().source().bytes().len(),
            context.frame() as *const Frame as usize,
            self.base,
        )
    }

    pub(super) fn row(
        &self,
        sample: usize,
        order: usize,
        layer: Layer,
        value: Measurement,
        before: &Gate,
        after: &Gate,
    ) -> String {
        assert_eq!(
            before.message, after.message,
            "NOP must preserve all Msg fields"
        );
        format!(
            "{{\"record\":\"sample\",\"sample\":{sample},\"order\":{order},\"layer\":\"{}\",\"control_bound\":{},\"isa\":\"A64\",\"seed\":\"{SEED:016x}\",\"input_x1\":0,\"input_flags\":0,\"entry_pc_reset\":{},\"repetitions\":{REPETITIONS},\"cpu_before\":{},\"cpu_after\":{},\"elapsed_ns\":{},\"ns_per_call\":{:.6},\"checksum\":\"{:016x}\",\"msg_state_before\":{},\"msg_state_after\":{},\"tc_interrupt_before\":{},\"tc_interrupt_after\":{},\"msg_before_hex\":\"{}\",\"msg_after_hex\":\"{}\"}}\n",
            layer.name(),
            layer.bound(),
            self.code.artifact().source().start(),
            value.cpu_before,
            value.cpu_after,
            value.elapsed.as_nanos(),
            value.elapsed.as_nanos() as f64 / REPETITIONS as f64,
            value.checksum,
            before.state,
            after.state,
            before.context_interrupt,
            after.context_interrupt,
            before.hex(),
            after.hex(),
        )
    }
}
