# Loopforge

<p align="center">
  <img src="assets/brand/loopforge.png" width="640" alt="Logo Loopforge con simbolo dell’infinito dal ciano all’arancio">
</p>

Loopforge è la base desktop Rust di una DAW con Scheduled Recording Slots. Il Milestone 5 aggiunge recupero dei progetti, diagnostica audio e uno stadio master condiviso. I callback CPAL trasferiscono i campioni in blocchi.

## Avvio

Con Rust e Cargo stabili:

```sh
cargo run
cargo check
cargo test
```

All'avvio trovi una traccia audio e un arrangiamento di 16 battute in 4/4. **+ Audio track** aggiunge una traccia. **Save** salva la sessione nella cartella indicata in **Folder** e **Open** carica una sessione esistente. La cartella iniziale è `Untitled.loopforge` sotto la directory di lavoro.

## Recupera un progetto

Quando sostituisce un manifest valido, **Save** conserva la versione precedente in `session.previous.json`. Il salvataggio prende un lock sulla cartella del progetto, sincronizza il nuovo manifest e lo pubblica con un'operazione atomica. Se il file principale è danneggiato, il salvataggio conserva la copia precedente già disponibile.

Indica la cartella in **Folder** e premi **Recover** per caricare la copia precedente come sessione da salvare. Puoi controllarla in timeline e poi premere **Save** per renderla la versione corrente. La copia precedente è un manifest con riferimenti agli stessi file sotto `media/`.

## Modifica la timeline

- Scegli tipo e durata, poi fai doppio clic su una corsia per creare uno slot. Puoi anche impostare traccia e battuta iniziale e premere **Add slot**.
- Seleziona uno slot con un clic o dal menu **Select slot**. Trascinalo per spostarlo nella stessa corsia o su un'altra traccia. Creazione e trascinamento agganciano la posizione al battito. Tieni premuto **Shift** per posizionare al tick.
- Per una destinazione precisa, scegli la traccia e il tick accanto a **To**, quindi premi **Move** o **Duplicate**. Senza una destinazione diversa, **Duplicate** posiziona la copia subito dopo lo slot originale. Con il focus su uno slot puoi usare anche **⌘/Ctrl+D** e **Delete**.
- Seleziona una take nella timeline e premi **⌘C** su macOS o **Ctrl+C** su Windows e Linux. Puoi copiarla anche dal pannello **Audio devices and takes**. Fai clic sulla corsia di destinazione e premi **⌘V** o **Ctrl+V** per creare uno slot di riproduzione in quel punto. Il nuovo slot usa il WAV originale e mantiene la take scelta anche dopo altre registrazioni sulla traccia.
- **Delete** rimuove lo slot dalla timeline e conserva il clip e il file WAV. Spostamenti e copie mantengono il riferimento al clip. Ferma il transport audio programmato prima di modificare gli slot.
- La forma d'onda dei clip viene letta dal WAV in background. Un clic sul righello sposta la testina, **Follow** segue la riproduzione e **Zoom** regola la scala orizzontale. **Loop** ripete la finestra impostata con **Loop start**, **Loop end** e **Set loop**.

## Metronomo

Attiva **Click** accanto al BPM e premi **Play**. Il metronomo segue la metrica e il loop e accentua il primo battito della battuta. Funziona anche in un progetto vuoto. Il click passa dal master verso l'uscita audio e la registrazione salva solo il segnale dell'ingresso. Puoi attivarlo e disattivarlo durante la riproduzione. Con **Record armed** e un target registrabile su una traccia armata, **Play** fa sentire una battuta di preconteggio secondo la metrica del progetto e mostra i battiti rimanenti. La registrazione programmata allinea il microfono all’uscita tramite i timestamp audio. Nei giri del loop resta il click normale.

## Registra e ascolta una take

