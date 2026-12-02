# Prüfung der Node-4-Arbeitsfassung mit StakeV5 / Fifty2

Arbeitsordner: `/var/orakel/oracle-node-stake-next`.
Basis: `4.0.0-preview.3`, Git `61768ffdd885df1b86c018df58ce422dd91226bc`.
StakeV5 bezeichnet die neue Pfand-ABI, nicht eine Node 5.
Die nachfolgende Releasevorbereitung verwendet die neue Identität
`4.1.0-preview.1`. Die folgenden Prüfnachweise beschreiben die lokale Prüfung
vor dieser gesondert beauftragten GitHub-Veröffentlichung.

## Ergebnis und Abgrenzung

Die neuen AG-Verträge wurden mit dem tatsächlich gepinnten Argent/SilverScript-
Compiler kompiliert. Echte VM-Läufe auf synthetischen UTXOs prüfen alle verwendeten
Programme und Signaturen. Lokale Transaktions-/Kontextprüfungen prüfen zusätzlich
Bilanz, eingefrorene Compute-/Storage-Mass, Gebühren und Reifegrenzen.
Eigener synchronisierter öffentlicher RPC wird in Executor-/Wallettests durch
kontrollierte Chain-Fixtures ersetzt. Es gab keine Mainnet-Signierung, keine
Übertragung von Nutzervermögen, keine Installation und keine Veröffentlichung.
Eine öffentliche Node-Annahme ist durch diese lokalen Tests nicht bewiesen.

Drei zusätzliche Agenten bearbeiteten getrennt die Verträge, Scanner/Speicher und
Wallet/Signer/Installation. Der Hauptagent integrierte die Profile, Mehrfachfunding,
Job-Bridge und öffentliche Reader und prüfte den gemeinsamen Stand.

## Tatsächlich geprüfte Abläufe

- V5-Eröffnung ab einem Atom; mehrere Einzahlungen zum selben kanonischen Pfand;
  Teilentnahme unter 7.000; Vollentnahme; Owner-/Origin-/Mengenfehler;
  vollständiger Altersneustart nach jeder Mengenänderung und stabile Genesis-ID.
- Echte Jobgenesis, Aktivierung, Antwortbeleg, Admission, gewichteter Median/SMT,
  exakt 2 KAS Reward, Abschluss mit null/einer/50 Antworten; Wallet-/Caller-
  Autorisierung und vollständige Rückholung des 1-KAS-Abschlussankers.
- Beleg-Rückholung ohne JSON-Envelope-Annahme, auch nach Aufstockung und vollständiger
  Pfandauflösung. Receipt-Balance unterscheidet diese rückzahlbaren Carrier von
  gewöhnlichem verfügbaren Walletguthaben.
- Mehrere gewöhnliche KAS-Inputs bei Aktivierung, Receipt und Admission; bis drei
  Token-Inputs und drei KAS-Inputs beim extern signierten Job-Builder; Carrier unter
  1 KAS, Tokenwechselgeld, fremde/geschützte/doppelte Inputs, Gebührenüberschreitung
  und veränderte Signatur-/Transaktionsdaten.
- Vollständige v4- und V5-Executorläufe mit einer konkurrierenden Node: akzeptierte
  Discovery, Aktivierung, genau einmal gespeicherte API-Auswahl, unbekannte
  Sendefolgen, Neustart, DAA-Reakzeptanz, Wiederverwendung alter signierter
  Varianten, konkurrierende Jobheads und tatsächliche 2-KAS-Auszahlung im Fixture.
  Der Beleg bleibt danach ausdrücklich rückholbar.
- 300 aufeinanderfolgende abgeschlossene Jobs, Ergebnisarchiv und Genesis-Alias;
  Reorg-Fenster und archivierte Inspect-Fortsetzungen; offene finanzielle
  Reservierungen; atomarer Kapazitätsabbruch; Freigabe heißer Beobachtungsplätze.
- Wallet-GC und Neustart erhalten V5-Origins und Beleg-Nachweise. Ein Branchwechsel
  findet alte 3.000-/7.000-Betragsstände erneut; verbrauchte bestätigte Ahnen werden
  nicht fälschlich als neue offene Transaktion gesendet.
- Nach Anker-Rückholung liefert der öffentliche Reader das historische Ergebnis
  mit `live_anchor=false`, ohne einen lebenden Ergebnis-UTXO zu behaupten.
