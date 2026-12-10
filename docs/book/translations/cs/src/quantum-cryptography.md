# Kvantova kryptografie — Analyza postkvantovych hrozeb

Tato kapitola analyzuje, jak by kvantove pocitace ovlivnily kryptograficke
primitivy pouzivane v GroveDB a protokolech chranenych transakci postavenych
na nem (Orchard, Dash Platform). Pokryva, ktere komponenty jsou zranitelne,
ktere jsou bezpecne, co znamena "harvest now, decrypt later" pro ulozena data
a jake existuji strategie zmirnovani — vcetne hybridnich navrhu KEM.

## Dva kvantove algoritmy, na kterych zalezi

Pouze dva kvantove algoritmy jsou pro kryptografii v praxi relevantni:

**Shoruv algoritmus** resi problem diskretniho logaritmu (a faktorizace celych
cisel) v polynomialnim case. Pro 255-bitovou eliptickou krivku jako Pallas
to vyzaduje priblizne 510 logickych qubitu — ale s rezii opravy chyb je skutecny
pozadavek priblizne 4 miliony fyzickych qubitu. Shoruv algoritmus **uplne
prolomil** veskerou kryptografii eliptickych krivek bez ohledu na velikost
klice.

**Groveruv algoritmus** poskytuje kvadraticke zrychleni pro hledani hrubou silou.
256-bitovy symetricky klic se efektivne stane 128-bitovym. Nicmene hloubka
obvodu pro Groveruv algoritmus na 128-bitovem prostoru klicu je stale 2^64
kvantovych operaci — mnoho kryptografu veri, ze to nikdy nebude prakticke na
skutecnem hardwaru kvuli limitum dekoherence. Groveruv algoritmus snizuje
bezpecnostni marze, ale neprolomuje dobre parametrizovanou symetrickou
kryptografii.

| Algoritmus | Cile | Zrychleni | Prakticky dopad |
|-----------|------|-----------|-----------------|
| **Shor** | ECC discrete log, RSA factoring | Polynomiální čas (exponenciální zrychlení oproti klasickému) | **Uplne prolomeni** ECC |
| **Grover** | Hledani symetrickych klicu, hash preimage | Kvadraticke (puleni bitu klice) | 256-bit → 128-bit (stale bezpecne) |

## Kryptograficke primitivy GroveDB

GroveDB a chraneny protokol zalozeny na Orchard pouzivaji smes primitiv
eliptickych krivek a symetrickych/hashovacich primitiv. Nasledujici tabulka
klasifikuje kazdy primitiv podle jeho kvantove zranitelnosti:

### Kvantove zranitelne (Shoruv algoritmus — 0 bitu postkvantove)

| Primitiv | Kde se pouziva | Co se prolomuje |
|----------|---------------|-----------------|
| **Pallas ECDLP** | Note commitments (cmx), ephemeral keys (epk/esk), viewing keys (ivk), payment keys (pk_d), nullifier derivation | Obnoveni libovolneho soukromeho klice z jeho verejneho protejsku |
| **ECDH key agreement** (Pallas) | Odvozovani symetrickych sifrovacich klicu pro note ciphertexts | Obnoveni incoming viewing key ze zname adresy → desifrovani kazdeho note poslaneho na tento ucet |
| **Sinsemilla hash** | Merkle cesty CommitmentTree, in-circuit hashing | Odolnost proti kolizim zavisi na ECDLP; degraduje, kdyz je Pallas prolomen |
| **Halo 2 IPA** | ZK system dukazu (polynomial commitment over Pasta curves) | Paddelani dukazu pro nepravdive tvrzeni (padelky, neopravnene utraty) |
| **Pedersen commitments** | Value commitments (cv_net) skryvajici castky transakci | Otevreni commitmentu na jinou hodnotu (padelani dukazu zustatku). Castky zustavaji skryte: commitment je dokonale skryvajici |

### Kvantove bezpecne (Groveruv algoritmus — 128+ bitu postkvantove)

| Primitiv | Kde se pouziva | Postkvantove zabezpeceni |
|----------|---------------|--------------------------|
| **Blake3** | Hashe uzlu Merk tree, MMR nodes, BulkAppendTree state roots, subtree path prefixes | 128-bit preimage, 128-bit second-preimage |
| **BLAKE2b-256** | KDF pro odvozovani symetrickych klicu, outgoing cipher key, PRF^expand | 128-bit preimage |
| **ChaCha20-Poly1305** | Sifruje enc_ciphertext a out_ciphertext (256-bit klice) | 128-bit key search (bezpecne, ale cesta odvozovani klice pres ECDH neni) |
| **PRF^expand** (BLAKE2b-512) | Odvozuje esk, rcm, psi z rseed | 128-bit PRF security |

### Infrastruktura GroveDB: Považována za kvantově bezpečnou za současných předpokladů

Všechny datové struktury GroveDB se spoléhají výhradně na hashování Blake3,
které je za současných kryptografických předpokladů považováno za kvantově odolné:

- **Merk AVL stromy** — hashe uzlů, combined_value_hash, propagace child hash
- **MMR stromy** — hashe interních uzlů, výpočet špiček, odvozování root
- **BulkAppendTree** — hashové řetězce bufferů, dense Merkle roots, epoch MMR
- **CommitmentTree state root** — `blake3("ct_state" || sinsemilla_root || bulk_state_root)`
- **Subtree path prefixes** — Blake3 hashování segmentů cest
- **V1 proofs** — řetězce autentizace skrze hierarchii Merk

**Na základě známých útoků nejsou potřeba žádné změny.** Důkazy Merk tree GroveDB,
kontroly konzistence MMR, rooty epoch BulkAppendTree a všechny řetězce autentizace
důkazů V1 jsou považovány za bezpečné proti kvantovým počítačům. Infrastruktura
založená na hashích je nejsilnější část systému v postkvantovém světě, i když se
hodnocení mohou vyvíjet s novými kryptoanalytickými technikami.

## Retroaktivni vs hrozby v realnem case

Toto rozliseni je klicove pro stanoveni priorit, co opravit a kdy.

