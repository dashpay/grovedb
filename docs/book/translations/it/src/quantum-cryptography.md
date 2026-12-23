# Crittografia Quantistica — Analisi delle Minacce Post-Quantistiche

Questo capitolo analizza come i computer quantistici influenzerebbero le primitive
crittografiche utilizzate in GroveDB e nei protocolli di transazioni schermate
costruiti sopra di esso (Orchard, Dash Platform). Copre quali componenti sono
vulnerabili, quali sono sicuri, cosa significa "raccogliere ora, decifrare dopo"
per i dati archiviati, e quali strategie di mitigazione esistono — inclusi i design
KEM ibridi.

## Due Algoritmi Quantistici Rilevanti

Solo due algoritmi quantistici sono rilevanti per la crittografia nella pratica:

**L'algoritmo di Shor** risolve il problema del logaritmo discreto (e la
fattorizzazione di interi) in tempo polinomiale. Per una curva ellittica a 255 bit
come Pallas, questo richiede circa 510 qubit logici — ma con l'overhead della
correzione degli errori, il requisito reale è circa 4 milioni di qubit fisici.
L'algoritmo di Shor **rompe completamente** tutta la crittografia a curve
ellittiche indipendentemente dalla dimensione della chiave.

**L'algoritmo di Grover** fornisce un'accelerazione quadratica per la ricerca a
forza bruta. Una chiave simmetrica a 256 bit diventa effettivamente 128 bit.
Tuttavia, la profondità del circuito per l'algoritmo di Grover su uno spazio di
chiavi a 128 bit è ancora 2^64 operazioni quantistiche — molti crittografi ritengono
che questo non sarà mai pratico su hardware reale a causa dei limiti di decoerenza.
L'algoritmo di Grover riduce i margini di sicurezza ma non rompe la crittografia
simmetrica ben parametrizzata.

| Algoritmo | Obiettivi | Accelerazione | Impatto pratico |
|-----------|-----------|---------------|-----------------|
| **Shor** | Logaritmo discreto ECC, fattorizzazione RSA | Tempo polinomiale (accelerazione esponenziale rispetto al classico) | **Rottura totale** di ECC |
| **Grover** | Ricerca chiavi simmetriche, preimmagine hash | Quadratica (dimezza i bit della chiave) | 256-bit → 128-bit (ancora sicuro) |

## Primitive Crittografiche di GroveDB

GroveDB e il protocollo schermato basato su Orchard utilizzano un mix di primitive a
curve ellittiche e primitive simmetriche/basate su hash. La tabella seguente classifica
ogni primitiva in base alla sua vulnerabilità quantistica:

### Vulnerabile al Quantistico (algoritmo di Shor — 0 bit post-quantistici)

| Primitiva | Dove è usata | Cosa si rompe |
|-----------|-------------|--------------|
| **Pallas ECDLP** | Impegni di nota (cmx), chiavi effimere (epk/esk), chiavi di visualizzazione (ivk), chiavi di pagamento (pk_d), derivazione dei nullifier | Recuperare qualsiasi chiave privata dalla sua controparte pubblica |
| **Accordo di chiavi ECDH** (Pallas) | Derivazione di chiavi di cifratura simmetriche per testi cifrati delle note | Recuperare la chiave di visualizzazione in entrata da un indirizzo noto → decifrare ogni nota inviata a quell'account |
| **Hash Sinsemilla** | Percorsi Merkle del CommitmentTree, hashing all'interno del circuito | La resistenza alle collisioni dipende da ECDLP; si degrada quando Pallas viene rotto |
| **Halo 2 IPA** | Sistema di prove ZK (impegno polinomiale sulle curve Pasta) | Falsificare prove per dichiarazioni false (contraffazione, spese non autorizzate) |
| **Impegni di Pedersen** | Impegni di valore (cv_net) che nascondono gli importi delle transazioni | Aprire un impegno a un valore diverso (falsificare prove di bilancio). Gli importi restano nascosti: l'impegno è perfettamente occultante |

### Sicuro contro il Quantistico (algoritmo di Grover — 128+ bit post-quantistici)

| Primitiva | Dove è usata | Sicurezza post-quantistica |
|-----------|-------------|---------------------------|
| **Blake3** | Hash dei nodi degli alberi Merk, nodi MMR, radici di stato di BulkAppendTree, prefissi dei percorsi dei sottoalberi | 128-bit preimmagine, 128-bit seconda preimmagine |
| **BLAKE2b-256** | KDF per derivazione di chiavi simmetriche, chiave di cifratura in uscita, PRF^expand | 128-bit preimmagine |
| **ChaCha20-Poly1305** | Cifra enc_ciphertext e out_ciphertext (chiavi a 256 bit) | 128-bit ricerca chiave (sicuro, ma il percorso di derivazione della chiave tramite ECDH non lo è) |
| **PRF^expand** (BLAKE2b-512) | Deriva esk, rcm, psi da rseed | 128-bit sicurezza PRF |

### Infrastruttura di GroveDB: Ritenuta Sicura contro il Quantistico sotto le Assunzioni Attuali

Tutte le strutture dati proprie di GroveDB si basano esclusivamente sull'hashing Blake3,
ritenuto resistente al quantistico sotto le attuali assunzioni crittografiche:

- **Alberi AVL Merk** — hash dei nodi, combined_value_hash, propagazione dell'hash figlio
- **Alberi MMR** — hash dei nodi interni, calcolo dei picchi, derivazione della radice
- **BulkAppendTree** — catene di hash del buffer, radici Merkle dense, MMR delle epoche
- **Radice di stato del CommitmentTree** — `blake3("ct_state" || sinsemilla_root || bulk_state_root)`
- **Prefissi dei percorsi dei sottoalberi** — hashing Blake3 dei segmenti di percorso
- **Prove V1** — catene di autenticazione attraverso la gerarchia Merk

**Nessuna modifica necessaria in base agli attacchi noti.** Le prove degli alberi Merk
di GroveDB, i controlli di coerenza MMR, le radici delle epoche di BulkAppendTree e
tutte le catene di autenticazione delle prove V1 sono ritenute sicure contro i computer
quantistici. L'infrastruttura basata su hash è la parte più solida del sistema
post-quantistico, anche se le valutazioni potrebbero evolversi con nuove tecniche
crittanalitiche.

