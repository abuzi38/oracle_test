# Changelog

## 4.1.0-preview.2 — V5/Fifty2 only

- Remove V4 stake, Fifty1 and legacy paid-job contract execution, embedded artifacts and old builder operations. Stake CLI and new job manifests default to V5/Fifty2.
- Reject legacy signing and pending transaction execution before publication; retain financial journals, input reservations and wallet identity.
- Preserve the exact StakeV5/Fifty2 contract programs, encrypted isolated signer, safe scanning, reorg handling, receipts, rewards and wallet installation/update protection.
- Preserve existing V5 wallet and journal data during installation and updates; software installation does not send funds.
