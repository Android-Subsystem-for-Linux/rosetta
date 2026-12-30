# Optional BuildBuddy RBE execution image with Qodana JVM Community preinstalled at /opt/qodana.
#
# Building & publishing (example):
#   docker build -t <registry>/rbe-qodana:263.8789.51 -f bazel/platforms/rbe_qodana/Dockerfile .
#   docker push <registry>/rbe-qodana:263.8789.51
#
# Activating on RBE (skips the ~1.5 GB ExtractQodana TreeArtifact action & staging;
# declare a platform inheriting //bazel/platforms:rbe_linux_x86_64 with
# constraint_values = ["//bazel/platforms:qodana_preinstalled"] and
# exec_properties = {"container-image": "docker://<registry>/rbe-qodana@sha256:<digest>"}):
#   bazel test --config=rbe \
#     --extra_execution_platforms=//bazel/platforms:rbe_linux_x86_64,//your/platform:rbe_qodana_linux_x86_64 \
#     --//bazel/platforms:rbe_qodana_image=/opt/qodana \
#     //bazel/lint:kotlin_inspect_framework_test \
#     //bazel/lint:kotlin_inspect_runtime_test \
#     //bazel/lint:kotlin_inspect_app_test \
#     //bazel/lint:kotlin_inspect_tools_tests_test

FROM gcr.io/flame-public/rbe-ubuntu24-04@sha256:be9853fc45092d2cf2bda3abed30d22182881659a50bf35c7125161d7cfc8a75

ARG QODANA_URL=https://download.jetbrains.com/qodana/2026.3/qodana-QDJVMC-263.8789.51.tar.gz
ARG QODANA_SHA256=828093bde343e674de54cf800ed4a448c45e221beedf7331c913bc9de824451e

RUN set -eux; \
    mkdir -p /opt/qodana; \
    curl -fsSL "${QODANA_URL}" -o /tmp/qodana.tar.gz; \
    echo "${QODANA_SHA256}  /tmp/qodana.tar.gz" | sha256sum -c -; \
    tar -xzf /tmp/qodana.tar.gz -C /opt/qodana --strip-components=1; \
    rm -f /tmp/qodana.tar.gz; \
    test -d /opt/qodana/plugins/Kotlin
