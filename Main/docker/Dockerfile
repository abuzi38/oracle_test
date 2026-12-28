FROM debian:13-slim@sha256:8aa5a7bf5a1955bddbe7d74fcdd0b91ab30e74362a8b73af672b0481b35b44a0

LABEL org.opencontainers.image.title="Oracle Main" \
      org.opencontainers.image.description="Kaspa Fifty2/Fifty3/Fifty4 Oracle worker"

COPY --chmod=755 target/release/oracle-main /usr/local/bin/oracle-main

USER 10001:10003
WORKDIR /data
STOPSIGNAL SIGTERM
ENTRYPOINT ["/usr/local/bin/oracle-main", "--config", "/etc/oracle-main/config.json"]
CMD ["run"]
