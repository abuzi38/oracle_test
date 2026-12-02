# Oracle Node 4

Version: **4.1.0-preview.1**, Linux x86_64, Rust 1.94.0.

Diese Vorschau ergänzt StakeV5 und das Jobprofil `oracle-fifty-atomic/2`.
Bestehende V4-Stakes und Fifty1-Jobs bleiben unterstützt. Installation und Update
verwenden dieselben geschützten Wallet-, Signer- und Journalpfade; eine Installation
überträgt keine Mittel in neue Verträge. Die vollständigen Regeln stehen in
[Grenzen und Abläufe](GRENZEN-UND-ABLAEUFE.md), die lokalen Prüfnachweise in
[Prüfergebnis](PRUEFERGEBNIS.md).

## Ablauf

Ein Job bindet ein Abfragedatum und ein bis drei JSON-API-Quellen. Vergangene Abfragen laufen nach Entdeckung, zukünftige ab dem angegebenen Zeitpunkt. Die Node fragt die Quellen über den vorhandenen begrenzten HTTPS-Transport mit DNS-/SSRF-Prüfung ab. Aus den erfolgreich gelieferten, darstellbaren Zahlen wählt sie mit Betriebssystemzufall einen Quellenwert. Sie speichert die Originalantworten und diese Auswahl vor dem Signieren dauerhaft; Neustarts und Wiederaufbau nach konkurrierenden Antworten dürfen die Auswahl nicht ändern.

Der gemeinsame Vertrag nimmt höchstens 50 verschiedene Node-Schlüssel auf. Jede angenommene Antwort erhält in derselben Transaktion genau **2 KAS** an den geprüften Node-Schlüssel. Der Pool beginnt bei 100 KAS; der Jobdatenanker von 1 KAS bleibt separat. Fifty2 erlaubt nach Abschluss die vollständige Rückholung des 1-KAS-Ankers durch den Eigentümer oder autorisierten Caller. Der Antragstellerpfand beträgt exakt 210 SOLUNI504E. Gebühren stammen aus eigenem Funding, nicht aus einer Kürzung der Nodevergütung oder des Jobpfands.

StakeV5 erlaubt jeden positiven Tokenbetrag, Aufstockungen und Teilrückzahlungen. Jede Mengenänderung startet die Reifezeit des gesamten Restpfands neu. Zur Antwortaufnahme muss der Node-Stake mindestens 7.000 SOLUNI504E enthalten, vor der Jobgenesis entstanden und strikt mehr als 864.000 DAA-Schritte alt sein. Je vollständigen 7.000 Token entsteht eine Stimme. Der Vertrag führt den gewichteten unteren Median über die aufgenommenen Nodewerte. Die zufällige Auswahl einer API-Quelle durch die Node und diese vertragliche Auswertung der Nodes sind zwei verschiedene Schritte.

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
tar -xzf oracle-node-4.1.0-preview.1-linux-x86_64.tar.gz
cd oracle-node-4.1.0-preview.1-linux-x86_64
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

KAS und SOLUNI an die angezeigte Adresse senden und mit `--wallet-balance` prüfen.
Für neues flexibles Pfand die V5-Auswahl bei jeder Pfandoperation ausdrücklich angeben:

```sh
# Finanzielle Verwaltungsbefehle der verwalteten Installation:
sudo /opt/oracle-node2/bin/oracle-node --config /etc/oracle-node2/config.json --stake-profile v5 --stake-deposit 3000
sudo /opt/oracle-node2/bin/oracle-node --config /etc/oracle-node2/config.json --stake-profile v5 --stake-topup 4000
```

Ohne Profilwahl bleibt V4 der kompatible Standard. Bestehende V4-Pfänder behalten ihre
ursprüngliche Hinterlegungszeit. Nur ein rechtzeitig vor Jobgenesis entstandenes und
strikt mehr als 864.000 DAA-Schritte altes Pfand berechtigt zur Aufnahme. Danach startet
`sudo systemctl enable --now oracle-node2.service` die automatische Verarbeitung.
**Optionale spätere Auszahlungen gehören nicht zur Einrichtung.** Teilentnahme erfolgt
mit `--stake-profile v5 --stake-withdraw-amount 1000`, Vollentnahme mit
`--stake-profile v5 --stake-withdraw`, jeweils als derselbe Root-Verwaltungsbefehl
mit derselben Konfiguration. Eine Entnahme kann die Antwortberechtigung aufheben;
auch eine Teilentnahme startet die Reife des gesamten Restpfands neu.
Auszahlungen benötigen eigenes KAS-Gebührenfunding. `--receipt-balance` zeigt die
rückholbaren **0,5 KAS je Antwortbeleg**; `--receipt-reclaim TXID:INDEX` fordert einen
Beleg ausdrücklich zurück. Dieser Carrier ist weder Gebühr noch Teil der 2-KAS-Vergütung.

