FROM debian:trixie AS mono-builder

ENV DEBIAN_FRONTEND=noninteractive

COPY mono_smoke.cs /src/mono_smoke.cs

RUN apt-get update && apt-get install -y --no-install-recommends \
    mono-mcs \
    && rm -rf /var/lib/apt/lists/* \
    && mkdir -p /out \
    && mcs -target:exe -platform:x64 -out:/out/mono_smoke_x64.exe /src/mono_smoke.cs \
    && mcs -target:exe -platform:x86 -out:/out/mono_smoke_x86.exe /src/mono_smoke.cs

FROM ubuntu:26.04

ENV DEBIAN_FRONTEND=noninteractive \
    LANG=C.UTF-8 \
    LC_ALL=C.UTF-8

ARG HANGOVER_TAR_URL="https://github.com/AndreRH/hangover/releases/download/hangover-11.16/hangover_11.16_ubuntu2604_resolute_arm64.tar"
ARG HANGOVER_TAR_SHA256="bdf7d91d67367a3dc6e856be3c6ab16e8d3b9049e7cd197844df20a7e4b45c52"

ARG MONO_URL="https://github.com/wine-mono/wine-mono/releases/download/wine-mono-11.3.0/wine-mono-11.3.0-arm64.tar.xz"
ARG MONO_SHA256="227cbeef943c71d9bbcbd9d00ea026decbc4ecfb758346f13d2a34a7fd8ecfcf"

ARG GECKO64_URL="https://dl.winehq.org/wine/wine-gecko/2.47.4/wine-gecko-2.47.4-x86_64.tar.xz"
ARG GECKO64_SHA256="fd88fc7e537d058d7a8abf0c1ebc90c574892a466de86706a26d254710a82814"

ARG GECKO32_URL="https://dl.winehq.org/wine/wine-gecko/2.47.4/wine-gecko-2.47.4-x86.tar.xz"
ARG GECKO32_SHA256="2cfc8d5c948602e21eff8a78613e1826f2d033df9672cace87fed56e8310afb6"

ARG DXVK2_URL="https://github.com/doitsujin/dxvk/releases/download/v2.7.1/dxvk-2.7.1.tar.gz"
ARG DXVK2_SHA256="d85ce7c79f57ecd765aaa1b9e7007cb875e6fde9f6d331df799bce73d513ce87"

ARG DXVK1_URL="https://github.com/doitsujin/dxvk/releases/download/v1.10.3/dxvk-1.10.3.tar.gz"
ARG DXVK1_SHA256="8d1a3c912761b450c879f98478ae64f6f6639e40ce6848170a0f6b8596fd53c6"

ARG VKD3D_URL="https://github.com/HansKristian-Work/vkd3d-proton/releases/download/v3.2/vkd3d-proton-3.2.tar.zst"
ARG VKD3D_SHA256="48c7bec7ce0846d045d97998a66a9d1a34bc7643ef6dae75a3cb81e810d08d9b"

RUN apt-get update && apt-get install -y --no-install-recommends \
    ca-certificates \
    curl \
    fontconfig \
    fonts-dejavu-core \
    fonts-wqy-microhei \
    jq \
    libvulkan1 \
    procps \
    sudo \
    vulkan-tools \
    xauth \
    xvfb \
    xz-utils \
    zstd \
    && rm -rf /var/lib/apt/lists/* \
    && fc-cache -f

# Install only hangover-wine (native ARM64 Wine 11.16 with ARM64EC/WoW64 and /dev/ntsync support);
# strip its FEX/Box64 emulator dependencies so Rosetta supplies asl.xtajit64.dll and asl.xtajit.dll.
RUN set -eu; \
    apt-get update; \
    mkdir -p /tmp/hangover /tmp/hangover-pkg; \
    curl -fsSL --retry 3 -o /tmp/hangover.tar "${HANGOVER_TAR_URL}"; \
    printf '%s  /tmp/hangover.tar\n' "${HANGOVER_TAR_SHA256}" | sha256sum -c -; \
    tar -xf /tmp/hangover.tar -C /tmp/hangover; \
    rm -f /tmp/hangover.tar; \
    dpkg-deb -R /tmp/hangover/hangover-wine_*.deb /tmp/hangover-pkg; \
    rm -f /tmp/hangover/hangover-wine_*.deb; \
    sed -i -E '/^Depends:/{s/\b(hangover-libarm64ecfex|fex-emu-wine|hangover-wowbox64)\b[^,|]*(\|[[:space:]]*(hangover-libarm64ecfex|fex-emu-wine|hangover-wowbox64)\b[^,|]*)*,?[[:space:]]*//g; s/,[[:space:]]*$//}' /tmp/hangover-pkg/DEBIAN/control; \
    grep '^Depends:' /tmp/hangover-pkg/DEBIAN/control; \
    dpkg-deb -Znone -b /tmp/hangover-pkg /tmp/hangover/hangover-wine.deb; \
    rm -rf /tmp/hangover-pkg; \
    apt-get install -y --no-install-recommends /tmp/hangover/hangover-wine.deb; \
    rm -rf /tmp/hangover /var/lib/apt/lists/*

# Pre-stage Wine Mono 11.3.0 (arm64 + x64 + x86 runtime DLLs) and Wine Gecko 2.47.4 (x86_64 + x86).
RUN set -eu; \
    mkdir -p /usr/share/wine/mono /usr/share/wine/gecko; \
    curl -fsSL --retry 3 -o /tmp/mono.tar.xz "${MONO_URL}"; \
    printf '%s  /tmp/mono.tar.xz\n' "${MONO_SHA256}" | sha256sum -c -; \
    tar -xJf /tmp/mono.tar.xz -C /usr/share/wine/mono; \
    rm -f /tmp/mono.tar.xz; \
    curl -fsSL --retry 3 -o /tmp/gecko64.tar.xz "${GECKO64_URL}"; \
    printf '%s  /tmp/gecko64.tar.xz\n' "${GECKO64_SHA256}" | sha256sum -c -; \
    tar -xJf /tmp/gecko64.tar.xz -C /usr/share/wine/gecko; \
    rm -f /tmp/gecko64.tar.xz; \
    curl -fsSL --retry 3 -o /tmp/gecko32.tar.xz "${GECKO32_URL}"; \
    printf '%s  /tmp/gecko32.tar.xz\n' "${GECKO32_SHA256}" | sha256sum -c -; \
    tar -xJf /tmp/gecko32.tar.xz -C /usr/share/wine/gecko; \
    rm -f /tmp/gecko32.tar.xz

# Pre-stage DXVK (2.7.1 incl. D8VK for Vulkan 1.3+, 1.10.3 for Vulkan 1.1-1.2) and VKD3D-Proton 3.2.
RUN set -eu; \
    mkdir -p /opt/asl-wine/addons /opt/asl-wine/tests; \
    curl -fsSL --retry 3 -o /tmp/dxvk2.tar.gz "${DXVK2_URL}"; \
    printf '%s  /tmp/dxvk2.tar.gz\n' "${DXVK2_SHA256}" | sha256sum -c -; \
    tar -xzf /tmp/dxvk2.tar.gz -C /opt/asl-wine/addons; \
    rm -f /tmp/dxvk2.tar.gz; \
    curl -fsSL --retry 3 -o /tmp/dxvk1.tar.gz "${DXVK1_URL}"; \
    printf '%s  /tmp/dxvk1.tar.gz\n' "${DXVK1_SHA256}" | sha256sum -c -; \
    tar -xzf /tmp/dxvk1.tar.gz -C /opt/asl-wine/addons; \
    rm -f /tmp/dxvk1.tar.gz; \
    curl -fsSL --retry 3 -o /tmp/vkd3d.tar.zst "${VKD3D_URL}"; \
    printf '%s  /tmp/vkd3d.tar.zst\n' "${VKD3D_SHA256}" | sha256sum -c -; \
    zstd -dc /tmp/vkd3d.tar.zst | tar -xf - -C /opt/asl-wine/addons; \
    rm -f /tmp/vkd3d.tar.zst

# Pre-stage DXVK 3.2.1 (Vulkan 1.3+ w/ full 3.x required feature set) in a separate layer
# so earlier base/Hangover/Mono/Gecko/DXVK2/1/VKD3D layers stay cached.
ARG DXVK3_URL="https://github.com/doitsujin/dxvk/releases/download/v3.2.1/dxvk-3.2.1.tar.gz"
ARG DXVK3_SHA256="18798917339c189a6b310f7f72a52fb85bbffc3b2c947b7934b5d271e522405c"
RUN set -eu; \
    curl -fsSL --connect-timeout 30 --speed-limit 1024 --speed-time 30 --retry 3 -o /tmp/dxvk3.tar.gz "${DXVK3_URL}"; \
    printf '%s  /tmp/dxvk3.tar.gz\n' "${DXVK3_SHA256}" | sha256sum -c -; \
    tar -xzf /tmp/dxvk3.tar.gz -C /opt/asl-wine/addons; \
    rm -f /tmp/dxvk3.tar.gz

RUN (userdel -r ubuntu 2>/dev/null || true) \
    && (groupdel ubuntu 2>/dev/null || true) \
    && groupadd -g 1000 user \
    && useradd -m -u 1000 -g 1000 -G video,render,input,audio -s /bin/bash user \
    && printf 'user ALL=(ALL) NOPASSWD:ALL\n' > /etc/sudoers.d/user \
    && chmod 0440 /etc/sudoers.d/user

COPY --from=mono-builder /out/mono_smoke_x64.exe /out/mono_smoke_x86.exe /opt/asl-wine/tests/
COPY --chmod=0755 asl-wine-prefix-init /usr/local/bin/asl-wine-prefix-init
COPY --chmod=0755 asl-wine-selftest /usr/local/bin/asl-wine-selftest

# Hangover 11.16's winevulkan leaves nested VkPhysicalDeviceLayeredApiVulkanPropertiesKHR::properties
# uninitialized (WineHQ Bug 61083, fixed in Wine MR !13059), causing vkd3d-proton to crash on
# VK_KHR_maintenance7 drivers (e.g. Mesa PanVK / Venus / gfxstream). Remove when upgrading Hangover.
ENV HODLL64=asl.xtajit64.dll \
    HODLL=asl.xtajit.dll \
    WINENTSYNC=1 \
    WINEPREFIX=/home/user/.wine \
    VKD3D_DISABLE_EXTENSIONS=VK_KHR_maintenance7

LABEL dev.asl.graphics="true" \
      dev.asl.audio="true" \
      dev.asl.allow-suid="true"

CMD ["/usr/local/bin/asl-wine-selftest"]
