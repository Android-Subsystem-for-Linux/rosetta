"""Base and dynamic feature split native library, asset, and audit manifests for //app."""

BASE_NATIVE_LIBS = {
    "//app/fonts:fonts_erofs_so": "arm64-v8a/libasl.erofs.fonts.so",
    "//app/webui/go:libasl_webui_so": "arm64-v8a/libasl.webui.so",
    "//bazel/toolchains/ndk:libc++_shared_so": "arm64-v8a/libc++_shared.so",
    "//bindings/libyuv:libyuv_so": "arm64-v8a/libyuv.so",
    "//bindings/mimalloc:libmimalloc_so": "arm64-v8a/libmimalloc.so",
    "//bindings/sqlite:libsqliteJni_so": "arm64-v8a/libsqliteJni.so",
    "//bindings/zstd:libzstd_so": "arm64-v8a/libzstd.so",
    "//framework/foundation/rust/jni:libasl_foundation_jni_so": "arm64-v8a/libasl.foundation.jni.so",
    "//guest:core_erofs_so": "arm64-v8a/libasl.erofs.core.so",
    "//runtime/engine/go:libasl_engine_so": "arm64-v8a/libasl.engine.so",
    "//runtime/executor/rust:libasl_executor_so": "arm64-v8a/libasl.executor.so",
    "//runtime/sentry/go:libasl_sentry_so": "arm64-v8a/libasl.sentry.so",
}

BASE_STORED_ASSET_FILES = {}

BASE_COMPRESSED_ASSET_DIRS = {
    "//app/webui/ts:dist": "webui",
}

BASE_COMPRESSED_ASSET_FILES = {
    "//:LICENSE": "licenses/app/Rosetta-AGPL-3.0.txt",
    "//:LICENSE-EXCEPTION": "licenses/app/Rosetta-AGPL-3.0-Exception.txt",
    "//app/webui:LICENSE.upstream": "licenses/app/webui-upstream-BSD-3-Clause.txt",
    "//bindings/sqlite:sqlite_bundled_license": "licenses/core/androidx-sqlite-bundled-LICENSE.txt",
    "@harmonyos_sans//:license": "licenses/app/harmonyos-sans-LICENSE.txt",
    "@jetbrains_mono//:license": "licenses/app/jetbrains-mono-LICENSE.txt",
    "@libyuv//:LICENSE": "licenses/core/libyuv-LICENSE.txt",
    "@mimalloc//:LICENSE": "licenses/core/mimalloc-LICENSE.txt",
    "@zstd//:LICENSE": "licenses/core/zstd-LICENSE.txt",
}

