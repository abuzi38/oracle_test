# Prüfung der Oracle Node 4

Geprüfter Quellbaum: `oracle-node-next`, Version `4.0.0-preview.2`, Rust 1.94.0.
Zielprofil: Kaspa Mainnet, Transaktionsversion 1, SOLUNI504E mit 8 Dezimalstellen.
Die bestehende Installation und echte Walletmittel wurden in diesem Chat nicht verändert.

Die unten genannten ursprünglichen Entwicklungsnachweise entstanden zunächst für `4.0.0-preview.1`. Die Fassung `4.0.0-preview.2` ergänzt die gezielte Scannerkorrektur für direkten Phase-0-Abschluss und portable historische Testfixtures. Ihr erneuter vollständiger GitHub-Prüflauf und die abschließenden Releaseprüfungen werden gesondert dokumentiert; ein fehlgeschlagener Vorlauf hat keine Binärveröffentlichung erzeugt.

## Zusätzliche Nachweise für preview.2

Die historischen VM-Referenztests laufen ohne benachbarte Repositories: fünf Sammelvertrags- und zehn Kernvertragsprüfungen bestanden aus einem isolierten Quellpaket. Dazu gehört die vollständige Aufnahme von 300 Nodes.

Die Scannerkorrektur verwendet den DAA des akzeptierenden Blocks für alle gemeinsam erzeugten UTXOs. Ein unabhängiger öffentlicher Mainnet-Replay erkannte den direkt abgeschlossenen Genesisjob `78fb0175645e1cac411efd5b26d51b0e77473bedf1bc298c9f66389eb86ca6e9` als geschlossen, Phase 3, ohne Records und mit Median null. Der bestätigte Abschlussanker ist `321fa1b1111f4033bc3fce6014fff84d74c71cfe91c13d506a56fbf14e59817f:2`. Dieser reine Leser benötigte keine Signierschlüssel oder lokalen Transaktionsarchive. Die externe Webprüfung des Jobabschlusses ersetzt keinen finanzierten Node-Antwort-/Belohnungsnachweis.

## Erreichte Prüfstufen

- **Kompiliert:** beide Releaseprogramme, gepinnter Compiler und vollständig eingebundene Vertragsartefakte.
- **Native VM und lokale Konsensvalidatoren:** sechs Fifty-Vertragsprüfungen einschließlich aller 50 verschiedenen Stakes/Receipts/Antwortaufnahmen, SMT und gewichteter Median, exakt 2 KAS je Node, automatischer Sammelschluss und atomarer Wallet-/Consumerabschluss.
- **Lokaler Executor-E2E:** akzeptierte Genesis, automatische Aktivierung, HTTPS-Abfrage, dauerhafte Zufallsauswahl, signiertes Receipt, unklarer Versand, Neustarts und Wiederholung derselben Bytes; anschließend tatsächlich gültige konkurrierende Antwort einer zweiten Wallet und Neubau mit derselben Quellenauswahl. Endzustand zwei Records und 97 KAS Jobwert.
- **DAA-/Reorgreparatur:** erster Receipt und Aktivierung werden bei nachgewiesen geändertem Geburts-DAA mit denselben finanziellen Inputs repariert. Bereits signierte Varianten bleiben archiviert; bei Rückkehr zum alten DAA werden exakt die alten Bytes verwendet. Quellenwahl und Inputreservierungen bleiben bestehen. Der echte Executor-E2E mit beiden Reparaturen ist in `fifty-runtime-repair-final.log` bestanden (51,77 Sekunden).
- **Walletschutz:** lokale Identität, Original-Tokenprogramme, echte VM, aktuelle Inputproofs, feste Auszahlungen, SIGALL, unveränderte Compute-/Storagewerte, unabhängige Relaygebühren und Operatorgebührenobergrenze geprüft.
- **Walletbridge:** externe SafeJSON-Signierung, tatsächliche VM-Finalisierung, Tokenwechselgeld, leerer atomarer Abschluss, manipulierte Ausgaben/Signaturen/Walletabsichten abgewiesen. Öffentlicher Leser prüft Livezellen, Manifest, kanonischen Genesisursprung, Journal, SMT und Median; ein leerer Abschluss wird nicht als Zahlenresultat ausgegeben.
- **Regression:** `regressions-final.log` enthält 343 bestandene Tests in 39 Testprogrammen, keine Fehler. Der separat vollständig bestandene 50er-Test ist in diesem Lauf ausgelassen; sein eigener abschließender 6-Testlauf ist vollständig bestanden. Darunter sind auch die bisherigen Scanner-, Wallet-, HTTP-, Operator- und 300-Node-Vertragsregressionen.

