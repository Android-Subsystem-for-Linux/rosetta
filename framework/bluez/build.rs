fn main() {
    let bluez_root = rust_build_support::marker_dir("BLUEZ_MARKER");
    let bindings_header = rust_build_support::env_path("BLUEZ_BINDINGS_HEADER");
    let shim_dir = bindings_header
        .parent()
        .expect("bindings.h parent")
        .join("shim");
    let shim_include = shim_dir.join("include");

    let builder = rust_build_support::android_ndk_bindgen("BLUEZ_ANDROID_API")
        .header(bindings_header.to_string_lossy().into_owned())
        .clang_arg(format!("-I{}", shim_include.display()))
        .clang_arg(format!("-I{}", shim_dir.display()))
        .clang_arg(format!("-I{}", bluez_root.display()))
        .default_enum_style(bindgen::EnumVariation::Consts)
        .prepend_enum_name(false)
        .allowlist_function(
            "bluez_reactor_(init|run|stop|post)\
            |bt_uuid(16|32|128)_create\
            |bt_uuid_(cmp|len|to_uuid128|to_le|to_string)\
            |bt_att_(new|ref|unref|set_close_on_unref|get_fd|get_mtu|set_mtu|send|chan_send\
            |chan_send_error_rsp|register|unregister|register_disconnect|unregister_disconnect\
            |register_exchange|unregister_exchange|unregister_all|cancel_all|ecode2str)\
            |gatt_db_(new|ref|unref|clear|isempty|insert_service|add_service|remove_service\
            |service_insert_characteristic|service_add_characteristic|service_insert_descriptor\
            |service_add_descriptor|service_set_active|foreach_service|service_foreach_char\
            |service_foreach_desc|get_attribute|attribute_get_type|attribute_get_handle\
            |attribute_get_service_data|attribute_get_char_data|attribute_get_permissions\
            |attribute_read_result|attribute_write_result)\
            |bt_gatt_server_(new|ref|unref|get_mtu|get_att|set_permissions|send_notification\
            |send_indication)\
            |bt_gatt_client_(new|ref|unref|is_ready|ready_register|ready_unregister\
            |set_service_changed|get_mtu|get_att|get_db|cancel|cancel_all|read_value\
            |read_long_value|write_without_response|write_value|write_long_value\
            |prepare_write|write_execute|register_notify|unregister_notify)",
        )
        .allowlist_type(
            "bt_uuid_t|uint128_t|bt_att|bt_att_chan|gatt_db|gatt_db_attribute\
            |bt_gatt_server|bt_gatt_client|bluez_reactor_task_fn\
            |bt_att_.*_func_t|gatt_db_.*_t|bt_gatt_.*_func_t|bt_gatt_.*_callback_t",
        )
        .allowlist_var(
            "BT_UUID_.*|BT_UUID16|BT_UUID32|BT_UUID128|MAX_LEN_UUID_STR\
            |GATT_.*|BT_ATT_.*|BT_GATT_.*",
        )
        .parse_callbacks(Box::new(bindgen::CargoCallbacks::new()));

    rust_build_support::write_bindings(builder, "bluez_sys.rs", "BlueZ shared");
}
