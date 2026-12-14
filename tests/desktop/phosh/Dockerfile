FROM debian:trixie

ENV DEBIAN_FRONTEND=noninteractive \
    LANG=C.UTF-8 \
    LC_ALL=C.UTF-8

RUN apt-get update && apt-get install -y --no-install-recommends \
    adwaita-icon-theme \
    ca-certificates \
    dbus \
    dbus-x11 \
    fontconfig \
    fonts-dejavu-core \
    fonts-noto-color-emoji \
    fonts-wqy-microhei \
    gnome-calculator \
    gnome-console \
    gnome-text-editor \
    kmscube \
    libinput-tools \
    locales \
    mesa-utils \
    nautilus \
    phoc \
    phosh-core \
    procps \
    wl-clipboard \
    xterm \
    xwayland \
    && rm -rf /var/lib/apt/lists/* \
    && fc-cache -f

RUN install -m 0755 /dev/stdin /usr/local/bin/start-phosh-desktop <<'EOF'
#!/bin/sh
set -eu
rm -rf /tmp/.X*-lock /tmp/.X11-unix /run/dbus/pid /var/run/dbus/pid /run/dbus/system_bus_socket
exec /mnt/asl/opt/graphics/bin/asl-desktop-session \
    phoc -C /usr/share/phosh/phoc.ini \
    -E 'sh -c "gsettings set org.gnome.desktop.screensaver lock-enabled false; gsettings set org.gnome.desktop.session idle-delay 0; exec /usr/libexec/phosh --unlocked"'
EOF

LABEL dev.rosetta.display="true" \
      dev.rosetta.audio="true"

CMD ["/usr/local/bin/start-phosh-desktop"]
