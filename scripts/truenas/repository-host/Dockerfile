# SPDX-License-Identifier: Apache-2.0
# SPDX-FileCopyrightText: 2026 Alexander Mohr
#
# A repository host for the TrueNAS test: an SSH server and borg, which
# docs/truenas.md leaves to an app of the user's own. The base image is the
# agent's, which has the borg the release ships with.
ARG AGENT_IMAGE
FROM ${AGENT_IMAGE}
RUN apt-get update \
    && apt-get install -y --no-install-recommends openssh-server openssh-sftp-server \
    && rm -rf /var/lib/apt/lists/* /etc/ssh/ssh_host_* \
    && mkdir -p /run/sshd \
    && useradd --uid 3100 --home-dir /mnt/home --shell /bin/sh borg \
    && usermod --password '*' borg
COPY start.sh /start.sh
EXPOSE 22
ENTRYPOINT ["sh", "/start.sh"]