1. Premi **Save** per creare la cartella del progetto. Le registrazioni vengono scritte in `media/`.
2. Apri **Audio devices and takes**. Seleziona input e output o mantieni i dispositivi predefiniti. **Input ch** sceglie il canale da registrare, numerato da 1. **Rate** e **Buffer** sostituiscono i valori del dispositivo quando abilitati. Se un click registrato dal microfono cade dopo la griglia, imposta **Recording offset** allo scarto misurato in millisecondi per anticipare le prossime take. Premi **Apply** per applicare le impostazioni.
3. Scegli una traccia dal selettore sopra la timeline e premi **Record take** in **Audio devices and takes**. Premi **Stop recording take** per finalizzare la take e aggiungerla ai clip del progetto. Salva il progetto per conservare il riferimento alla take alla prossima apertura.
4. Seleziona la take in **Audio devices and takes** e premi **Play take**. **Stop take** interrompe l'ascolto.

In **Audio devices and takes**, il controllo **Master** regola l'uscita della timeline e l'ascolto delle take, anche durante la riproduzione. Il meter indica il picco prima del clipping. Il gain è salvato nel progetto.

Su macOS consenti l'accesso al microfono quando richiesto. Su Linux il backend CPAL predefinito richiede le librerie di sviluppo ALSA per la compilazione.

La registrazione manuale acquisisce un canale per volta in WAV PCM float a 32 bit. L'ascolto riproduce una take per volta e adatta il sample rate a quello dell'uscita. L'anteprima carica al massimo 32 milioni di campioni complessivi, circa 11 minuti per un file mono a 48 kHz. L'ascolto manuale con **Play take** opera separatamente dal transport, dai controlli mixer e dagli slot.

## Registra e riproduci dalla timeline

1. Salva il progetto. Scegli una traccia e attiva **Arm**.
2. Crea un **Recording target** di una battuta alla battuta 2 e un **Playback slot** della stessa durata alla battuta 4, sulla stessa traccia.
3. A transport fermo, premi **Record** nella barra superiore. Quando il pulsante mostra **Record armed**, premi **Play**. Il motore registra quando raggiunge il target. Una take completa disarma automaticamente la traccia, diventa riproducibile anche dal target e viene assegnata a tutti i playback slot compatibili della traccia.
4. Premi **Stop**, poi **Save** per conservare i riferimenti ai WAV. Premi di nuovo **Record armed** a transport fermo per disattivare la registrazione e riascoltare l'arrangiamento con **Play**.

Le tracce armate possono registrare in contemporanea dal canale d'ingresso selezionato. Due slot sono compatibili quando appartengono alla stessa traccia e hanno la stessa durata in tick. L'ultima take completata sostituisce le assegnazioni di quel gruppo. Uno slot già in riproduzione termina la take con cui è partito. Gain, pan, mute e solo si applicano al mix della timeline. Gli slot e il mixer vengono acquisiti all'avvio dello scheduler. **Arm** riabilita la registrazione sul prossimo target raggiunto e la take precedente resta assegnata fino al completamento della nuova. Puoi riarmare durante la riproduzione. Se il run era partito senza ingresso, Loopforge riavvia l'audio dalla posizione corrente per aprirlo.

La pausa conserva il cursore e un'eventuale take in corso. Stop, seek e cambi di BPM o loop scartano le take parziali e conservano quelle completate. Un seek dentro un target salta quel target per il passaggio corrente. Un seek dentro uno slot playback prosegue dall'offset corrispondente. Senza target attivi o clip assegnati, il transport resta un'anteprima silenziosa.

Imposta **Loop start** e **Loop end** in formato battuta.battito.tick e premi **Set loop**. Puoi scrivere solo il numero della battuta. Per ripetere le battute 2–4 usa `2` come inizio e `5` come fine esclusiva. **Loop** commuta la ripetizione conservando questi valori nel progetto. Con il loop attivo, **Play** parte dall'inizio della finestra se la testina è fuori. Per essere registrato, un target deve rientrare per intero nella finestra. I clip che la attraversano riprendono dall'offset corrispondente al punto di ingresso.

## Effetti per traccia

