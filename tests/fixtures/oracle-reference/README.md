# Portable historical native-VM regression fixtures

These are the exact compiled reference programs previously loaded by the tests
from neighboring `orakel-sammlung` and `orakel-kern` development checkouts.
The artifacts and their original Argent/stake sources are retained byte-for-byte;
`PROVENANCE.json` records source-relative paths, hashes and compiler revisions.
They exercise the existing collection/300-node and bounded core regressions.
They do not replace the production Fifty profile or alter its artifact pins.

The labs embed these artifacts at compile time and check their SHA256 before
parsing. Missing files therefore fail compilation rather than depending on a
particular developer's parent directory. Stake and KCC token programs continue
to use the project's pinned `contracts/attested` and `contracts/vendor` artifacts.
All transactions use synthetic UTXOs and public fixture keys, with no RPC/wallet
or live funds. No original source checkout is required to run either test target.
