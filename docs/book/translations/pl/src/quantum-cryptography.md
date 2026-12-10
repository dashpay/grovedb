# Kryptografia kwantowa — Analiza zagrożeń postkwantowych

Ten rozdział analizuje, jak komputery kwantowe wpłynęłyby na prymitywy
kryptograficzne używane w GroveDB i protokołach transakcji chronionych
zbudowanych na nim (Orchard, Dash Platform). Obejmuje on, które komponenty są
podatne, które są bezpieczne, co oznacza "harvest now, decrypt later" dla
przechowywanych danych i jakie strategie łagodzenia istnieją — w tym hybrydowe
projekty KEM.

## Dwa algorytmy kwantowe, które mają znaczenie

Tylko dwa algorytmy kwantowe są istotne dla kryptografii w praktyce:

**Algorytm Shora** rozwiązuje problem logarytmu dyskretnego (i faktoryzacji
liczb całkowitych) w czasie wielomianowym. Dla 255-bitowej krzywej eliptycznej
jak Pallas wymaga to około 510 kubitów logicznych — ale z narzutem korekcji
błędów rzeczywiste wymaganie wynosi około 4 milionów kubitów fizycznych.
Algorytm Shora **całkowicie łamie** całą kryptografię krzywych eliptycznych
niezależnie od rozmiaru klucza.

**Algorytm Grovera** zapewnia kwadratowe przyspieszenie przeszukiwania
brute-force. 256-bitowy klucz symetryczny efektywnie staje się 128-bitowym.
Jednak głębokość obwodu dla algorytmu Grovera na 128-bitowej przestrzeni kluczy
wynosi nadal 2^64 operacji kwantowych — wielu kryptografów uważa, że nigdy nie
będzie to praktyczne na rzeczywistym sprzęcie z powodu limitów dekoherencji.
Algorytm Grovera zmniejsza marginesy bezpieczeństwa, ale nie łamie dobrze
sparametryzowanej kryptografii symetrycznej.

| Algorytm | Cele | Przyspieszenie | Praktyczny wpływ |
|----------|------|----------------|------------------|
| **Shor** | ECC discrete log, RSA factoring | Czas wielomianowy (wykładnicze przyspieszenie nad klasycznym) | **Całkowite złamanie** ECC |
| **Grover** | Przeszukiwanie kluczy symetrycznych, hash preimage | Kwadratowe (połowi bity klucza) | 256-bit → 128-bit (nadal bezpieczne) |

## Prymitywy kryptograficzne GroveDB

GroveDB i protokół chroniony oparty na Orchard używają mieszanki prymitywów
krzywych eliptycznych i symetrycznych/opartych na hashach. Poniższe tabele
klasyfikują każdy prymityw według jego podatności kwantowej:

### Podatne na atak kwantowy (algorytm Shora — 0 bitów postkwantowych)

| Prymityw | Miejsce użycia | Co zostaje złamane |
|----------|---------------|---------------------|
| **Pallas ECDLP** | Note commitments (cmx), ephemeral keys (epk/esk), viewing keys (ivk), payment keys (pk_d), nullifier derivation | Odzyskanie dowolnego klucza prywatnego z jego publicznego odpowiednika |
| **ECDH key agreement** (Pallas) | Wyprowadzanie kluczy szyfrowania symetrycznego dla note ciphertexts | Odzyskanie incoming viewing key ze znanego adresu → odszyfrowanie każdego note wysłanego na to konto |
| **Sinsemilla hash** | Ścieżki Merkle CommitmentTree, in-circuit hashing | Odporność na kolizje zależy od ECDLP; maleje, gdy Pallas zostaje złamany |
| **Halo 2 IPA** | System dowodów ZK (polynomial commitment over Pasta curves) | Fałszowanie dowodów dla fałszywych stwierdzeń (fałszerstwo, nieautoryzowane wydatki) |
| **Pedersen commitments** | Value commitments (cv_net) ukrywające kwoty transakcji | Otwarcie commitmentu na inną wartość (fałszowanie dowodów salda). Kwoty pozostają ukryte: commitment jest doskonale ukrywający |

### Bezpieczne kwantowo (algorytm Grovera — 128+ bitów postkwantowych)

| Prymityw | Miejsce użycia | Bezpieczeństwo postkwantowe |
|----------|---------------|------------------------------|
| **Blake3** | Hashe węzłów Merk tree, MMR nodes, BulkAppendTree state roots, subtree path prefixes | 128-bit preimage, 128-bit second-preimage |
| **BLAKE2b-256** | KDF do wyprowadzania kluczy symetrycznych, outgoing cipher key, PRF^expand | 128-bit preimage |
| **ChaCha20-Poly1305** | Szyfruje enc_ciphertext i out_ciphertext (klucze 256-bit) | 128-bit key search (bezpieczne, ale ścieżka wyprowadzania klucza przez ECDH nie jest) |
| **PRF^expand** (BLAKE2b-512) | Wyprowadza esk, rcm, psi z rseed | 128-bit PRF security |

### Infrastruktura GroveDB: bezpieczna kwantowo z założenia

Wszystkie struktury danych GroveDB opierają się wyłącznie na hashowaniu Blake3:

- **Merk AVL trees** — hashe węzłów, combined_value_hash, propagacja child hash
- **MMR trees** — hashe węzłów wewnętrznych, obliczanie szczytów, wyprowadzanie root
- **BulkAppendTree** — łańcuchy hashowe bufora, dense Merkle roots, epoch MMR
- **CommitmentTree state root** — `blake3("ct_state" || sinsemilla_root || bulk_state_root)`
- **Subtree path prefixes** — hashowanie Blake3 segmentów ścieżki
- **V1 proofs** — łańcuchy uwierzytelniania przez hierarchię Merk

**Obecnie nie są potrzebne żadne zmiany.** Dowody Merk tree GroveDB, sprawdzanie
spójności MMR, rooty epok BulkAppendTree i wszystkie łańcuchy uwierzytelniania
dowodów V1 pozostają bezpieczne wobec komputerów kwantowych. Infrastruktura
oparta na hashach jest najsilniejszą częścią systemu postkwantowego.

