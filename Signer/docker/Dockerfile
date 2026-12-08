FROM debian:13-slim@sha256:8aa5a7bf5a1955bddbe7d74fcdd0b91ab30e74362a8b73af672b0481b35b44a0

LABEL org.opencontainers.image.title="Oracle Wallet Signer" \
      org.opencontainers.image.description="Isolated Oracle wallet transaction service"

RUN mkdir -p /etc/oracle-wallet-signer
COPY --chmod=755 dist/oracle-wallet-signer /usr/local/bin/oracle-wallet-signer

USER 10002:10003
STOPSIGNAL SIGTERM
ENTRYPOINT ["/usr/local/bin/oracle-wallet-signer", "--config", "/etc/oracle-wallet-signer/config.json"]
CMD ["serve"]
