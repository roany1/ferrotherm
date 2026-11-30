# Editor STEP — stato rispetto alla specifica "STEP CAD Simplifier"

Stato alla versione 0.5.1. **Fatto** = funziona ed è provato (test automatici
e/o prova sull'assieme GCU di 305 pezzi). **Parziale** = c'è, con i limiti
indicati. **No** = non ancora implementato.

L'editor è dentro FerroTherm (Rust, egui, OpenCascade 7.x compilato in
WebAssembly), non un'applicazione Python/PySide6 separata come chiede la
sezione 16: il kernel geometrico è lo stesso (OCCT), la struttura modulare
è in `ferrotherm-io` (`fasteners.rs` riconoscimento e chirurgia del file
STEP, `holefill.rs` operazioni OCCT, `defeature.rs` riconoscimento dei
dettagli) e `ferrotherm-gui` (`step_editor.rs`).

## 2. Interfaccia

| Voce | Stato |
|---|---|
| Menu, toolbar, albero, vista 3D, pannello operazioni | Fatto (elenco pezzi piatto con assieme di appartenenza, non ad albero) |
| Pannello proprietà | Parziale: nel menu del tasto destro (nome, istanze, dimensioni, volume, assieme, tipo di minuteria, PCB) |
| Console / barra di avanzamento | Fatto (riga di stato, barra per pezzo, report dell'ultima operazione) |
| Cronologia | Parziale: Undo / Redo fino a 10 passi, senza elenco visibile |
| Tema chiaro / scuro | Fatto (segue il tema dell'applicazione) |
| Nessuna operazione distruttiva automatica | Fatto: tutto parte da un clic; il file originale non viene mai sovrascritto |
| Opzioni anche con tasto destro sui pezzi | Fatto |

## 3. Importazione

| Voce | Stato |
|---|---|
| STEP AP203 / AP214 / AP242, .stp | Fatto |
| BREP, IGES | No |
| Assiemi, nomi, colori, posizioni, unità | Fatto (conservati byte per byte nel file salvato) |
| Migliaia di componenti | Parziale: provato su 305 pezzi / 732 corpi / 340 000 triangoli |

## 4. Vista 3D

| Voce | Stato |
|---|---|
| Rotazione, panoramica, zoom, viste iso/alto/fronte/destra, adatta | Fatto (basso, retro, sinistra: no) |
| Vista esplosa, wireframe, trasparenza, piani di sezione | No |
| Assi | Fatto |
| Selezione singola e multipla di componenti | Fatto (clic, Ctrl+clic, elenco) |
| Selezione di facce e spigoli | No |
| Isola, nascondi, mostra | Fatto |
| Misure (distanze, diametri, angoli) | Parziale: dimensioni e volume del pezzo nel menu; misure libere no |
| Colori per selezionato / candidato / modificato | Fatto (+ protetto) |

## 5. Minuterie

| Voce | Stato |
|---|---|
| Viti, bulloni, dadi, rondelle, rivetti, spine, perni, grani, distanziali, inserti | Fatto (riconoscimento per nome in 5 lingue, norme ISO/DIN/UNI, filettature, forma, famiglia di codice) |
| Seeger, prigionieri come categorie a sé | No (finiscono in "pin"/"screw" se il nome li indica) |
| Filettature geometriche | No |
| Opzioni separate per tipo (checkbox) | Parziale: il tipo è mostrato e filtrabile per nome; non c'è una checkbox per tipo |
| Parole chiave manuali | Parziale: da riga di comando (`--remove`, `--keep`); nell'editor con il filtro e "Matching the filter" |
| Elenco con confidenza prima della rimozione | Fatto (scheda Fasteners; posizione = evidenziazione in 3D) |

## 6. Rimozione manuale

| Voce | Stato |
|---|---|
| Selezionato, identici, stesso gruppo, per nome, per dimensione, per volume, nascosti, conserva solo i selezionati (Inverti + Rimuovi) | Fatto |
| Per superficie, dentro una regione | No |
| Protect Component | Fatto |

## 7. Chiusura fori

| Voce | Stato |
|---|---|
| Fori delle viti / bulloni rimossi | Fatto (asse dentro la vite tolta, diametro compatibile) |
| Passanti, ciechi, svasati, lamati, cilindrici, conici | Fatto (riconosciuti come gruppi coassiali cilindro/cono/piano) |
| Filettati | Parziale: solo se esportati come superfici analitiche |
| Aperture irregolari | No |
| Entro un diametro, solo sui pezzi selezionati | Fatto |
| Mantieni ventilazione / proteggi fori | Parziale: le griglie restano aperte se i fori sono più grandi della soglia o il pezzo è protetto; nessuna protezione per singolo foro |
| Metodo | Rimozione delle facce ed estensione delle adiacenti (BRepAlgoAPI_Defeaturing); controllo: solido valido, ingombro non cresciuto, volume entro il limite; altrimenti il pezzo resta com'era |
| Profondità min/max, distanza di associazione | No |

## 8–9. Semplificazione

| Voce | Stato |
|---|---|
| Raccordi, smussi, piccoli rilievi (borchie), piccoli fori | Fatto |
| Scanalature, incisioni, scritte, nervature, piccole facce/spigoli | No |
| Unificazione facce complanari | Fatto (automatica dopo ogni operazione) |
| Riparazione superfici, gap | No |
| Filtri per volume, lunghezza caratteristica | Fatto; per superficie, spessore, % del volume e combinazioni AND/OR: no |
| Anteprima | No (c'è Undo) |
| PCB mai modificate | Fatto |
| Pezzi troppo lenti per OCCT | Fatto: lavoro in un processo separato, al massimo 90 s per pezzo, poi il pezzo resta com'era con il consiglio di usare il blocco |

## 10. Sostituzione con primitive

| Voce | Stato |
|---|---|
| Bounding box (nel sistema del pezzo) | Fatto |
| Parallelepipedo orientato, cilindro, sfera, equivalente per volume o superficie | No |

## 11. Preparazione simulazione

Conservazione di dissipatori, ventole, aperture: indiretta (si proteggono i
pezzi). Dominio fluido, cavità, interferenze, contatti, gap, unione e
separazione dei corpi: **no**. L'import in FerroTherm costruisce poi il
modello termico (materiali, PCB dallo stack-up, ventole).

## 12–15

| Voce | Stato |
|---|---|
| Preset (Light, Thermal, CFD…) | No (valori di default pensati per l'analisi termica) |
| Validate Geometry / rollback | Parziale: ogni modifica è verificata e rifiutata se non valida; nessun comando "Validate" / "Repair" separato |
| Confronto prima/dopo | Parziale: conteggi e volumi nel report dell'operazione; nessuna sovrapposizione grafica |
| Esportazione STEP | Fatto (stesso formato e schema dell'originale) |
| BREP, IGES, OBJ, report PDF/CSV/JSON | No (STL e report JSON da riga di comando: `ferrotherm fasteners --report`) |
| Salvataggio di progetto dell'editor | No |
