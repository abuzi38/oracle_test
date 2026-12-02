# Öffentlicher Fifty2-Scanner ohne Wallet

Ein unabhängiger Beobachter liest dieselbe akzeptierte Chain wie die Betreiber-Node. Er besitzt weder Wallet noch Signerzugang. `--observe` deaktiviert Signierung, Veröffentlichung und Wiederholung vorhandener Outboxtransaktionen. Der Beobachter benötigt eine eigene beschreibbare SQLite-Datei; das ist kein Schreibzugriff auf die Blockchain.

`config.observer.example.json` als eigene Konfiguration kopieren und `rpc_server` an einen synchronisierten Mainnet-RPC mit UTXO-Index anpassen. `database` auf einen eigenen absoluten Pfad setzen. Walletpfad zeigt auf eine nicht vorhandene Datei. Kein `credentials_file`, keine Betreiberregistrierung und kein Signersocket sind erforderlich. Mit demselben geprüften Binary starten:

```sh
/opt/oracle-node2/bin/oracle-node --config /etc/oracle-fifty-observer/config.json --observe
```

Ein eigener unprivilegierter Dienstbenutzer erhält Schreibrecht ausschließlich am Beobachterverzeichnis. Ein Webdienst benötigt nur Leserecht am Journal und am Konfigurationsfile sowie den lokalen RPC-Zugang. SQLite-WAL-Leser können Zugriff auf `-wal`/`-shm` benötigen; deshalb eine dedizierte gemeinsame Lesergruppe oder einen separaten öffentlichen Export verwenden. Keine Rechte auf Credential-/Signer-/Betreiberverzeichnisse vergeben.

Der Scanner muss vor neuen Jobs laufen. Frischer Start beginnt mit einem begrenzten jüngeren Chainabschnitt. Für ältere Jobs ist ein ausdrückliches `start_block` mit noch verfügbaren akzeptierten Transaktionskörpern nötig; fehlende oder geprunte Daten werden nicht als vollständige Historie ausgegeben. Ein Checkpoint darf nicht gelöscht werden, um Fehler zu übergehen.

Der Leser ruft das neue Binary mit `--job-builder REQUEST.json` auf:

```json
{"operation":"fifty-head","job_id":"GENESIS_TXID_HEX","config":"/etc/oracle-fifty-observer/config.json"}
```

Der Leser öffnet keinen Writer und keine Wallet. Er prüft aktuellen synchronisierten RPC, ausgewählten Chainanker, aktuelle UTXOs, gepinnte Vertragsprogramme, kanonische Genesisbindung, Quellenmanifest, Journal, Hashbaum und Median erneut. Ein veralteter/fehlender Jobkopf führt zu einem Fehler, bis der Scanner den Nachfolger nachgewiesen hat.

Der Beobachter aktiviert keine Jobs und zahlt keine Gebühren. Diese Tätigkeiten übernehmen finanzierte Betreiber-Nodes. Ist nur der Beobachter aktiv, bleibt ein neuer Job im Zustand0.

Diese Fassung entdeckt ausschließlich `oracle-fifty-atomic/2`. Andere Vertragsprofile werden nicht als Fifty2 umgedeutet.