Neue Beispielkonfigurationen begrenzen Gebühren auf 0,5 KAS je Transaktion. Das ist
nur eine Obergrenze; berechnet wird die tatsächliche Gebühr. Vorhandene explizite
Grenzen bleiben erhalten. Worker-Konfiguration und geschützte Signer-Policy müssen
bewusst zusammenpassen, siehe [Upgrade](docs/UPGRADE.md).

Die interaktive Einrichtung zeigt den Wiederherstellungsschlüssel einmal im Terminal und verlangt die Bestätigung der externen Sicherung. Normale Neustarts und Updates zeigen keinen Schlüssel und benötigen kein Passwort. Die öffentliche Walletbeschreibung im Worker enthält keinen privaten Schlüssel. Details und die vollständige Sicherungsmenge stehen in [SIGNER.md](docs/SIGNER.md).

Für ein Update zuerst Writer stoppen und Konfiguration sowie beide Journale und Credential-Wiederherstellungsdaten konsistent sichern. Dann das geprüfte neue Paket mit derselben Installationsart installieren. **Keine neue Wallet initialisieren und keine Datenbank löschen.** Anschließend unveränderte Walletadresse, `--doctor` und `--status` prüfen. [UPGRADE.md](docs/UPGRADE.md) beschreibt den Ablauf und Grenzen der Vertragsmigration.

Portable Softwareinstallation: `sh install.sh --prefix /absoluter/pfad --software-only`. Portable Klartextwallets besitzen nicht die Prozessisolierung der verwalteten Installation. Docker verwendet die vorhandenen persistenten Volumes; siehe [SIGNER.md](docs/SIGNER.md).

## Jobbuilder und öffentliche Ergebnisse

`oracle-node --job-builder REQUEST.json` akzeptiert die Operationen `fifty-make-manifest`, `fifty-prepare-create`, `fifty-prepare-finalize`, `fifty-finalize`, `fifty-head`, `fifty-prepare-anchor-reclaim` und `fifty-capabilities`. Alle Builderoperationen arbeiten mit öffentlichen Eingaben; `fifty-finalize` prüft die tatsächliche Wallet-SIGALL sowie die vollständige Transaktion in der nativen VM. Der Builder sendet selbst keine Transaktion.

Neue V5-Jobs wählen im Manifest `profile: "oracle-fifty-atomic/2"`; bei
`fifty-make-manifest` kann dies als `settings.profile` angegeben werden. Das Profil
bleibt für alle Folgeschritte maßgeblich; bestehende Jobs werden nicht umgedeutet.

Die Builder verwenden mehrere gewöhnliche eigene KAS-Inputs und bis zu drei echte
Token-Inputs für die Jobgenesis. Beim V5-Aufstocken zählt das bereits gesperrte Pfand
als einer dieser drei Token-Inputs. Tokenwechselgeld bleibt erhalten. Der native
Adapter unterstützt zusätzlich den Covenantmodus; dessen Abschluss verlangt die
tatsächliche Callerzelle.

Ein öffentlicher Indexer kann denselben Nodecode ohne Wallet im Beobachtermodus verwenden. Anleitung: [FIFTY-OBSERVER.md](docs/FIFTY-OBSERVER.md). `fifty-head` liefert den frisch geprüften Jobzustand und alle Einzelrecords; ohne Antwort ist `median` ausdrücklich `null`. Geschlossene Jobs werden nach dem Reorgfenster und Ende finanzieller Reservierungen archiviert und bleiben abfragbar. Nach Ankerrückholung ist `live_anchor` ausdrücklich `false`.

## Entwickeln und prüfen

```sh
cargo +1.94.0 build --locked
cargo +1.94.0 test --locked --lib --tests
```

Ein Quellbuild benötigt zusätzlich einen C/C++-Compiler und `protoc`. Mit bereits gefülltem Cargo-Cache können dieselben Befehle mit `--offline` ausgeführt werden.

Die Build-/Prüfprotokolle dieser Fassung und tatsächlich erreichte Prüfstufen stehen in [FIFTY-VALIDATION.md](docs/FIFTY-VALIDATION.md). Lokale VM- und synthetische RPC-Tests sind kein Nachweis echter Bestätigung im öffentlichen Netzwerk. Installation oder Tests starten keine vorhandenen Dienste und geben keine echten Mittel aus.
