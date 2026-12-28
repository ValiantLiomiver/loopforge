# Loopforge

<p align="center">
  <img src="assets/brand/loopforge.png" width="640" alt="Logo Loopforge con simbolo dell’infinito dal ciano all’arancio">
</p>

Loopforge è la base desktop Rust di una DAW con Scheduled Recording Slots. Il Milestone 1 comprende un transport silenzioso, il modello dell'arrangiamento, il salvataggio dei progetti e il controllo MCP della sessione attiva.

## Avvio

Con Rust e Cargo stabili:

```sh
cargo run
cargo check
cargo test
```

All'avvio trovi una traccia audio e un arrangiamento di 16 battute in 4/4. **+ Audio track** aggiunge una traccia. Per aggiungere uno slot, scegli traccia, tipo, battuta iniziale e durata, quindi premi **Add slot**. Un clic su una corsia imposta traccia e battuta iniziale nel modulo. Un clic sul righello sposta la testina. **Loop** ripete l'intero arrangiamento. Puoi regolare nome, colore, gain, pan, mute, solo e arm per ciascuna traccia.

**Save** salva la sessione nella cartella indicata in **Folder**. **Open** carica la sessione da una cartella esistente. Per impostazione iniziale la cartella è `Untitled.loopforge` sotto la directory di lavoro.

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
| `project_configure` | Nome del progetto, BPM e loop |
| `project_open` / `project_save` | Apertura e salvataggio di una cartella progetto |
| `transport` | Play, pause, stop e seek in tick |
| `track_add` / `track_update` | Creazione traccia e modifica di nome, colore, gain, pan, mute, solo e arm |
| `slot_add` | Creazione di recording target, playback slot o empty slot usando battute numerate da 1 |

Per esempio, `slot_add` con `{"track_id":1,"start_bar":5,"duration_bars":2,"kind":"recording_target"}` crea un target nelle battute 5 e 6. `project_open` richiede `discard_unsaved: true` per scartare modifiche in corso. `project_save` richiede `overwrite: true` per sostituire una sessione diversa già salvata.

Il listener usa loopback per impostazione iniziale. Per consentire un altro computer, imposta `LOOPFORGE_CONTROL_BIND` all'indirizzo IP di una specifica interfaccia del server e `LOOPFORGE_CONTROL_TOKEN` a un segreto di almeno 32 caratteri ASCII senza spazi. Passa lo stesso segreto al bridge tramite ambiente, o all'host HTTP tramite `Authorization: Bearer …`. Il trasporto integrato usa HTTP in chiaro e va usato su loopback, su una rete privata protetta o tramite un tunnel cifrato. Il bridge accetta indirizzi IP numerici e usa la forma `[IPv6]:PORT` per IPv6.

I tool di salvataggio e apertura accettano un solo nome di cartella sotto `LOOPFORGE_PROJECTS`, che deve esistere. Se la variabile manca, il server usa la directory di lavoro. I tool rifiutano i collegamenti simbolici nei percorsi di progetto che utilizzano. La GUI accetta anche percorsi locali assoluti.

## Architettura

- [transport](src/transport/mod.rs) converte posizioni musicali in frame con aritmetica intera. Una semiminima vale 960 tick. La conversione arrotonda al primo frame a partire dal confine musicale. La durata di uno slot deriva dalla differenza fra i suoi due confini convertiti.
- [timeline](src/timeline/mod.rs) definisce tracce, slot e riferimenti ai clip. Ogni slot appartiene a una traccia e ha un tipo, una posizione e una durata indipendenti. Gli stati operativi di registrazione e riproduzione ripartono da inattivo a ogni apertura.
- [project](src/project/mod.rs) valida il formato JSON versionato. Ogni cartella contiene `session.json` e `media/`. I salvataggi scrivono un file temporaneo prima di pubblicare il nuovo manifest. I file audio vengono referenziati con percorsi relativi sotto `media/`.
- [session](src/session.rs) è lo stato applicativo usato dalla GUI e dai tool. Il transport di anteprima deriva i frame dal tempo monotono trascorso e conserva il resto della conversione fra aggiornamenti.
- [gui](src/gui/mod.rs) presenta l'arrangiamento e i controlli in eframe. [control](src/control/mod.rs) gestisce la rete su un thread dedicato e consegna le richieste al thread proprietario della sessione tramite un canale limitato. Tutte le modifiche alla sessione avvengono in sequenza sullo stesso thread.

Il backend CPAL e la gestione dei buffer e dei dispositivi sono previsti per il Milestone 2. rtrb permetterà il passaggio di comandi e buffer preallocati fra controllo e callback. I/O su disco, codifica WAV e decodifica Symphonia saranno eseguiti fuori dal callback. Le comunicazioni fra worker non real-time potranno usare Crossbeam dove serve. La GUI segnala **Audio offline** e **Record** resta disattivato. Gli slot mostrano tipo e nome dell'eventuale clip. Forme d'onda, spostamento, duplicazione e rimozione degli slot appartengono ai milestone successivi.

Per il Milestone 3, lo scheduler dovrà consumare il contatore di frame del backend audio e rispettare intervalli semiaperti `[inizio, fine)`. Il piano è avviare la registrazione sul confine iniziale attraversato durante il play, anche per più tracce nello stesso frame. Un seek oltre il confine iniziale salterà la registrazione per quel passaggio. Stop, seek e cambio di tempo interromperanno eventuali take parziali. La pausa congelerà il cursore. Ogni giro di loop potrà riattivare lo stesso target una volta. Una take completata sarà assegnata agli slot playback compatibili per durata sulla stessa traccia.

## Identità visiva

Il [logo ufficiale](assets/brand/loopforge.png) è l'asset di riferimento per documentazione e interfaccia. La finestra presenta il marchio completo, mentre l'icona compatta usa il simbolo dell'infinito. Per i controlli e le etichette l'app usa [Oxanium Medium](https://github.com/sevmeyer/oxanium), distribuito con la [licenza SIL Open Font](assets/brand/Oxanium-OFL.txt). I contatori e il righello usano il monospace per mantenere allineate le cifre.

In interfaccia il grafite fa da sfondo, il ciano identifica riproduzione, testina e selezione, e l'arancio evidenzia i target di registrazione e gli avvisi.