1. Premi **FX** nella testata della traccia, poi **+ Add Effect**. Cerca per nome e usa i filtri di categoria e formato. **Rescan plugins** aggiorna il catalogo.
2. Fai clic sul nome di un effetto per aprirne i controlli. Trascina la maniglia per cambiare l’ordine oppure usa le frecce. Ogni effetto e l’intera catena hanno il proprio bypass.
3. Usa **Copy chain** e **Paste chain** tra tracce. Il menu **Factory presets** contiene dieci catene originali. Nel campo dei file indica un percorso JSON e usa **Export chain**, **Export selected effect** o **Import preset**. L’esportazione crea un file nuovo. **Save** salva la configurazione delle tracce nel progetto.
4. Per un plugin usa i parametri generici o **Open plugin editor**. Il pulsante apre l’editor VST3 o l’editor CLAP compatibile con il sistema. **Apply and close** acquisisce lo stato e i parametri dell’editor. Per un editor CLAP incorporato, chiudi la sua finestra per applicare le modifiche.

Gli insert vengono elaborati in ordine dopo la somma delle clip della singola traccia, prima di gain, pan, mute e solo. I WAV registrati dagli slot contengono il segnale di ingresso. Le clip mono vengono riprodotte su entrambi i canali della traccia e i WAV stereo conservano i due canali. **Play take** resta un’anteprima del materiale sorgente. Le modifiche entrano nel prossimo blocco da renderizzare. Le catene native usano un crossfade di 10 ms. Quando la catena contiene plugin esterni, il passaggio sfuma in 5 ms al segnale diretto e in 5 ms alla catena aggiornata, così il motore elabora una sola catena alla volta. I plugin invariati conservano l’istanza quando si riordinano o si modificano altri insert. I parametri dei plugin vengono inviati al blocco successivo. Il buffer di uscita già in coda aggiunge la normale latenza di ascolto. La sostituzione di una catena inizializza i nuovi processori e può interrompere le code lunghe di riverbero o delay.

### Plugin esterni

Il catalogo cerca nelle directory standard CLAP e VST3 dell’utente e del sistema. Per aggiungere directory CLAP usa `CLAP_PATH`. La scansione e ogni istanza esterna usano processi ausiliari. Il percorso salvato nel progetto serve a identificare il bundle. Il caricamento usa il catalogo installato e l’identificativo del plugin. Un effetto che manca, non si inizializza o supera la scadenza di rendering lascia passare il segnale e mostra un errore. Dopo una scansione puoi usare **Reload plugins** durante la riproduzione.

Il callback CPAL legge esclusivamente dalla coda già esistente. Il worker che prepara l’audio scambia blocchi fino a 128 frame con i processi esterni, con un limite per risposta e un budget per riempimento della coda. Il bridge supporta un bus di ingresso e uno di uscita mono o stereo a 32 bit. Sidechain e compensazione automatica della latenza del plugin sono fuori dal supporto corrente. I processi separati isolano i crash del plugin. I plugin installati vengono eseguiti con i permessi del processo utente.