## Minacce Retroattive vs. in Tempo Reale

Questa distinzione è fondamentale per stabilire le priorità su cosa correggere e quando.

**Le minacce retroattive** compromettono dati già archiviati. Un avversario registra
i dati oggi e li decifra quando i computer quantistici saranno disponibili. Queste
minacce **non possono essere mitigate a posteriori** — una volta che i dati sono sulla
blockchain, non possono essere ri-cifrati o ritirati.

**Le minacce in tempo reale** influenzano solo le transazioni create in futuro. Un
avversario con un computer quantistico potrebbe falsificare firme o prove, ma solo
per nuove transazioni. Le vecchie transazioni sono già state validate e confermate
dalla rete.

| Minaccia | Tipo | Cosa viene esposto | Urgenza |
|----------|------|--------------------|---------|
| **Decifratura delle note** (enc_ciphertext) | **Retroattiva** | Ogni nota inviata a un account di cui l'avversario conosce uno degli indirizzi: quale indirizzo, importo, memo, rseed | **Alta** — archiviato permanentemente |
| Impegni di valore (cv_net) | Non retroattiva | Nulla. L'impegno è perfettamente occultante, quindi gli importi restano nascosti; si rompe solo il suo vincolo (vedi falsificazione della firma di vincolo) | Nessuna |
| Dati di recupero del mittente (out_ciphertext) | Non retroattiva | Nulla finché la chiave di visualizzazione in uscita resta segreta: la sua chiave è un PRF BLAKE2b di `ovk`, non un accordo di chiavi | Nessuna |
| Falsificazione dell'autorizzazione di spesa | Tempo reale | Potrebbe falsificare nuove firme di spesa | Bassa — aggiornare prima dell'arrivo del CQ |
| Falsificazione di prove Halo 2 | Tempo reale | Potrebbe falsificare nuove prove (contraffazione) | Bassa — aggiornare prima dell'arrivo del CQ |
| Collisione di Sinsemilla | Tempo reale | Potrebbe falsificare nuovi percorsi Merkle | Bassa — sussunta dalla falsificazione di prove |
| Falsificazione della firma di vincolo | Tempo reale | Potrebbe falsificare nuove prove di bilancio | Bassa — aggiornare prima dell'arrivo del CQ |

### Cosa Viene Rivelato Esattamente?

**Se la cifratura delle note viene rotta** (la minaccia HNDL principale):

L'attacco parte da un indirizzo di pagamento, non dalla catena. Un indirizzo è
`(d, pk_d)` con `pk_d = [ivk] * g_d` e `g_d = DiversifyHash(d)`. Un avversario
quantistico che possiede un indirizzo di un account risolve quell'equazione per la
chiave di visualizzazione in entrata `ivk` con l'algoritmo di Shor. Con `ivk` fa ciò
che fa il portafoglio del proprietario: per ogni nota archiviata calcola
`[ivk] * epk`, deriva la chiave simmetrica e prova a decifrare `enc_ciphertext`. Si
apre ogni nota inviata a **qualsiasi** indirizzo di quell'account, perché tutti gli
indirizzi diversificati di un account condividono un unico `ivk`. Questo rivela il
testo in chiaro completo della nota:

| Campo | Dimensione | Cosa rivela |
|-------|-----------|------------|
| version | 1 byte | Versione del protocollo (non sensibile) |
| diversifier | 11 bytes | Quale degli indirizzi dell'account è stato pagato |
| value | 8 bytes | Importo esatto della transazione |
| rseed | 32 bytes | La casualità della nota (`esk`, `rcm`, `psi`) |
| memo | 36 bytes (DashMemo) | Dati applicativi, potenzialmente identificativi |

Senza un indirizzo dell'account del destinatario il record archiviato non dà
all'avversario nulla da risolvere: `epk = [esk] * g_d` ha due incognite, perché né
`g_d` né `pk_d` vengono archiviati, e l'impegno di nota li nasconde entrambi.

L'esposizione è quindi per account, e dipende da chi conosce uno degli indirizzi
dell'account:

- **Un indirizzo pubblicato**, come l'indirizzo schermato di un profilo pubblico.
  Chiunque può eseguire l'attacco contro quell'account.
- **Un indirizzo dato a una controparte**: un exchange, un esercente, un contatto.
  Quella controparte, e chiunque a cui abbia passato l'indirizzo, può eseguirlo.
- **Un indirizzo che ha viaggiato sotto un accordo di chiavi classico**, come un
  indirizzo dentro un messaggio cifrato con uno scambio di chiavi a curva ellittica.
  Lo stesso avversario rompe prima quell'accordo di chiavi e legge l'indirizzo.