**Retroaktivni hrozby** kompromituji data, ktera jsou jiz ulozena. Protivnik
zaznamenava data dnes a desifruje je, az budou kvantove pocitace k dispozici.
Tyto hrozby **nelze zmirnil dodatecne** — jakmile jsou data na retezci, nelze
je znovu zasifrovat ani stahnout.

**Hrozby v realnem case** ovlivnuji pouze transakce vytvorene v budoucnosti.
Protivnik s kvantovym pocitacem by mohl padelat podpisy nebo dukazy, ale pouze
pro nove transakce. Stare transakce jiz byly validovany a potvrzeny siti.

| Hrozba | Typ | Co se odhalí | Naléhavost |
|--------|-----|-------------|------------|
| **Desifrovani note** (enc_ciphertext) | **Retroaktivni** | Kazdy note poslany na ucet, jehoz nekterou adresu protivnik zna: na kterou adresu, castka, memo, rseed | **Vysoka** — ulozeno navzdy |
| Value commitments (cv_net) | Neni retroaktivni | Nic. Commitment je dokonale skryvajici, takze castky zustavaji skryte; prolomi se pouze jeho binding (viz paddelani binding podpisu) | Zadna |
| Data obnovy odesilatele (out_ciphertext) | Neni retroaktivni | Nic, dokud outgoing viewing key zustava tajny: jeho klic je BLAKE2b PRF z `ovk`, ne dohoda klicu | Zadna |
| Paddelani autorizace utraty | V realnem case | Mohl by padelat nove podpisy utraty | Nizka — aktualizace pred prichodem QC |
| Paddelani dukazu Halo 2 | V realnem case | Mohl by padelat nove dukazy (padelky) | Nizka — aktualizace pred prichodem QC |
| Kolize Sinsemilla | V realnem case | Mohl by padelat nove Merkle cesty | Nizka — zahrnuto v paddelani dukazu |
| Paddelani binding podpisu | V realnem case | Mohl by padelat nove dukazy zustatku | Nizka — aktualizace pred prichodem QC |

### Co presne se odhali?

**Pokud je sifrovani note prolomeno** (hlavni hrozba HNDL):

Utok zacina od platebni adresy, ne od retezce. Adresa je `(d, pk_d)`, kde
`pk_d = [ivk] * g_d` a `g_d = DiversifyHash(d)`. Kvantovy protivnik, ktery drzi
jednu adresu uctu, vyresi tuto rovnici pro incoming viewing key `ivk` pomoci
Shorova algoritmu. S `ivk` dela to, co penezenka vlastnika: pro kazdy ulozeny
note spocita `[ivk] * epk`, odvodi symetricky klic a zkusi desifrovat
`enc_ciphertext`. Otevre se kazdy note poslany na **libovolnou** adresu tohoto
uctu, protoze vsechny diverzifikovane adresy uctu sdileji jeden `ivk`. To odhali
uplny plaintext note:

| Pole | Velikost | Co odhaluje |
|------|----------|------------|
| version | 1 byte | Verze protokolu (necitlive) |
| diversifier | 11 bytes | Na kterou z adres uctu se platilo |
| value | 8 bytes | Presna castka transakce |
| rseed | 32 bytes | Nahodnost note (`esk`, `rcm`, `psi`) |
| memo | 36 bytes (DashMemo) | Aplikacni data, potencialne identifikujici |

Bez adresy uctu prijemce neda ulozeny zaznam protivnikovi nic k reseni:
`epk = [esk] * g_d` ma dve nezname, protoze ani `g_d`, ani `pk_d` nejsou
ulozeny a note commitment skryva oba.

Odhaleni je proto po uctech a zavisi na tom, kdo zna nekterou z adres uctu:

- **Zverejnena adresa**, napriklad chranena adresa verejneho profilu. Utok
  proti tomuto uctu muze provest kdokoli.
- **Adresa predana protistrane**: burze, obchodnikovi, kontaktu. Muze ho
  provest tato protistrana a kdokoli, komu adresu predala.
- **Adresa, ktera putovala pod klasickou dohodou klicu**, napriklad adresa ve
  zprave sifrovane vymenou klicu na eliptickych krivkach. Tentyz protivnik
  nejprve prolomi tuto dohodu klicu a adresu precte.

U takoveho uctu se protivnik dozvi kazdou prichozi platbu: jeji castku, jeji
memo a adresu, na kterou byla poslana. Z toho samotneho se nedozvi, kdy je note
utracen. Nullifier note totiz zavisi take na nullifier deriving key `nk`, ktery
nelze obnovit z adresy ani z `ivk`. (Vraceny zbytek (change), ktery penezenka
posila na adresu pod stejnym `ivk`, je odhalen jako kazdy jiny prichozi note a
oznaci transakci, ktera ho vytvorila, jako vlastni transakci uctu.)

**Value commitments nejsou retroaktivni hrozbou.**

`cv_net = [v]*V + [rcv]*R` je Pedersen commitment s cerstvym nahodnym `rcv`.
Je dokonale skryvajici: pro kazdou kandidatni castku existuje `rcv`, ktere dava
stejny bod, takze reseni diskretnich logaritmu da jednu rovnici o dvou
neznamych a protivnikovi o `v` nic nerekne. Shoruv algoritmus prolomi
**binding** commitmentu: protivnik muze otevrit commitment na jinou castku, coz
je padelani zustatku v realnem case uvedene vyse.

**Ani data obnovy odesilatele nejsou retroaktivni hrozbou.**

`out_ciphertext` je zasifrovan klicem odvozenym pomoci BLAKE2b z outgoing
viewing key odesilatele `ovk`, value commitment, note commitment a `epk`. Neni
v tom zadna dohoda klicu a `ovk` nema verejny protejsek, takze Shoruv algoritmus
nema na co utocit. Otevre se jen tomu, kdo drzi `ovk`.

## Utok "Harvest Now, Decrypt Later"

Toto je nejnalehavejsi a nejpraktictejsi kvantova hrozba.

**Model utoku:** Statni protivnik (nebo jakekoliv strana s dostatecnym
ulozistem) zaznamenava vsechna data chranenych transakci na retezci dnes. Tato
data jsou verejne dostupna na blockchainu a nemenitelna. Protivnik take sbira
platebni adresy, kdekoli se objevi. Ceka na kryptograficky relevantni kvantovy
pocitac (CRQC) a pote pro kazdy ucet, jehoz adresu drzi:

