# Storage- und Scanner-Prüfung

Arbeitsstand: neuer Stake-Workspace, keine Veröffentlichung oder Live-Mutation. Die veröffentlichte preview.3 bleibt unverändert. Vertragsgrenzen und Ressourcenbudgets sind unterschiedliche Dinge: Ein Ressourcenbudget darf keine stillschweigende fachliche Regel über die Lebenszeit einer Node werden.

## Behobener Befund: 256 Jobs über die gesamte Lebenszeit

Bisher zählte `fifty_heads` auch endgültig geschlossene Jobs gegen `storage.max_jobs` (standardmäßig 256). Die Tabelle wurde nicht bereinigt; ein späterer neuer Job konnte deshalb den gesamten atomaren Scancommit verhindern.

Jetzt begrenzt `max_jobs` nur `ready` und `unknown`. Geschlossene Heads bleiben im Arbeitsbestand, solange eines ihrer Ereignisse im tatsächlich behaltenen Reorg-Fenster liegt. Danach werden sie komprimiert nach `fifty_closed_archive` verschoben. Nicht gelöscht wird das öffentliche Ergebnis: vollständiger bisheriger Record, Manifest, Ursprung, letzter Jobzustand, Median/Journal und Abschlussanker bleiben anhand kanonischer Job-ID und bekannter Genesis-Tx-ID abfragbar. `fifty_head`, `fifty_job` und der schreibgeschützte `read_fifty_head` lesen beide Speicherbereiche.

Die Archivierung entfernt lediglich die redundante Arbeitskopie und ihre bereits außerhalb des Recovery-Fensters liegenden Kopfereignisse. Beobachtungen und die einmal gezogene Quellenauswahl werden atomar als `record.local_observations` in das komprimierte Ergebnis verschoben; der unveränderte Beobachtungs-Lookup bleibt auch über die öffentliche Genesis-ID verfügbar. Die heißen Beobachtungszeilen geben dadurch ihre Arbeitskapazität frei. Signierte Varianten, Receipts, Konfliktbeweise und finanzielle Outboxeinträge werden dabei nicht gelöscht. Offene Fifty-Operationen sowie walletweite Reservierungen des aktuellen Ergebnis-Ausgangs verhindern die Archivierung. Das gilt auch für eine noch unbestätigte Anchor-Rückforderung, die keinen Eintrag in den Fifty-Admissiontabellen hat.

Ein akzeptiertes `inspect` eines alten Ergebnisses lädt genau den per Outpoint indizierten Archivhead. Die vorherige Finalfassung wird als Reorg-Baseline reaktiviert. Erst wenn die komplette neue Ereignisfolge aus dem Reorg-Fenster fällt, darf die aktualisierte Finalfassung wieder archiviert werden. Der Index zeigt danach auf den neuen Ergebnis-Ausgang.

## Diskgrenzen und sichtbare Kapazität

Das neue `storage.max_fifty_archive_bytes` begrenzt komprimierte Ergebnisdaten, standardmäßig 16 MiB. Zusätzlich gilt weiterhin `max_db_bytes` für die gesamte SQLite-Datenbank einschließlich Tabellen und Indizes. Unbegrenzt viele vollständige lokale Ergebnisse bei endlichem Speicher sind nicht möglich. Ein volles Archiv führt deshalb zu einer ausdrücklichen Kapazitätsmeldung und einem unveränderten Cursor; kein Ergebnis wird automatisch verdrängt.

`--status` enthält `fifty_storage`: aktive Jobs, geschlossene Arbeitskopien, archivierte Ergebnisse, komprimierte Archivbytes, Datenbankseitenbytes, zuletzt konfigurierte Budgets und Warnungen ab ungefähr 90 Prozent Auslastung. Die Abfrage öffnet SQLite weiterhin ausschließlich lesend. Nahe der Archivgrenze entsteht zusätzlich eine feste Logwarnung ohne Nutzdaten.

Unterstützte Betreibermaßnahme: konsistentes Backup prüfen, freien Speicher sicherstellen und `storage.max_fifty_archive_bytes` beziehungsweise `storage.max_db_bytes` passend erhöhen. Bei aktiver Überlast kann `max_jobs` erhöht oder die Ursache blockierter aktiver Jobs behoben werden. Das Löschen von SQL-Zeilen, Signerhistorie oder Reservierungen ist kein Recovery-Verfahren. Ein späterer Export-/Retentionbefehl müsste separat geprüft werden; dieses Update implementiert keinen stillen Ergebnisverlust und keinen solchen Löschbefehl.

## Profilgenaue Discovery und Anchor-Rückforderung

Legacy Fifty und Fifty2 werden durch ihre tatsächlichen gepinnten Programme und das passende Manifestprofil unterschieden. `record.profile` hält das verifizierte Profil fest; gespeicherte JSON-Flags allein wählen kein Programm. `live_fifty_cell` akzeptiert ausschließlich einen exakten State-/Script-Match gegen eines der beiden Bundles. Ein v4-State wird niemals in einen v5-State umgeschrieben.

