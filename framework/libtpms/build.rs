fn main() {
    let include_dir = rust_build_support::marker_dir("LIBTPMS_MARKER").join("include");
    let builder = rust_build_support::android_ndk_bindgen("LIBTPMS_ANDROID_API")
        .clang_arg(format!("-I{}", include_dir.display()))
        .default_enum_style(bindgen::EnumVariation::Consts)
        .prepend_enum_name(false)
        .header_contents(
            "libtpms_wrapper.h",
            "#include <libtpms/tpm_error.h>\n\
             #include <libtpms/tpm_library.h>\n\
             #include <libtpms/tpm_memory.h>\n\
             #include <libtpms/tpm_nvfilename.h>\n\
             #include <libtpms/tpm_types.h>\n",
        )
        .allowlist_function(
            "TPMLIB_(GetVersion|ChooseTPMVersion|MainInit|Terminate|Process|CancelCommand\
            |RegisterCallbacks|SetBufferSize|SetDebugLevel|WasManufactured|GetState|SetState)\
            |TPM_(Malloc|Free)",
        )
        .allowlist_type("TPMLIB_(TPMVersion|StateType)|libtpms_callbacks|TPM_(RESULT|BOOL|MODIFIER_INDICATOR)")
        .allowlist_var(
            "TPMLIB_(TPM_VERSION_2|STATE_.*)\
            |TPM_(SUCCESS|FAIL|RETRY|BAD_PARAMETER|PERMANENT_ALL_NAME|SAVESTATE_NAME|VOLATILESTATE_NAME)",
        );
    rust_build_support::write_bindings(builder, "libtpms_sys.rs", "libtpms");
}