```text
Step 1: Take one payment address of the account, (d, pk_d): published, received
        as a counterparty, or read from a classically encrypted message.

Step 2: Solve ECDLP on Pallas via Shor's algorithm:
        pk_d = [ivk] * g_d,  g_d = DiversifyHash(d)  →  recover ivk

Step 3: Read every stored record from the CommitmentTree BulkAppendTree:
        cmx (32) || rho (32) || cv_net (32) || epk (32) || enc_ciphertext (104) || out_ciphertext (80)

Step 4: Compute the shared secret as the recipient's wallet would:
        shared_secret = [ivk] * epk

Step 5: Derive symmetric key (BLAKE2b is quantum-safe, but input is compromised):
        K_enc = BLAKE2b-256("Zcash_OrchardKDF", shared_secret || epk)

Step 6: Try to decrypt enc_ciphertext using ChaCha20-Poly1305. It opens for
        every note sent to any address of the account:
        → version || diversifier || value || rseed || memo
```

Na jeden ucet staci jeden beh Shorova algoritmu. Kroky 3 az 6 jsou bezne
zkusebni desifrovani, ktere provadi penezenka, a nepotrebuji zadny kvantovy
pocitac.

**Klicovy poznatek:** Symetricke sifrovani (ChaCha20-Poly1305) je dokonale
kvantove bezpecne. Zranitelnost je zcela v **ceste odvozovani klice** —
symetricky klic je odvozen ze shared secret ECDH a ECDH je prolomen Shorovym
algoritmem. Utocnik neprolomuje sifrovani; obnovuje klic.

**Retroaktivita:** Tento utok je **plne retroaktivni**. Kazdy note jiz ulozeny
pro ucet se stane citelnym, jakmile CRQC existuje a jeho provozovatel zna
nekterou z adres uctu, vcetne adresy, ktera se stane znamou az pozdeji. Data
nelze znovu zasifrovat ani chranit dodatecne. Proto se to musi resit pred
ulozenim dat, ne az po.

## Zmirnovani: Hybridni KEM (ML-KEM + ECDH)

Obranou pred HNDL je odvozovani symetrickeho sifrovaciho klice z **dvou
nezavislych mechanismu dohody klicu**, takze prolomeni pouze jednoho je
nedostatecne. Tomu se rika hybridni KEM.

### ML-KEM-768 (CRYSTALS-Kyber)

ML-KEM je postkvantovy mechanismus zapouzdreni klicu standardizovany NIST
(FIPS 203, srpen 2024) zalozeny na problemu Module Learning With Errors (MLWE).

| Parametr | ML-KEM-512 | ML-KEM-768 | ML-KEM-1024 |
|----------|-----------|-----------|------------|
| Public key (ek) | 800 bytes | **1 184 bytes** | 1 568 bytes |
| Ciphertext (ct) | 768 bytes | **1 088 bytes** | 1 568 bytes |
| Shared secret | 32 bytes | 32 bytes | 32 bytes |
| Kategorie NIST | 1 (128-bit) | **3 (192-bit)** | 5 (256-bit) |

**ML-KEM-768** je doporucena volba — je to sada parametru pouzivana X-Wing,
PQXDH protokolem Signal a hybridni vymenou klicu TLS v Chrome/Firefox.
Kategorie 3 poskytuje pohodlnou marzi proti budoucim pokrokum kryptoanalyzy
mrizek.

### Jak hybridni schema funguje

**Soucasny tok (zranitelny):**

```text
Sender:
  esk = PRF(rseed, rho)                    // deterministic from note
  epk = [esk] * g_d                         // Pallas curve point
  shared_secret = [esk] * pk_d              // ECDH (broken by Shor's)
  K_enc = BLAKE2b("Zcash_OrchardKDF", shared_secret || epk)
  enc_ciphertext = ChaCha20(K_enc, note_plaintext)
```

**Hybridni tok (kvantove odolny):**

```text
Sender:
  esk = PRF(rseed, rho)                    // unchanged
  epk = [esk] * g_d                         // unchanged
  ss_ecdh = [esk] * pk_d                    // same ECDH

  (ct_pq, ss_pq) = ML-KEM-768.Encaps(ek_pq)  // NEW: lattice-based KEM
                                                // ek_pq from recipient's address

  K_enc = BLAKE2b(                          // MODIFIED: combines both secrets
      "DashPlatform_HybridKDF",
      ss_ecdh || ss_pq || ct_pq || epk
  )

  enc_ciphertext = ChaCha20(K_enc, note_plaintext)  // unchanged
```

**Desifrovani prijemcem:**

```text
Recipient:
  ss_ecdh = [ivk] * epk                    // same ECDH (using incoming viewing key)
  ss_pq = ML-KEM-768.Decaps(dk_pq, ct_pq)  // NEW: KEM decapsulation
  K_enc = BLAKE2b("DashPlatform_HybridKDF", ss_ecdh || ss_pq || ct_pq || epk)
  note_plaintext = ChaCha20.Decrypt(K_enc, enc_ciphertext)
```

### Zaruka bezpecnosti