[Clack](https://github.com/prokopyl/clack) e [clap-sys](https://github.com/prokopyl/clap-sys) sono disponibili sotto MIT o Apache-2.0. [vst3-host](https://github.com/HelgeSverre/rust-vst3-host) usa MIT e i [binding Rust VST3](https://github.com/coupler-rs/vst3-rs) sono disponibili sotto MIT o Apache-2.0. I pacchetti sono compatibili con GPL-3.0-or-later e Loopforge non distribuisce plugin esterni. Le licenze applicabili ai componenti distribuiti restano incluse nei rispettivi sorgenti.

Nel lockfile, `com-scrape-types`, `core-foundation`, `crossbeam-queue`, `winapi` e i relativi pacchetti GNU per Windows dichiarano MIT o Apache-2.0. I binding `objc2-cloud-kit`, `objc2-core-data`, `objc2-core-image`, `objc2-core-text` e `objc2-core-video` dichiarano Zlib, Apache-2.0 o MIT. `xcb` dichiara MIT. Su Linux il backend VST3 richiede XCB per le finestre native.

### Test degli effetti

Esegui `cargo check` e `cargo test -- --test-threads=1`. Il test del processo CLAP usa una fixture originale con gli [header CLAP](https://github.com/free-audio/clap) disponibili localmente. Su macOS:

```sh
cc -dynamiclib -I /path/to/clap/include tests/fixtures/loopforge_gain.c -o /tmp/loopforge_gain.clap
LOOPFORGE_TEST_CLAP=/tmp/loopforge_gain.clap cargo test --test fx_plugin -- --ignored
```

Su Linux usa `-shared -fPIC` al posto di `-dynamiclib`.

## Controllo MCP

Avvia la finestra con il server di controllo:

```sh
cargo run -- --control 8765
```

Un host MCP che supporta Streamable HTTP può usare direttamente `http://127.0.0.1:8765/mcp`. Per un host che usa stdio, configura l'eseguibile `loopforge` con gli argomenti `mcp connect 127.0.0.1:8765`. Il percorso dell'eseguibile va normalmente espresso in forma assoluta:

```json
{
  "mcpServers": {
    "loopforge": {
      "command": "/percorso/assoluto/loopforge",
      "args": ["mcp", "connect", "127.0.0.1:8765"]
    }
  }
}
```

Il bridge copia i messaggi JSON-RPC tra stdio e l'endpoint Loopforge. Il server supporta la negoziazione MCP, `ping`, la discovery e l'invocazione dei tool su Streamable HTTP con risposte JSON. La GUI riflette le modifiche remote e i tool leggono le modifiche locali.

| Tool | Operazioni |
| --- | --- |
| `project_status` | Stato del progetto, tracce, slot, BPM, metrica, sample rate e posizione del transport |
| `project_configure` | Nome del progetto, BPM e attivazione del loop |
| `loop_configure` | Lettura e modifica dell'inizio e della fine esclusiva del loop in tick |
| `metronome_configure` | Lettura e modifica del click del transport |
| `project_open` / `project_save` | Apertura e salvataggio di una cartella progetto |
| `project_check` / `project_recover` | Verifica dei due manifest e dei percorsi media, caricamento della copia precedente |
| `transport` | Play, pause, stop e seek in tick |
| `track_add` / `track_update` | Creazione traccia e modifica di nome, colore, gain, pan, mute, solo e arm |
| `slot_add` | Creazione per battute numerate da 1 o per tick esatti |
| `slot_move` | Spostamento di uno slot a un tick, anche su un'altra traccia |
| `slot_duplicate` | Duplicazione di uno slot con lo stesso riferimento al clip |
| `slot_delete` | Rimozione dello slot dalla timeline |
| `audio_devices` / `audio_status` | Elenco dispositivi, ID, configurazione, attività ed errori dello stream |
| `audio_master` / `audio_diagnostics` | Gain master, picco, frame elaborati, clipping, problemi di coda ed errori del backend |
| `audio_configure` | Imposta input, output, sample rate, frame per buffer, canale di acquisizione e compensazione delle take programmate (`recording_offset_ms`) |
| `audio_record_start` / `audio_record_stop` | Inizia una take su `track_id` e finalizza il WAV, restituendo `clip_id` |
| `audio_play` / `audio_stop` | Ascolta e interrompe una take fuori dal transport |
| `scheduler_configure` | Attiva o disattiva la registrazione programmata a transport fermo |
| `scheduler_status` | Legge posizione, frequenza, slot attivi ed errori dello scheduler |

Per esempio, `slot_add` con `{"track_id":1,"start_bar":5,"duration_bars":2,"kind":"recording_target"}` crea un target nelle battute 5 e 6. `project_open` richiede `discard_unsaved: true` per scartare modifiche in corso. `project_save` richiede `overwrite: true` per sostituire una sessione diversa già salvata.

Per posizioni precise, `slot_add` accetta `start_tick` e `duration_ticks` al posto di `start_bar` e `duration_bars`. Una semiminima vale 960 tick. Esempi di modifica:

| Tool | Argomenti |
| --- | --- |
| `slot_move` | `{"slot_id":3,"track_id":2,"start_tick":960}` |
| `slot_duplicate` | `{"slot_id":3,"start_tick":1920}` |
| `slot_delete` | `{"slot_id":3}` |

In `slot_move` e `slot_duplicate`, ometti `track_id` per usare la traccia di origine. Se ometti anche `start_tick` in `slot_duplicate`, la copia parte alla fine dell'originale.

Per attivare il click via MCP, chiama `metronome_configure` con `{"enabled":true}`. Ometti l'argomento per leggere lo stato.

Per impostare una finestra di loop via MCP, chiama `loop_configure` con `{"start_tick":3840,"end_tick":15360,"enabled":true}`. In 4/4 corrisponde alle battute 2–4. Chiama lo stesso tool senza argomenti per leggere la finestra corrente. Dopo una take, riabilita la traccia con `track_update` e `{"track_id":1,"armed":true}`.

Per controllare un salvataggio, chiama `project_check` con `{"folder":"Prova.loopforge"}`. Il risultato distingue manifest valido, assente o illeggibile e riporta i percorsi dei media indisponibili. Usa `project_recover` con lo stesso argomento per caricare la versione precedente, poi `project_save` per pubblicarla. Come per `project_open`, `discard_unsaved: true` autorizza lo scarto delle modifiche correnti.

Per abbassare il master, chiama `audio_master` con `{"gain_db":-6}`. `audio_diagnostics` restituisce il picco e i contatori cumulativi dall'avvio dell'app. Il picco torna a zero quando lo stream di uscita si ferma.

Per registrare via MCP, invoca `project_save` con `{"folder":"Prova.loopforge"}`, poi `audio_record_start` con `{"track_id":1}`. Invoca `audio_record_stop` per ottenere il `clip_id`, salva il progetto e passa l'ID ad `audio_play`. Per impostare l'hardware, usa gli ID restituiti da `audio_devices`. `audio_configure` sostituisce le impostazioni precedenti e usa i valori predefiniti per i campi omessi.

Per programmare una take via MCP, salva il progetto, arma la traccia con `track_update` e crea gli slot con `slot_add`. Invoca `scheduler_configure` con `{"recording_enabled":true}`, poi `transport` con `{"action":"play"}`. Leggi gli slot attivi con `scheduler_status` e le assegnazioni persistibili con `project_status`. Per programmare l'ascolto basta avviare il transport con un clip già assegnato a un playback slot. Usa `transport` con `{"action":"stop"}` prima di salvare.

Il listener usa loopback per impostazione iniziale. Per consentire un altro computer, imposta `LOOPFORGE_CONTROL_BIND` all'indirizzo IP di una specifica interfaccia del server e `LOOPFORGE_CONTROL_TOKEN` a un segreto di almeno 32 caratteri ASCII senza spazi. Passa lo stesso segreto al bridge tramite ambiente, o all'host HTTP tramite `Authorization: Bearer …`. Il trasporto integrato usa HTTP in chiaro e va usato su loopback, su una rete privata protetta o tramite un tunnel cifrato. Il bridge accetta indirizzi IP numerici e usa la forma `[IPv6]:PORT` per IPv6.

I tool di salvataggio e apertura accettano un solo nome di cartella sotto `LOOPFORGE_PROJECTS`, che deve esistere. Se la variabile manca, il server usa la directory di lavoro. I tool rifiutano i collegamenti simbolici nei percorsi di progetto che utilizzano. La GUI accetta anche percorsi locali assoluti. Apertura, salvataggio e accesso ai media via MCP richiedono un progetto all'interno della radice configurata.

## Architettura

- [transport](src/transport/mod.rs) converte posizioni musicali in frame con aritmetica intera. Una semiminima vale 960 tick. La conversione arrotonda al primo frame a partire dal confine musicale. La durata di uno slot deriva dalla differenza fra i suoi due confini convertiti.
- [timeline](src/timeline/mod.rs) definisce tracce, slot e riferimenti ai clip. Ogni slot appartiene a una traccia e ha un tipo, una posizione e una durata indipendenti. Gli stati operativi di registrazione e riproduzione ripartono da inattivo a ogni apertura.
- [project](src/project/mod.rs) valida il formato JSON versionato. Ogni cartella contiene `session.json` e `media/`. I salvataggi e i salvataggi con copia dei media serializzano le scritture sulla cartella e conservano un manifest precedente valido. I file audio vengono referenziati con percorsi relativi sotto `media/`.
- [session](src/session.rs) è lo stato applicativo usato dalla GUI e dai tool. Il transport di anteprima deriva i frame dal tempo monotono trascorso e conserva il resto della conversione fra aggiornamenti.
- [gui](src/gui/mod.rs) presenta l'arrangiamento e i controlli in eframe. [control](src/control/mod.rs) gestisce la rete su un thread dedicato e consegna le richieste al thread proprietario della sessione tramite un canale limitato. Tutte le modifiche alla sessione avvengono in sequenza sullo stesso thread.

- [audio](src/audio/mod.rs) possiede gli stream CPAL su un worker indipendente. Il callback di input deposita campioni in una coda rtrb preallocata. Il worker scrive e finalizza il WAV con hound. Il callback di output legge campioni già decodificati da Symphonia e converte la frequenza senza allocazioni, I/O o lock nel callback. Il motore scarta una take incompleta in caso di disconnessione o saturazione della coda e mostra l'errore.
- Le [forme d'onda](src/audio/waveform.rs) decodificano i WAV per blocchi e conservano un inviluppo min/max a risoluzione limitata. La GUI richiede la forma d'onda dei clip visibili su un worker separato e riusa il risultato per tutti gli slot che puntano allo stesso clip.

Lo [scheduler](src/audio/scheduler.rs) compila gli intervalli musicali in intervalli di frame semiaperti `[inizio, fine)`. Il worker conta i frame in acquisizione quando registra e alimenta un buffer di uscita consumato da CPAL. I callback scambiano solo campioni e indicatori atomici. Una take completata è subito disponibile in memoria, così uno slot adiacente può partire prima che il writer separato finisca di salvare il WAV. Il riferimento del progetto viene aggiornato dopo la pubblicazione del file.

Lo [stadio DSP master](src/audio/dsp.rs) riceve frame stereo da entrambi i percorsi di uscita. I processori possiedono il proprio stato di callback. I parametri arrivano tramite atomiche e il gain viene interpolato in circa 5 ms. Il meter pubblica una volta per callback. Le code rtrb pubblicano e consumano blocchi, mentre lo scheduler mantiene le transizioni al singolo frame. Il worker riusa i vettori dello stato degli slot e rileva arresti di progresso dei dispositivi. Le callback segnalano la causa del guasto con indicatori atomici, che il worker converte in messaggi.

L'ingresso e l'uscita dello scheduler usano la stessa frequenza nominale. L'accodamento d'uscita introduce latenza hardware e applicativa. La deriva fra clock di dispositivi distinti può esaurire o saturare la coda. In entrambi i casi il transport si ferma. Scheduler e anteprima usano buffer di take limitati. L'arrangiamento può precaricare fino a 32 milioni di campioni mono e programmare fino a 32 milioni di frame complessivi di registrazione armata per avvio.

## Identità visiva

Il [logo ufficiale](assets/brand/loopforge.png) è l'asset di riferimento per documentazione e interfaccia. La finestra presenta il marchio completo, mentre l'icona compatta usa il simbolo dell'infinito. Per i controlli e le etichette l'app usa [Oxanium Medium](https://github.com/sevmeyer/oxanium), distribuito con la [licenza SIL Open Font](assets/brand/Oxanium-OFL.txt). I contatori e il righello usano il monospace per mantenere allineate le cifre.

In interfaccia il grafite fa da sfondo, il ciano identifica riproduzione, testina e selezione, e l'arancio evidenzia i target di registrazione e gli avvisi.