FEATURE_SPLITS = [
    {
        "name": "graphics",
        "title_resource": "@string/feature_graphics_title",
        "feature_deps": ["//app/graphics:graphics"],
        "resource_files": ["//app/graphics:res_files"],
        "resource_package": "com.github.asl.rosetta.graphics",
        "resource_package_id": "0x81",
        "native_libs": {
            "//bindings/adrenotools:libadrenotools_so": "arm64-v8a/libadrenotools.so",
            "//bindings/adrenotools:libhook_impl_so": "arm64-v8a/libhook_impl.so",
            "//bindings/adrenotools:liblinkernsbypass_so": "arm64-v8a/liblinkernsbypass.so",
            "//bindings/adrenotools:libmain_hook_so": "arm64-v8a/libmain_hook.so",
            "//guest/graphics:graphics_erofs_so": "arm64-v8a/libasl.erofs.features.graphics.so",
            "//runtime/graphics/rust/client:libasl_graphics_client_so": "arm64-v8a/libasl.graphics.client.so",
            "//runtime/graphics/rust/server:libasl_graphics_so": "arm64-v8a/libasl.graphics.so",
            "//runtime/graphics/rust/server:libgfxstream_backend_so": "arm64-v8a/libgfxstream_backend.so",
        },
        "stored_asset_files": {},
        "compressed_asset_files": {
            "//runtime/graphics/assets:mesa_license_txt": "licenses/graphics/mesa-MIT-LICENSE.txt",
            "@gfxstream//:LICENSE": "licenses/graphics/gfxstream-LICENSE.txt",
            "@libadrenotools//:LICENSE": "licenses/graphics/libadrenotools-LICENSE.txt",
            "@liblinkernsbypass//:LICENSE": "licenses/graphics/liblinkernsbypass-LICENSE.txt",
        },
        "stored_asset_dirs": {},
        "required_entries": [
            "assets/asl-services/graphics/com.github.asl.foundation.split.ActivityOverride",
            "assets/asl-services/graphics/com.github.asl.hilt.FeatureHiltContributor",
            "assets/asl-services/graphics/com.github.asl.process.EmployeeFactory",
            "assets/asl-services/graphics/com.github.asl.rosetta.dashboard.DashboardServiceContributor",
            "assets/asl-services/graphics/com.github.asl.container.ContainerDriver",
            "assets/licenses/graphics/mesa-MIT-LICENSE.txt",
        ],
    },
    {
        "name": "graphics_turnip",
        "title_resource": "@string/feature_graphics_turnip_title",
        "include_in_monolithic": False,
        "feature_deps": ["//runtime/graphics/kotlin/drivers/turnip"],
        "native_libs": {
            "//runtime/graphics/assets:turnip_so": "arm64-v8a/libvulkan_freedreno.so",
        },
        "stored_asset_files": {},
        "compressed_asset_files": {
            "//runtime/graphics/assets:mesa_license_txt": "licenses/graphics/turnip/mesa-MIT-LICENSE.txt",
        },
        "stored_asset_dirs": {},
        "required_entries": [
            "assets/asl-services/graphics_turnip/com.github.asl.sys.graphics.driver.VulkanDriverSplitProvider",
            "assets/licenses/graphics/turnip/mesa-MIT-LICENSE.txt",
            "lib/arm64-v8a/libvulkan_freedreno.so",
        ],
    },
    {
        "name": "graphics_panvk",
        "title_resource": "@string/feature_graphics_panvk_title",
        "include_in_monolithic": False,
        "feature_deps": ["//runtime/graphics/kotlin/drivers/panvk"],
        "native_libs": {
            "//runtime/graphics/assets:panvk_so": "arm64-v8a/libvulkan_panfrost.so",
            "//runtime/graphics/assets:panvk_bifrost_so": "arm64-v8a/libvulkan_panfrost_bifrost.so",
        },
        "stored_asset_files": {},
        "compressed_asset_files": {
            "//runtime/graphics/assets:mesa_license_txt": "licenses/graphics/panvk/mesa-MIT-LICENSE.txt",
        },
        "stored_asset_dirs": {},
        "required_entries": [
            "assets/asl-services/graphics_panvk/com.github.asl.sys.graphics.driver.VulkanDriverSplitProvider",
            "assets/licenses/graphics/panvk/mesa-MIT-LICENSE.txt",
            "lib/arm64-v8a/libvulkan_panfrost.so",
            "lib/arm64-v8a/libvulkan_panfrost_bifrost.so",
        ],
    },
    {
        "name": "graphics_radv",
        "title_resource": "@string/feature_graphics_radv_title",
        "include_in_monolithic": False,
        "feature_deps": ["//runtime/graphics/kotlin/drivers/radv"],
        "native_libs": {
            "//runtime/graphics/assets:radv_xclipse_so": "arm64-v8a/libvulkan_radeon.so",
        },
        "stored_asset_files": {},
        "compressed_asset_files": {
            "//runtime/graphics/assets:mesa_license_txt": "licenses/graphics/radv/mesa-MIT-LICENSE.txt",
            "@radv_xclipse_driver//:NOTICE.txt": "licenses/graphics/radv/radv-xclipse-NOTICE.txt",
        },
        "stored_asset_dirs": {},
        "required_entries": [
            "assets/asl-services/graphics_radv/com.github.asl.sys.graphics.driver.VulkanDriverSplitProvider",
            "assets/licenses/graphics/radv/mesa-MIT-LICENSE.txt",
            "assets/licenses/graphics/radv/radv-xclipse-NOTICE.txt",
            "lib/arm64-v8a/libvulkan_radeon.so",
        ],
    },
    {
        "name": "audio",
        "title_resource": "@string/feature_audio_title",
        "feature_deps": ["//runtime/audio/kotlin"],
        "native_libs": {
            "//bindings/oboe:liboboe_so": "arm64-v8a/liboboe.so",
            "//bindings/pulseaudio:libprotocol_native_so": "arm64-v8a/libprotocol-native.so",
            "//bindings/pulseaudio:libpulse_so": "arm64-v8a/libpulse.so",
            "//bindings/pulseaudio:libpulsecommon_so": "arm64-v8a/libpulsecommon-17.0.so",
            "//bindings/pulseaudio:libpulsecore_so": "arm64-v8a/libpulsecore-17.0.so",
            "//bindings/pulseaudio:libsndfile_so": "arm64-v8a/libsndfile.so",
            "//bindings/pulseaudio:libspeexdsp_so": "arm64-v8a/libspeexdsp.so",
            "//guest/audio:audio_erofs_so": "arm64-v8a/libasl.erofs.features.audio.so",
            "//runtime/audio/rust:libasl_audio_so": "arm64-v8a/libasl.audio.so",
        },
        "stored_asset_files": {},
        "compressed_asset_files": {},
        "stored_asset_dirs": {
            "//runtime/audio/assets:licenses_tree": "",
        },
        "required_entries": [
            "assets/asl-services/audio/com.github.asl.foundation.os.RuntimePermission",
            "assets/asl-services/audio/com.github.asl.process.EmployeeFactory",
            "assets/asl-services/audio/com.github.asl.container.ContainerDriver",
        ],
    },
    {
        "name": "codec",
        "title_resource": "@string/feature_codec_title",
        "feature_deps": ["//runtime/codec/kotlin"],
        "native_libs": {
            "//guest/codec:codec_erofs_so": "arm64-v8a/libasl.erofs.features.codec.so",
            "//runtime/codec/rust:libasl_codec_so": "arm64-v8a/libasl.codec.so",
        },
        "stored_asset_files": {},
        "compressed_asset_files": {},
        "stored_asset_dirs": {},
        "required_entries": [
            "assets/asl-services/codec/com.github.asl.process.EmployeeFactory",
            "assets/asl-services/codec/com.github.asl.container.ContainerDriver",
        ],
    },
    {
        "name": "camera",
        "title_resource": "@string/feature_camera_title",
        "feature_deps": ["//runtime/camera/kotlin"],
        "native_libs": {
            "//runtime/camera/rust:libasl_camera_so": "arm64-v8a/libasl.camera.so",
        },
        "stored_asset_files": {},
        "compressed_asset_files": {},
        "stored_asset_dirs": {},
        "required_entries": [
            "assets/asl-services/camera/com.github.asl.foundation.os.RuntimePermission",
            "assets/asl-services/camera/com.github.asl.process.EmployeeFactory",
            "assets/asl-services/camera/com.github.asl.container.ContainerDriver",
            "lib/arm64-v8a/libimage_processing_util_jni.so",
            "lib/arm64-v8a/libsurface_util_jni.so",
        ],
    },
    {
        "name": "bluetooth",
        "title_resource": "@string/feature_bluetooth_title",
        "feature_deps": ["//runtime/bluetooth/kotlin"],
        "native_libs": {
            "//bindings/bluez/cpp:libbluez_shared_so": "arm64-v8a/libbluez_shared.so",
            "//runtime/bluetooth/rust:libasl_bluetooth_so": "arm64-v8a/libasl.bluetooth.so",
        },
        "stored_asset_files": {},
        "compressed_asset_files": {
            "@bluez//:COPYING.LIB": "licenses/bluetooth/BlueZ-LGPL-2.1.txt",
        },
        "stored_asset_dirs": {},
        "required_entries": [
            "assets/asl-services/bluetooth/com.github.asl.foundation.os.RuntimePermission",
            "assets/asl-services/bluetooth/com.github.asl.process.EmployeeFactory",
            "assets/asl-services/bluetooth/com.github.asl.container.ContainerDriver",
        ],
    },
    {
        "name": "inference",
        "title_resource": "@string/feature_inference_title",
        "include_in_monolithic": True,
        "feature_deps": ["//runtime/inference/kotlin/core"],
        "native_libs": {
            "//bindings/bhook:libbytehook_so": "arm64-v8a/libbytehook.so",
            "//bindings/bhook:libshadowhook_nothing_so": "arm64-v8a/libshadowhook_nothing.so",
            "//bindings/bhook:libshadowhook_so": "arm64-v8a/libshadowhook.so",
            "//bindings/onnxruntime:libonnxruntime_so": "arm64-v8a/libonnxruntime.so",
            "//guest/inference:inference_erofs_so": "arm64-v8a/libasl.erofs.features.inference.so",
            "//runtime/inference/rust:libasl_inference_so": "arm64-v8a/libasl.inference.so",
        },
        "stored_asset_files": {},
        "compressed_asset_files": {
            "@bytehook_license//file": "licenses/inference/bytehook-LICENSE.txt",
            "@onnxruntime_license//file": "licenses/inference/onnxruntime-LICENSE.txt",
            "@shadowhook_license//file": "licenses/inference/shadowhook-LICENSE.txt",
            "@triton_common//:LICENSE": "licenses/inference/triton-common-LICENSE.txt",
        },
        "stored_asset_dirs": {},
        "required_entries": [
            "assets/asl-services/inference/com.github.asl.process.EmployeeFactory",
            "assets/asl-services/inference/com.github.asl.container.ContainerDriver",
            "assets/licenses/inference/bytehook-LICENSE.txt",
            "assets/licenses/inference/shadowhook-LICENSE.txt",
            "lib/arm64-v8a/libasl.erofs.features.inference.so",
            "lib/arm64-v8a/libbytehook.so",
            "lib/arm64-v8a/libshadowhook.so",
            "lib/arm64-v8a/libshadowhook_nothing.so",
        ],
    },
    {
        "name": "inference_qnn",
        "title_resource": "@string/feature_inference_qnn_title",
        "include_in_monolithic": False,
        "feature_deps": ["//runtime/inference/kotlin/qnn"],
        "native_libs": {
            "//bindings/qnn:libonnxruntime_providers_qnn_so": "arm64-v8a/libonnxruntime_providers_qnn.so",
            "//bindings/qnn:libqnn_htp_prepare_so": "arm64-v8a/libQnnHtpPrepare.so",
            "//bindings/qnn:libqnn_htp_so": "arm64-v8a/libQnnHtp.so",
            "//bindings/qnn:libqnn_htp_v68_stub_so": "arm64-v8a/libQnnHtpV68Stub.so",
            "//bindings/qnn:libqnn_htp_v69_stub_so": "arm64-v8a/libQnnHtpV69Stub.so",
            "//bindings/qnn:libqnn_htp_v73_stub_so": "arm64-v8a/libQnnHtpV73Stub.so",
            "//bindings/qnn:libqnn_htp_v75_stub_so": "arm64-v8a/libQnnHtpV75Stub.so",
            "//bindings/qnn:libqnn_htp_v79_stub_so": "arm64-v8a/libQnnHtpV79Stub.so",
            "//bindings/qnn:libqnn_htp_v81_stub_so": "arm64-v8a/libQnnHtpV81Stub.so",
            "//bindings/qnn:libqnn_htp_v85_stub_so": "arm64-v8a/libQnnHtpV85Stub.so",
            "//bindings/qnn:libqnn_system_so": "arm64-v8a/libQnnSystem.so",
        },
        "stored_asset_files": {
            "//bindings/qnn:skel_tar_zst": "inference/qnn/skel.tar.zst",
        },
        "compressed_asset_files": {
            "//bindings/qnn:qnn_license_pdf": "licenses/inference/qnn/LICENSE.pdf",
            "//bindings/qnn:qnn_notice_txt": "licenses/inference/qnn/NOTICE.txt",
        },
        "stored_asset_dirs": {},
        "required_entries": [
            "assets/asl-services/inference_qnn/com.github.asl.sys.inference.backend.InferenceBackendProvider",
            "assets/inference/qnn/skel.tar.zst",
            "assets/licenses/inference/qnn/LICENSE.pdf",
            "assets/licenses/inference/qnn/NOTICE.txt",
        ],
    },
    {
        "name": "inference_neuropilot",
        "title_resource": "@string/feature_inference_neuropilot_title",
        "include_in_monolithic": False,
        "feature_deps": ["//runtime/inference/kotlin/neuropilot"],
        "native_libs": {
            "//bindings/neuropilot:libneuron_op_capability_so": "arm64-v8a/libneuron_op_capability.so",
            "//bindings/neuropilot:libonnxruntime_providers_neuropilot_so": "arm64-v8a/libonnxruntime_providers_neuropilot.so",
        },
        "stored_asset_files": {},
        "compressed_asset_files": {
            "@onnxruntime_ep_neuropilot_license//file": "licenses/inference/neuropilot/MIT-LICENSE.txt",
        },
        "stored_asset_dirs": {},
        "required_entries": [
            "assets/asl-services/inference_neuropilot/com.github.asl.sys.inference.backend.InferenceBackendProvider",
            "assets/licenses/inference/neuropilot/MIT-LICENSE.txt",
        ],
    },
    {
        "name": "tpm",
        "title_resource": "@string/feature_tpm_title",
        "feature_deps": ["//runtime/tpm/kotlin"],
        "native_libs": {
            "//bindings/libtpms:libcrypto_so": "arm64-v8a/libcrypto.so",
            "//bindings/libtpms:libtpms_so": "arm64-v8a/libtpms.so",
            "//runtime/tpm/rust:libasl_tpm_so": "arm64-v8a/libasl.tpm.so",
        },
        "stored_asset_files": {},
        "compressed_asset_files": {
            "@libtpms//:LICENSE": "licenses/tpm/libtpms-LICENSE.txt",
            "@openssl//:LICENSE.txt": "licenses/tpm/openssl-LICENSE.txt",
        },
        "stored_asset_dirs": {},
        "required_entries": [
            "assets/asl-services/tpm/com.github.asl.process.EmployeeFactory",
            "assets/asl-services/tpm/com.github.asl.container.ContainerDriver",
        ],
    },
    {
        "name": "devtools",
        "title_resource": "@string/feature_devtools_title",
        "feature_deps": ["//app/devtools:devtools"],
        "manifest_components": '<provider android:name="com.github.asl.devtools.DevToolsProvider" android:authorities="${applicationId}.devtools" android:process=":supervisor" android:exported="true" android:permission="android.permission.DUMP" />',
        "resource_files": ["//devtools/kotlin:res_files"],
        "resource_package": "com.github.asl.devtools",
        "resource_package_id": "0x80",
        "native_libs": {},
        "stored_asset_files": {
            "//devtools/python/cli:devtools": "host/devtools",
        },
        "compressed_asset_files": {},
        "stored_asset_dirs": {},
        "required_entries": [
            "assets/asl-services/devtools/com.github.asl.rosetta.MainFragmentContributor",
            "assets/host/devtools",
        ],
    },
]