- Zufallsauswahl aus erfolgreichen numerischen API-Antworten; fehlende Credentials
  einer Quelle verhindern keinen unabhängigen zulässigen Abruf. Gültige Fifty-
  Manifeste zwischen 5 und 7 KiB durchlaufen die Collection; historische OJOB-
  Grenzen von 4 KiB und die Fifty-Grenze von 8 KiB bleiben getrennt wirksam.

## Compute und Gebühren

Der zusätzliche vollständige Fifty2-Lauf prüfte 50 Attests und 50 Admissions.
Gemessen: Attest maximal 68, Gate-Advance 61, Receipt-Consume 31, Job-Admission 551.
Die vor Signierung festgelegten Budgets 96/96/96/768 deckten diese Ausführungen.

Die echten nativen Wallet-/FeePolicy-Stichproben bei Antwort 1, 25 und 50 mit jeweils
**drei** gewöhnlichen Fundinginputs benötigen jeweils **25.189.600 Sompi =
0,251896 KAS** bei der gepinnten Relayrate. Der zusätzliche Bytecode/Witness bestimmt
dabei die Gebühr. Ein kleineres Compute-Budget beseitigt diese Kosten nicht.

Neue Musterkonfigurationen und die Fifty2-Bridge verwenden deshalb **0,5 KAS als
Obergrenze**, nicht als pauschale Gebühr. Berechnet wird weiterhin die tatsächlich
notwendige Gebühr. Bestehende explizite Grenzen und unabhängige Signerpolitik
werden nicht überschrieben; der historische Config-Fallback bleibt 0,25 KAS.
Vor einem tatsächlichen Profilwechsel sind beide Betreibergrenzen abzugleichen.

## Ausführung und Nachweise

Der erste komplette Regressionlauf bestand mit 372 Tests einschließlich der
historischen vollständigen 50- und 300-Antwort-Läufe. Der abschließende Stand bestand mit **381 Tests im gemeinsamen Lauf**,
**null Fehlern** und drei bewusst ausgelassenen, separat erfolgreichen Langfällen.
Damit sind **384 Rust-Testfälle** abgedeckt. Die drei bereits
belegten langen Fälle werden dabei gezielt ausgelassen; der neue Fifty2-50-Lauf
wurde nach der Budgetkorrektur zusätzlich vollständig ausgeführt.

Die finalen konkreten Testzahlen und Befehle stehen in
`.local/validation/final-result.json`. Relevante lokale Logs:

- `full-suite.log`: erster vollständiger Lauf einschließlich historischer Langfälle.
- `final-regression.log`: gemeinsamer abschließender Stand.
- `fifty-v2-compute-fees-sampled-final.log`: neuer vollständiger 50-Antwort-Lauf,
  native Gebührenstichproben 1/25/50; abgebrochene Profiling-Zwischenlogs zählen nicht.
- `final-clippy.log`, `format.log`: Clippy mit Warnungen als Fehler, Formatierung.
- `final-install-layout.log`, `final-upgrade-guards.log`: je 15 isolierte Installations-
  bzw. v4/v5-Update-Guardprüfungen, mit synthetischen Wallet-/Journalmarkern.

Diese Installer-Fixtures prüfen Aktualisierung und Erhalt von Konfiguration,
Wallet, SQLite-WAL/SHM, Credentials, Locks und Signerjournal sowie Ablehnung alter
oder umgeleiteter Zustände. Echte systemd-Credentialbereitstellung und ein neuer
Docker-Rollout wurden in diesem Überarbeitungsschritt nicht erneut ausgeführt.
Die echte verwaltete Installation gehört zur anschließenden Freigabe.

## Verbleibende Grenzen

Die vollständige fachliche und betriebliche Aufstellung steht in
[GRENZEN-UND-ABLAEUFE.md](GRENZEN-UND-ABLAEUFE.md). Insbesondere bleiben die
KCC-Grenze von drei Tokeninputs, begrenzte Reorg-/Speicherbudgets und die bewusste
Gebührenobergrenze erhalten. Alte unveränderliche Jobverträge erhalten durch
neuen Quellcode keinen nachträglichen Anker-Rückholeinstieg.

Artefakte und Quellen beider neuer Profile sind gehasht; die bisherigen Stake-,
Fifty- und Tokenprogramme sind gegenüber der Basis unverändert. Die eigentliche
Pfand-/Job-Gültigkeit beruht auf Programmausführung, nicht auf den Prüfsummen allein.