Kombinovany KEM je bezpecny IND-CCA2, pokud je **kterykoli** komponentni KEM
bezpecny. To je formalne dokazano
[Giaconem, Heuerem a Poetteringem (2018)](https://eprint.iacr.org/2018/024)
pro kombinatory KEM pouzivajici PRF (BLAKE2b splnuje podminky) a nezavisle
[dukazem bezpecnosti X-Wing](https://eprint.iacr.org/2024/039).

| Scenar | ECDH | ML-KEM | Kombinovany klic | Status |
|--------|------|--------|-----------------|--------|
| Klasicky svet | Bezpecny | Bezpecny | **Bezpecny** | Oba nedotcene |
| Kvant prolomuje ECC | **Prolomeny** | Bezpecny | **Bezpecny** | ML-KEM chrani |
| Pokroky mrizek prolomuji ML-KEM | Bezpecny | **Prolomeny** | **Bezpecny** | ECDH chrani (stejne jako dnes) |
| Oba prolomeny | Prolomeny | Prolomeny | **Prolomeny** | Vyzaduje dva soucasne prurivy |

Pro drive popsany utok to znamena, ze obnoveni `ivk` z adresy uz nic neotevre:
`K_enc` potrebuje take `ss_pq` a to vyzaduje klic pro dekapsulaci. Predani nebo
zverejneni adresy prestava byt retroaktivnim rizikem pro obsah notes
vytvorenych v hybridnim schematu.

Zbyva jedno odhaleni a tyka se toho, kdy byly notes poslany, ne co obsahuji.
Adresa vytvorena pro jedinou protistranu umoznuje komukoli, kdo ji ziska,
kdykoli pozdeji spocitat jeji tagy a videt, ktere ulozene notes na ni byly
poslany (viz
[Adresy, propojitelnost a detekce notes](#addresses-linkability-and-note-detection)).
Zverejnena adresa toto odhaleni nema.

Notes ulozene pred hybridnim schematem zustavaji odhalene stejne jako predtim.

### Dopad na velikost

Hybridni KEM pridava sifrovy text ML-KEM-768 (1 088 bajtu) ke kazdemu
ulozenemu note a rozsiruje odchozi sifrovy text o shared secret ML-KEM pro
obnoveni odesilatele. Zaznam doplnuje 16bajtovy detekcni tag, vysvetleny v
casti [Adresy, propojitelnost a detekce notes](#addresses-linkability-and-note-detection):

**Ulozeny zaznam na note:**

```text
┌──────────────────────────────────────────────────────────────────┐
│  Current (312 bytes)         Hybrid (1,448 bytes)                │
│                                                                  │
│  cmx:             32         cmx:              32                │
│  rho:             32         rho:              32                │
│  cv_net:          32         cv_net:           32                │
│  epk:             32         epk:              32                │
│  enc_ciphertext: 104         ct_pq:         1,088  ← NEW         │
│  out_ciphertext:  80         tag:              16  ← NEW         │
│                              enc_ciphertext:  104                │
│                              out_ciphertext:  112  ← +32         │
│  ─────────────────           ──────────────────────              │
│  Total:          312         Total:          1,448  (4.6x)       │
└──────────────────────────────────────────────────────────────────┘
```

**Uloziste ve velkém meritku:**

| Notes | Soucasne (312 B) | Hybridni (1 448 B) | Delta |
|-------|-----------------|---------------------|-------|
| 100 000 | 29,8 MB | 138 MB | +108 MB |
| 1 000 000 | 298 MB | 1,35 GB | +1,06 GB |
| 10 000 000 | 2,91 GB | 13,5 GB | +10,6 GB |

**Velikost adresy:**

```text
Current:  diversifier (11) + pk_d (32) = 43 bytes
Hybrid:   diversifier (11) + pk_d (32) + ek_pq (1,184) = 1,227 bytes
```

1 184-bajtovy verejny klic ML-KEM musi byt obsazen v adrese, aby odesilatel
mohl provest zapouzdreni. Pri ~1 960 znacich Bech32m je to velke, ale stale se
vejde do QR kodu (max. ~2 953 alfanumerickych znaku). Adresa take uvadi, zda
je zverejnena, nebo urcena pro protistranu, coz rozhoduje o tom, jak jeji
odesilatel vyplni tag.

### Sprava klicu

Kazdy par klicu ML-KEM je deterministicky odvozen ze spending key, a to pres
jeden koren. Ucet ma vice nez jeden par klicu; proc, vysvetluje nasledujici
cast.

```text
SpendingKey (sk) [32 bytes]
  |
  +-> ... (all existing Orchard key derivation unchanged)
  |
  +-> kem_root = PRF^expand(sk, [T_KEM])[0..32]
        |
        +-> account key:       d || z = PRF^expand(kem_root, [0x00])
        +-> counterparty key:  d || z = PRF^expand(kem_root, [0x01] || context)
              |
              +-> (ek_pq, dk_pq) = ML-KEM-768.KeyGen(d, z)
                    ek_pq: 1,184 bytes (public, included in the address)
                    dk_pq: 2,400 bytes (private, rebuilt from d || z when needed)
```

`PRF^expand` vraci 64 bajtu, coz je presne seed `d || z`, ktery prijima
generovani klicu podle FIPS 203. `context` je 32 bajtu, ktere oznacuji jeden
vztah s protistranou. Vybira ho aplikace a musi to byt neco, co obnovena
penezenka dokaze znovu spocitat z dat, ktera stale muze precist.

`T_KEM` je domenovy bajt, ktery zatim neni prirazen. Musi to byt takovy, ktery
`PRF^expand` jeste nepouziva. Drivejsi verze teto kapitoly uvadela `0x09` a
`0x0A`; `0x09` je obsazeny, odvozuje `psi` z `rseed`.

**Nejsou potreba zmeny v zalohach.** Stavajici 24-slovni seed fraze pokryva
kazdy klic ML-KEM, protoze vsechny jsou odvozeny ze spending key
deterministicky. Obnoveni penezenky funguje jako drive, pokud lze kazdy
`context` znovu spocitat.

**Viewing keys.** Zarizeni, ktere jen sleduje platby, potrebuje vedle incoming
viewing key `kem_root`, 32 bajtu. Z `kem_root` zarizeni znovu sestavi klic pro
dekapsulaci uctu. Pro klic protistrany potrebuje take `context` teto
protistrany: bud umi precist data, ze kterych penezenka `context` pocita, nebo
mu penezenka kontexty preda. Bez `context` zarizeni nedokaze odvodit klic ani
tagy teto protistrany a jeji platby nevidi.

### Adresy, propojitelnost a detekce notes {#addresses-linkability-and-note-detection}

#### Problem

Orchard dava jednomu uctu libovolny pocet adres, ktere nelze od sebe rozlisit.
Adresa je `(d, pk_d)` s `pk_d = [ivk] * g_d`: stejne tajemstvi aplikovane na
jiny zakladni bod pro kazdy diversifier `d`. Nikdo bez `ivk` nedokaze poznat,
ze dve takove adresy patri k sobe, a penezenka najde platby na vsechny z nich
jednim zkusebnim desifrovanim na note.

ML-KEM zadnou takovou operaci nema. Klic pro dekapsulaci ma jeden klic pro
zapouzdreni. Pokud by kazda adresa uctu nesla stejny `ek_pq`, kdokoli, kdo
drzi dve adresy uctu, by je mohl propojit porovnanim techto 1 184 bajtu.

Rozsah tohoto problemu:

- **Na retezci se nic neobjevi.** Zaznamy poolu neobsahuji zadne adresy a od
  sifroveho textu ML-KEM se neocekava, ze identifikuje klic, pro ktery byl
  vytvoren. Tato vlastnost (anonymita, neboli key privacy) je pro Kyber ze
  3. kola dokazana v praci
  [Maram a Xagawa](https://eprint.iacr.org/2022/1696). O publikovanem dukazu
  pro finalni schema FIPS 203 zatim nevime.
- **Propojit je mohou jen ti, kdo drzi dve adresy.** Typickym pripadem je
  obchodnik a burza, kteri porovnaji adresy, ktere jim dal jeden zakaznik.
- **Jde o ztratu pouze vuci klasickym protivnikum.** Kvantovy protivnik, ktery
  drzi dve adresy, je propoji uz dnes: z jedne obnovi `ivk` a na druhe overi
  `pk_d' = [ivk] * g_d'`.

#### Navrhovany design: klic pro kazdou protistranu, nalezeny podle tagu

Adresa nese vlastni klic ML-KEM a ten zavisi na tom, pro koho je adresa
urcena.

| Druh adresy | Klic ML-KEM | Kdo ji smi drzet | Jak penezenka najde jeji notes |
|-------------|-------------|------------------|--------------------------------|
| **Zverejnena** | Klic uctu | Kdokoli | Zkusebnim desifrovanim |
| **Pro protistranu** | Cerstvy par klicu pro tuto protistranu, z `context` | Jedna protistrana | Podle tagu note |

Vraceny zbytek jde na vlastni adresu penezenky pod klicem uctu a najde se
stejnym zkusebnim desifrovanim.

Dve adresy pro protistrany jednoho uctu, vytvorene pro ruzne kontexty,
nesdileji nic, co by se dalo porovnat: jejich `pk_d` jsou nepropojitelne jako
dnes a jejich `ek_pq` jsou nezavisle klice. Dve adresy vytvorene pro tentyz
`context` nesou stejny `ek_pq`, a proto `context` oznacuje jeden vztah a nikdy
se nepouzije znovu pro jiny. Format adresy ma pro kazdy druh stejnych 1 227
bajtu. Typ adresy rika, o ktery druh jde, protoze odesilatel zachazi s tagem
odlisne.

Nezavisle klice maji svou cenu: zadny jednotlivy klic pro dekapsulaci neotevre
kazdy note, takze penezenka musi vedet, pro ktery klic byl note vytvoren, nez
ho zkusi. K tomu slouzi tag.

**Tag.** Kazdy ulozeny note nese 16bajtovy tag v otevrene podobe.

```text
Counterparty address (sender and recipient both hold ek_pq):
  k_tag = BLAKE2b-256("DashPlatform_TagKey", ek_pq)
  tag_n = BLAKE2b("DashPlatform_NoteTag", k_tag || n)[0..16]     n = 0, 1, 2, ...

Published address, change, and dummy notes:
  tag   = 16 random bytes
```

Odesilatel pouzije kazde `n` jednou a pokracuje dal. Obe strany pracuji s
jednou velikosti okna `W`, ktera je konstantou protokolu:

- Odesilatel nikdy nepouzije `n`, ktere je o `W` nebo vice za nejvyssim `n`
  jeho vlastnich ulozenych notes. Ulozeny note je odesilateluv vlastni, kdyz
  se jeho `out_ciphertext` otevre pod outgoing viewing key odesilatele; shodny
  tag nestaci, protoze tag muze zkopirovat kdokoli.
- Prijemce si pro kazdy klic protistrany udrzuje ve vyhledavaci tabulce tagy
  az do `W` za nejvyssim `n`, ktere se desifrovalo.

Prijemce desifruje kazdy note, ktery odesilatel pocita, a mozna i vic, protoze
na adresu muze platit i kdokoli jiny, kdo ji drzi, a takove notes odesilatel
nepocita. Nejvyssi `n`, ktere prijemce desifroval, proto nikdy neni pod
odesilatelovym, takze kazdy tag, ktery muze poctivy odesilatel pouzit, je
v tabulce prijemce, pokud prijemce cte ulozene notes poporade (viz pravidla
nize).

```text
For each stored note:
  ss_ecdh = [ivk] * epk                   // once; it does not depend on the ML-KEM key
  1. Look the tag up. On a hit the table names the counterparty key:
       ss_pq = ML-KEM-768.Decaps(dk_pq of that counterparty, ct_pq)
       decrypt; on success extend that counterparty's window.
  2. With no hit, or if that did not decrypt, try the account's key:
       ss_pq = ML-KEM-768.Decaps(dk_pq of the account, ct_pq)
       decrypt.
```

Pravidla, na kterych design zavisi:

- **Kazdy note nese tag.** Note bez tagu by vycnival. Platba na zverejnenou
  adresu, vraceny zbytek a dummy notes nesou nahodne bajty.
- **Odesilatel pouzije tag jednou.** Dva notes se stejnym tagem vypadaji
  souvisejici. Je to povinnost odesilatele, kterou nic nevynucuje, a citac ji
  nemuze vzdy dodrzet; pripady jsou uvedeny nize.
- **Shoda, ktera se nedesifruje, nic nemeni.** Kdokoli muze zkopirovat tag,
  ktery videl, na vlastni note, takze okno posouva jen note, ktery se
  desifruje. Tabulka si ponechava jiz pouzite tagy, takze note, ktery nektery
  z nich opakuje, se stale najde.
- **Note za oknem se prehledne.** Proto odesilatelova mez a prijemcova tabulka
  pouzivaji stejne `W`.
- **Prijemce cte ulozene notes v poradi, v jakem byly ulozeny.**
  Odesilatelova mez pocita jen notes, ktere uz jsou ulozene, takze note, ktery
  dovoli vyssi `n`, je vzdy ulozen pred notem, ktery ho pouzije. Penezenka,
  ktera prochazi v jinem poradi, napriklad od nejnovejsich, musi znovu zkusit
  notes, ktere nedokazala otevrit, pokazde, kdyz se nejake okno posune.
- **Penezenky porovnavaji tagy lokalne.** Penezenka, ktera se serveru zepta na
  notes s danymi tagy, tomuto serveru prozradi, ktere notes jsou jeji.
- **Adresa pro protistranu jde jedne protistrane.** Kdo ji drzi, muze spocitat
  jeji tagy a tak rozpoznat kazdou platbu na ni.
- **Adresa pro protistranu se prenasi postkvantovym kanalem.** Kdo ji precte
  pri prenosu, zna take jeji tagy.
- **Tag a `ct_pq` jsou pokryty signature hash bundlu**, stejne jako dnes
  sifrove texty, takze ani jeden nelze pri prenosu zmenit.

Odesilatel obnoveny ze seedu nema zaznam o `n`, ktera pouzil. Spocita
`tag_0, tag_1, ...` pro adresu a hleda kazdy z nich mezi ulozenymi notes,
pricemz note zapocita jen tehdy, kdyz je jeho vlastni. Hledani konci po `W`
citacich za sebou bez vlastniho note: odesilatelova mez znamena, ze zadna
mezera mezi dvema jeho ulozenymi notes nemuze byt tak dlouha. Odesilatel pak
pokracuje o pevnou rezervu za nejvyssim nalezenym `n`. Rezerva je potreba,
protoze transakce odeslana pred obnovenim muze byt stale nevyrizena a jeji tag
jeste neni videt. Rezerva je nejvyse `W - 2`, coz odesilatele drzi uvnitr jeho
meze.

Citac nemuze vyloucit kazde opakovani. Stejne `n` se zvoli dvakrat, kdyz:

- dve zarizeni jednoho odesilatele plati stejne protistrane, zatimco platba
  jednoho je stale nevyrizena nebo ji druhe jeste nevidelo;
- obnoveny odesilatel mel vice nevyrizenych transakci, nez rezerva dovoluje;
- odesilatel je obnoven podruhe nebo na druhem zarizeni, zatimco platba
  provedena od prvniho obnoveni je stale nevyrizena. Hledani najde stejne
  nejvyssi `n` a pevna rezerva vede ke stejne volbe, takze staci jedna
  nevyrizena platba.

Opakovany tag nezpusobi ztratu platby: prijemce najde oba notes. Pozorovateli
naznacuje, ze dva notes spolu souviseji, stejny odesilatel a stejna
protistrana, aniz by ukazal, kdo to je. Neni to dukaz, protoze kdokoli muze
zkopirovat tag, ktery videl, na vlastni note. Tag vazany na note, popsany mezi
alternativami, se opakovat nemuze.

Tag je 16bajtove pole ulozeneho zaznamu zobrazeneho v casti Dopad na velikost.

#### Co se ktera strana muze dozvedet

| Kdo | Co se dozvi |
|-----|-------------|
| Pozorovatel retezce | Z jednotliveho note nic: tag vypada nahodne a sifrovy text neidentifikuje svuj klic (s vyhradou dukazu anonymity vyse). Dva notes se stejnym tagem naznacuji, ze spolu souviseji |
| Protistrana | Ktere notes byly poslany na adresu, kterou dostala: jeji vlastni platby |
| Nekdo jiny, kdo ziska adresu pro protistranu | Ktere notes byly poslany na tuto adresu a kdy. Ne jejich obsah |
| Dve protistrany porovnavajici sve adresy | Klasicky nic. Kvantovy protivnik je propoji pres `ivk`, stejne jako dnes |
| Kdokoli, kdo drzi zverejnenou adresu | Jak na ni zaplatit. Ne ktere notes na ni sly |
| Kvantovy protivnik drzici libovolnou adresu | `ivk`. To samo o sobe uz neotevre zadny note, protoze kazdy klic potrebuje take `ss_pq` |

#### Naklady skenovani

Tato cisla aplikuji odhady jednotlivych kroku z nasledujici casti na kazdy
design. Jsou to vypocty z odhadu, ne mereni.

| Design | Prace na ulozeny note | 100 000 notes |
|--------|-----------------------|---------------|
| Dnes | 1 ECDH | ~10 s |
| Jeden klic na ucet | 1 ECDH + 1 Decaps | ~14 s |
| Klic na protistranu s tagy | 1 vyhledani + 1 ECDH + 1 Decaps | ~14 s |
| Klic na protistranu bez tagu, 50 protistran | 1 ECDH + 50 Decaps | ~3,5 min |
| Ucet na protistranu bez tagu, 50 protistran | 50 ECDH + 50 Decaps | ~12 min |

S tagy pocet protistran do nakladu nevstupuje. Radek pocita jednu dekapsulaci
na note. Note, ktery kopiruje znamy tag, aniz by se desifroval, stoji jednu
navic, asi 40 us, protoze penezenka pak zkusi i klic uctu; ECDH se neopakuje.
Kdo to dela, zaplati pokazde za note.

#### Zvazovane alternativy

- **Jeden klic na ucet.** Nejjednodussi design a to, co tato kapitola
  navrhovala nejprve. Drzitele dvou adres je mohou propojit. To je prijatelne
  tam, kde je o kazde adrese uctu uz znamo, ze patri jednomu vlastnikovi.
- **Jeden ucet na protistranu.** Nic se nesdili, ani `ivk`, takze adresy
  zustavaji nepropojitelne i vuci kvantovemu protivnikovi. Znasobuje klicovy
  material, potrebuje tagy nebo jedno zkusebni desifrovani na ucet a platba,
  ktera cerpa z notes prijatych od dvou protistran, potrebuje v jednom bundlu
  dva spending keys.
- **Tag vazany na note, ne na citac.**
  `tag = BLAKE2b("DashPlatform_NoteTag", k_tag || rho)[0..16]`, s `rho`
  samotneho note, ktere je ulozeno vedle nej. `rho` je nullifier odhaleny
  akci note, takze se neopakuje, dokud pool zaznamenava nullifier kazde akce,
  vcetne dummy utraceni v bundlech pouze s vystupy (Dash Platform to dela od
  verze protokolu 14). Odesilatel pak nevede zadny citac, tag se nemuze
  vyskytnout dvakrat a tag zkopirovany na jiny note se s nicim neshoduje.
  Cenou je, ze prijemce uz nemuze tag vyhledat:
  pro kazdy ulozeny note spocita jeden hash na kazdy klic protistrany. Pri
  ~0,5 us na BLAKE2b, ktere predpoklada nasledujici cast, to je ~25 us na note
  pro 50 protistran a ~500 us pro 1 000, oproti ~141 us za zkusebni
  desifrovani. Citac udrzuje skenovani nezavisle na poctu protistran; tag
  vazany na note udrzuje odesilatele bez stavu a vylucuje opakovani.
- **Nekolik klicu pro zapouzdreni pro jeden klic pro dekapsulaci.** To by byla
  skutecna diverzifikace. ML-KEM ve standardizovane podobe ji nenabizi a
  nenasli jsme zadnou publikovanou konstrukci, takze design na zadnou
  nespoleha.

Design Tachyon od Zcash se ubira stejnym smerem: adresa je platebni klic plus
klic ML-KEM pro zapouzdreni, vytvoreny nove pro kazdeho odesilatele, a notes se
nachazeji podle tagu (viz
[popis Tachyonu](https://github.com/tachyon-zcash/tachyon/pull/129)).

#### Priklad: DashPay

Zadost o kontakt v DashPay uz nese chranenou adresu urcenou jen pro tento
kontakt, odvozenou z unikatniho klice zadosti. Hash tehoz unikatniho klice
muze slouzit jako `context` a zadost nese adresu pro protistranu s jejim
klicem ML-KEM. Sifrovani samotne zadosti pak musi byt postkvantove, coz
vymena klicu secp256k1 z DIP-15 neni. Chranena adresa verejneho profilu je
zverejnena adresa.

#### Otevrene otazky

- Anonymita sifrovych textu ML-KEM podle FIPS 203, jak je uvedeno vyse.
- Zda se tag ridi citacem, nebo je vazany na note. S citacem: jak se
  odesilatel s nekolika zarizenimi vyhne dvojimu pouziti jednoho `n`.
- Velikost tagu, velikost okna `W` a rezerva po obnoveni.
- Co dostane zarizeni urcene jen ke sledovani: `kem_root` a kontexty, nebo jen
  seedy nekterych klicu.
- Oddelovace domen.

Nic z toho zatim neprezkoumal zadny kryptograf.

### Vykon trial decryption

| Krok | Soucasne | Hybridni | Delta |
|------|---------|----------|-------|
| Pallas ECDH | ~100 us | ~100 us | — |
| ML-KEM-768 Decaps | — | ~40 us | +40 us |
| BLAKE2b KDF | ~0,5 us | ~1 us | — |
| ChaCha20 (52 bytes) | ~0,1 us | ~0,1 us | — |
| **Celkem na note** | **~101 us** | **~141 us** | **+40% overhead** |

Skenovani 100 000 notes: ~10,1 s → ~14,1 s. Rezie je vyznamna, ale ne
neprijatelna. Dekapsulace ML-KEM bezi v konstantnim case bez vyhody davkoveho
zpracovani (na rozdil od operaci s eliptickymi krivkami), takze se skaluje
linearne.

### Dopad na ZK obvody

**Zadny.** Hybridni KEM je zcela ve vrstve transportu/sifrovani. Obvod Halo 2
prokazuje existenci note, spravnost nullifier a rovnovahu hodnot — nedokazuje
nic o sifrovani. Zadne zmeny proving keys, verifying keys ani omezeni obvodu.

### Srovnani s odvetvim

| System | Pristup | Status |
|--------|---------|--------|
| **Signal** (PQXDH) | X25519 + ML-KEM-768, povinne pro vsechny uzivatele | **Nasazeno** (2023) |
| **Chrome/Firefox TLS** | X25519 + ML-KEM-768 hybridni vymena klicu | **Nasazeno** (2024) |
| **X-Wing** (navrh IETF) | X25519 + ML-KEM-768, ucelovy kombinator | Navrh standardu |
| **Zcash** | [ZIP 2005](https://zips.z.cash/zip-2005): kvantova obnovitelnost fondu v novem poolu, ktera nechrani obsah notes. Tachyon: adresa pro kazdeho odesilatele, kazda s vlastnim klicem ML-KEM | ZIP 2005 finalni; Tachyon ve fazi navrhu |
| **Dash Platform** | Pallas ECDH + ML-KEM-768 (navrhovano) | Faze navrhu |

## Kdy nasadit

### Otazka casoveho harmonogramu

- **Soucasny stav (2026):** Zadny kvantovy pocitac nemuze prolomit 255-bitove
  ECC. Nejvetsi demonstrovana kvantova faktorizace: ~50 bitu. Mezera: rady
  velikosti.
- **Kratkodobe (2030-2035):** Hardwarove plany od IBM, Google, Quantinuum
  ciluji na miliony qubitu. Implementace a sady parametru ML-KEM dozraji.
- **Strednedobne (2035-2050):** Vetsina odhadu umistuje prichod CRQC do tohoto
  okna. Data HNDL sbirana dnes jsou ohrozena.
- **Dlouhodobe (2050+):** Konsensus mezi kryptografy: velke kvantove pocitace
  jsou otazkou "kdy", ne "jestli".

### Doporucena strategie

**1. Navrhujte s ohledem na aktualizovatelnost jiz nyni.** Zajistete, aby format
ulozeneho zaznamu, struktura `TransmittedNoteCiphertext` a rozlozeni polozek
BulkAppendTree byly verzovane a rozsiritelne. To je malo nakladne a uchovava
moznost pozdeji pridat sifrovy text hybridniho KEM a detekcni tag.

**2. Nasadte hybridni KEM, az bude pripraven, a ucinte ho povinnym.** Nenabizejte
dva pooly (klasicky a hybridni). Rozdeleni anonymni mnoziny porazi ucel
chranenych transakci — uzivatele schovavajici se v mensi skupine jsou mene
soukromi, ne vice. Po nasazeni kazdy note pouziva hybridni schema a nese tag.

**3. Ciloujte na okno 2028-2030.** To je dobre pred jakoukoli realistickou
kvantovou hrozbou, ale po stabilizaci implementaci a velikosti parametru ML-KEM.
Umoznuje to take ucit se ze zkusenosti s nasazenim Zcash a Signal.

**4. Monitorujte spousteci udalosti:**
- NIST nebo NSA narizujici terminy postkvantove migrace
- Vyznamne pokroky v kvantovem hardwaru (>100 000 fyzickych qubitu s opravou
  chyb)
- Kryptoanalyticke pokroky proti problemum mrizek (ovlivnily by volbu ML-KEM)

### Co nevyzaduje nalehave akce

| Komponenta | Proc muze pockat |
|-----------|------------------|
| Podpisy autorizace utraty | Paddelani je v realnem case, ne retroaktivni. Aktualizace na ML-DSA/SLH-DSA pred prichodem CRQC. |
| System dukazu Halo 2 | Paddelani dukazu je v realnem case. Migrace na system zalozeny na STARK, az bude potreba. |
| Odolnost Sinsemilla proti kolizim | Uzitecna pouze pro nove utoky, ne retroaktivni. Zahrnuta v migraci systemu dukazu. |
| Value commitments | Jejich skryvani nestoji na zadnem predpokladu obtiznosti, takze castky zustavaji skryte. Prolomi se pouze binding, a to v realnem case. Zahrnuto v migraci systemu dukazu. |
| Infrastruktura GroveDB Merk/MMR/Blake3 | **Jiz kvantove bezpecna na zaklade soucasnych kryptografickych predpokladu.** Neni potreba zadnych akci na zaklade znamych utoku. |

## Reference postkvantovych alternativ

### Pro sifrovani (nahrada ECDH)

| Schema | Typ | Public key | Ciphertext | Kategorie NIST | Poznamky |
|--------|-----|-----------|-----------|----------------|---------|
| ML-KEM-768 | Lattice (MLWE) | 1 184 B | 1 088 B | 3 (192-bit) | FIPS 203, prumyslovy standard |
| ML-KEM-512 | Lattice (MLWE) | 800 B | 768 B | 1 (128-bit) | Mensi, nizsi marze |
| ML-KEM-1024 | Lattice (MLWE) | 1 568 B | 1 568 B | 5 (256-bit) | Zbytecne pro hybrid |

### Pro podpisy (nahrada RedPallas/Schnorr)

| Schema | Typ | Public key | Signature | Kategorie NIST | Poznamky |
|--------|-----|-----------|----------|----------------|---------|
| ML-DSA-65 (Dilithium) | Lattice | 1 952 B | 3 293 B | 3 | FIPS 204, rychly |
| SLH-DSA (SPHINCS+) | Zalozeny na hashich | 32-64 B | 7 856-49 856 B | 1-5 | FIPS 205, konzervativni |
| XMSS/LMS | Zalozeny na hashich (stateful) | 60 B | 2 500 B | ruzne | Stateful — znovupouziti = prolomeni |

### Pro ZK dukazy (nahrada Halo 2)

| System | Predpoklad | Velikost dukazu | Postkvantovy | Poznamky |
|--------|-----------|----------------|-------------|---------|
| STARKs | Hash functions (collision resistance) | ~100-400 KB | **Ano** | Pouzivano StarkNet |
| Plonky3 | FRI (hash-based polynomial commitment) | ~50-200 KB | **Ano** | Aktivni vyvoj |
| Halo 2 (soucasny) | ECDLP on Pasta curves | ~5 KB | **Ne** | Soucasny system Orchard |
| Lattice SNARKs | MLWE | Vyzkum | **Ano** | Neni pripraveno pro produkci |

### Ekosystem Rust crate

| Crate | Zdroj | FIPS 203 | Overeny | Poznamky |
|-------|-------|----------|---------|---------|
| `libcrux-ml-kem` | Cryspen | Ano | Formalne overeny (hax/F*) | Nejvyssi zaruka |
| `ml-kem` | RustCrypto | Ano | Constant-time, neauditovany | Kompatibilita s ekosystemem |
| `fips203` | integritychain | Ano | Constant-time | Pure Rust, no_std |

## Shrnutí

```text
┌─────────────────────────────────────────────────────────────────────┐
│  SHRNUTÍ KVANTOVÝCH HROZEB PRO GROVEDB + ORCHARD                    │
│                                                                     │
│  BEZPEČNÉ ZA SOUČASNÝCH PŘEDPOKLADŮ (založené na hašování):         │
│    ✓ Blake3 Merk stromy, MMR, BulkAppendTree                        │
│    ✓ BLAKE2b KDF, PRF^expand                                        │
│    ✓ Symetrické šifrování ChaCha20-Poly1305                         │
│    ✓ Všechny autentizační řetězce důkazů GroveDB                    │
│                                                                     │
│  OPRAVIT PŘED ULOŽENÍM DAT (retroaktivní HNDL):                     │
│    ✗ Šifrování poznámek (dohoda klíčů ECDH) → Hybridní KEM          │
│      odhaleno: každý účet se známou adresou                         │
│      neodhaleno: závazky hodnot, out_ciphertext                     │
│                                                                     │
│  OPRAVIT PŘED PŘÍCHODEM KVANTOVÝCH POČÍTAČŮ (pouze reálný čas):     │
│    ~ Autorizace útraty → ML-DSA / SLH-DSA                           │
│    ~ ZK důkazy → STARKs / Plonky3                                   │
│    ~ Sinsemilla → hašovací Merkle strom                             │
│    ~ Vazba závazků hodnot → spolu se systémem důkazů                │
│                                                                     │
│  DOPORUČENÝ HARMONOGRAM:                                            │
│    2026-2028: Návrh pro rozšiřitelnost, verzování formátů           │
│    2028-2030: Nasazení povinného hybridního KEM pro šifrování       │
│               s klíčem ML-KEM pro každou protistranu a tagy         │
│    2035+: Migrace podpisů a systému důkazů dle potřeby              │
└─────────────────────────────────────────────────────────────────────┘
```

---