## Zagrożenia retroaktywne vs zagrożenia w czasie rzeczywistym

To rozróżnienie jest kluczowe dla priorytetyzacji tego, co naprawić i kiedy.

**Zagrożenia retroaktywne** kompromitują dane, które są już przechowywane.
Przeciwnik rejestruje dane dzisiaj i odszyfrowuje je, gdy komputery kwantowe
będą dostępne. Te zagrożenia **nie mogą być złagodzone po fakcie** — gdy dane
są na łańcuchu, nie można ich ponownie zaszyfrować ani odwołać.

**Zagrożenia w czasie rzeczywistym** wpływają tylko na transakcje tworzone w
przyszłości. Przeciwnik z komputerem kwantowym może fałszować podpisy lub
dowody, ale tylko dla nowych transakcji. Stare transakcje zostały już
zwalidowane i potwierdzone przez sieć.

| Zagrożenie | Typ | Co zostaje ujawnione | Pilność |
|-----------|------|----------------------|---------|
| **Odszyfrowanie note** (enc_ciphertext) | **Retroaktywne** | Każdy note wysłany na konto, którego jeden z adresów zna przeciwnik: który adres, kwota, memo, rseed | **Wysoka** — przechowywane na zawsze |
| Value commitments (cv_net) | Nieretroaktywne | Nic. Commitment jest doskonale ukrywający, więc kwoty pozostają ukryte; łamie się tylko jego wiązanie (zob. fałszowanie podpisu binding) | Brak |
| Dane odzyskiwania nadawcy (out_ciphertext) | Nieretroaktywne | Nic, dopóki outgoing viewing key pozostaje tajny: jego klucz to PRF BLAKE2b z `ovk`, a nie uzgadnianie kluczy | Brak |
| Fałszowanie autoryzacji wydatków | W czasie rzeczywistym | Może fałszować nowe podpisy wydatków | Niska — aktualizacja przed QC |
| Fałszowanie dowodów Halo 2 | W czasie rzeczywistym | Może fałszować nowe dowody (fałszerstwo) | Niska — aktualizacja przed QC |
| Kolizja Sinsemilla | W czasie rzeczywistym | Może fałszować nowe ścieżki Merkle | Niska — obejmowane przez fałszowanie dowodów |
| Fałszowanie podpisu binding | W czasie rzeczywistym | Może fałszować nowe dowody salda | Niska — aktualizacja przed QC |

### Co dokładnie zostaje ujawnione?

**Jeśli szyfrowanie note zostanie złamane** (główne zagrożenie HNDL):

Atak zaczyna się od adresu płatności, a nie od łańcucha. Adres to `(d, pk_d)`,
gdzie `pk_d = [ivk] * g_d` i `g_d = DiversifyHash(d)`. Przeciwnik kwantowy,
który posiada jeden adres konta, rozwiązuje to równanie względem incoming
viewing key `ivk` za pomocą algorytmu Shora. Mając `ivk`, robi to samo co
portfel właściciela: dla każdego przechowywanego note oblicza `[ivk] * epk`,
wyprowadza klucz symetryczny i próbuje odszyfrować `enc_ciphertext`. Otwiera
się każdy note wysłany na **dowolny** adres tego konta, ponieważ wszystkie
zdywersyfikowane adresy konta współdzielą jeden `ivk`. To ujawnia pełny
plaintext note:

| Pole | Rozmiar | Co ujawnia |
|------|---------|-----------|
| version | 1 byte | Wersja protokołu (niewrażliwa) |
| diversifier | 11 bytes | Który z adresów konta otrzymał płatność |
| value | 8 bytes | Dokładna kwota transakcji |
| rseed | 32 bytes | Losowość note (`esk`, `rcm`, `psi`) |
| memo | 36 bytes (DashMemo) | Dane aplikacji, potencjalnie identyfikujące |

Bez adresu konta odbiorcy przechowywany rekord nie daje przeciwnikowi nic do
rozwiązania: `epk = [esk] * g_d` ma dwie niewiadome, ponieważ ani `g_d`, ani
`pk_d` nie są przechowywane, a note commitment ukrywa oba.

Ekspozycja dotyczy więc poszczególnych kont i zależy od tego, kto zna jeden z
adresów konta:

- **Adres opublikowany**, na przykład chroniony adres profilu publicznego.
  Każdy może przeprowadzić atak na to konto.
- **Adres przekazany kontrahentowi**: giełdzie, sprzedawcy, kontaktowi. Ten
  kontrahent, a także każdy, komu przekazał adres, może go przeprowadzić.
- **Adres, który był przesyłany przy klasycznym uzgadnianiu kluczy**, na
  przykład adres w wiadomości zaszyfrowanej z użyciem wymiany kluczy na
  krzywych eliptycznych. Ten sam przeciwnik najpierw łamie to uzgadnianie
  kluczy i odczytuje adres.

Dla takiego konta przeciwnik poznaje każdą przychodzącą płatność: jej kwotę,
jej memo i adres, na który została wysłana. Samo to nie mówi mu, kiedy note
zostaje wydany. Nullifier note zależy również od nullifier deriving key `nk`,
którego nie da się odzyskać z adresu ani z `ivk`. (Reszta, którą portfel wysyła
na adres pod tym samym `ivk`, jest ujawniona jak każdy inny przychodzący note i
oznacza transakcję, która ją wytworzyła, jako transakcję tego konta.)

**Value commitments nie są zagrożeniem retroaktywnym.**

`cv_net = [v]*V + [rcv]*R` to Pedersen commitment ze świeżym losowym `rcv`.
Jest doskonale ukrywający: dla każdej kandydującej kwoty istnieje `rcv`, który
daje ten sam punkt, więc rozwiązanie logarytmów dyskretnych daje jedno równanie
z dwiema niewiadomymi i nie mówi przeciwnikowi nic o `v`. Algorytm Shora łamie
**wiązanie** (binding) commitmentu: przeciwnik może otworzyć commitment na inną
kwotę, co jest wymienionym wyżej fałszowaniem salda w czasie rzeczywistym.

