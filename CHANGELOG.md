# Changelog

## 4.0.0-preview.3 — recover valid sub-1-KAS stake token carriers

- Fix canonical stake discovery rejecting authenticated token outputs below 1 KAS even though the deposit builder and original v4 contract permit them. The separate stake gate still requires exactly 1 KAS.
- Preserve the original covenant, token amount, owner and stake age; existing compatible stakes require no redeposit or contract migration. Withdrawal returns the complete token amount and carrier to the owner, with separate KAS funding for fees.
- Add native deposit/withdraw and live-discovery regressions using the reported 0.70040020 KAS token carrier.

## 4.0.0-preview.2 — atomic Fifty jobs

- Use the accepting block DAA consistently for discovered job, pledge and token UTXOs; verify closed-job recovery by a fresh accepted-chain Mainnet replay.
- Recognize direct closure of an unactivated job from its actual original birth and pledge anchors; public observers retain its confirmed closed status.
- Make historical native VM regressions portable by bundling their exact reference artifacts, sources and provenance instead of reading sibling directories.

- Add a separate pinned atomic 50-answer contract profile, genuine receipt/admission builders and exactly 2 KAS per accepted node answer.
- Preserve the existing v4 wallet, encrypted isolated signer, original stake age and accepted-chain scan protection. An existing valid v4 stake does not need a new deposit.
- Persist a uniformly random successful API source value per node/job before signing; accept exact numeric JSON values and strings without floating-point rounding.
- Add canonical public manifests, external-wallet create/finalize verification and a public no-wallet head reader.
- Recover competing heads and first-birth DAA changes using identical financial inputs, archived signed variants and the original source choice.
- Ship versioned source/binary packages, guarded executable updates and tested portable/managed installation preserving operator state.
- Current wallet builder requires one sufficiently large token input and one ordinary KAS input; fragmented balances are explicitly rejected. No funded public-network or browser-wallet end-to-end validation is claimed.
