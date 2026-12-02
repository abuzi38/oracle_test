# Vertrags- und Ablaufprüfung: StakeV5 / Fifty2

Regeln für die Vorschau 4.1.0-preview.1, geprüft am 2. Dezember 2026.
Bestehende On-chain-Verträge bleiben unverändert. Die lokale Prüfung hat keine
echten Wallettransaktionen oder Installation ausgeführt.
Die folgenden fachlichen Grenzen sind bewusst sichtbar; Ressourcenlimits werden
nicht als angebliche Vertragsregeln ausgegeben.

## Entfernte unnötige Einschränkungen

| Problem | Neuer Ablauf | Bestehende Verträge |
| --- | --- | --- |
| Unter 7.000 SOLUNI keine Einzahlung | StakeV5 erlaubt jedes positive Atom; Aufstockung erhöht denselben echten gesperrten Betrag. | V4 hat unveränderliche Menge und bleibt separat rückzahlbar. |
| Keine Aufstockung oder Teilrückzahlung | Neue Owner-SIGALL-Einstiege; voller Rest jederzeit auszahlbar, auch unter einer Stufe. | Keine Umdeutung alter Gates. |
| 1 KAS im geschlossenen Job dauerhaft gebunden | Fifty2 erlaubt dem Job-Eigentümer bzw. autorisierten Caller die vollständige Rückholung des Abschlussankers. Gebühren separat. | Alter Job hat diesen Einstieg nicht; eine neue Software kann ihn nicht hinzufügen. |
| 0,5 KAS Antwortbeleg über CLI nicht rückholbar | `--receipt-balance`, `--receipt-reclaim TXID:INDEX`; echte gepinnte Vertragszustände statt JSON-Payload-Annahme. Auch nach Pfandauflösung. | Alter Belegvertrag hatte den Einstieg bereits; die Wallet-Unterstützung fehlte. |
| Geschlossene Jobs verbrauchen lebenslang die 256 Plätze | Geschlossene Ergebnisse verlassen nach dem Reorgfenster und Ende finanzieller Reservierungen den Arbeitsbestand. Komprimiertes indiziertes Archiv bleibt abfragbar. | Auch bisherige Fifty-Jobs profitieren von der Speicheränderung. |
| Ein einzelner großer KAS-Ausgang erforderlich | Builder und Fifty-Wallet verwenden mehrere gewöhnliche eigene KAS-Ausgänge, mit echten Inputs vor Massenermittlung und Signatur. | Auch bisherige Fifty-Transaktionen. |
| Job-Erstellung benötigt einen großen Token-Ausgang | Bis drei echte Token-Inputs werden zusammengeführt; Resttoken und KAS-Wechselgeld bleiben erhalten. | Dasselbe Tokenprogramm. |
| Interner 4-KiB-Transport blockiert gültige 8-KiB-Fifty-Manifeste | Nur die interne Fifty-Collection erlaubt 16 KiB für synthetische Metadaten; das öffentliche Fifty-Manifest bleibt 8 KiB. | Historische OJOB-Validatoren und Wireformate bleiben bei 4 KiB. |
| Fehlende Zugangsdaten einer Quelle blockieren alle anderen | Fifty überspringt diese Quelle ohne Abruf; eine erfolgreiche numerische öffentliche/ausdrücklich erlaubte Quelle reicht. | Strengere historische Mehrquellen-Profile behalten ihre eigene Politik. |

## Gewählte fachliche Regeln

- Eine Stufe sind **7.000 SOLUNI504E**, nicht 7.000 KAS. Gewicht ist Ganzzahldivision: 3.000 + 4.000 = eine Stimme; 14.000 = zwei; ein Rest erhöht keine Stimme. Das beeinflusst den gewichteten Median. Ein zugelassener Node erhält weiterhin genau 2 KAS, unabhängig von seinen Stufen.
- Jede Erhöhung und jede Teilentnahme setzt die Reifezeit des **gesamten verbleibenden Pfands** zurück. Vollentnahme beendet es. Neue Menge erbt kein altes Alter. Ein zurückgesetztes Pfand ist für bereits ältere Jobs nicht zugelassen.
- Reife wird anhand authentifizierter DAA-Scores geprüft: 864.000 DAA plus die erforderliche strikte Locktime-/Konsensgrenze. Das ist keine garantierte Uhrzeit. Entnahmen warten nicht auf die Belohnungsreife.
- **50 Antworten sind die Obergrenze**, kein erforderliches Quorum. Ein Eintrag je Node-Schlüssel und Job verhindert Mehrfachvergütung. Der Eigentümer/Caller kann früher schließen; bei 50 Antworten ist weiterhin ein eigener autorisierter Abschluss nötig.
- Aus bis zu drei erfolgreichen numerischen API-Ergebnissen wird genau eines zufällig gewählt. Auswahl und Wert werden vor Signierung dauerhaft gespeichert; Wiederanlauf erzeugt keine neue Auswahl. Die Antwort belegt keinen historischen API-Stand, wenn der Abruf erst später erfolgt.
- Die 210 SOLUNI Erstellerpfand und der 100-KAS-Pool mit 2 KAS je Antwort bleiben Bestandteil dieses Jobprofils. Unverbrauchter Pool und Erstellerpfand werden beim Abschluss zurückgegeben; der zunächst verbleibende 1-KAS-Anker kann in Fifty2 danach separat zurückgeholt werden.