Ein akzeptierter Spend eines bereits finalisierten Fifty2-Ankers ohne Jobnachfolger entspricht dem neuen zulässigen Terminalabschluss. Der letzte Finalrecord bleibt `closed`; `anchor_spent` speichert Spend-Tx-ID, akzeptierenden Anchor und verbrauchten Outpoint. Die öffentliche Ergebnisabfrage darf ihn als historische Information ausgeben, jedoch nicht als lebenden UTXO darstellen. Der Spend ist selbst ein Reorg-Ereignis: Wird er zurückgenommen, verschwinden Spendmarkierung und der vermeintliche Spend-Nachweis gemeinsam. Legacy-Programme erhalten dadurch keinen neuen Auszahlungspfad.

## Weitere Grenzen: Einstufung und Maßnahme

| Grenze | Einstufung | Verhalten / Maßnahme |
| --- | --- | --- |
| `max_jobs = 256` | Konfigurierbares aktives Arbeitsbudget | Kein Lebenszeitlimit mehr für geschlossene Fifty-Jobs. Aktive Überlast bleibt ausdrücklich blockierend; keine unbekannten Jobs fallen still weg. Legacy-Jobs behalten ihre vorhandene Ablaufbereinigung. |
| `max_fifty_archive_bytes = 16 MiB` | Neues konfigurierbares Archivbudget | Vollständige komprimierte Finalrecords statt unbegrenzter heißer Heads; volle Kapazität stoppt atomar und sichtbar. |
| `max_db_bytes = 64 MiB` | Notwendige, konfigurierbare physische Gesamtgrenze | SQLite kann auch durch Indizes oder geschützte Nachweise voll werden. Nicht durch Entfernen finanzieller Historie umgehen. WAL-Dateigröße ist zusätzlich vom Checkpointfortschritt und offenen Lesern abhängig. |
| `max_reports = 4096` | Konfigurierbare Grenzen mehrerer Arbeits-/Nachweistabellen | Gilt unter anderem für reorgrelevante Fifty-Ereignisse und heiße Beobachtungen. Nach sicherer Closed-Archivierung sind Beobachtungen im komprimierten Ergebnis statt in diesem Arbeitsbudget erhalten; sequenziell abgeschlossene Jobs verbrauchen daher keine Lifetime-Beobachtungsplätze. Signierte Nachweise bleiben geschützt. Bei voller Kapazität bleibt die Arbeit erhalten. |
| `max_wallet_cells = 2048` | Konfigurierbares Wallet-/Receipt-Budget | Lebende Receipts und Recovery-Proofs bleiben erhalten. Bereits ausgegebene Fifty-Zellen werden erst außerhalb des Reorg-Fensters entfernt. Rückforderung alter Receipt-Carrier kann die Anzahl lebender Zellen reduzieren. |
| `max_report_bytes = 2 MiB` | Konfigurierbare Einzelrecordgrenze | Verhindert unkontrollierte Bodies/Outboxpayloads. Nicht mit dem viel kleineren Vertragsmanifestlimit verwechseln. |
| `max_outbox_bytes = 32 MiB`, `max_wallet_bytes = 8 MiB` | Konfigurierbare Nachweis-/Outboxbudgets | Reservierte und signierte Inputs bleiben geschützt. Bei Überschreitung explizit stoppen, keine neue Finanzierung oder neue Antwort erfinden. |
| Bis 50 Varianten pro Fifty-Reparaturfamilie | Bestehende feste Sicherheitsgrenze | Schützt vor unbegrenzten DAA-Reparaturschleifen. Bekannte alte Varianten dürfen weiter identisch zurückgegeben werden. Diese Zahl bezeichnet keine Jobantworten. Eine Änderung benötigt eigene Signer-/Replayprüfung. |
| 256 Scan-History-Anker / 64 KiB History | Bestehende feste Recovery-Grenze | GC verwendet den tatsächlichen Tabelleninhalt, keine bloße Zeitannahme. Tieferer Reorg stoppt zur expliziten Recovery; Archivierung behauptet keine beliebige Rückspulfähigkeit. |
| `max_reorg_anchors = 128` | Konfigurierbare Scan-Proofgrenze innerhalb der Recovery-History | Erhöhbar unterhalb des vorhandenen Journallimits. Keine unbegrenzte Rücknahme und kein Sprung zum neuen Tip. |
| Bootstrap 64 Anker | Konfigurierbarer Startbereich | Frische Datenbanken scannen nicht automatisch die gesamte Kette. Für ältere Jobs ist ein expliziter verfügbarer Startblock erforderlich. Bestehende Cursor werden nicht gelöscht oder ersetzt. |
| 32 Anker pro Batch | Konfigurierbares Durchsatzbudget | Teilung nur zwischen vollständigen Acceptance-Gruppen; keine halbe Gruppe committen. |
| Block/Scan/RPC je 8 MiB, Cache 16 MiB, Mergeblöcke 4096 | Konfigurierbare Ressourcenbudgets | Größere gültige Gruppen benötigen passende Einstellungen und Speicher. Fehlende Bodies, abgeschnittene Antworten oder Budgetüberschreitung halten den Cursor. Cache muss mindestens einen vollständigen Block halten können. |
| Archivdecoder maximal 64 MiB je Record | Feste Defensive für öffentliche Reader | Begrenzt Dekompression auch bei beschädigter lokaler DB. Übliche Records sind bereits durch das kleinere `max_report_bytes` begrenzt. Keine Vertragsmengenregel. |

