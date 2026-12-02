# Additives Pfand und Fifty2 — überprüfbare Arbeitsfassung

Basis: veröffentlichte Node 4 `4.0.0-preview.3`, Commit
`61768ffdd885df1b86c018df58ce422dd91226bc`. Dieser separate Ordner enthält die
Überarbeitung, keine veröffentlichte oder installierte Version.

Die Nutzerentscheidung ist umgesetzt: Jede positive SOLUNI504E-Einzahlung zählt
zum selben echten gesperrten Gesamtpfand. Volle 7.000 SOLUNI ergeben jeweils eine
Stimme. Jede Aufstockung und jede Teilentnahme setzt das Alter des gesamten
verbleibenden Pfands zurück. Vollentnahme beendet das Pfand. Entnahmen sind auch
unterhalb einer Stufe erlaubt und benötigen keine Belohnungsreife.

Die separaten Programme `contracts/stake-v5/` und `contracts/fifty-v2/` enthalten
kompilierte, gepinnte Artefakte. Die alten Programme bleiben getrennt. V5-CLI wird
bewusst mit `--stake-profile v5` gewählt. Fifty2-Manifeste tragen
`oracle-fifty-atomic/2`; der Builder wählt damit das passende gepinnte Programm.

- [Grenzen und Abläufe](GRENZEN-UND-ABLAEUFE.md): entfernte Einschränkungen, bewusst erhaltene Regeln und verbleibende Grenzen.
- [Prüfergebnis](PRUEFERGEBNIS.md): tatsächlich ausgeführte Nachweise und Grenzen der Prüfung.
- [StakeV5](contracts/stake-v5/README.md): Zustände, Aufstockung, Teil-/Vollentnahme, Ursprung und Carrier.
- [Fifty2](contracts/fifty-v2/README.md): Antworten, Belohnung, Abschluss und Anker-Rückholung.
- [Scannerprüfung](STORAGE-SCANNER-REVIEW.md): Arbeitsbestand, Archiv, Reorg und Kapazitätsverhalten.
- [Walletprüfung](WALLET-RECLAIM-REVIEW.md): Belege, Schlüsselgrenze und Wiederanlauf.

Die älteren Design- und Akzeptanzdateien dokumentieren die Entwurfsarbeit.
Varianten mit nur teilweise zurückgesetzter Reife sind verworfen; sie beschreiben
keine offene Nutzerentscheidung mehr. Die verbindliche Regel steht oben und in
den beiden neuen Vertrags-READMEs.