## Verbleibende technische Grenzen und ihre Folgen

| Grenze | Herkunft / Zweck | Verhalten / Handlung |
| --- | --- | --- |
| Höchstens drei Token-Inputs | Tatsächlich gepinnter KCC-Vertrag: ein Leader plus zwei Delegatoren. | Registrierung/Job können drei nutzen; Aufstockung verbraucht bereits den gesperrten Token-Input und erlaubt daher zwei zusätzliche. Stärker fragmentierte Token vorher konsolidieren; Walletsumme allein genügt nicht. |
| Ein kanonischer Stake je Profil in der automatischen Ausführung | Alle Aufstockungen sollen einen echten Gesamtstake fortsetzen; mehrere Gates dürfen nicht außerhalb des Vertrags zusammengerechnet werden. | Bei Mehrdeutigkeit anhalten und explizit auflösen; kein willkürliches Ausgeben fremder oder paralleler Stakes. V4 und V5 dürfen nebeneinander existieren, aber Jobs akzeptieren nur das passende Profil. |
| Positive Menge, acht Dezimalstellen, maximal i64::MAX Atome | Tokenarithmetik und Vertragsinteger. | Kein Runden, kein Null-Deposit, kein Überlauf. Teilentnahme lässt einen positiven Rest; Vollentnahme nutzt eigenen Einstieg. |
| 1 KAS Gate / 0,5 KAS Beleg | Feste Carrier des Profils, keine Teilnahmegebühr. | Rückzahlbar; Token-Carrier wird erhalten und darf unter 1 KAS liegen. Ausreichend separate gewöhnliche KAS für Gebühren erforderlich. |
| Messbare Netzwerkgebühren und Massengrenzen | Gepinnte Kaspa-Transaktionsregeln; echte Inputs/Compute/Storage werden vor SIGALL festgelegt. | Eine nicht relayfähige oder zu teure Transaktion darf nicht signiert/gesendet werden. Mehr Inputs können höhere Gebühren erfordern. |
| Neue Musterkonfiguration maximal 0,5 KAS Gebühr; bisheriger Fallback 0,25 KAS | Betreiberbudget (`max_fee_sompi`) plus unabhängige Signerobergrenze, keine pauschal abgebuchte Gebühr. | Fifty2 benötigt durch den größeren Bytecode im Executor-Fixture tatsächlich 0,251416 KAS bei der gepinnten Relayrate. Neue Installationsvorlage und Fifty2-Bridge wählen deshalb 0,5 KAS als Obergrenze. Bestehende explizite Grenzen und Signerpolitik werden nicht angehoben; für einen Wechsel sind beide bewusst abzugleichen. Die historische Bridge behält 0,25 KAS. |
| Standard 20 KAS-Fundinginputs | `max_funding_inputs` begrenzt Aufwand pro automatischer Transaktion. Job-Bridge nimmt höchstens 20 Kandidaten; Token-Bridge ebenfalls höchstens 20 Kandidaten und wählt daraus bis drei. | Kein einzelner großer Ausgang mehr nötig. Bei größerer Fragmentierung Konsolidierung bzw. bewusstes Betreiberbudget; Signerschutz bleibt unabhängig. |
| 256 gleichzeitig aktive/ungeklärte Jobs | Konfigurierbares `storage.max_jobs` zum Schutz vor Ressourcenmissbrauch. Geschlossene Jobs zählen dafür nicht mehr. | Keine lebenslange 256-Job-Grenze. Viele gleichzeitig offene Jobs können weiterhin Kapazitätsfehler verursachen; Budget nach realer Hardware wählen. |
| Archiv 16 MiB komprimiert, DB 64 MiB standardmäßig | `max_fifty_archive_bytes`, `max_db_bytes`: endlicher Plattenplatz, nicht Zahl bisheriger Jobs. | Status meldet Nutzung und Warnungen ab 90 Prozent. Bei Überfüllung transaktionaler Fehler, kein stilles Löschen finanzieller Belege. Budget erhöhen. |
| 4.096 heiße Reports/Beobachtungen, 2 MiB pro Report; 32 MiB Outbox; 2.048 Walletzellen / 8 MiB Walletstate | Weitere konfigurierbare Speicherbudgets. | Abgeschlossene Arbeitsdaten werden nur unter Beachtung laufender Transaktionen bereinigt; Reservierungen und unbekannte Finanztransaktionen dürfen nicht wegoptimiert werden. |
| Reorgjournal 256 Anker; standardmäßig 128 rückrollbare Anker, Bootstrap 64 | Begrenzter beweisbarer Wiederaufbau statt unbegrenzter RAM-/Disknutzung. | Tieferer unbekannter Reorg muss sicher stoppen und einen geprüften Wiederaufbau verlangen. Keine eigenmächtige Cursorüberspringung. |
| 32 Anker pro Scan; Block/Scan/RPC je 8 MiB, Cache 16 MiB, höchstens 4.096 Mergeblöcke | `scan`-Budgets, portionsweises Scannen und Schutz gegen übergroße Antworten. | Pro Runde begrenzt, kein Gesamtlimit der Chain. Bei realen größeren Daten passende Budgets erhöhen; Cursor bleibt bei Fehlern erhalten. |
| Live-UTXO-Antwort höchstens 10.000 Zellen | Lokale Antwortprüfung gegen Ressourcenmissbrauch. | Keine falsche Unspent-Behauptung durch Abschneiden; Fehler statt Teilbeweis. |
| 1–3 Quellen, Manifest 8.192 Bytes, Name 80 Zeichen, Queryzeit 500.000.000–3.999.999.699 Sekunden | Festes Profil/ABI und derzeitige Manifestvalidierung. | Vor Finanzierung ablehnen. Größere Manifeste/mehr Quellen brauchen ein neues bewusstes Profil; die Zeitobergrenze ist eine verbleibende Anwendungspolitik. |
| EXACT64-Zahl, Exponent ±1.000.000 | Eindeutige exakte numerische Darstellung und begrenzte VM-Arithmetik. | Nicht numerische/zu große Werte werden vor Belegerstellung abgelehnt; kein Float-Runden. |
| HTTP standardmäßig acht Abrufe/DNS-Auflösungen parallel, 30 Sekunden pro Versuch | `http`-Budgets, zusätzlich Quellen- und Antwortgrößen-/Dekompressionsschutz. | Fehlende/fehlerhafte Quelle ist kein automatischer Gesamtfehler, solange eine zulässige numerische Quelle gelingt. SSRF-, Host- und Secret-Freigaben bleiben erhalten. |
| Ein ungelöster finanzieller Outboxvorgang reserviert seine Inputs | Verhindert Doppelspend, neue Zufallsauswahl und Verlust nach Neustart/Reorg. | Identische eingefrorene Absicht weiter verfolgen; kein Timeout, der Stake automatisch neu ausgibt. |
| Separates Mindestwechselgeld von 10.000 Sompi bei einigen Stake-/Reclaimbuildern | Verbleibende Builderpolitik, keine 7.000-SOLUNI-Regel. | Kann trotz exakt passender Summe weitere gewöhnliche KAS erfordern. Nicht als Konsenszwang ausgeben; weitere Änderung braucht Bilanz-/Dustprüfung. |

