FROM debian:trixie

ENV DEBIAN_FRONTEND=noninteractive \
    LANG=C.UTF-8 \
    LC_ALL=C.UTF-8

RUN apt-get update && apt-get install -y --no-install-recommends \
    breeze-icon-theme \
    ca-certificates \
    dbus \
    dbus-x11 \
    dolphin \
    fontconfig \
    fonts-dejavu-core \
    fonts-noto-color-emoji \
    fonts-wqy-microhei \
    kalk \
    kio-extras \
    kmscube \
    konsole \
    kwin-wayland \
    kwrite \
    libinput-tools \
    locales \
    mesa-utils \
    plasma-mobile \
    procps \
    qmlkonsole \
    qt6-svg-plugins \
    qt6-wayland \
    sudo \
    wl-clipboard \
    xwayland \
    && rm -rf /var/lib/apt/lists/* \
    && rm -f /usr/share/dbus-1/services/org.freedesktop.portal.Documents.service \
        /usr/share/dbus-1/services/org.kde.kmtpd5.service \
        /usr/share/dbus-1/services/org.kde.runners.baloo.service \
        /etc/xdg/autostart/baloo_file.desktop \
        /etc/xdg/autostart/powerdevil.desktop \
    && cp /usr/bin/kwin_wayland /usr/bin/kwin_wayland.nocap \
    && mv -f /usr/bin/kwin_wayland.nocap /usr/bin/kwin_wayland \
    && fc-cache -f

RUN groupadd -g 1000 user \
    && useradd -m -u 1000 -g 1000 -G video,render,input,audio -s /bin/bash user \
    && printf 'user ALL=(ALL) NOPASSWD:ALL\n' > /etc/sudoers.d/user \
    && chmod 0440 /etc/sudoers.d/user \
    && mkdir -p /home/user/.config \
    && printf '[InitialStart]\nwizardRun=true\n' > /home/user/.config/plasmamobilerc \
    && chown -R 1000:1000 /home/user/.config

RUN install -m 0755 /dev/stdin /usr/local/bin/start-plasma-mobile <<'EOF'
#!/bin/sh
set -eu
rm -rf /tmp/.X*-lock /tmp/.X11-unix /run/dbus/pid /var/run/dbus/pid /run/dbus/system_bus_socket
export ASL_SESSION_USER=user
export QT_QPA_PLATFORMTHEME=KDE
export QT_QUICK_CONTROLS_STYLE=org.kde.breeze
export QT_ENABLE_GLYPH_CACHE_WORKAROUND=1
export QT_QUICK_CONTROLS_MOBILE=true
export PLASMA_INTEGRATION_USE_PORTAL=1
export PLASMA_PLATFORM=phone:handset
export PLASMA_DEFAULT_SHELL=org.kde.plasma.mobileshell
export XDG_MENU_PREFIX=plasma-
export XDG_CONFIG_DIRS="/home/user/.config/plasma-mobile:/etc/xdg:${XDG_CONFIG_DIRS:-/etc/xdg}"
HOME=/home/user XDG_CONFIG_HOME=/home/user/.config XDG_DATA_HOME=/home/user/.local/share XDG_CACHE_HOME=/home/user/.cache \
    su -s /bin/sh user -c 'QT_QPA_PLATFORM=offscreen plasma-mobile-envmanager --apply-settings' || true
exec /mnt/asl/opt/graphics/bin/asl-desktop-session startplasma-wayland --xwayland
EOF

LABEL dev.rosetta.display="true" \
      dev.rosetta.audio="true" \
      dev.rosetta.allow-suid="true"

CMD ["/usr/local/bin/start-plasma-mobile"]
