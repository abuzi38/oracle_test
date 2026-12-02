# Regeln und Grenzen — StakeV5 / Fifty2

Diese Fassung führt ausschließlich StakeV5 und `oracle-fifty-atomic/2` aus.

| Regel | Verhalten |
| --- | --- |
| Einzahlung | Jeder positive SOLUNI504E-Betrag ab einem Atom; Nachzahlungen addieren sich zum echten gesperrten Betrag. |
| Stimmgewicht | Je volle 7.000 SOLUNI eine Stimme: 3.000 + 4.000 = eine; 14.000 = zwei. Es sind Token, keine KAS. |
| Pfandalter | Jede Erhöhung oder Teilentnahme setzt die Reife des gesamten Restpfands zurück. Geburt vor Jobgenesis und strikt mehr als 864.000 DAA für Aufnahme erforderlich. |
| Auszahlung | Teil- oder Vollentnahme ausdrücklich durch Betreiber; Vollentnahme verlangt keine Belohnungsreife. Gebühren aus separatem KAS-Funding. |
| Quellen | Ein bis drei APIs; ein erfolgreich geliefertes darstellbares Zahlenergebnis zufällig wählen und vor Signierung dauerhaft fixieren. |
| Aufnahme | Höchstens 50 verschiedene Node-Schlüssel; genau 2 KAS atomar pro aufgenommener Antwort, unabhängig von Stimmgewicht. |
| Ergebnis | Gewichteter unterer Median der Nodewerte. API-Wahrheit wird nicht bewiesen. |
| Jobpfand | Exakt 210 SOLUNI504E. Anfangspool 100 KAS, separater Jobanker 1 KAS. |
| Jobabschluss | Eigentümer oder autorisierter Caller schließt; danach vollständiger 1-KAS-Anker ausdrücklich rückholbar, Gebühren separat. |
| Antwortbeleg | 0,5 KAS rückholbarer Carrier, keine Gebühr. Vor Vergütung zurückgeholter Beleg ist nicht mehr zur Aufnahme nutzbar. |
| Funding | Mehrere eigene gewöhnliche KAS-Inputs, bis drei Token-Inputs. Aufstockung zählt das vorhandene Pfand als einen Tokeninput. |

## Ressourcen- und Eingabegrenzen

Dies sind Schutzbudgets, keine zusätzlichen Stimm- oder Pfandregeln:

- Standardmäßig 256 aktive/ungeklärte Jobs, konfigurierbar. Geschlossene Jobs werden nach Reorgfenster und Ende finanzieller Reservierungen archiviert und bleiben abfragbar.
- Standardmäßig 64 MiB Gesamtdatenbank, 16 MiB komprimiertes Jobarchiv und 32 MiB Herkunftsbelege. Bei Überfüllung Fehler statt stiller Löschung von Finanzhistorie. Status zeigt Nutzung.
- Reorgjournal 256 Anker, standardmäßig 128 rückrollbare Anker und 64 Bootstrapanker. Ein tieferer unbelegter Reorg stoppt sicher. Ein frischer Scanner kennt nicht automatisch beliebig alte Jobs.
- Standardmäßig 32 Anker pro Runde, Block/Scan/RPC je 8 MiB, Cache 16 MiB, bis 4.096 Mergeblöcke. Fehler verschieben den Cursor nicht.
- Bis 10.000 Live-UTXOs je Antwort; unvollständige Daten werden nicht als vollständiger Beweis ausgegeben.
- Manifest maximal 8.192 Bytes, Name 80 Zeichen, Queryzeit 500.000.000–3.999.999.699 Unixsekunden. Interner HTTPS-Transport 16 KiB.
- EXACT64 erlaubt bis 64 signifikante Stellen und adjustierte Exponenten ±1.000.000. Ungültige Werte werden vor Quellenauswahl abgelehnt.
- HTTPS-URL 2.048 Bytes, POST-JSON 4.096 Bytes, JSON-Pointer 512 Bytes/32 Segmente. Bis 16 Header und acht ausdrücklich freigegebene Credential-Verweise je Quelle.
- Quellenversuche 1–3; Timeout bis 30.000 ms. Antwortgröße bis 4 MiB, Standard 1 MiB, zusätzliche Dekompressions- und SSRF-Grenzen. Eine Quelle ohne passende Credentials wird übersprungen.
- Worker-/Signer-IPC 4 MiB. Signierte Reparaturfamilien höchstens 50 Varianten; bekannte Varianten bleiben wiederverwendbar. Das ist keine Jobantwortgrenze.
- Gewöhnliches KAS-Funding standardmäßig bis 20 Inputs. Einige Builder verlangen mindestens 10.000 Sompi Wechselgeld. Fragmentierung kann trotz ausreichender Gesamtsumme weitere Konsolidierung erfordern.
- Neue Gebührenobergrenze 0,5 KAS je Transaktion, keine Pauschalgebühr. Bestehende explizite Worker-/Signergrenzen bleiben erhalten; historischer Fallback 0,25 KAS.

Walletschutz, TLS/DNS/SSRF-Prüfungen, Eingabeprüfung und finanzielle Reservierungen
bleiben wirksam. Installation und Tests senden keine echten Mittel.
[Prüfergebnisse](docs/V5-ONLY-VALIDATION.md), [Update](docs/UPGRADE.md).