## Ergebnisaufbewahrung und Rückholung

Ein geschlossener Job ist aus dem aktiven Arbeitsbestand löschbar, aber sein
Endergebnis und die Herkunft signierter Vorgänge bleiben für Reorgs, Medianbelege,
Wiederanlauf und die eigene Buchführung relevant. Deshalb gibt es das Archiv.
Nach bestätigter Anker-Rückholung liefert der Headreader das historische Ergebnis
mit `anchor_spent` und `live_anchor=false`, ohne einen nicht mehr existierenden
UTXO als lebend auszugeben. Anwendungen, die ein lebendes On-chain-Ergebnis
abfragen wollen, sollen den Anker erst nach der Verwendung zurückholen.

Die Receipt-Rückholung ist explizit und getrennt vom Stake-Withdraw. Wer einen
Beleg vor noch nicht abgeschlossener Vergütung zurückholt, kann ihn anschließend
nicht für eine Admission ausgeben. Balance und Recovery verwenden öffentliche
Journaleinträge und aktuelle eigene RPC-Proofs, keine Seeds/privaten Dateien.

## Prüfung und Freigabe

Die konkreten Prüfergebnisse stehen in `PRUEFERGEBNIS.md`. Lokale VM- oder
Konsens-Fixtures sind keine Mainnetbestätigung. Compiler-/Quellpins und alte
Programme bleiben getrennt. Das Verzeichnis ist eine überprüfbare Arbeitsfassung;
Einführung, Versionierung, Release und Installation erfolgen erst nach der
Besprechung dieses Ergebnisses.