Per un account di questo tipo l'avversario apprende ogni pagamento in entrata: il
suo importo, il suo memo e l'indirizzo a cui è stato inviato. Da questo soltanto non
apprende quando una nota viene spesa. Il nullifier di una nota dipende anche dalla
chiave di derivazione dei nullifier `nk`, che non può essere recuperata da un
indirizzo né da `ivk`. (Il resto che un portafoglio invia a un indirizzo sotto lo
stesso `ivk` è esposto come qualsiasi altra nota in entrata, e contrassegna la
transazione che lo ha prodotto come propria dell'account.)

**Gli impegni di valore non sono una minaccia retroattiva.**

`cv_net = [v]*V + [rcv]*R` è un impegno di Pedersen con un `rcv` casuale nuovo. È
perfettamente occultante: per ogni importo candidato esiste un `rcv` che dà lo stesso
punto, quindi risolvere logaritmi discreti produce un'equazione in due incognite e
non dice all'avversario nulla su `v`. Ciò che l'algoritmo di Shor rompe è il
**vincolo** dell'impegno: l'avversario può aprire un impegno a un altro importo, che
è la falsificazione di bilancio in tempo reale elencata sopra.

**Neanche i dati di recupero del mittente sono una minaccia retroattiva.**

`out_ciphertext` è cifrato con una chiave derivata tramite BLAKE2b dalla chiave di
visualizzazione in uscita del mittente `ovk`, dall'impegno di valore, dall'impegno di
nota e da `epk`. Non è coinvolto alcun accordo di chiavi, e `ovk` non ha una
controparte pubblica, quindi l'algoritmo di Shor non ha nulla da attaccare. Si apre
solo per chi possiede `ovk`.

## L'Attacco "Raccogli Ora, Decifra Dopo"

Questa è la minaccia quantistica più urgente e pratica.

**Modello di attacco:** Un avversario statale (o qualsiasi parte con sufficiente
capacità di archiviazione) registra tutti i dati delle transazioni schermate on-chain
oggi. Questi dati sono pubblicamente disponibili sulla blockchain e sono immutabili.
L'avversario raccoglie anche gli indirizzi di pagamento ovunque compaiano. Attende un
computer quantistico crittograficamente rilevante (CRQC), poi, per ogni account di
cui possiede un indirizzo:

```text
Passo 1: Prendere un indirizzo di pagamento dell'account, (d, pk_d): pubblicato,
         ricevuto come controparte, o letto da un messaggio cifrato classicamente.

Passo 2: Risolvere l'ECDLP su Pallas tramite l'algoritmo di Shor:
         pk_d = [ivk] * g_d,  g_d = DiversifyHash(d)  →  recuperare ivk

Passo 3: Leggere ogni record archiviato dal BulkAppendTree del CommitmentTree:
         cmx (32) || rho (32) || cv_net (32) || epk (32) || enc_ciphertext (104) || out_ciphertext (80)

Passo 4: Calcolare il segreto condiviso come farebbe il portafoglio del destinatario:
         shared_secret = [ivk] * epk

Passo 5: Derivare la chiave simmetrica (BLAKE2b è sicuro quantisticamente, ma l'input è compromesso):
         K_enc = BLAKE2b-256("Zcash_OrchardKDF", shared_secret || epk)

Passo 6: Provare a decifrare enc_ciphertext usando ChaCha20-Poly1305. Si apre per
         ogni nota inviata a qualsiasi indirizzo dell'account:
         → version || diversifier || value || rseed || memo
```

Basta un'esecuzione di Shor per account. I passi da 3 a 6 sono l'ordinaria
decifratura di prova che esegue un portafoglio, e non richiedono un computer
quantistico.

**Punto chiave:** La cifratura simmetrica (ChaCha20-Poly1305) è perfettamente sicura
contro il quantistico. La vulnerabilità risiede interamente nel **percorso di
derivazione della chiave** — la chiave simmetrica è derivata da un segreto condiviso
ECDH, e l'ECDH è rotto dall'algoritmo di Shor. L'attaccante non rompe la cifratura;
recupera la chiave.

**Retroattività:** Questo attacco è **completamente retroattivo**. Ogni nota già
archiviata per un account diventa leggibile una volta che esiste un CRQC e il suo
operatore conosce uno degli indirizzi dell'account, compreso un indirizzo che diventa
noto solo in seguito. I dati non possono essere ri-cifrati o protetti a posteriori.
Ecco perché deve essere affrontato prima che i dati vengano archiviati, non dopo.

## Mitigazione: KEM Ibrido (ML-KEM + ECDH)

La difesa contro l'HNDL consiste nel derivare la chiave di cifratura simmetrica da
**due meccanismi indipendenti di accordo di chiavi**, in modo che romperne solo uno
sia insufficiente. Questo si chiama KEM ibrido.

### ML-KEM-768 (CRYSTALS-Kyber)

ML-KEM è il meccanismo di incapsulamento di chiavi post-quantistico standardizzato
dal NIST (FIPS 203, agosto 2024) basato sul problema Module Learning With Errors
(MLWE).

| Parametro | ML-KEM-512 | ML-KEM-768 | ML-KEM-1024 |
|-----------|-----------|-----------|------------|
| Chiave pubblica (ek) | 800 bytes | **1,184 bytes** | 1,568 bytes |
| Testo cifrato (ct) | 768 bytes | **1,088 bytes** | 1,568 bytes |
| Segreto condiviso | 32 bytes | 32 bytes | 32 bytes |
| Categoria NIST | 1 (128-bit) | **3 (192-bit)** | 5 (256-bit) |

**ML-KEM-768** è la scelta raccomandata — è il set di parametri utilizzato da X-Wing,
PQXDH di Signal e lo scambio di chiavi ibrido TLS di Chrome/Firefox. La Categoria 3
fornisce un margine confortevole contro futuri avanzamenti nella crittoanalisi dei
reticoli.

### Come Funziona lo Schema Ibrido

**Flusso attuale (vulnerabile):**

```text
Mittente:
  esk = PRF(rseed, rho)                    // deterministico dalla nota
  epk = [esk] * g_d                         // punto della curva Pallas
  shared_secret = [esk] * pk_d              // ECDH (rotto da Shor)
  K_enc = BLAKE2b("Zcash_OrchardKDF", shared_secret || epk)
  enc_ciphertext = ChaCha20(K_enc, note_plaintext)
```

**Flusso ibrido (resistente al quantistico):**

```text
Mittente:
  esk = PRF(rseed, rho)                    // invariato
  epk = [esk] * g_d                         // invariato
  ss_ecdh = [esk] * pk_d                    // stesso ECDH

  (ct_pq, ss_pq) = ML-KEM-768.Encaps(ek_pq)  // NUOVO: KEM basato su reticoli
                                                // ek_pq dall'indirizzo del destinatario

  K_enc = BLAKE2b(                          // MODIFICATO: combina entrambi i segreti
      "DashPlatform_HybridKDF",
      ss_ecdh || ss_pq || ct_pq || epk
  )

  enc_ciphertext = ChaCha20(K_enc, note_plaintext)  // invariato
```

**Decifratura del destinatario:**

```text
Destinatario:
  ss_ecdh = [ivk] * epk                    // stesso ECDH (usando la chiave di visualizzazione in entrata)
  ss_pq = ML-KEM-768.Decaps(dk_pq, ct_pq)  // NUOVO: decapsulamento KEM
  K_enc = BLAKE2b("DashPlatform_HybridKDF", ss_ecdh || ss_pq || ct_pq || epk)
  note_plaintext = ChaCha20.Decrypt(K_enc, enc_ciphertext)
```

### Garanzia di Sicurezza

Il KEM combinato è sicuro IND-CCA2 se **uno qualsiasi** dei KEM componenti è sicuro.
Questo è formalmente dimostrato da [Giacon, Heuer e Poettering (2018)](https://eprint.iacr.org/2018/024)
per i combinatori di KEM che usano un PRF (BLAKE2b si qualifica), e indipendentemente
dalla [prova di sicurezza di X-Wing](https://eprint.iacr.org/2024/039).

| Scenario | ECDH | ML-KEM | Chiave combinata | Stato |
|----------|------|--------|-----------------|-------|
| Mondo classico | Sicuro | Sicuro | **Sicuro** | Entrambi intatti |
| Il quantistico rompe ECC | **Rotto** | Sicuro | **Sicuro** | ML-KEM protegge |
| Avanzamenti sui reticoli rompono ML-KEM | Sicuro | **Rotto** | **Sicuro** | ECDH protegge (come oggi) |
| Entrambi rotti | Rotto | Rotto | **Rotto** | Richiede due scoperte simultanee |

Per l'attacco descritto in precedenza questo significa che recuperare `ivk` da un
indirizzo non apre più nulla: `K_enc` richiede anche `ss_pq`, e questo richiede la
chiave di decapsulamento. Consegnare o pubblicare un indirizzo smette di essere un
rischio retroattivo per il contenuto delle note create con lo schema ibrido.

Rimane un'esposizione, e riguarda quando le note sono state inviate, non cosa
contengono. Un indirizzo creato per una sola controparte permette a chiunque lo
ottenga, in qualsiasi momento successivo, di calcolarne i tag e vedere quali note
archiviate gli sono state inviate (vedi
[Indirizzi, Collegabilità e Rilevamento delle Note](#addresses-linkability-and-note-detection)).
Un indirizzo pubblicato non ha questa esposizione.

Le note archiviate prima dello schema ibrido restano esposte come lo erano.

### Impatto sulla Dimensione

Il KEM ibrido aggiunge il testo cifrato ML-KEM-768 (1,088 bytes) a ogni nota
archiviata e espande il testo cifrato in uscita per includere il segreto condiviso
ML-KEM per il recupero del mittente. Un tag di rilevamento di 16 byte, spiegato in
[Indirizzi, Collegabilità e Rilevamento delle Note](#addresses-linkability-and-note-detection),
completa il record:

**Record archiviato per nota:**

```text
┌──────────────────────────────────────────────────────────────────┐
│  Attuale (312 bytes)         Ibrido (1,448 bytes)                │
│                                                                  │
│  cmx:             32         cmx:              32                │
│  rho:             32         rho:              32                │
│  cv_net:          32         cv_net:           32                │
│  epk:             32         epk:              32                │
│  enc_ciphertext: 104         ct_pq:         1,088  ← NUOVO       │
│  out_ciphertext:  80         tag:              16  ← NUOVO       │
│                              enc_ciphertext:  104                │
│                              out_ciphertext:  112  ← +32         │
│  ─────────────────           ──────────────────────              │
│  Total:          312         Total:          1,448  (4.6x)       │
└──────────────────────────────────────────────────────────────────┘
```

**Archiviazione su scala:**

| Note | Attuale (312 B) | Ibrido (1,448 B) | Delta |
|------|----------------|------------------|-------|
| 100,000 | 29.8 MB | 138 MB | +108 MB |
| 1,000,000 | 298 MB | 1.35 GB | +1.06 GB |
| 10,000,000 | 2.91 GB | 13.5 GB | +10.6 GB |

**Dimensione dell'indirizzo:**

```text
Attuale: diversifier (11) + pk_d (32) = 43 bytes
Ibrido:  diversifier (11) + pk_d (32) + ek_pq (1,184) = 1,227 bytes
```

La chiave pubblica ML-KEM di 1,184 byte deve essere inclusa nell'indirizzo affinché
i mittenti possano eseguire l'incapsulamento. Con circa 1,960 caratteri Bech32m, è
grande ma rientra ancora in un codice QR (massimo ~2,953 caratteri alfanumerici).
L'indirizzo indica anche se è un indirizzo pubblicato o di controparte, il che
determina come il mittente compila il tag.

### Gestione delle Chiavi

Ogni coppia di chiavi ML-KEM è derivata deterministicamente dalla chiave di spesa,
attraverso un'unica radice. Un account ha più di una coppia di chiavi; la sezione
successiva spiega perché.

```text
SpendingKey (sk) [32 bytes]
  |
  +-> ... (tutta la derivazione di chiavi Orchard esistente invariata)
  |
  +-> kem_root = PRF^expand(sk, [T_KEM])[0..32]
        |
        +-> chiave dell'account:     d || z = PRF^expand(kem_root, [0x00])
        +-> chiave di controparte:   d || z = PRF^expand(kem_root, [0x01] || context)
              |
              +-> (ek_pq, dk_pq) = ML-KEM-768.KeyGen(d, z)
                    ek_pq: 1,184 bytes (pubblica, inclusa nell'indirizzo)
                    dk_pq: 2,400 bytes (privata, ricostruita da d || z quando serve)
```

`PRF^expand` restituisce 64 byte, che sono esattamente il seed `d || z` richiesto
dalla generazione di chiavi di FIPS 203. `context` è un valore di 32 byte che
identifica una relazione con una controparte. Lo sceglie l'applicazione, e deve
essere qualcosa che un portafoglio ripristinato possa ricalcolare da dati che è
ancora in grado di leggere.

`T_KEM` è un byte di dominio non ancora assegnato. Deve essere uno che `PRF^expand`
non usa già. Una versione precedente di questo capitolo mostrava `0x09` e `0x0A`;
`0x09` è già occupato, deriva `psi` da `rseed`.

**Nessuna modifica ai backup necessaria.** La frase seed di 24 parole esistente copre
ogni chiave ML-KEM perché sono tutte derivate deterministicamente dalla chiave di
spesa. Il recupero del portafoglio funziona come prima, a condizione che ogni
`context` possa essere ricalcolato.

**Chiavi di visualizzazione.** Un dispositivo che si limita a osservare i pagamenti
ha bisogno di `kem_root`, 32 byte, accanto alla chiave di visualizzazione in entrata.
Da `kem_root` il dispositivo ricostruisce la chiave di decapsulamento dell'account.
Per una chiave di controparte ha bisogno anche del `context` di quella controparte:
o può leggere i dati da cui il portafoglio calcola `context`, o il portafoglio gli
consegna i context. Senza un `context` il dispositivo non può derivare la chiave né
i tag di quella controparte, e non vede quei pagamenti.

### Indirizzi, Collegabilità e Rilevamento delle Note {#addresses-linkability-and-note-detection}

#### Il problema

Orchard dà a un account un numero qualsiasi di indirizzi che non si possono
distinguere tra loro. Un indirizzo è `(d, pk_d)` con `pk_d = [ivk] * g_d`: lo stesso
segreto applicato a un punto base diverso per ogni diversifier `d`. Nessuno senza
`ivk` può capire che due di questi indirizzi appartengono allo stesso account, e il
portafoglio trova i pagamenti a tutti con una sola decifratura di prova per nota.

ML-KEM non ha un'operazione del genere. Una chiave di decapsulamento ha una sola
chiave di incapsulamento. Se ogni indirizzo di un account portasse lo stesso
`ek_pq`, chiunque possieda due degli indirizzi dell'account potrebbe collegarli
confrontando quei 1,184 byte.

La portata del problema:

- **Nulla compare sulla catena.** I record del pool non contengono indirizzi, e non
  ci si aspetta che un testo cifrato ML-KEM identifichi la chiave per cui è stato
  creato. Questa proprietà (anonimato, o privacy della chiave) è dimostrata per
  Kyber del round 3 da [Maram e Xagawa](https://eprint.iacr.org/2022/1696). Non
  conosciamo ancora una dimostrazione pubblicata per lo schema finale FIPS 203.
- **Solo chi possiede due indirizzi può collegarli.** Un esercente e un exchange che
  confrontano gli indirizzi dati loro da uno stesso cliente sono il caso tipico.
- **È una perdita solo contro avversari classici.** Un avversario quantistico che
  possiede due indirizzi li collega già oggi: recupera `ivk` da uno e verifica
  `pk_d' = [ivk] * g_d'` sull'altro.

#### Design proposto: una chiave per controparte, trovata tramite un tag

Un indirizzo porta la propria chiave ML-KEM, e la chiave dipende da chi è il
destinatario dell'indirizzo.

| Tipo di indirizzo | Chiave ML-KEM | Chi può possederlo | Come il portafoglio trova le sue note |
|-------------------|---------------|--------------------|---------------------------------------|
| **Pubblicato** | La chiave dell'account | Chiunque | Tramite decifratura di prova |
| **Di controparte** | Una coppia di chiavi nuova per questa controparte, da `context` | Una sola controparte | Tramite il tag della nota |

Il resto va a un indirizzo del portafoglio stesso sotto la chiave dell'account, e
viene trovato con la stessa decifratura di prova.

Due indirizzi di controparte di uno stesso account, creati per context diversi, non
condividono nulla che si possa confrontare: i loro `pk_d` non sono collegabili come
oggi, e i loro `ek_pq` sono chiavi indipendenti. Due indirizzi creati per lo stesso
`context` portano lo stesso `ek_pq`, ed è per questo che un `context` indica una sola
relazione e non viene mai riutilizzato per un'altra. Il formato dell'indirizzo è lo
stesso di 1,227 byte per ogni tipo. Il tipo di indirizzo dice di quale tipo si
tratta, perché un mittente tratta il tag in modo diverso.

Le chiavi indipendenti hanno un costo: nessuna singola chiave di decapsulamento apre
tutte le note, quindi il portafoglio deve sapere per quale chiave è stata creata una
nota prima di provarla. È a questo che serve il tag.

**Il tag.** Ogni nota archiviata porta un tag di 16 byte in chiaro.

```text
Indirizzo di controparte (mittente e destinatario possiedono entrambi ek_pq):
  k_tag = BLAKE2b-256("DashPlatform_TagKey", ek_pq)
  tag_n = BLAKE2b("DashPlatform_NoteTag", k_tag || n)[0..16]     n = 0, 1, 2, ...

Indirizzo pubblicato, resto e note fittizie:
  tag   = 16 byte casuali
```

Il mittente usa ogni `n` una volta e va avanti. Entrambe le parti lavorano con una
stessa dimensione di finestra `W`, una costante del protocollo:

- Il mittente non usa mai un `n` che si trovi `W` o più oltre l'`n` più alto delle
  proprie note archiviate. Una nota archiviata è del mittente quando il suo
  `out_ciphertext` si apre con la chiave di visualizzazione in uscita del mittente;
  un tag corrispondente non basta, perché chiunque può copiare un tag.
- Il destinatario conserva, per ogni chiave di controparte, i tag fino a `W` oltre
  l'`n` più alto che è stato decifrato, in una tabella di ricerca.

Il destinatario decifra ogni nota che il mittente conta, e forse di più, poiché
chiunque altro possieda l'indirizzo può anch'egli pagare quell'indirizzo e il
mittente non conta quelle note. L'`n` più alto che il destinatario ha decifrato non è
quindi mai inferiore a quello del mittente, perciò ogni tag che un mittente onesto
può usare si trova nella tabella del destinatario, purché il destinatario legga le
note archiviate nell'ordine in cui sono state archiviate (vedi le regole più avanti).

```text
Per ogni nota archiviata:
  ss_ecdh = [ivk] * epk                   // una volta; non dipende dalla chiave ML-KEM
  1. Cercare il tag. In caso di corrispondenza la tabella indica la chiave di controparte:
       ss_pq = ML-KEM-768.Decaps(dk_pq di quella controparte, ct_pq)
       decifrare; in caso di successo estendere la finestra di quella controparte.
  2. Senza corrispondenza, o se la decifratura non è riuscita, provare la chiave dell'account:
       ss_pq = ML-KEM-768.Decaps(dk_pq dell'account, ct_pq)
       decifrare.
```

Regole da cui dipende il design:

- **Ogni nota porta un tag.** Una nota senza tag si noterebbe. Un pagamento a un
  indirizzo pubblicato, il resto e le note fittizie portano byte casuali.
- **Un mittente usa un tag una sola volta.** Due note con lo stesso tag sembrano
  collegate. È un obbligo del mittente che nulla fa rispettare, e un contatore non
  sempre riesce a rispettarlo; i casi sono elencati più avanti.
- **Una corrispondenza che non si decifra non cambia nulla.** Chiunque può copiare
  un tag che ha visto su una propria nota, quindi solo una nota che si decifra sposta
  la finestra. La tabella conserva i tag già usati, così una nota che ne ripete uno
  viene comunque trovata.
- **Una nota oltre la finestra viene persa.** Per questo il limite del mittente e la
  tabella del destinatario usano lo stesso `W`.
- **Il destinatario legge le note archiviate nell'ordine in cui sono state
  archiviate.** Il limite del mittente conta solo le note già archiviate, quindi la
  nota che consente un `n` più alto è sempre archiviata prima della nota che lo usa.
  Un portafoglio che scorre le note in un altro ordine, per esempio dalle più recenti,
  deve riprovare le note che non è riuscito ad aprire ogni volta che una finestra si
  sposta.
- **I portafogli confrontano i tag localmente.** Un portafoglio che chiede a un
  server le note con determinati tag rivela a quel server quali note sono sue.
- **Un indirizzo di controparte va a una sola controparte.** Chi lo possiede può
  calcolarne i tag e quindi riconoscere ogni pagamento fatto a esso.
- **Un indirizzo di controparte viaggia su un canale post-quantistico.** Chi lo
  legge in transito ne apprende anche i tag.
- **Il tag e `ct_pq` sono coperti dall'hash di firma del bundle**, come lo sono oggi
  i testi cifrati, quindi nessuno dei due può essere modificato in transito.

Un mittente ripristinato dal proprio seed non ha traccia degli `n` che ha usato.
Calcola `tag_0, tag_1, ...` per l'indirizzo e cerca ciascuno tra le note archiviate,
contando una nota solo quando è propria. La ricerca termina dopo `W` contatori di
fila senza una nota propria: il limite del mittente implica che nessun intervallo
tra due delle sue note archiviate possa essere così lungo. Il mittente poi prosegue
con un margine fisso oltre l'`n` più alto trovato. Il margine è necessario perché
una transazione inviata prima del ripristino può essere ancora in sospeso, e il suo
tag non è ancora visibile. Il margine è al massimo `W - 2`, il che mantiene il
mittente entro il proprio limite.

Un contatore non può escludere ogni ripetizione. Lo stesso `n` viene scelto due
volte quando:

- due dispositivi di uno stesso mittente pagano la stessa controparte mentre il
  pagamento di uno è ancora in sospeso, o non ancora visto dall'altro;
- un mittente ripristinato aveva più transazioni in sospeso di quante il margine ne
  consenta;
- un mittente viene ripristinato una seconda volta, o su un secondo dispositivo,
  mentre un pagamento fatto dopo il primo ripristino è ancora in sospeso. La ricerca
  trova lo stesso `n` più alto e il margine fisso porta alla stessa scelta, quindi
  basta un solo pagamento in sospeso.

Un tag ripetuto non fa perdere un pagamento: il destinatario trova entrambe le note.
A un osservatore suggerisce che le due note sono collegate, stesso mittente e stessa
controparte, senza mostrare chi siano. Non è una prova, perché chiunque può copiare
un tag che ha visto su una propria nota. Un tag legato alla nota, descritto tra le
alternative, non può ripetersi.

Il tag è il campo di 16 byte del record archiviato mostrato in Impatto sulla
Dimensione.

#### Cosa può apprendere ciascuna parte

| Chi | Cosa apprende |
|-----|---------------|
| Osservatore della catena | Nulla da una singola nota: un tag sembra casuale, e il testo cifrato non identifica la sua chiave (fatta salva la dimostrazione di anonimato citata sopra). Due note con lo stesso tag suggeriscono di essere collegate |
| Una controparte | Quali note sono state inviate all'indirizzo che ha ricevuto: i propri pagamenti |
| Qualcun altro che ottiene un indirizzo di controparte | Quali note sono state inviate a quell'indirizzo, e quando. Non il loro contenuto |
| Due controparti che confrontano i propri indirizzi | Nulla, classicamente. Un avversario quantistico li collega tramite `ivk`, come fa oggi |
| Chiunque possieda l'indirizzo pubblicato | Come pagarlo. Non quali note gli sono state inviate |
| Un avversario quantistico che possiede un indirizzo qualsiasi | `ivk`. Da solo non apre più alcuna nota, perché ogni chiave richiede anche `ss_pq` |

#### Costo di scansione

Queste cifre applicano a ciascun design le stime per passo della sezione successiva.
Sono calcoli su stime, non misurazioni.

| Design | Lavoro per nota archiviata | 100,000 note |
|--------|----------------------------|--------------|
| Oggi | 1 ECDH | ~10 s |
| Una chiave per account | 1 ECDH + 1 Decaps | ~14 s |
| Chiave per controparte con tag | 1 ricerca + 1 ECDH + 1 Decaps | ~14 s |
| Chiave per controparte senza tag, 50 controparti | 1 ECDH + 50 Decaps | ~3.5 min |
| Account per controparte senza tag, 50 controparti | 50 ECDH + 50 Decaps | ~12 min |

Con i tag il numero di controparti non entra nel costo. La riga conta un
decapsulamento per nota. Una nota che copia un tag noto senza decifrarsi costa un
decapsulamento in più, circa 40 us, perché il portafoglio prova allora anche la
chiave dell'account; l'ECDH non viene ripetuto. Chi fa questo paga una nota ogni
volta.

#### Alternative considerate

- **Una chiave per account.** Il design più semplice, e quello che questo capitolo
  ha proposto per primo. Chi possiede due indirizzi può collegarli. Questo è
  accettabile quando è già noto che tutti gli indirizzi di un account appartengono a
  un unico proprietario.
- **Un account per controparte.** Non si condivide nulla, nemmeno `ivk`, quindi gli
  indirizzi restano non collegabili anche contro un avversario quantistico.
  Moltiplica il materiale di chiavi, richiede tag o una decifratura di prova per
  account, e un pagamento che attinge a note ricevute da due controparti richiede due
  chiavi di spesa in un solo bundle.
- **Un tag legato alla nota, non a un contatore.**
  `tag = BLAKE2b("DashPlatform_NoteTag", k_tag || rho)[0..16]`, con il `rho` della
  nota stessa, che è archiviato accanto a essa. Un `rho` è il nullifier rivelato
  dall'azione della nota, quindi non si ripete finché il pool registra il nullifier di
  ogni azione, comprese le spese fittizie dei bundle con soli output (Dash Platform
  lo fa dalla versione di protocollo 14). Il mittente allora non tiene alcun
  contatore, un tag non può comparire due volte, e un tag copiato su un'altra nota non
  corrisponde a nulla. Il prezzo è che il destinatario non può più cercare un tag in
  una tabella:
  per ogni nota archiviata calcola un hash per ogni chiave di controparte. Con i
  ~0.5 us per BLAKE2b che assume la sezione successiva, sono ~25 us per nota per 50
  controparti e ~500 us per 1,000, contro ~141 us per la decifratura di prova. Il
  contatore mantiene la scansione indipendente dal numero di controparti; il tag
  legato alla nota mantiene il mittente senza stato ed esclude le ripetizioni.
- **Più chiavi di incapsulamento per una chiave di decapsulamento.** Questa sarebbe
  una vera diversificazione. ML-KEM così come è standardizzato non la offre, e non
  abbiamo trovato alcuna costruzione pubblicata, quindi il design non si basa su di
  essa.

Il design Tachyon di Zcash va nella stessa direzione: un indirizzo è una chiave di
pagamento più una chiave di incapsulamento ML-KEM, generata nuova per ogni mittente,
e le note vengono scoperte tramite tag (vedi il
[documento su Tachyon](https://github.com/tachyon-zcash/tachyon/pull/129)).

#### Esempio: DashPay

Una richiesta di contatto DashPay porta già un indirizzo schermato destinato solo a
quel contatto, derivato dalla chiave unica della richiesta. Un hash della stessa
chiave unica può servire come `context`, e la richiesta porta l'indirizzo di
controparte con la sua chiave ML-KEM. La cifratura della richiesta stessa deve allora
essere post-quantistica, cosa che lo scambio di chiavi secp256k1 di DIP-15 non è.
L'indirizzo schermato di un profilo pubblico è un indirizzo pubblicato.

#### Questioni aperte

- L'anonimato dei testi cifrati ML-KEM sotto FIPS 203, come notato sopra.
- Se il tag segue un contatore o è legato alla nota. Con un contatore: come un
  mittente con più dispositivi evita di usare due volte lo stesso `n`.
- La dimensione del tag, la dimensione della finestra `W` e il margine dopo un
  ripristino.
- Cosa riceve un dispositivo di sola osservazione: `kem_root` e i context, o solo i
  seed di alcune chiavi.
- I separatori di dominio.

Niente di tutto questo è stato ancora esaminato da un crittografo.

### Prestazioni della Decifratura di Prova

| Passo | Attuale | Ibrido | Delta |
|-------|---------|--------|-------|
| Pallas ECDH | ~100 us | ~100 us | — |
| ML-KEM-768 Decaps | — | ~40 us | +40 us |
| BLAKE2b KDF | ~0.5 us | ~1 us | — |
| ChaCha20 (52 bytes) | ~0.1 us | ~0.1 us | — |
| **Totale per nota** | **~101 us** | **~141 us** | **+40% overhead** |

Scansione di 100,000 note: ~10.1 sec → ~14.1 sec. L'overhead è significativo ma non
proibitivo. Il decapsulamento ML-KEM è in tempo costante senza vantaggio di
elaborazione in batch (a differenza delle operazioni su curve ellittiche), quindi scala
linearmente.

### Impatto sui Circuiti ZK

**Nessuno.** Il KEM ibrido è interamente nel livello di trasporto/cifratura. Il
circuito Halo 2 dimostra l'esistenza delle note, la correttezza dei nullifier e il
bilancio dei valori — non dimostra nulla riguardo alla cifratura. Nessuna modifica
alle chiavi di prova, chiavi di verifica o vincoli del circuito.

### Confronto con l'Industria

| Sistema | Approccio | Stato |
|---------|-----------|-------|
| **Signal** (PQXDH) | X25519 + ML-KEM-768, obbligatorio per tutti gli utenti | **Distribuito** (2023) |
| **Chrome/Firefox TLS** | X25519 + ML-KEM-768 scambio di chiavi ibrido | **Distribuito** (2024) |
| **X-Wing** (bozza IETF) | X25519 + ML-KEM-768, combinatore dedicato | Bozza di standard |
| **Zcash** | [ZIP 2005](https://zips.z.cash/zip-2005): recuperabilità quantistica dei fondi in un nuovo pool, che non protegge il contenuto delle note. Tachyon: un indirizzo per mittente, ciascuno con la propria chiave ML-KEM | ZIP 2005 finale; Tachyon in progettazione |
| **Dash Platform** | Pallas ECDH + ML-KEM-768 (proposto) | Fase di progettazione |

## Quando Distribuire

### La Questione della Tempistica

- **Stato attuale (2026):** Nessun computer quantistico può rompere ECC a 255 bit.
  La più grande fattorizzazione quantistica dimostrata: ~50 bit. Divario: ordini di
  grandezza.
- **Breve termine (2030-2035):** Le roadmap hardware di IBM, Google, Quantinuum puntano
  a milioni di qubit. Le implementazioni e i set di parametri ML-KEM saranno maturati.
- **Medio termine (2035-2050):** La maggior parte delle stime colloca l'arrivo del CRQC
  in questa finestra. I dati HNDL raccolti oggi sono a rischio.
- **Lungo termine (2050+):** Consenso tra i crittografi: i computer quantistici su
  larga scala sono una questione di "quando", non di "se".

### Strategia Raccomandata

**1. Progettare per l'aggiornabilità ora.** Assicurarsi che il formato del record
archiviato, la struttura `TransmittedNoteCiphertext` e il layout delle voci del
BulkAppendTree siano versionati e estensibili. Questo ha un basso costo e preserva
l'opzione di aggiungere in seguito il testo cifrato del KEM ibrido e il tag di
rilevamento.

**2. Distribuire il KEM ibrido quando pronto, renderlo obbligatorio.** Non offrire due
pool (classico e ibrido). Dividere l'insieme di anonimato vanifica lo scopo delle
transazioni schermate — gli utenti che si nascondono in un gruppo più piccolo hanno
meno privacy, non di più. Quando distribuito, ogni nota utilizza lo schema ibrido e
porta un tag.

**3. Puntare alla finestra 2028-2030.** Questo è ben prima di qualsiasi minaccia
quantistica realistica ma dopo che le implementazioni di ML-KEM e le dimensioni dei
parametri si saranno stabilizzate. Consente anche di apprendere dall'esperienza di
distribuzione di Zcash e Signal.

**4. Monitorare gli eventi scatenanti:**
- NIST o NSA che impongono scadenze di migrazione post-quantistica
- Avanzamenti significativi nell'hardware quantistico (>100,000 qubit fisici con
  correzione degli errori)
- Avanzamenti crittoanalitici contro problemi di reticoli (influenzerebbero la scelta
  di ML-KEM)

### Cosa Non Richiede Azione Urgente

| Componente | Perché può aspettare |
|------------|---------------------|
| Firme di autorizzazione di spesa | La falsificazione è in tempo reale, non retroattiva. Aggiornare a ML-DSA/SLH-DSA prima dell'arrivo del CRQC. |
| Sistema di prove Halo 2 | La falsificazione di prove è in tempo reale. Migrare a un sistema basato su STARK quando necessario. |
| Resistenza alle collisioni di Sinsemilla | Utile solo per nuovi attacchi, non retroattivi. Sussunta dalla migrazione del sistema di prove. |
| Impegni di valore | Il loro occultamento non si basa su alcuna assunzione di difficoltà, quindi gli importi restano nascosti. Si rompe solo il vincolo, e questo avviene in tempo reale. Sussunti dalla migrazione del sistema di prove. |
| Infrastruttura GroveDB Merk/MMR/Blake3 | **Già sicura sotto le attuali assunzioni crittografiche.** Nessuna azione necessaria in base agli attacchi noti. |

## Riferimento delle Alternative Post-Quantistiche

### Per la Cifratura (sostituzione di ECDH)

| Schema | Tipo | Chiave pubblica | Testo cifrato | Categoria NIST | Note |
|--------|------|----------------|--------------|----------------|------|
| ML-KEM-768 | Lattice (MLWE) | 1,184 B | 1,088 B | 3 (192-bit) | FIPS 203, standard industriale |
| ML-KEM-512 | Lattice (MLWE) | 800 B | 768 B | 1 (128-bit) | Più piccolo, margine inferiore |
| ML-KEM-1024 | Lattice (MLWE) | 1,568 B | 1,568 B | 5 (256-bit) | Eccessivo per l'ibrido |

### Per le Firme (sostituzione di RedPallas/Schnorr)

| Schema | Tipo | Chiave pubblica | Firma | Categoria NIST | Note |
|--------|------|----------------|-------|----------------|------|
| ML-DSA-65 (Dilithium) | Lattice | 1,952 B | 3,293 B | 3 | FIPS 204, veloce |
| SLH-DSA (SPHINCS+) | Basato su hash | 32-64 B | 7,856-49,856 B | 1-5 | FIPS 205, conservativo |
| XMSS/LMS | Basato su hash (con stato) | 60 B | 2,500 B | variabile | Con stato — riutilizzare = rompere |

### Per le Prove ZK (sostituzione di Halo 2)

| Sistema | Ipotesi | Dimensione prova | Post-quantistico | Note |
|---------|---------|-----------------|-----------------|------|
| STARKs | Funzioni hash (resistenza alle collisioni) | ~100-400 KB | **Sì** | Usato da StarkNet |
| Plonky3 | FRI (impegno polinomiale basato su hash) | ~50-200 KB | **Sì** | Sviluppo attivo |
| Halo 2 (attuale) | ECDLP sulle curve Pasta | ~5 KB | **No** | Sistema attuale di Orchard |
| Lattice SNARKs | MLWE | Ricerca | **Sì** | Non pronto per la produzione |

### Ecosistema di Crate Rust

| Crate | Fonte | FIPS 203 | Verificato | Note |
|-------|-------|----------|------------|------|
| `libcrux-ml-kem` | Cryspen | Sì | Formalmente verificato (hax/F*) | Massima garanzia |
| `ml-kem` | RustCrypto | Sì | Tempo costante, non verificato | Compatibilità con l'ecosistema |
| `fips203` | integritychain | Sì | Tempo costante | Rust puro, no_std |

## Riepilogo

```text
┌─────────────────────────────────────────────────────────────────────┐
│  RIEPILOGO DELLE MINACCE QUANTISTICHE PER GROVEDB + ORCHARD         │
│                                                                     │
│  SICURO SOTTO LE ATTUALI ASSUNZIONI (basato su hash):               │
│    ✓ Alberi Merk Blake3, MMR, BulkAppendTree                        │
│    ✓ BLAKE2b KDF, PRF^expand                                        │
│    ✓ Cifratura simmetrica ChaCha20-Poly1305                         │
│    ✓ Tutte le catene di autenticazione delle prove di GroveDB       │
│                                                                     │
│  CORREGGERE PRIMA DI ARCHIVIARE I DATI (HNDL retroattivo):          │
│    ✗ Cifratura delle note (accordo di chiavi ECDH) → KEM Ibrido     │
│      esposti: ogni account con un indirizzo noto                    │
│      non esposti: impegni di valore, out_ciphertext                 │
│                                                                     │
│  CORREGGERE PRIMA DELL'ARRIVO DEI COMPUTER QUANTISTICI              │
│  (solo tempo reale):                                                │
│    ~ Autorizzazione di spesa → ML-DSA / SLH-DSA                     │
│    ~ Prove ZK → STARKs / Plonky3                                    │
│    ~ Sinsemilla → albero Merkle basato su hash                      │
│    ~ Vincolo degli impegni di valore → con il sistema di prove      │
│                                                                     │
│  TEMPISTICA RACCOMANDATA:                                           │
│    2026-2028: Progettare per aggiornabilità, versionare i formati   │
│    2028-2030: Distribuire KEM ibrido obbligatorio per la cifratura  │
│               delle note, con una chiave ML-KEM per controparte     │
│               e tag                                                 │
│    2035+: Migrare firme e sistema di prove se necessario            │
└─────────────────────────────────────────────────────────────────────┘
```

---