def _build_split_aggregates():
    all_native_libs = dict(BASE_NATIVE_LIBS)
    all_stored_asset_files = dict(BASE_STORED_ASSET_FILES)
    all_compressed_asset_files = dict(BASE_COMPRESSED_ASSET_FILES)
    all_compressed_asset_dirs = dict(BASE_COMPRESSED_ASSET_DIRS)
    all_stored_asset_dirs = {}
    forbidden_base_entries = [
        "lib/arm64-v8a/libimage_processing_util_jni.so",
        "lib/arm64-v8a/libsurface_util_jni.so",
    ]
    forbidden_monolithic_entries = []
    aab_feature_required_entries = []
    for split in FEATURE_SPLITS:
        if split.get("include_in_monolithic", True):
            all_native_libs.update(split["native_libs"])
            all_stored_asset_files.update(split["stored_asset_files"])
            all_compressed_asset_files.update(split["compressed_asset_files"])
            all_compressed_asset_dirs.update(split.get("compressed_asset_dirs", {}))
            all_stored_asset_dirs.update(split["stored_asset_dirs"])
        else:
            for path in split["native_libs"].values():
                forbidden_monolithic_entries.append("lib/" + path)
            for path in split["stored_asset_files"].values():
                forbidden_monolithic_entries.append("assets/" + path.lstrip("/"))
            for path in split["compressed_asset_files"].values():
                forbidden_monolithic_entries.append("assets/" + path.lstrip("/"))
        for path in split["native_libs"].values():
            forbidden_base_entries.append("lib/" + path)
        for path in split["stored_asset_files"].values():
            forbidden_base_entries.append("assets/" + path.lstrip("/"))
        for entry in split["required_entries"]:
            aab_feature_required_entries.append("%s/%s" % (split["name"], entry))
    return struct(
        all_native_libs = all_native_libs,
        all_stored_asset_files = all_stored_asset_files,
        all_compressed_asset_files = all_compressed_asset_files,
        all_compressed_asset_dirs = all_compressed_asset_dirs,
        all_stored_asset_dirs = all_stored_asset_dirs,
        forbidden_base_entries = forbidden_base_entries,
        forbidden_monolithic_entries = forbidden_monolithic_entries,
        aab_feature_required_entries = aab_feature_required_entries,
    )

SPLIT_AGGREGATES = _build_split_aggregates()
