# Offline transaction validator adapter

Five validator source files are copied unchanged from rusty-kaspa revision
`a41a333b08848f41bf737b72592e463a6011b8ac`; `UPSTREAM-SHA256.json` records their
hashes and the ISC license is included. There is no RocksDB dependency.

`validate(transaction, synthetic_utxos, current_daa, median_time_ms)` calls the
original isolation, header-context and populated-transaction validators with
unmodified pinned Mainnet parameters and full script checking. This includes
relative-lock maturity using each actual fixture UTXO's `block_daa_score`.

It does not establish UTXO existence, chain acceptance, DAG context correctness,
relay policy, or network confirmation. Fixtures supply those context inputs.
