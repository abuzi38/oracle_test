# Build from the extracted Linux binary release, which supplies bin/oracle-node.
FROM debian:trixie-slim

ENV container=docker
RUN printf '#!/bin/sh\nexit 101\n' > /usr/sbin/policy-rc.d \
    && chmod 755 /usr/sbin/policy-rc.d \
    && apt-get update \
    && apt-get install -y --no-install-recommends \
       systemd systemd-sysv dbus python3 unzip ca-certificates procps \
       passwd util-linux libgcc-s1 \
    && rm -rf /var/lib/apt/lists/* \
    && groupadd --gid 996 oracle-node2 \
    && useradd --uid 996 --gid 996 --no-create-home \
       --home-dir /var/lib/oracle-node2 --shell /usr/sbin/nologin oracle-node2 \
    && groupadd --gid 994 oracle-signer2 \
    && useradd --uid 994 --gid 994 --no-create-home \
       --home-dir /var/lib/oracle-node2-signer --shell /usr/sbin/nologin oracle-signer2

# Deliberate public-file allowlist: never COPY a wallet, database or local config.
COPY bin/oracle-node bin/oracle-signer bin/silverc /opt/oracle-release/bin/
COPY install.sh config.example.json LICENSE /opt/oracle-release/
COPY tools/ /opt/oracle-release/tools/
COPY docs/ /opt/oracle-release/docs/
COPY third_party/ /opt/oracle-release/third_party/
COPY packages/compiler-sources/ /opt/oracle-release/packages/compiler-sources/
COPY docker/entrypoint.sh /usr/local/sbin/oracle-container
COPY docker/journald.conf /etc/systemd/journald.conf.d/oracle.conf
RUN chmod 755 /usr/local/sbin/oracle-container \
    && ORACLE_INSTALL_NO_HOST_KEY=1 sh /opt/oracle-release/install.sh --software-only \
    && install -d -m 700 /var/lib/private /var/backups \
    && install -d -m 755 /opt/oracle-node2-kaspa \
    && ln -s /dev/null /etc/systemd/system/systemd-machine-id-commit.service

STOPSIGNAL SIGRTMIN+3
ENTRYPOINT ["/usr/local/sbin/oracle-container"]
