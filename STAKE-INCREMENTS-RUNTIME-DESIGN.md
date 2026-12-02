# Laufzeit: additive Stakes und Fifty2

Arbeitsstand im neuen Stake-Workspace; die veröffentlichte preview.3 und ihr Recovery-Verhalten werden nicht verändert. Implementierungsdetails und Vertragsprüfungen stehen ergänzend in `STAKE-INCREMENTS-CONTRACT-DESIGN.md`, `STAKE-INCREMENTS-ACCEPTANCE.md` und `STORAGE-SCANNER-REVIEW.md`.

## Entschiedene Regeln

Jede positive SOLUNI504E-Einzahlung ab einem Atom ist zulässig. Mengen werden ganzzahlig mit acht Nachkommastellen verarbeitet. Das vollständige Tiergewicht ist `floor(total_atoms / 700000000000)`. Unter 7.000 SOLUNI ist der Betrag tatsächlich gesperrt, aber noch ohne Jobberechtigung. Mehr Gewicht verändert den Median, nicht die Anzahl der Antworten oder die einmalige 2-KAS-Vergütung pro Node-Schlüssel und Job.

Die Reiferegel ist jetzt ausdrücklich entschieden: **Jede Mengenänderung setzt das Alter des gesamten neuen Stakes zurück.** Das betrifft Aufstockungen und partielle Entnahmen. Eine bloße Antwort, Admission oder unveränderte Fortsetzung tut das nicht. Die früher diskutierten getrennten Alters-Buckets und History-Prefix-Proofs sind verworfene Alternativen und keine offene Implementierungsanforderung mehr.

V5 hält die aktuelle Menge in `totalAtoms` und die unveränderliche Ursprungsmenge separat in `genesisAtoms`. Kanonischer Ursprung und Kontoidentität bleiben prüfbar, obwohl sich die aktuelle Menge ändern darf. Nach einer Mengenänderung wird `birthDaa = 0` durch den ersten echten kontrollierten Spend genau einmal aus dem gemeinsamen tatsächlichen Gate-/Token-Input-DAA gebunden. Jede Folgetransaktion muss diese Bindung korrekt behandeln; unveränderte Fortsetzungen dürfen das Alter nicht erneut zurücksetzen.

Die bestehende Jobregel bleibt zu beachten: Der wirksame Stake-Birth muss vor der Job-Genesis liegen und zum Antwortzeitpunkt ausreichend reif sein. Nach einer Mengenänderung kann ein vorher berechtigtes Konto deshalb ältere Jobs nicht mehr bedienen. Eine spätere Aktivierung verschiebt den Genesisanker nicht. Das ist eine sichtbare Folge des vollständigen Altersneustarts, keine zusätzliche Verzögerung durch den Scheduler.

## Profile und geschützte Migration

| Jobprofil | Stake | Programm-/Zustandswahl |
| --- | --- | --- |
| `oracle-fifty-atomic/1`, bisherige Governance | Unveränderter Stake v4 | Bisherige gepinnte Artefakte und Operationssemantik |
| `oracle-fifty-atomic/2` | Additiver Stake v5 | Neue separat gepinnte Programme und native Operationen |

Eine Profilangabe allein ist kein Nachweis: Der Adapter muss State und tatsächlichen ScriptPublicKey exakt gegen das entsprechende Bundle prüfen. Ein v4-Stake wird nicht umgeschrieben oder automatisch abgezogen. Alte offenen Transaktionen, Origins, Receipts, Reservierungen und Signerantworten bleiben erhalten. Neue Operationen dürfen nicht durch generische Ausnahmen in alten Signerregeln ermöglicht werden.

Beide Profile benötigen eine gemeinsame aktive Wallet-/Input-Reservierungsautorität. Zwei unabhängige Journale mit derselben Wallet und getrennt als frei angenommenem KAS-Bestand wären unsicher. Ein zukünftiger Schemawechsel benötigt ein konsistentes Backup und eine geprüfte Übernahme der vollständigen alten Outbox-/Signerhistorie; eine leere neue Signerhistorie ist keine Migration.

## Befehle und Kontofortsetzungen

Die neuen V5-Befehle unterscheiden Ersteinzahlung, Aufstockung, partielle Entnahme und vollständige Auszahlung. Die bisherigen v4-Befehle behalten ihre Mindestmenge und unveränderliche Mengenbindung. Ein Komfortbefehl darf nur anhand des ausdrücklich gewählten beziehungsweise authentifizierten Profils routen.

Jede Einzahlung beweist tatsächlich eigene Tokeninputs, exakte Zielmenge und Tokenrest. Separate native Finanzierung trägt Gebühren; Token-Carrier werden anhand ihrer echten Inputwerte erhalten. Die preview.3-Korrektur bleibt gültig: Ein Token-Carrier unter 1 KAS ist kein zu geringer SOLUNI-Stake. Ein fester Gate-Carrier und eine SOLUNI-Tierschwelle sind verschiedene Regeln.

