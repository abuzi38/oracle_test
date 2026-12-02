# Upgrade auf 4.1.0-preview.2

Diese Fassung führt ausschließlich StakeV5 und `oracle-fifty-atomic/2` aus.
V4-Pfand, Fifty1, alte Paid-Jobs und deren Signier-/Zahlungsoperationen sind entfernt.
Ein Update verändert keinen bestehenden On-chain-Vertrag und sendet keine Mittel.

## Software aktualisieren und Wallet erhalten

1. Worker und Signer stoppen. Konfiguration, öffentliche Walletbeschreibung,
   verschlüsselte Credentials, passenden Hostkey und machine-id sowie konsistente
   vollständige Worker-/Signerjournale einschließlich nötiger WAL/SHM-Dateien sichern.
2. Paketprüfsummen und übereinstimmende Node-/Signerversion prüfen. Bestehende
   Dienstkonten, Pfade, Eigentümer, Rechte und Docker-Mounts beibehalten.
3. Aus dem geprüften Paket `sudo sh install.sh --software-only` ausführen.
   Installerprüfungen laufen vor dem Austausch. Beide Dienste während des gesamten
   Updates gestoppt lassen; Austausch erfolgt atomar pro Datei.
4. Zuerst Signer starten, unveränderte Walletadresse mit `--wallet-info` und
   `--wallet-balance` prüfen, dann `--doctor`, `--status` und den Worker prüfen.

**Keine neue Wallet initialisieren und keine Datenbank löschen.** Die historischen
Dateinamen `attested-v4.sqlite3` und `signer-attested-v4.sqlite3` sowie Application-IDs
`0x4f524134` / `0x4f535134` werden auch für V5 verwendet. Sie bleiben erhalten,
damit Reservierungen, eingefrorene Antworten und Signaturhistorie nicht verloren gehen.
Eine vorhandene kompatible V5-Einzahlung behält ihre Identität und ihr Alter.

Neue Worker-/Signerbeispiele begrenzen Gebühren auf 50.000.000 Sompi (0,5 KAS).
Bestehende explizite Grenzen werden nicht still erhöht; ohne Konfigurationswert
bleibt der historische Fallback 25.000.000 Sompi. Beide unabhängigen Budgets müssen
bewusst zusammenpassen. Der Installer lehnt eine abweichende Signerpolicy vor dem
Staging ab. Gebühren werden aus tatsächlicher Masse berechnet, die Grenze ist keine
Pauschale. Gewöhnliches KAS-Funding bleibt von geschützten Trägerausgängen getrennt.

## Neue Pfandverwaltung

V5 ist der einzige Standard; `--stake-profile v5` bleibt ein optionaler Alias.
Ein positiver Betrag ab einem Tokenatom ist zulässig. Beispiele für getrennte,
ausdrückliche Betreiberaktionen mit derselben Wallet:

```sh
sudo /opt/oracle-node2/bin/oracle-node --config /etc/oracle-node2/config.json --stake-deposit 3000
sudo /opt/oracle-node2/bin/oracle-node --config /etc/oracle-node2/config.json --stake-topup 4000
```

Dies sind keine Installationsschritte. Teilentnahme erfolgt ausdrücklich mit
`--stake-withdraw-amount BETRAG`, Vollentnahme mit `--stake-withdraw`.
Jede Erhöhung oder Teilentnahme setzt die Reife des gesamten Restpfands zurück.
Antwortbelege separat mit `--receipt-balance` prüfen und einen ausdrücklich gewählten
Beleg mit `--receipt-reclaim TXID:INDEX` zurückholen. Ein vor Vergütung ausgegebener
Beleg kann nicht mehr zur Antwortaufnahme verwendet werden.

## Docker

Exakte bestehende Volumes/Bindquellen, Containerzielpfade und UID/GID erhalten.
Nie `down -v` für ein Update verwenden. Ein Compose-Aufruf mit anderem Projektnamen
kann neue leere Volumes erzeugen. Das bestehende Setup vor dem Austausch inventarisieren.
Automatischen Workerstart und Resume-Marker während einer Recoveryprüfung unterbinden.
Verschlüsseltes Credential, Hostkey und machine-id müssen als passender Satz erhalten
bleiben. Erst denselben öffentlichen Walletschlüssel prüfen, dann Writer freigeben.
Details stehen in [SIGNER.md](SIGNER.md).