**Dane odzyskiwania nadawcy również nie są zagrożeniem retroaktywnym.**

`out_ciphertext` jest szyfrowany kluczem wyprowadzonym za pomocą BLAKE2b z
outgoing viewing key `ovk` nadawcy, value commitment, note commitment i `epk`.
Nie ma tu żadnego uzgadniania kluczy, a `ovk` nie ma publicznego odpowiednika,
więc algorytm Shora nie ma czego atakować. Otwiera się on tylko dla kogoś, kto
posiada `ovk`.

## Atak "Harvest Now, Decrypt Later"

To jest najpilniejsze i najbardziej praktyczne zagrożenie kwantowe.

**Model ataku:** Przeciwnik na poziomie państwowym (lub dowolna strona z
wystarczającą ilością pamięci) rejestruje wszystkie dane chronionych transakcji
on-chain dzisiaj. Dane te są publicznie dostępne na blockchainie i niezmienne.
Przeciwnik zbiera też adresy płatności, gdziekolwiek się pojawią. Czeka na
kryptograficznie istotny komputer kwantowy (CRQC), a następnie, dla każdego
konta, którego adres posiada:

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

Wystarczy jedno uruchomienie algorytmu Shora na konto. Kroki od 3 do 6 to
zwykłe trial decryption, które wykonuje portfel, i nie wymagają komputera
kwantowego.

**Kluczowy wniosek:** Szyfrowanie symetryczne (ChaCha20-Poly1305) jest
doskonale bezpieczne kwantowo. Podatność leży całkowicie w **ścieżce
wyprowadzania klucza** — klucz symetryczny jest wyprowadzany z shared secret
ECDH, a ECDH jest łamany przez algorytm Shora. Atakujący nie łamie szyfrowania;
odzyskuje klucz.

**Retroaktywność:** Ten atak jest **całkowicie retroaktywny**. Każdy note już
przechowywany dla konta staje się czytelny, gdy CRQC będzie istniało, a jego
operator pozna jeden z adresów konta, również adres, który stanie się znany
dopiero później. Danych nie można ponownie zaszyfrować ani ochronić po fakcie.
Dlatego należy to rozwiązać, zanim dane zostaną zapisane, nie po.

## Łagodzenie: Hybrydowy KEM (ML-KEM + ECDH)

Obrona przed HNDL polega na wyprowadzaniu klucza szyfrowania symetrycznego z
**dwóch niezależnych mechanizmów uzgadniania kluczy**, tak aby złamanie tylko
jednego było niewystarczające. Nazywa się to hybrydowym KEM.

### ML-KEM-768 (CRYSTALS-Kyber)

ML-KEM to standaryzowany przez NIST (FIPS 203, sierpień 2024) postkwantowy
mechanizm enkapsulacji kluczy oparty na problemie Module Learning With Errors
(MLWE).

| Parametr | ML-KEM-512 | ML-KEM-768 | ML-KEM-1024 |
|----------|-----------|-----------|------------|
| Public key (ek) | 800 bytes | **1 184 bytes** | 1 568 bytes |
| Ciphertext (ct) | 768 bytes | **1 088 bytes** | 1 568 bytes |
| Shared secret | 32 bytes | 32 bytes | 32 bytes |
| Kategoria NIST | 1 (128-bit) | **3 (192-bit)** | 5 (256-bit) |

**ML-KEM-768** to rekomendowany wybór — jest to zestaw parametrów używany przez
X-Wing, PQXDH Signal i hybrydową wymianę kluczy TLS Chrome/Firefox. Kategoria 3
zapewnia komfortowy margines przed przyszłymi postępami kryptoanalizy kratek.

### Jak działa schemat hybrydowy

**Obecny przepływ (podatny):**

```text
Sender:
  esk = PRF(rseed, rho)                    // deterministic from note
  epk = [esk] * g_d                         // Pallas curve point
  shared_secret = [esk] * pk_d              // ECDH (broken by Shor's)
  K_enc = BLAKE2b("Zcash_OrchardKDF", shared_secret || epk)
  enc_ciphertext = ChaCha20(K_enc, note_plaintext)
```

**Przepływ hybrydowy (odporny kwantowo):**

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

**Odszyfrowanie odbiorcy:**

```text
Recipient:
  ss_ecdh = [ivk] * epk                    // same ECDH (using incoming viewing key)
  ss_pq = ML-KEM-768.Decaps(dk_pq, ct_pq)  // NEW: KEM decapsulation
  K_enc = BLAKE2b("DashPlatform_HybridKDF", ss_ecdh || ss_pq || ct_pq || epk)
  note_plaintext = ChaCha20.Decrypt(K_enc, enc_ciphertext)
```

### Gwarancja bezpieczeństwa

