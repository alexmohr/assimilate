# SPDX-License-Identifier: Apache-2.0
# SPDX-FileCopyrightText: 2026 Alexander Mohr
#
# A stand-in for an Unraid machine: a Docker host with the web interface of
# Unraid, at the place it has there. Unraid itself starts Docker only with a
# license, which is bound to its boot device. The project does not ship this
# image: the web interface is under the GPL, version 2.
FROM docker:29-dind@sha256:2e5afaf0dca61bfd7da2939d4d446772b9fdcd2f9da0d18a4613d4a454dfb30c
# The commit of the release scripts/test-unraid.sh names.
ARG WEBGUI_COMMIT
RUN apk add --no-cache bash coreutils curl grep iproute2 openssl \
        php84-cli php84-ctype php84-curl php84-dom php84-mbstring php84-session php84-simplexml \
    && ln -sf /usr/bin/php84 /usr/bin/php \
    && echo 'short_open_tag = On' > /etc/php84/conf.d/unraid.ini \
    && ln -sf /usr/local/bin/docker /usr/bin/docker
ADD https://github.com/unraid/webgui.git#${WEBGUI_COMMIT}:emhttp /usr/local/emhttp
# What Unraid sets up when it boots.
RUN mkdir -p /var/local/emhttp /boot/config/plugins/dockerMan/templates-user /mnt/user/appdata \
    && printf 'NAME="tower"\ntimeZone="Etc/UTC"\n' > /var/local/emhttp/var.ini
COPY dockerman.php /dockerman.php