Die untereinander getrennten logischen Budgets ersetzen die physische Gesamtgrenze nicht. Insbesondere signierte Reparaturvarianten und weiterhin lebende Receipts bleiben echte Aufbewahrungskosten; archivierte Beobachtungen zählen zum Archiv- und Datenbankbudget. Eine zukünftige beweisgestützte Kompaktierung finanzieller Nachweise wäre ein eigener Auftrag; hier werden diese nicht durch eine vermeintliche Closed-Job-GC gelöscht.

## Scannerinvarianten

- Ausschließlich der synchronisierte eigene Mainnet-Knoten mit UTXO-Index liefert die akzeptierte Reihenfolge. Headeridentität und ausgewählter Vorgänger müssen zum einen Acceptance-Snapshot passen.
- `acceptance_daa_score` stammt vom akzeptierenden Block. Der DAA des bloß enthaltenen Quellblocks darf keine Job-/Tokengeburt ersetzen. Historische Discovery mischt keine einzelnen Live-UTXO-Abfragen hinein.
- Reorg, Headereignisse, finanziell relevante bestätigte Spends und Cursor werden atomar beziehungsweise anhand des bestehenden verifizierten Recovery-Snapshots behandelt. Archivänderungen erhöhen denselben Reorg-Epochmarker.
- Mehrfachprofile werden anhand gepinnter Bytecodes erkannt. Eine fehlende oder widersprüchliche lokale Fortsetzung bleibt unbekannt; sie wird nicht durch einen erfundenen neuen Finanzzustand ersetzt.

## Ausgeführte beziehungsweise verbindliche Prüfungen

Neue Store-Integration: 300 aufeinanderfolgende Ready/Closed-Jobs, Abfrage aller Ergebnisse über beide IDs, offene Transaktion samt identischen Bytes und Reservierungen, Rücknahme des jüngsten Abschlusses bei weiterhin abrufbarem alten Archivresultat; exakte Reorg-Fenstergrenze; atomare aktive Überlast und volle Archivkapazität; schreibgeschützter Status mit konfigurierter Warnschwelle; offene Anchor-Rückforderung ohne Fifty-Outbox-Link.

Zusätzlicher Store-Test: alter archivierter Head → akzeptiertes Inspect → Reorg zur vorherigen Finalfassung → erneutes Inspect → Archivierung mit aktualisiertem Outpointindex.

Profiltests: echte gepinnte Builder-/Scriptzustände beider Profile; historische Discovery ohne Live-RPC; Fifty2-Anchor-Spend erhält Finalrecord über Reorg und erneute Archivierung; Legacy-Reclaim wird verweigert; Live-State-Verwechslung zwischen v4 und v5 wird abgewiesen. Die Tests simulieren die Accepted-Event-Grenze mit Buildertransaktionen; unabhängige echte Signatur-/VM-/Konsenstests der Vertragsagenten bleiben zusätzlich erforderlich.


V5-Nachweise nach Wallet-GC: `v5_stake_lineages` erhält die vollständigen öffentlichen Stake-Deskriptoren getrennt von V4. Der Schlüssel besteht aus Covenant-ID, `amount_raw` und `birth_daa`; dadurch verdrängt ein Topup mit erneutem Birth 0 keine ältere Betragsvariante. Anzahl bleibt durch `max_wallet_cells` und physisch `max_db_bytes` beschränkt. Der Reader behandelt diese Datensätze ausschließlich als Discovery-Hints und authentifiziert Programm, Ursprung und aktuelle UTXOs erneut.

`public_discovery_evidence` bewahrt vollständige öffentliche V5-/Fifty-Transaktionspayloads und Legacy-Receipt-Envelopes, damit nach dem Entfernen finaler Delivery-Zeilen weiterhin Receipt- und Abstammungsnachweise vorhanden sind. `fifty_evidence()` vereinigt diese mit den unveränderten `fifty_variants` und noch vorhandenen Wallet-/Reportdaten. Signierte Transaktion und geordnete Eingänge eines TxID dürfen nicht wechseln; aufgefrischte öffentliche Proof-Metadaten dürfen ergänzt werden. Vor GC erfolgt atomarer Backfill auch für bestehende Journale. Eigene konfigurierte Bytegrenze `max_discovery_evidence_bytes` (Standard 32 MiB) begrenzt diese zusätzliche dauerhafte Payload-Kopie; sie ist separat vom 32-MiB-Outboxbudget und wird zusätzlich durch das globale DB-Budget begrenzt. Volle Kapazität verwirft weder Belege noch ausstehende Arbeit, sondern lässt den gesamten Schreib-/GC-Schritt unverändert fehlschlagen. Es entstehen keine neuen Sendungen oder Reservierungen allein durch einen archivierten Hint.