Połączony KEM jest bezpieczny IND-CCA2, jeśli **którykolwiek** z komponentów
KEM jest bezpieczny. Jest to formalnie udowodnione przez
[Giacon, Heuer i Poettering (2018)](https://eprint.iacr.org/2018/024)
dla kombinatorów KEM używających PRF (BLAKE2b się kwalifikuje) i niezależnie
przez [dowód bezpieczeństwa X-Wing](https://eprint.iacr.org/2024/039).

| Scenariusz | ECDH | ML-KEM | Połączony klucz | Status |
|-----------|------|--------|-----------------|--------|
| Świat klasyczny | Bezpieczny | Bezpieczny | **Bezpieczny** | Oba nienaruszone |
| Kwant łamie ECC | **Złamany** | Bezpieczny | **Bezpieczny** | ML-KEM chroni |
| Postępy kratek łamią ML-KEM | Bezpieczny | **Złamany** | **Bezpieczny** | ECDH chroni (tak jak dziś) |
| Oba złamane | Złamany | Złamany | **Złamany** | Wymaga dwóch jednoczesnych przełomów |

Dla opisanego wcześniej ataku oznacza to, że odzyskanie `ivk` z adresu niczego
już nie otwiera: `K_enc` potrzebuje również `ss_pq`, a to wymaga klucza
dekapsulacji. Przekazanie lub opublikowanie adresu przestaje być retroaktywnym
ryzykiem dla zawartości notes utworzonych w schemacie hybrydowym.

Pozostaje jedna ekspozycja, i dotyczy tego, kiedy notes zostały wysłane, a nie
tego, co zawierają. Adres utworzony dla jednego kontrahenta pozwala każdemu, kto
go zdobędzie, w dowolnym późniejszym czasie obliczyć jego tagi i zobaczyć, które
przechowywane notes zostały na niego wysłane (zob.
[Adresy, powiązywalność i wykrywanie notes](#addresses-linkability-and-note-detection)).
Adres opublikowany nie ma tej ekspozycji.

Notes zapisane przed schematem hybrydowym pozostają tak samo ujawnione jak
wcześniej.

### Wpływ na rozmiar

Hybrydowy KEM dodaje szyfrogram ML-KEM-768 (1 088 bajtów) do każdego
przechowywanego note i rozszerza outgoing ciphertext, aby uwzględnić shared
secret ML-KEM dla odzyskiwania nadawcy. 16-bajtowy tag wykrywania, objaśniony w
sekcji
[Adresy, powiązywalność i wykrywanie notes](#addresses-linkability-and-note-detection),
uzupełnia rekord:

**Przechowywany rekord na note:**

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

**Przechowywanie w skali:**

| Notes | Obecne (312 B) | Hybrydowe (1 448 B) | Delta |
|-------|---------------|---------------------|-------|
| 100 000 | 29,8 MB | 138 MB | +108 MB |
| 1 000 000 | 298 MB | 1,35 GB | +1,06 GB |
| 10 000 000 | 2,91 GB | 13,5 GB | +10,6 GB |

**Rozmiar adresu:**

```text
Current:  diversifier (11) + pk_d (32) = 43 bytes
Hybrid:   diversifier (11) + pk_d (32) + ek_pq (1,184) = 1,227 bytes
```

1 184-bajtowy klucz publiczny ML-KEM musi być zawarty w adresie, aby nadawcy
mogli wykonać enkapsulację. Przy ~1 960 znakach Bech32m jest to duży rozmiar,
ale nadal mieści się w kodzie QR (maks. ~2 953 znaków alfanumerycznych). Adres
określa też, czy jest adresem opublikowanym, czy adresem kontrahenta, co
decyduje o tym, jak jego nadawca wypełnia tag.

### Zarządzanie kluczami

Każda para kluczy ML-KEM jest wyprowadzana deterministycznie ze spending key,
poprzez jeden wspólny korzeń. Konto ma więcej niż jedną parę kluczy; następna
sekcja wyjaśnia dlaczego.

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

`PRF^expand` zwraca 64 bajty, czyli dokładnie seed `d || z`, który przyjmuje
generowanie kluczy FIPS 203. `context` to 32 bajty, które identyfikują jedną
relację z kontrahentem. Wybiera go aplikacja i musi to być coś, co odtworzony
portfel potrafi ponownie obliczyć z danych, które nadal może odczytać.

`T_KEM` to bajt domeny, który nie został jeszcze przydzielony. Musi to być
bajt, którego `PRF^expand` jeszcze nie używa. Wcześniejsza wersja tego rozdziału
pokazywała `0x09` i `0x0A`; `0x09` jest zajęty, wyprowadza `psi` z `rseed`.

**Nie są potrzebne zmiany w kopiach zapasowych.** Istniejące 24-wyrazowe frazy
seed obejmują każdy klucz ML-KEM, ponieważ wszystkie są wyprowadzane ze
spending key deterministycznie. Odzyskiwanie portfela działa jak dotychczas, o
ile każdy `context` da się ponownie obliczyć.

**Viewing keys.** Urządzenie, które tylko obserwuje płatności, potrzebuje
`kem_root`, 32 bajty, obok incoming viewing key. Na podstawie `kem_root`
urządzenie odtwarza klucz dekapsulacji konta. Dla klucza kontrahenta
potrzebuje też `context` tego kontrahenta: albo może odczytać dane, z których
portfel oblicza `context`, albo portfel przekazuje mu konteksty. Bez `context`
urządzenie nie może wyprowadzić klucza ani tagów tego kontrahenta i nie widzi
tych płatności.

### Adresy, powiązywalność i wykrywanie notes {#addresses-linkability-and-note-detection}

#### Problem

Orchard daje jednemu kontu dowolną liczbę adresów, których nie da się od siebie
odróżnić. Adres to `(d, pk_d)`, gdzie `pk_d = [ivk] * g_d`: ten sam sekret
zastosowany do innego punktu bazowego dla każdego diversifier `d`. Nikt bez
`ivk` nie potrafi stwierdzić, że dwa takie adresy należą do siebie, a portfel
znajduje płatności na wszystkie z nich za pomocą jednego trial decryption na
note.

ML-KEM nie ma takiej operacji. Klucz dekapsulacji ma jeden klucz enkapsulacji.
Gdyby każdy adres konta zawierał ten sam `ek_pq`, każdy, kto posiada dwa adresy
konta, mógłby je powiązać, porównując te 1 184 bajty.

Skala tego problemu:

- **Nic nie pojawia się na łańcuchu.** Rekordy puli nie zawierają adresów, a
  szyfrogram ML-KEM nie powinien identyfikować klucza, dla którego został
  utworzony. Ta właściwość (anonimowość, czyli key privacy) została udowodniona
  dla Kyber z rundy 3 przez
  [Maram i Xagawa](https://eprint.iacr.org/2022/1696). Nie znamy jeszcze
  opublikowanego dowodu dla ostatecznego schematu FIPS 203.
- **Powiązać je mogą tylko ci, którzy posiadają dwa adresy.** Typowym
  przypadkiem jest sprzedawca i giełda porównujący adresy, które dał im jeden
  klient.
- **To strata tylko wobec klasycznych przeciwników.** Przeciwnik kwantowy
  posiadający dwa adresy wiąże je już dziś: odzyskuje `ivk` z jednego i
  sprawdza `pk_d' = [ivk] * g_d'` na drugim.

#### Proponowany projekt: klucz na kontrahenta, znajdowany po tagu

Adres zawiera własny klucz ML-KEM, a klucz zależy od tego, dla kogo jest adres.

| Rodzaj adresu | Klucz ML-KEM | Kto może go posiadać | Jak portfel znajduje swoje notes |
|---------------|-------------|----------------------|----------------------------------|
| **Opublikowany** | Klucz konta | Każdy | Przez trial decryption |
| **Kontrahenta** | Świeża para kluczy dla tego kontrahenta, z `context` | Jeden kontrahent | Po tagu note |

Reszta trafia na własny adres portfela pod kluczem konta i jest znajdowana tym
samym trial decryption.

Dwa adresy kontrahentów jednego konta, utworzone dla różnych kontekstów, nie
współdzielą niczego, co dałoby się porównać: ich `pk_d` są niepowiązywalne tak
jak dziś, a ich `ek_pq` to niezależne klucze. Dwa adresy utworzone dla tego
samego `context` niosą ten sam `ek_pq`, i dlatego `context` oznacza jedną
relację i nigdy nie jest ponownie używany dla innej. Format adresu ma te same
1 227 bajtów dla każdego rodzaju.
Typ adresu mówi, jakiego jest rodzaju, ponieważ nadawca traktuje tag inaczej.

Niezależne klucze mają swój koszt: żaden pojedynczy klucz dekapsulacji nie
otwiera każdego note, więc portfel musi wiedzieć, dla którego klucza note
został utworzony, zanim spróbuje. Do tego służy tag.

**Tag.** Każdy przechowywany note niesie jawnie 16-bajtowy tag.

```text
Counterparty address (sender and recipient both hold ek_pq):
  k_tag = BLAKE2b-256("DashPlatform_TagKey", ek_pq)
  tag_n = BLAKE2b("DashPlatform_NoteTag", k_tag || n)[0..16]     n = 0, 1, 2, ...

Published address, change, and dummy notes:
  tag   = 16 random bytes
```

Nadawca używa każdego `n` raz i idzie dalej. Obie strony pracują z jednym
rozmiarem okna `W`, stałą protokołu:

- Nadawca nigdy nie używa `n`, które jest o `W` lub więcej powyżej najwyższego
  `n` jego własnych przechowywanych notes. Przechowywany note jest własnym
  note nadawcy, gdy jego `out_ciphertext` otwiera się pod outgoing viewing key
  nadawcy; pasujący tag nie wystarcza, ponieważ każdy może skopiować tag.
- Odbiorca przechowuje, dla każdego klucza kontrahenta, tagi do `W` powyżej
  najwyższego `n`, które zostało odszyfrowane, w tablicy wyszukiwania.

Odbiorca odszyfrowuje każdy note, który liczy nadawca, a być może więcej,
ponieważ każdy inny, kto posiada adres, też może na niego zapłacić, a nadawca
tych notes nie liczy. Najwyższe `n`, które odbiorca odszyfrował, nigdy więc nie
jest niższe niż u nadawcy, zatem każdy tag, którego może użyć uczciwy nadawca,
jest w tablicy odbiorcy, pod warunkiem że odbiorca czyta przechowywane notes
po kolei (zob. reguły poniżej).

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

Zasady, od których zależy projekt:

- **Każdy note niesie tag.** Note bez tagu wyróżniałby się. Płatność na adres
  opublikowany, reszta i dummy notes niosą losowe bajty.
- **Nadawca używa tagu raz.** Dwa notes z tym samym tagiem wyglądają na
  powiązane. To obowiązek nadawcy, którego nic nie wymusza, a licznik nie
  zawsze jest w stanie go dotrzymać; przypadki wymieniono poniżej.
- **Trafienie, które się nie odszyfrowuje, niczego nie zmienia.** Każdy może
  skopiować widziany tag na własny note, więc tylko note, który się
  odszyfrowuje, przesuwa okno. Tablica zachowuje już użyte tagi, więc note,
  który powtarza jeden z nich, nadal zostaje znaleziony.
- **Note poza oknem zostaje pominięty.** Dlatego ograniczenie nadawcy i
  tablica odbiorcy używają tego samego `W`.
- **Odbiorca czyta przechowywane notes w kolejności, w jakiej zostały
  zapisane.** Ograniczenie nadawcy liczy tylko notes już przechowywane, więc
  note, który pozwala na wyższe `n`, jest zawsze zapisany przed note, który go
  używa. Portfel, który skanuje w innej kolejności, na przykład od
  najnowszych, musi ponownie próbować notes, których nie mógł otworzyć, za
  każdym razem, gdy okno się przesuwa.
- **Portfele dopasowują tagi lokalnie.** Portfel, który prosi serwer o notes z
  danymi tagami, mówi temu serwerowi, które notes są jego.
- **Adres kontrahenta trafia do jednego kontrahenta.** Kto go posiada, może
  obliczyć jego tagi i w ten sposób rozpoznać każdą płatność na niego.
- **Adres kontrahenta jest przesyłany kanałem postkwantowym.** Ktoś, kto
  odczyta go w trakcie przesyłania, również pozna jego tagi.
- **Tag i `ct_pq` są objęte signature hash bundle'a**, tak jak dziś
  szyfrogramy, więc żadnego z nich nie można zmienić w trakcie przesyłania.

Nadawca odtworzony z seeda nie ma zapisu użytych `n`. Oblicza
`tag_0, tag_1, ...` dla adresu i szuka każdego z nich wśród przechowywanych
notes, licząc note tylko wtedy, gdy jest jego własny. Wyszukiwanie kończy się
po `W` kolejnych licznikach bez takiego note: ograniczenie nadawcy oznacza, że
żadna przerwa między dwoma jego przechowywanymi notes nie może być tak długa.
Nadawca kontynuuje następnie o stały margines powyżej najwyższego znalezionego
`n`. Margines jest potrzebny, ponieważ transakcja wysłana przed odtworzeniem
może nadal oczekiwać, a jej tag nie jest jeszcze widoczny. Margines wynosi co
najwyżej `W - 2`, co utrzymuje nadawcę w granicach jego ograniczenia.

Licznik nie może wykluczyć każdego powtórzenia. To samo `n` zostaje wybrane
dwukrotnie, gdy:

- dwa urządzenia jednego nadawcy płacą temu samemu kontrahentowi, gdy płatność
  jednego z nich nadal oczekuje lub nie została jeszcze zauważona przez drugie;
- odtworzony nadawca miał więcej oczekujących transakcji, niż pozwala margines;
- nadawca zostaje odtworzony po raz drugi lub na drugim urządzeniu, gdy
  płatność wykonana od pierwszego odtworzenia nadal oczekuje. Wyszukiwanie
  znajduje to samo najwyższe `n`, a stały margines prowadzi do tego samego
  wyboru, więc wystarczy jedna oczekująca płatność.

Powtórzony tag nie powoduje utraty płatności: odbiorca znajduje oba notes.
Obserwatorowi sugeruje, że te dwa notes są powiązane, ten sam nadawca i ten sam
kontrahent, bez ujawniania, kim są. Nie jest to dowód, ponieważ każdy może
skopiować widziany tag na własny note. Tag powiązany z note, opisany wśród
alternatyw, nie może się powtórzyć.

Tag to 16-bajtowe pole przechowywanego rekordu pokazanego w sekcji Wpływ na
rozmiar.

#### Czego może się dowiedzieć każda ze stron

| Kto | Czego się dowiaduje |
|-----|---------------------|
| Obserwator łańcucha | Niczego z pojedynczego note: tag wygląda losowo, a szyfrogram nie identyfikuje swojego klucza (z zastrzeżeniem powyższego dowodu anonimowości). Dwa notes z tym samym tagiem sugerują, że są powiązane |
| Kontrahent | Które notes zostały wysłane na adres, który otrzymał: jego własne płatności |
| Ktoś inny, kto zdobędzie adres kontrahenta | Które notes zostały wysłane na ten adres i kiedy. Nie ich zawartość |
| Dwóch kontrahentów porównujących swoje adresy | Niczego, klasycznie. Przeciwnik kwantowy wiąże je przez `ivk`, tak jak dziś |
| Każdy, kto posiada adres opublikowany | Jak na niego zapłacić. Nie które notes na niego trafiły |
| Przeciwnik kwantowy posiadający dowolny adres | `ivk`. Samo w sobie nie otwiera to już żadnego note, ponieważ każdy klucz potrzebuje też `ss_pq` |

#### Koszt skanowania

Te liczby stosują szacunki dla poszczególnych kroków z następnej sekcji do
każdego projektu. To arytmetyka na szacunkach, nie pomiary.

| Projekt | Praca na przechowywany note | 100 000 notes |
|---------|-----------------------------|---------------|
| Dziś | 1 ECDH | ~10 s |
| Jeden klucz na konto | 1 ECDH + 1 Decaps | ~14 s |
| Klucz na kontrahenta z tagami | 1 wyszukanie + 1 ECDH + 1 Decaps | ~14 s |
| Klucz na kontrahenta bez tagów, 50 kontrahentów | 1 ECDH + 50 Decaps | ~3,5 min |
| Konto na kontrahenta bez tagów, 50 kontrahentów | 50 ECDH + 50 Decaps | ~12 min |

Przy tagach liczba kontrahentów nie wpływa na koszt. Wiersz liczy jedną
dekapsulację na note. Note, który kopiuje znany tag bez odszyfrowania, kosztuje
jedną więcej, około 40 us, ponieważ portfel próbuje wtedy również klucza konta;
ECDH nie jest powtarzane. Kto to robi, płaci za note za każdym razem.

#### Rozważane alternatywy

- **Jeden klucz na konto.** Najprostszy projekt i to, co ten rozdział
  zaproponował najpierw. Posiadacze dwóch adresów mogą je powiązać. Jest to
  akceptowalne tam, gdzie i tak wiadomo, że każdy adres konta należy do jednego
  właściciela.
- **Jedno konto na kontrahenta.** Nic nie jest współdzielone, nawet `ivk`, więc
  adresy pozostają niepowiązywalne również wobec przeciwnika kwantowego.
  Mnoży to materiał kluczowy, wymaga tagów albo jednego trial decryption na
  konto, a płatność korzystająca z notes otrzymanych od dwóch kontrahentów
  wymaga dwóch spending keys w jednym bundle'u.
- **Tag powiązany z note, a nie z licznikiem.**
  `tag = BLAKE2b("DashPlatform_NoteTag", k_tag || rho)[0..16]`, z `rho`
  samego note, które jest przechowywane obok niego. `rho` to nullifier
  ujawniony przez akcję note, więc nie powtarza się, dopóki pula zapisuje
  nullifier każdej akcji, w tym dummy spends bundle'i zawierających tylko
  wyjścia (Dash Platform robi to od wersji protokołu 14). Nadawca nie
  przechowuje wtedy licznika, tag nie może wystąpić dwukrotnie, a tag
  skopiowany na inny note niczego nie dopasowuje. Ceną jest to, że odbiorca nie
  może już wyszukać tagu w tablicy:
  dla każdego przechowywanego note oblicza jeden hash na klucz kontrahenta. Przy
  ~0,5 us na BLAKE2b, które zakłada następna sekcja, daje to ~25 us na note
  dla 50 kontrahentów i ~500 us dla 1 000, wobec ~141 us na trial
  decryption. Licznik utrzymuje skanowanie niezależnym od liczby
  kontrahentów; tag powiązany z note pozwala nadawcy nie przechowywać stanu i
  wyklucza powtórzenia.
- **Kilka kluczy enkapsulacji dla jednego klucza dekapsulacji.** To byłaby
  prawdziwa dywersyfikacja. ML-KEM w standardowej postaci tego nie oferuje, a
  nie znaleźliśmy żadnej opublikowanej konstrukcji, więc projekt na niej nie
  polega.

Projekt Tachyon w Zcash idzie w tym samym kierunku: adres to klucz płatności
plus klucz enkapsulacji ML-KEM, tworzony na nowo dla każdego nadawcy, a notes
są wykrywane po tagach (zob.
[opis Tachyon](https://github.com/tachyon-zcash/tachyon/pull/129)).

#### Przykład: DashPay

Contact request w DashPay już zawiera chroniony adres przeznaczony wyłącznie
dla tego kontaktu, wyprowadzony z unikalnego klucza żądania. Hash tego samego
unikalnego klucza może służyć jako `context`, a żądanie niesie adres
kontrahenta wraz z jego kluczem ML-KEM. Szyfrowanie samego żądania musi wtedy
być postkwantowe, czym wymiana kluczy secp256k1 z DIP-15 nie jest. Chroniony
adres profilu publicznego jest adresem opublikowanym.

#### Otwarte pytania

- Anonimowość szyfrogramów ML-KEM w FIPS 203, jak wspomniano wyżej.
- Czy tag wynika z licznika, czy jest powiązany z note. Przy liczniku: jak
  nadawca z kilkoma urządzeniami unika dwukrotnego użycia jednego `n`.
- Rozmiar tagu, rozmiar okna `W` i margines po odtworzeniu.
- Co otrzymuje urządzenie watch-only: `kem_root` i konteksty, czy tylko seedy
  niektórych kluczy.
- Separatory domen.

Nic z tego nie zostało jeszcze sprawdzone przez kryptografa.

### Wydajność trial decryption

| Krok | Obecne | Hybrydowe | Delta |
|------|--------|-----------|-------|
| Pallas ECDH | ~100 us | ~100 us | — |
| ML-KEM-768 Decaps | — | ~40 us | +40 us |
| BLAKE2b KDF | ~0,5 us | ~1 us | — |
| ChaCha20 (52 bytes) | ~0,1 us | ~0,1 us | — |
| **Łącznie na note** | **~101 us** | **~141 us** | **+40% overhead** |

Skanowanie 100 000 notes: ~10,1 s → ~14,1 s. Narzut jest znaczący, ale nie
przeszkadza. Dekapsulacja ML-KEM działa w stałym czasie bez korzyści z
przetwarzania wsadowego (w przeciwieństwie do operacji na krzywych eliptycznych),
więc skaluje się liniowo.

### Wpływ na obwody ZK

**Brak.** Hybrydowy KEM jest całkowicie w warstwie transportu/szyfrowania.
Obwód Halo 2 dowodzi istnienia note, poprawności nullifier i równowagi
wartości — nie dowodzi niczego na temat szyfrowania. Brak zmian w proving keys,
verifying keys ani ograniczeniach obwodu.

### Porównanie z branżą

| System | Podejście | Status |
|--------|-----------|--------|
| **Signal** (PQXDH) | X25519 + ML-KEM-768, obowiązkowe dla wszystkich użytkowników | **Wdrożony** (2023) |
| **Chrome/Firefox TLS** | X25519 + ML-KEM-768 hybrydowa wymiana kluczy | **Wdrożony** (2024) |
| **X-Wing** (projekt IETF) | X25519 + ML-KEM-768, dedykowany kombinator | Projekt standardu |
| **Zcash** | [ZIP 2005](https://zips.z.cash/zip-2005): kwantowa odzyskiwalność środków w nowej puli, która nie chroni zawartości notes. Tachyon: adres na nadawcę, każdy z własnym kluczem ML-KEM | ZIP 2005 ostateczny; Tachyon w fazie projektowej |
| **Dash Platform** | Pallas ECDH + ML-KEM-768 (proponowany) | Faza projektowa |

## Kiedy wdrożyć

### Pytanie o oś czasu

- **Stan obecny (2026):** Żaden komputer kwantowy nie może złamać 255-bitowego
  ECC. Największa zademonstrowana faktoryzacja kwantowa: ~50 bitów. Różnica:
  rzędy wielkości.
- **Krótkoterminowo (2030-2035):** Mapy drogowe sprzętu od IBM, Google,
  Quantinuum celują w miliony kubitów. Implementacje i zestawy parametrów ML-KEM
  dojrzeją.
- **Średnioterminowo (2035-2050):** Większość szacunków umieszcza pojawienie się
  CRQC w tym oknie. Dane HNDL zbierane dzisiaj są zagrożone.
- **Długoterminowo (2050+):** Konsensus wśród kryptografów: komputery kwantowe
  na dużą skalę to kwestia "kiedy", a nie "czy".

### Rekomendowana strategia

**1. Projektuj z myślą o aktualizowalności już teraz.** Upewnij się, że format
przechowywanego rekordu, struktura `TransmittedNoteCiphertext` i układ wpisów
BulkAppendTree są wersjonowane i rozszerzalne. To ma niski koszt i zachowuje
opcję późniejszego dodania szyfrogramu hybrydowego KEM i tagu wykrywania.

**2. Wdróż hybrydowy KEM, gdy będzie gotowy; uczyń go obowiązkowym.** Nie
oferuj dwóch pul (klasycznej i hybrydowej). Podzielenie zbioru anonimowości
niweczy cel transakcji chronionych — użytkownicy ukrywający się w mniejszej
grupie są mniej prywatni, nie bardziej. Po wdrożeniu każdy note używa schematu
hybrydowego i niesie tag.

**3. Celuj w okno 2028-2030.** Jest to na długo przed jakimkolwiek realistycznym
zagrożeniem kwantowym, ale po ustabilizowaniu implementacji i rozmiarów
parametrów ML-KEM. Pozwala to również uczyć się z doświadczeń wdrożeniowych
Zcash i Signal.

**4. Monitoruj zdarzenia wyzwalające:**
- NIST lub NSA narzucające terminy migracji postkwantowej
- Znaczące postępy w sprzęcie kwantowym (>100 000 kubitów fizycznych z korekcją
  błędów)
- Postępy kryptoanalityczne wobec problemów kratek (wpłynęłyby na wybór ML-KEM)

### Co nie wymaga pilnych działań

| Komponent | Dlaczego może poczekać |
|-----------|------------------------|
| Podpisy autoryzacji wydatków | Fałszowanie jest w czasie rzeczywistym, nie retroaktywne. Aktualizacja do ML-DSA/SLH-DSA przed przyjściem CRQC. |
| System dowodów Halo 2 | Fałszowanie dowodów jest w czasie rzeczywistym. Migracja do systemu opartego na STARK, gdy będzie potrzebna. |
| Odporność na kolizje Sinsemilla | Przydatna tylko dla nowych ataków, nie retroaktywna. Obejmowana przez migrację systemu dowodów. |
| Value commitments | Ich ukrywanie nie opiera się na żadnym założeniu o trudności, więc kwoty pozostają ukryte. Łamie się tylko wiązanie, a to dzieje się w czasie rzeczywistym. Obejmowane przez migrację systemu dowodów. |
| Infrastruktura GroveDB Merk/MMR/Blake3 | **Już bezpieczna kwantowo przy obecnych założeniach kryptograficznych.** Nie są potrzebne żadne działania na podstawie znanych ataków. |

## Referencja alternatyw postkwantowych

### Do szyfrowania (zastępując ECDH)

| Schemat | Typ | Public key | Ciphertext | Kategoria NIST | Uwagi |
|---------|-----|-----------|-----------|----------------|-------|
| ML-KEM-768 | Lattice (MLWE) | 1 184 B | 1 088 B | 3 (192-bit) | FIPS 203, standard branżowy |
| ML-KEM-512 | Lattice (MLWE) | 800 B | 768 B | 1 (128-bit) | Mniejszy, niższy margines |
| ML-KEM-1024 | Lattice (MLWE) | 1 568 B | 1 568 B | 5 (256-bit) | Przesada dla hybrydy |

### Do podpisów (zastępując RedPallas/Schnorr)

| Schemat | Typ | Public key | Signature | Kategoria NIST | Uwagi |
|---------|-----|-----------|----------|----------------|-------|
| ML-DSA-65 (Dilithium) | Lattice | 1 952 B | 3 293 B | 3 | FIPS 204, szybki |
| SLH-DSA (SPHINCS+) | Oparty na hashach | 32-64 B | 7 856-49 856 B | 1-5 | FIPS 205, konserwatywny |
| XMSS/LMS | Oparty na hashach (stateful) | 60 B | 2 500 B | różne | Stateful — ponowne użycie = złamanie |

### Do dowodów ZK (zastępując Halo 2)

| System | Założenie | Rozmiar dowodu | Postkwantowy | Uwagi |
|--------|----------|---------------|-------------|-------|
| STARKs | Hash functions (collision resistance) | ~100-400 KB | **Tak** | Używany przez StarkNet |
| Plonky3 | FRI (hash-based polynomial commitment) | ~50-200 KB | **Tak** | Aktywny rozwój |
| Halo 2 (obecny) | ECDLP on Pasta curves | ~5 KB | **Nie** | Obecny system Orchard |
| Lattice SNARKs | MLWE | Badania | **Tak** | Nie gotowy produkcyjnie |

### Ekosystem crate'ów Rust

| Crate | Źródło | FIPS 203 | Zweryfikowany | Uwagi |
|-------|--------|----------|---------------|-------|
| `libcrux-ml-kem` | Cryspen | Tak | Formalnie zweryfikowany (hax/F*) | Najwyższe gwarancje |
| `ml-kem` | RustCrypto | Tak | Constant-time, nie audytowany | Zgodność z ekosystemem |
| `fips203` | integritychain | Tak | Constant-time | Pure Rust, no_std |

## Podsumowanie

```text
┌─────────────────────────────────────────────────────────────────────┐
│  PODSUMOWANIE ZAGROŻEŃ KWANTOWYCH DLA GROVEDB + ORCHARD             │
│                                                                     │
│  BEZPIECZNE PRZY OBECNYCH ZAŁOŻENIACH (oparte na hashach):          │
│    ✓ Blake3 drzewa Merk, MMR, BulkAppendTree                        │
│    ✓ BLAKE2b KDF, PRF^expand                                        │
│    ✓ Szyfrowanie symetryczne ChaCha20-Poly1305                      │
│    ✓ Wszystkie łańcuchy uwierzytelniania dowodów GroveDB            │
│                                                                     │
│  NAPRAWIĆ PRZED ZAPISANIEM DANYCH (retroaktywne HNDL):              │
│    ✗ Szyfrowanie notes (uzgadnianie kluczy ECDH) → Hybrydowy KEM    │
│      ujawnione: każde konto ze znanym adresem                       │
│      nieujawnione: value commitments, out_ciphertext                │
│                                                                     │
│  NAPRAWIĆ PRZED POJAWIENIEM SIĘ KOMPUTERÓW KWANTOWYCH (tylko czas   │
│  rzeczywisty):                                                      │
│    ~ Autoryzacja wydatków → ML-DSA / SLH-DSA                        │
│    ~ Dowody ZK → STARKs / Plonky3                                   │
│    ~ Sinsemilla → drzewo Merkle oparte na hashach                   │
│    ~ Wiązanie value commitments → razem z systemem dowodów          │
│                                                                     │
│  ZALECANY HARMONOGRAM:                                              │
│    2026-2028: Projektowanie pod kątem rozszerzalności,              │
│               wersjonowanie przechowywanych formatów                │
│    2028-2030: Wdrożenie obowiązkowego hybrydowego KEM dla           │
│               szyfrowania notes, z kluczem ML-KEM na kontrahenta    │
│               i tagami                                              │
│    2035+: Migracja podpisów i systemu dowodów w razie potrzeby      │
└─────────────────────────────────────────────────────────────────────┘
```

---