Mengenänderung, Antwort und Auszahlung konsumieren denselben aktuellen Kontokopf und werden durch Walletlock, Outbox und Reservierungen serialisiert. Ein Restart bei unklarer Sendebestätigung darf weder einen zweiten Deposit erzeugen noch neue Finanzierungsinputs wählen. Kopfkonkurrenz benötigt einen nachgewiesenen akzeptierten Spend, bevor ein alter Versuch freigegeben wird.

## Admission und Antwortauswahl

Der Executor wählt den Adapter anhand des authentifizierten Jobprofils. Der alte Resolver darf mehrere v4-Stakes weiterhin nicht zu einem additiven Konto summieren. V5-Berechtigung basiert auf dem tatsächlichen aktuellen Konto und seinem neuen Gesamt-Birth; es gibt keine freigeschaltete Mischadmission über alte und neue Proofs.

Die erfolgreiche numerische API-Antwort wird wie bisher zufällig aus den erfolgreichen Quellen ausgewählt und vor Signierung dauerhaft gespeichert. Konkurrenz, Restart, Gebührenfehler und Reorg dürfen keine neue Auswahl auslösen. Receipt und Admission binden dasselbe Profil, Konto, Job und dieselbe Antwort. Ein nach einer Mengenänderung veraltetes Receipt darf nicht ungeprüft gegen den neuen Betrag verwendet werden.

Die Signersemantik trennt Profile, Operationen, Node und Job. Ein fachlicher Top-up ist keine DAA-Metadatenreparatur. Erlaubte First-birth-Reparaturen benötigen exakt dieselben finanziellen Outpoints und Beweisinhalte; nur die ausdrücklich zulässigen DAA-Felder dürfen sich ändern. Alte Varianten bleiben erhalten, und die Rückkehr zu einem alten DAA-Wert liefert die bereits gespeicherte alte Signatur.

## Scanner, Ergebnisse und Ressourcen

Die begrenzte Accepted-Chain-Discovery bleibt die einzige Quelle akzeptierter Reihenfolge. Job, Gate und Token erhalten den DAA des **akzeptierenden** Blockheaders; der Quellblock-DAA genügt nicht. Historische Discovery darf nicht einzelne Geschwister durch spätere Live-Abfragen aus einem anderen Branch ersetzen. Vor einer neuen Signatur werden aktuelle Live-Proofs dagegen weiterhin gemeinsam geprüft.

Neue Datensätze halten mindestens Profil, kanonischen Ursprung, aktuellen Head, Gesamtmenge, Birth und Accepting-Anchor. Reorgs rollen fachlichen Zustand und Cursor anhand desselben Journals zurück. Ein nicht rekonstruierbarer Head bleibt gesperrt statt einen Betrag aus Konfigurationssummen zu erraten.

Geschlossene Fifty-Jobs verbrauchen kein aktives Lifetime-Joblimit mehr. Nach dem vollständigen behaltenen Reorg-Fenster und ohne offene finanzielle Bindung verlässt ihr Arbeitsrecord den Hotbestand; ein komprimiertes indiziertes Archiv erhält das öffentliche Ergebnis. Ein akzeptierter neuer Fifty2-Anchor-Reclaim entfernt den lebenden Ausgang, aber nicht das historische Finalergebnis. `anchor_spent` bleibt selbst reorgfähig. Details, Budgets, Warnungen und Operatoraktionen stehen in `STORAGE-SCANNER-REVIEW.md`.

## Verbindliche Nachweise vor Freigabe

- 1 Atom, Dezimalgrenzen, mehrere Einzahlungen über 7.000/14.000 hinweg, partielle und vollständige Entnahme, exakte Mengenbilanz und Integerüberlauf.
- Vollständiger Altersneustart bei jeder Mengenänderung; einmalige tatsächliche DAA-Bindung; kein Neustart durch unveränderte Antworten; Auswirkungen auf ältere und neue Jobs.
- Echte gepinnte VM-/Konsensausführung beider Profile, Kreuzprofil-Abweisung, Token-Carrier unter 1 KAS und keine Abzüge vom gesperrten Tokenvermögen für Gebühren.
- Konto- und Jobkopfkonkurrenz, unbekannter Broadcast, Restart, Reorg und Rückkehr alter signierter Varianten; unveränderte API-Auswahl und keine doppelte Einzahlung.
- Legacy-Withdraw und alte Fifty-Jobs bleiben nutzbar. Neue Terminalreclaims behalten das öffentliche Ergebnis und lassen sich innerhalb des Journalfensters zurücknehmen.
- Mehr als 256 abgeschlossene Jobs, indizierte öffentliche Ergebnisabfragen, Reorg-Grenzen, unveränderte offene Outbox und sichtbare atomare Kapazitätsfehler.
- Installation und Update erhalten geschützte Wallet-Zugangsdaten, alle Reservierungen und die Signerhistorie. Keine Finanzoperation oder Migration wird durch dieses Dokument autorisiert.
