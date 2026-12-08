FROM debian:13-slim@sha256:8aa5a7bf5a1955bddbe7d74fcdd0b91ab30e74362a8b73af672b0481b35b44a0

LABEL org.opencontainers.image.title="Oracle Job Indexer" \
      org.opencontainers.image.description="Read-only observer of accepted Kaspa oracle jobs"

COPY --chmod=755 target/release/oracle-job-indexer /usr/local/bin/oracle-job-indexer

RUN mkdir -p /data \
    && chown 10001:10001 /data \
    && /usr/local/bin/oracle-job-indexer --version

USER 10001:10001
WORKDIR /data
STOPSIGNAL SIGTERM
ENTRYPOINT ["/usr/local/bin/oracle-job-indexer", "--config", "/etc/oracle-job-indexer/config.json"]
CMD ["run"]
