# Oracle Node 4

Neue getrennte Fassung der Rust-Node mit dem atomaren Fifty-Vertrag aus `orakel-50-atomic-safe`.
Version: **4.0.0-preview.3**, Linux x86_64, Rust 1.94.0.

Die vorherige Quellfassung unter `orakel 2.0` und bestehende Laufzeitdaten werden durch diesen Quellbaum nicht verändert. Eine Installation verwendet weiterhin die bekannten `oracle-node2`-Servicekonten und Datenpfade, damit ein ausdrückliches Update dieselbe Wallet und ihre Journale weiterverwenden kann.

## Ablauf

Ein Job bindet ein Abfragedatum und ein bis drei JSON-API-Quellen. Vergangene Abfragen laufen nach Entdeckung, zukünftige ab dem angegebenen Zeitpunkt. Die Node fragt die Quellen über den vorhandenen begrenzten HTTPS-Transport mit DNS-/SSRF-Prüfung ab. Aus den erfolgreich gelieferten, darstellbaren Zahlen wählt sie mit Betriebssystemzufall einen Quellenwert. Sie speichert die Originalantworten und diese Auswahl vor dem Signieren dauerhaft; Neustarts und Wiederaufbau nach konkurrierenden Antworten dürfen die Auswahl nicht ändern.

Der gemeinsame Vertrag nimmt höchstens 50 verschiedene Node-Schlüssel auf. Jede angenommene Antwort erhält in derselben Transaktion genau **2 KAS** an den geprüften Node-Schlüssel. Der Pool beginnt bei 100 KAS; der Jobdatenanker von 1 KAS bleibt separat. Der Antragstellerpfand beträgt exakt 210 SOLUNI504E. Gebühren stammen aus eigenem Funding, nicht aus einer Kürzung der Nodevergütung oder des Jobpfands.

Der Node-Stake muss mindestens 7.000 SOLUNI504E enthalten, vor der Jobgenesis entstanden und strikt mehr als 864.000 DAA-Schritte alt sein. Je vollständigen 7.000 Token entsteht eine Stimme. Der Vertrag führt den gewichteten unteren Median über die aufgenommenen Nodewerte. Die zufällige Auswahl einer API-Quelle durch die Node und diese vertragliche Auswertung der Nodes sind zwei verschiedene Schritte.

Das Zahlenformat enthält bis zu 64 signifikante Stellen und adjustierte Exponenten von −1.000.000 bis +1.000.000. Werte außerhalb dieser Grenzen werden abgewiesen. Wallet-, API- und Scanprüfungen beweisen keine sachliche Wahrheit einer externen API.

## Struktur

| Verzeichnis | Verantwortung |
| --- | --- |
| `src/fifty/` | Echte native Vertragsbuilder, EXACT64, Journal und Node-Hashbaum |
| `contracts/fifty/` | Gepinnte Vertragsquellen und eingebundene Artefakte |
| `src/fifty_manifest.rs`, `src/fifty_cli.rs` | Öffentliches Manifest und Offline-Builderschnittstelle |
| `src/chain/`, `src/storage/` | Akzeptierter DAG-Scan, Herkunft, aktuelle Zustände, Reorgs und SQLite-Journale |
| `src/daemon/` | Abfragen, dauerhafte Auswahl, Veröffentlichungen und Wiederanlauf |
| `src/http/` | Begrenzter HTTPS-Transport und lokale Zugangsdaten |
| `src/wallet/`, `src/signer/` | Walletoperationen und getrennte Signierautorität |
| `tools/`, `docker/` | Installation, Updates, Dienste und Releasepakete |
| `tests/`, `docs/` | Ablaufprüfungen und Betriebsanleitungen |

Die bisherigen Protokollmodule sind für vorhandene Wallet-/Journaloperationen und Regressionstests enthalten. Alte Jobs werden nicht als Fifty-Jobs umgedeutet. Die historische Beschreibung der Vorgängerversion steht in [LEGACY-NODE.md](docs/LEGACY-NODE.md).

## Installation und Wallet

Voraussetzungen für das Binärpaket sind Linux x86_64 mit glibc ab 2.39, Python 3 und die üblichen Linux-Installationswerkzeuge. Die verwaltete Installation verwendet systemd; Rust wird auf dem Zielserver nicht benötigt.

Aus dem geprüften Binärpaket:

```sh
sha256sum --ignore-missing -c SHA256SUMS
tar -xzf oracle-node-4.0.0-preview.3-linux-x86_64.tar.gz
cd oracle-node-4.0.0-preview.3-linux-x86_64
sudo sh install.sh
```

Das Programm liegt unter `/opt/oracle-node2`, Konfiguration unter `/etc/oracle-node2`, öffentliche Walletbeschreibung und Nodejournal unter `/var/lib/oracle-node2`. Der getrennte Signer behält seine eigenen geschützten Credential- und Journalpfade. Installation allein erzeugt keine neue Wallet und versendet keine Transaktion.