Weitere ausdrücklich verbleibende Anwendungspolitiken:

- Pro eingefrorener Fifty-Reparaturfamilie höchstens 50 unterschiedliche signierte Varianten. Bekannte Varianten bleiben wiederverwendbar. Das ist eine defensive Reparaturgrenze und hat nichts mit den 50 Jobantworten zu tun; eine dauerhafte Störung soll sichtbar behandelt werden, statt unbegrenzt neue Signaturen zu erzeugen.
- Der optionale Referenz-Consumer hat `minimumAnswers` zwischen 0 und 50. Er kann ab dieser gewählten Schwelle öffentlich schließen; vorher benötigt er die Eigentümersignatur. Die Zahl 25 in Tests ist eine Beispielkonfiguration, keine allgemeine Teilnahmebedingung. Wallet-Jobs haben diese zusätzliche Consumerpolitik nicht.
- Ein frischer Scanner startet standardmäßig 64 Anker zurück. Er entdeckt damit keine beliebig alten Jobs automatisch. Ein expliziter Startblock mit verfügbaren historischen Bodies ist für ältere Jobs erforderlich. Der vorhandene Cursor einer laufenden Node wird erhalten.
- Laufende Belege und signierte Finanzhistorie beanspruchen weiterhin begrenzten Speicher. V5-Origins und Beleg-Nachweise dürfen bei gewöhnlicher Arbeitsdatenbereinigung nicht verschwinden; Herkunftshinweise werden getrennt dauerhaft erhalten und vor Nutzung erneut on-chain geprüft.

Das öffentliche Herkunfts-/Belegjournal hat zusätzlich ein eigenes konfigurierbares
`storage.max_discovery_evidence_bytes` von standardmäßig 32 MiB. V5-Origins
werden vor gewöhnlicher Wallet-GC getrennt erhalten; unterschiedliche
Mengen-/Altersstände bleiben für Branchwechsel auffindbar. Die Zahl der
V5-Herkunftshinweise ist durch `max_wallet_cells` begrenzt. Das sind
Ressourcenbudgets, keine Pfand- oder Jobzahlregeln. Die gesamte Datenbankgrenze
wirkt zusätzlich; die einzelnen Budgets sind keine Zusage gleichzeitiger
Vollbelegung. Closed-Job-Beobachtungen liegen im komprimierten Ergebnisarchiv
und verbrauchen danach keine heißen Beobachtungsplätze mehr.

Weitere Eingabe- und Transportschutzgrenzen aus der Quellenvalidierung:

| Eingabe | Grenze |
| --- | --- |
| HTTPS-URL | 2.048 Bytes; öffentliche erlaubte Ziele, DNS-/SSRF-Prüfung bei tatsächlichem Verbindungsaufbau |
| POST-JSON-Body | 4.096 Bytes je Quelle |
| Statische Header | höchstens 16; Name 128, Wert 1.024 Bytes; verbotene Transport-/Secretheader werden abgelehnt |
| Credential-Verweise | höchstens acht je Quelle; Host, Job-Hash und öffentliche Antwort müssen ausdrücklich freigegeben sein |
| JSON-Pointer | 512 Bytes, höchstens 32 Pfadsegmente; ausgewählter Rohwert höchstens 16.384 Bytes |
| Inhaltsprüfungen | höchstens 16 je Quelle; Datumsprüfung `max_days` 0–366, falls ausdrücklich verwendet |
| Quellenversuche | 1–3, Standard eins; Timeout 1–30.000 ms, Standard 10.000 ms |
| Antwortgröße | 1–4.194.304 Bytes, Standard 1.048.576; zusätzliche Dekompressionsgrenzen, unter anderem höchstens 64 gzip-Mitglieder |
| Wallet-/Signer-IPC | 4 MiB je Anfrage/Antwort; Socketpfad und geschützte Dateiberechtigungen werden geprüft |

Diese Größen schützen die eigene Node und begrenzen fremdbestimmte Arbeit. Sie
sind keine zusätzlichen Stimmen-, Einsatz- oder Belohnungsregeln. Die historischen
OJOB-Manifeste behalten ihre eigene 4.096-Byte-Grenze. Eine interne
Transportkonvertierung darf die 8.192-Byte-Grenze eines gültigen Fifty-Manifests
nicht unbemerkt auf dieses alte Format verkleinern.