Nach diesen Reparaturen wurden die vollständigen Bibliotheksprüfungen nochmals ausgeführt: **126 bestanden**, zusätzlich **2 Manifest- und 5 native Vertragsprüfungen** bestanden (`post-reorg-tests.log`). Der vollständige 50er-Lauf war bereits separat bestanden; dieser wurde nicht unnötig wiederholt.

## Installationspakete

Beide endgültigen Releaseprogramme wurden erfolgreich optimiert gebaut. `cargo clippy --all-targets -- -D warnings` ist bestanden. SHA256, sichere Archivpfade, eingebundene Vertragsquellen, Compiler und dessen mitgelieferte Buildquellen wurden geprüft.

**Alle 15 Installationsprüfungen bestanden:** frische portable und verwaltete Installation, erneute Installation mit bytegenau erhaltenen Konfigurations-/Wallet-/SQLite-/WAL-/SHM-/Credential-/Lockdateien, getrennte Dateirechte sowie Abweisung unpassender Altprofile und unsicherer Symlinks. Der zusätzliche Stagingtest weist unvollständige Releases vor Austausch ab. Architektur-/Linkerstart und übereinstimmende Node-/Signerversion werden vor Änderungen geprüft.

Diese Prüfungen verwenden ausschließlich synthetische Dateien unter temporären Verzeichnissen und simulierte Systemkonten/Dienste. Keine vorhandene Betreiberinstallation wurde aktualisiert und keine produktive systemd-Credential wurde entschlüsselt. Nachweise: `package-install-final.log`, `release-build-final.log`, `clippy-all-final.log`.

## Befehle und Nachweise

```sh
cargo +1.94.0 build --offline --locked --release --bins
cargo +1.94.0 test --offline --locked --lib --tests -- --skip full_fifty_contract_job_with_atomic_consumer_refund
cargo +1.94.0 test --offline --locked --test fifty_vm -- --nocapture
```

Die Entwicklungsprüfung verwendete den vorhandenen gemeinsamen Cargo-Cache über `CARGO_TARGET_DIR`; die Quellen und Binärpakete benötigen diesen absoluten Serverpfad nicht. Lokale Test-Sockets benötigten eine Ausführung außerhalb der Socket-Sperre der Entwicklungsumgebung.

Vertragsnachweise einschließlich Revisionen und Artefakt-SHA256: [FIFTY-CONTRACT-VALIDATION.md](FIFTY-CONTRACT-VALIDATION.md).
Vollständige Entwicklungslogs liegen im Quellarbeitsverzeichnis unter `.local/validation/`; sie sind keine privaten Walletdaten und werden nicht in die Downloadarchive übernommen.

## Praktische Grenzen

Die Node verarbeitet numerische JSON-Werte und numerische JSON-Strings exakt. Nicht darstellbare Werte werden vor der Quellenauswahl abgewiesen. Der Wallet-Jobbuilder verwendet derzeit einen hinreichend großen Tokeninput und einen hinreichend großen gewöhnlichen KAS-Input. Fragmentierte Bestände werden nicht automatisch kombiniert. Der native Adapter unterstützt auch den Caller-Covenantmodus; der Wallet-Webbridge ersetzt dessen echte Callerautorisierung nicht.

Frische Scanner starten mit einer begrenzten jüngeren Historie. Ältere/geprunte Daten benötigen einen ausdrücklich gewählten, noch abrufbaren Startpunkt und öffentliche Zustandsdaten. Unbelegte oder über die konfigurierten Reorg-/Speichergrenzen hinausgehende Historie führt zu sicherem Anhalten. Keine Cursor-/Datenbanklöschung als Reparatur verwenden.

Diese Prüfung belegt keine tatsächliche Mainnetbestätigung einer finanzierten Antwort, keine echte KasWare-Signierung und keinen Wallet-E2E mit echten Mitteln. Die native VM und die lokalen Konsensvalidatoren ersetzen weder DAG-Auswahl noch Mempoolannahme oder Bestätigung. Docker-/systemd-Credential-Wiederherstellung mit echten Betreiber-Credentials wurde nicht ausgeführt.