Nur für eine neue Betreiberwallet:

```sh
sudo /opt/oracle-node2/bin/oracle-node --config /etc/oracle-node2/config.json --wallet-init
sudo systemctl enable --now oracle-node2-signer.service
sudo -u oracle-node2 /opt/oracle-node2/bin/oracle-node --config /etc/oracle-node2/config.json --wallet-info
sudo -u oracle-node2 /opt/oracle-node2/bin/oracle-node --config /etc/oracle-node2/config.json --doctor
```

KAS und SOLUNI an die angezeigte Adresse senden, Guthaben mit `--wallet-balance` prüfen und den Stake über `--stake-deposit 7000` mit derselben Konfiguration einrichten. Ein schon vorhandener gültiger v4-Stake wird übernommen; seine ursprüngliche Hinterlegungszeit bleibt erhalten. Der Stake muss vor der Genesis eines neuen Jobs existieren und bei Antwortaufnahme strikt älter als 864.000 DAA-Schritte sein. Danach startet `sudo systemctl enable --now oracle-node2.service` die automatische Verarbeitung. `--stake-withdraw` gibt den aktuellen Stake ausdrücklich an dieselbe Wallet zurück und benötigt eigenes Gebührenfunding.

Die interaktive Einrichtung zeigt den Wiederherstellungsschlüssel einmal im Terminal und verlangt die Bestätigung der externen Sicherung. Normale Neustarts und Updates zeigen keinen Schlüssel und benötigen kein Passwort. Die öffentliche Walletbeschreibung im Worker enthält keinen privaten Schlüssel. Details und die vollständige Sicherungsmenge stehen in [SIGNER.md](docs/SIGNER.md).

Für ein Update zuerst Writer stoppen und Konfiguration sowie beide Journale und Credential-Wiederherstellungsdaten konsistent sichern. Dann das geprüfte neue Paket mit derselben Installationsart installieren. **Keine neue Wallet initialisieren und keine Datenbank löschen.** Anschließend unveränderte Walletadresse, `--doctor` und `--status` prüfen. [UPGRADE.md](docs/UPGRADE.md) beschreibt den Ablauf und Grenzen der Vertragsmigration.

Portable Softwareinstallation: `sh install.sh --prefix /absoluter/pfad --software-only`. Portable Klartextwallets besitzen nicht die Prozessisolierung der verwalteten Installation. Docker verwendet die vorhandenen persistenten Volumes; siehe [SIGNER.md](docs/SIGNER.md).

## Jobbuilder und öffentliche Ergebnisse

`oracle-node --job-builder REQUEST.json` akzeptiert die Operationen `fifty-make-manifest`, `fifty-prepare-create`, `fifty-prepare-finalize`, `fifty-finalize`, `fifty-head` und `fifty-capabilities`. Alle Builderoperationen arbeiten mit öffentlichen Eingaben; `fifty-finalize` prüft die tatsächliche Wallet-SIGALL sowie die vollständige Transaktion in der nativen VM. Der Builder sendet selbst keine Transaktion.

Der Walletbuilder verwendet derzeit einen hinreichend großen Token-UTXO (mindestens210 SOLUNI) und einen hinreichend großen gewöhnlichen KAS-UTXO. Tokenwechselgeld bleibt erhalten; fragmentierte Bestände werden ausdrücklich abgewiesen. Das gilt auch dann, wenn deren Summe reichen würde. Der native Adapter unterstützt zusätzlich den Covenantmodus; sein Abschluss verlangt die tatsächliche Callerzelle. Die Wallet-CLI führt keinen Covenantabschluss mit einer Ersatz-Walletsignatur aus.

Ein öffentlicher Indexer kann denselben Nodecode ohne Wallet im Beobachtermodus verwenden. Anleitung: [FIFTY-OBSERVER.md](docs/FIFTY-OBSERVER.md). `fifty-head` liefert den frisch geprüften Jobzustand und alle Einzelrecords; ohne Antwort ist `median` ausdrücklich `null`.

## Entwickeln und prüfen

```sh
cargo +1.94.0 build --locked
cargo +1.94.0 test --locked --lib --tests
```

Ein Quellbuild benötigt zusätzlich einen C/C++-Compiler und `protoc`. Mit bereits gefülltem Cargo-Cache können dieselben Befehle mit `--offline` ausgeführt werden.

Die Build-/Prüfprotokolle dieser Fassung und tatsächlich erreichte Prüfstufen stehen in [FIFTY-VALIDATION.md](docs/FIFTY-VALIDATION.md). Lokale VM- und synthetische RPC-Tests sind kein Nachweis echter Bestätigung im öffentlichen Netzwerk. Installation oder Tests starten keine vorhandenen Dienste und geben keine echten Mittel aus.
