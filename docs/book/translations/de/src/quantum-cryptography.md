# Quantenkryptographie — Post-Quanten-Bedrohungsanalyse

Dieses Kapitel analysiert, wie Quantencomputer die in GroveDB und den darauf
aufbauenden geschuetzten Transaktionsprotokollen (Orchard, Dash Platform) verwendeten
kryptographischen Primitive beeinflussen wuerden. Es behandelt, welche Komponenten
verwundbar sind, welche sicher sind, was "jetzt ernten, spaeter entschluesseln"
fuer gespeicherte Daten bedeutet, und welche Mitigationsstrategien existieren —
einschliesslich hybrider KEM-Designs.

## Zwei Relevante Quantenalgorithmen

Nur zwei Quantenalgorithmen sind fuer die Kryptographie in der Praxis relevant:

**Shors Algorithmus** loest das Problem des diskreten Logarithmus (und die
Ganzzahlfaktorisierung) in polynomialer Zeit. Fuer eine 255-Bit-elliptische Kurve
wie Pallas erfordert dies etwa 510 logische Qubits — aber mit dem Overhead der
Fehlerkorrektur liegt die tatsaechliche Anforderung bei etwa 4 Millionen physischen
Qubits. Shors Algorithmus **bricht vollstaendig** jede Kryptographie auf elliptischen
Kurven, unabhaengig von der Schluesselgroesse.

**Grovers Algorithmus** bietet eine quadratische Beschleunigung fuer die
Brute-Force-Suche. Ein 256-Bit-symmetrischer Schluessel wird effektiv zu 128 Bit.
Allerdings betraegt die Schaltungstiefe fuer Grovers Algorithmus bei einem
128-Bit-Schluesselraum immer noch 2^64 Quantenoperationen — viele Kryptographen
glauben, dass dies aufgrund von Dekohaerenzgrenzen auf realer Hardware nie praktikabel
sein wird. Grovers Algorithmus reduziert Sicherheitsmargen, bricht aber gut
parametrisierte symmetrische Kryptographie nicht.

| Algorithmus | Ziele | Beschleunigung | Praktische Auswirkung |
|-------------|-------|----------------|----------------------|
| **Shor** | ECC diskreter Logarithmus, RSA-Faktorisierung | Polynomiale Zeit (exponentielle Beschleunigung gegenueber klassisch) | **Vollstaendige Brechung** von ECC |
| **Grover** | Symmetrische Schluesselsuche, Hash-Preimage | Quadratisch (halbiert Schluessel-Bits) | 256-bit → 128-bit (immer noch sicher) |

## Kryptographische Primitive von GroveDB

GroveDB und das auf Orchard basierende geschuetzte Protokoll verwenden eine Mischung
aus Primitiven fuer elliptische Kurven und symmetrischen/hash-basierten Primitiven.
Die folgende Tabelle klassifiziert jede Primitive nach ihrer Quantenverwundbarkeit:

### Quantenverwundbar (Shors Algorithmus — 0 Bits Post-Quanten)

| Primitive | Verwendung | Was gebrochen wird |
|-----------|-----------|-------------------|
| **Pallas ECDLP** | Note-Commitments (cmx), ephemere Schluessel (epk/esk), Betrachtungsschluessel (ivk), Zahlungsschluessel (pk_d), Nullifier-Ableitung | Jeden privaten Schluessel aus seinem oeffentlichen Gegenstueck wiederherstellen |
| **ECDH-Schluesselvereinbarung** (Pallas) | Ableitung symmetrischer Verschluesselungsschluessel fuer Note-Chiffretexte | Den eingehenden Betrachtungsschluessel aus einer bekannten Adresse wiederherstellen → jede an dieses Konto gesendete Note entschluesseln |
| **Sinsemilla-Hash** | Merkle-Pfade des CommitmentTree, Hashing innerhalb des Schaltkreises | Kollisionsresistenz haengt von ECDLP ab; verschlechtert sich wenn Pallas gebrochen wird |
| **Halo 2 IPA** | ZK-Beweissystem (polynomiales Commitment ueber Pasta-Kurven) | Beweise fuer falsche Aussagen faelschen (Faelschung, unautorisierte Ausgaben) |
| **Pedersen-Commitments** | Wert-Commitments (cv_net), die Transaktionsbetraege verbergen | Ein Commitment auf einen anderen Wert oeffnen (Balance-Beweise faelschen). Betraege bleiben verborgen: Das Commitment ist perfekt verbergend |

### Quantensicher (Grovers Algorithmus — 128+ Bits Post-Quanten)

| Primitive | Verwendung | Post-Quanten-Sicherheit |
|-----------|-----------|------------------------|
| **Blake3** | Knotenhashes von Merk-Baeumen, MMR-Knoten, BulkAppendTree-Zustandswurzeln, Unterbaum-Pfadpraefixe | 128-bit Preimage, 128-bit zweite Preimage |
| **BLAKE2b-256** | KDF fuer symmetrische Schluesselableitung, ausgehender Chiffrierschluessel, PRF^expand | 128-bit Preimage |
| **ChaCha20-Poly1305** | Verschluesselt enc_ciphertext und out_ciphertext (256-Bit-Schluessel) | 128-bit Schluesselsuche (sicher, aber der Schluesselableitungspfad ueber ECDH ist es nicht) |
| **PRF^expand** (BLAKE2b-512) | Leitet esk, rcm, psi von rseed ab | 128-bit PRF-Sicherheit |

### GroveDB-Infrastruktur: Unter Aktuellen Annahmen Als Quantensicher Angesehen

Alle eigenen Datenstrukturen von GroveDB basieren ausschliesslich auf Blake3-Hashing,
das unter aktuellen kryptographischen Annahmen als quantenresistent gilt:

- **Merk-AVL-Baeume** — Knotenhashes, combined_value_hash, Kind-Hash-Propagation
- **MMR-Baeume** — interne Knotenhashes, Peak-Berechnung, Wurzelableitung
- **BulkAppendTree** — Puffer-Hash-Ketten, dichte Merkle-Wurzeln, Epochen-MMR
- **CommitmentTree-Zustandswurzel** — `blake3("ct_state" || sinsemilla_root || bulk_state_root)`
- **Unterbaum-Pfadpraefixe** — Blake3-Hashing von Pfadsegmenten
- **V1-Beweise** — Authentifizierungsketten durch die Merk-Hierarchie

**Keine Aenderungen erforderlich, basierend auf bekannten Angriffen.** GroveDBs
Merk-Baum-Beweise, MMR-Konsistenzpruefungen, BulkAppendTree-Epochenwurzeln und alle
V1-Beweis-Authentifizierungsketten gelten als weiterhin sicher gegen Quantencomputer.
Die hash-basierte Infrastruktur ist der staerkste Teil des Systems im
Post-Quanten-Bereich, wobei sich Einschaetzungen mit neuen kryptoanalytischen
Techniken aendern koennen.

## Retroaktive vs. Echtzeit-Bedrohungen

Diese Unterscheidung ist entscheidend fuer die Priorisierung, was wann behoben werden muss.

**Retroaktive Bedrohungen** kompromittieren bereits gespeicherte Daten. Ein Angreifer
zeichnet heute Daten auf und entschluesselt sie, wenn Quantencomputer verfuegbar werden.
Diese Bedrohungen **koennen nachtraeglich nicht gemildert werden** — sobald die Daten
auf der Blockchain sind, koennen sie nicht erneut verschluesselt oder zurueckgerufen
werden.

**Echtzeit-Bedrohungen** betreffen nur zukuenftig erstellte Transaktionen. Ein
Angreifer mit einem Quantencomputer koennte Signaturen oder Beweise faelschen, aber
nur fuer neue Transaktionen. Alte Transaktionen wurden bereits vom Netzwerk validiert
und bestaetigt.

| Bedrohung | Typ | Was exponiert wird | Dringlichkeit |
|-----------|-----|-------------------|---------------|
| **Note-Entschluesselung** (enc_ciphertext) | **Retroaktiv** | Jede Note, die an ein Konto gesendet wurde, von dem der Angreifer eine Adresse kennt: welche Adresse, Betrag, Memo, rseed | **Hoch** — dauerhaft gespeichert |
| Wert-Commitments (cv_net) | Nicht retroaktiv | Nichts. Das Commitment ist perfekt verbergend, daher bleiben Betraege verborgen; nur seine Bindung bricht (siehe Faelschung der Bindungssignatur) | Keine |
| Sender-Wiederherstellungsdaten (out_ciphertext) | Nicht retroaktiv | Nichts, solange der ausgehende Betrachtungsschluessel geheim bleibt: Sein Schluessel ist eine BLAKE2b-PRF von `ovk`, keine Schluesselvereinbarung | Keine |
| Faelschung der Ausgabenautorisierung | Echtzeit | Koennte neue Ausgabensignaturen faelschen | Niedrig — vor Ankunft des QC aktualisieren |
| Halo 2-Beweisfaelschung | Echtzeit | Koennte neue Beweise faelschen (Faelschung) | Niedrig — vor Ankunft des QC aktualisieren |
| Sinsemilla-Kollision | Echtzeit | Koennte neue Merkle-Pfade faelschen | Niedrig — durch Beweisfaelschung subsumiert |
| Faelschung der Bindungssignatur | Echtzeit | Koennte neue Balance-Beweise faelschen | Niedrig — vor Ankunft des QC aktualisieren |

### Was Genau Wird Offengelegt?

**Wenn die Note-Verschluesselung gebrochen wird** (die primaere HNDL-Bedrohung):

Der Angriff beginnt bei einer Zahlungsadresse, nicht bei der Blockchain. Eine Adresse
ist `(d, pk_d)` mit `pk_d = [ivk] * g_d` und `g_d = DiversifyHash(d)`. Ein
Quantenangreifer, der eine Adresse eines Kontos besitzt, loest diese Gleichung mit
Shors Algorithmus nach dem eingehenden Betrachtungsschluessel `ivk` auf. Mit `ivk`
tut er, was die Wallet des Eigentuemers tut: Fuer jede gespeicherte Note berechnet er
`[ivk] * epk`, leitet den symmetrischen Schluessel ab und versucht, `enc_ciphertext`
zu entschluesseln. Jede Note, die an **irgendeine** Adresse dieses Kontos gesendet
wurde, oeffnet sich, weil alle diversifizierten Adressen eines Kontos denselben `ivk`
teilen. Dies offenbart den vollstaendigen Note-Klartext:

| Feld | Groesse | Was es offenbart |
|------|---------|-----------------|
| version | 1 byte | Protokollversion (nicht sensibel) |
| diversifier | 11 bytes | Welche der Adressen des Kontos bezahlt wurde |
| value | 8 bytes | Genauer Transaktionsbetrag |
| rseed | 32 bytes | Die Zufallswerte der Note (`esk`, `rcm`, `psi`) |
| memo | 36 bytes (DashMemo) | Anwendungsdaten, potenziell identifizierend |

Ohne eine Adresse des Empfaengerkontos gibt der gespeicherte Datensatz dem Angreifer
nichts zu loesen: `epk = [esk] * g_d` hat zwei Unbekannte, weil weder `g_d` noch
`pk_d` gespeichert ist und das Note-Commitment beide verbirgt.

Die Exposition besteht daher pro Konto und haengt davon ab, wer eine der Adressen des
Kontos kennt:

- **Eine veroeffentlichte Adresse**, etwa die geschuetzte Adresse eines oeffentlichen
  Profils. Jeder kann den Angriff gegen dieses Konto ausfuehren.
- **Eine einer Gegenpartei gegebene Adresse**: einer Boerse, einem Haendler, einem
  Kontakt. Diese Gegenpartei und jeder, an den sie die Adresse weitergegeben hat,
  kann ihn ausfuehren.
- **Eine Adresse, die unter einer klassischen Schluesselvereinbarung uebertragen
  wurde**, etwa eine Adresse in einer Nachricht, die mit einem Schluesselaustausch
  auf elliptischen Kurven verschluesselt ist. Derselbe Angreifer bricht zuerst diese
  Schluesselvereinbarung und liest die Adresse.

Fuer ein solches Konto erfaehrt der Angreifer jede eingehende Zahlung: ihren Betrag,
ihr Memo und die Adresse, an die sie gesendet wurde. Daraus allein erfaehrt er nicht,
wann eine Note ausgegeben wird. Der Nullifier einer Note haengt auch vom
Nullifier-Ableitungsschluessel `nk` ab, der sich weder aus einer Adresse noch aus
`ivk` wiederherstellen laesst. (Wechselgeld, das eine Wallet an eine Adresse unter
demselben `ivk` sendet, ist wie jede andere eingehende Note exponiert, und es
kennzeichnet die Transaktion, die es erzeugt hat, als eigene Transaktion des Kontos.)

**Wert-Commitments sind keine retroaktive Bedrohung.**

`cv_net = [v]*V + [rcv]*R` ist ein Pedersen-Commitment mit einem frischen zufaelligen
`rcv`. Es ist perfekt verbergend: Fuer jeden moeglichen Betrag gibt es ein `rcv`, das
denselben Punkt ergibt, sodass das Loesen diskreter Logarithmen eine Gleichung mit
zwei Unbekannten liefert und dem Angreifer nichts ueber `v` verraet. Was Shors
Algorithmus bricht, ist die **Bindung** des Commitments: Der Angreifer kann ein
Commitment auf einen anderen Betrag oeffnen, was die oben aufgefuehrte
Echtzeit-Faelschung von Balance-Beweisen ist.

**Auch Sender-Wiederherstellungsdaten sind keine retroaktive Bedrohung.**

`out_ciphertext` ist unter einem Schluessel verschluesselt, der mit BLAKE2b aus dem
ausgehenden Betrachtungsschluessel `ovk` des Senders, dem Wert-Commitment, dem
Note-Commitment und `epk` abgeleitet wird. Es ist keine Schluesselvereinbarung
beteiligt, und `ovk` hat kein oeffentliches Gegenstueck, sodass Shors Algorithmus
nichts anzugreifen hat. `out_ciphertext` oeffnet sich nur fuer jemanden, der `ovk`
besitzt.

## Der "Jetzt Ernten, Spaeter Entschluesseln"-Angriff

Dies ist die dringendste und praktischste Quantenbedrohung.

**Angriffsmodell:** Ein staatlicher Angreifer (oder jede Partei mit ausreichend
Speicherplatz) zeichnet heute alle geschuetzten On-Chain-Transaktionsdaten auf.
Diese Daten sind oeffentlich auf der Blockchain verfuegbar und unveraenderlich.
Der Angreifer sammelt ausserdem Zahlungsadressen, wo immer sie auftauchen. Er wartet
auf einen kryptographisch relevanten Quantencomputer (CRQC) und dann, fuer jedes
Konto, von dem er eine Adresse besitzt:

```text
Schritt 1: Eine Zahlungsadresse des Kontos nehmen, (d, pk_d): veroeffentlicht, als
           Gegenpartei erhalten oder aus einer klassisch verschluesselten Nachricht gelesen.

Schritt 2: ECDLP auf Pallas via Shors Algorithmus loesen:
           pk_d = [ivk] * g_d,  g_d = DiversifyHash(d)  →  ivk wiederherstellen

Schritt 3: Jeden gespeicherten Datensatz aus dem BulkAppendTree des CommitmentTree lesen:
           cmx (32) || rho (32) || cv_net (32) || epk (32) || enc_ciphertext (104) || out_ciphertext (80)

Schritt 4: Gemeinsames Geheimnis berechnen, wie es die Wallet des Empfaengers tun wuerde:
           shared_secret = [ivk] * epk

Schritt 5: Symmetrischen Schluessel ableiten (BLAKE2b ist quantensicher, aber die Eingabe ist kompromittiert):
           K_enc = BLAKE2b-256("Zcash_OrchardKDF", shared_secret || epk)

Schritt 6: Versuchen, enc_ciphertext mit ChaCha20-Poly1305 zu entschluesseln. Es oeffnet
           sich fuer jede Note, die an irgendeine Adresse des Kontos gesendet wurde:
           → version || diversifier || value || rseed || memo
```

Ein Shor-Lauf pro Konto genuegt. Die Schritte 3 bis 6 sind die gewoehnliche
Probeentschluesselung, die eine Wallet durchfuehrt, und benoetigen keinen
Quantencomputer.

**Zentrale Erkenntnis:** Die symmetrische Verschluesselung (ChaCha20-Poly1305) ist
perfekt quantensicher. Die Verwundbarkeit liegt vollstaendig im
**Schluesselableitungspfad** — der symmetrische Schluessel wird aus einem gemeinsamen
ECDH-Geheimnis abgeleitet, und ECDH wird durch Shors Algorithmus gebrochen. Der
Angreifer bricht nicht die Verschluesselung; er stellt den Schluessel wieder her.

**Retroaktivitaet:** Dieser Angriff ist **vollstaendig retroaktiv**. Jede bereits fuer
ein Konto gespeicherte Note wird lesbar, sobald ein CRQC existiert und dessen
Betreiber eine der Adressen des Kontos kennt, auch eine Adresse, die erst spaeter
bekannt wird. Die Daten koennen nachtraeglich nicht erneut verschluesselt oder
geschuetzt werden. Deshalb muss dies adressiert werden, bevor Daten gespeichert werden,
nicht danach.

## Mitigation: Hybrides KEM (ML-KEM + ECDH)

Die Verteidigung gegen HNDL besteht darin, den symmetrischen Verschluesselungsschluessel
aus **zwei unabhaengigen Schluesselvereinbarungsmechanismen** abzuleiten, sodass das
Brechen von nur einem unzureichend ist. Dies wird als hybrides KEM bezeichnet.

### ML-KEM-768 (CRYSTALS-Kyber)

ML-KEM ist der vom NIST standardisierte (FIPS 203, August 2024) Post-Quanten-
Schluesselkapselungsmechanismus, basierend auf dem Module Learning With Errors
(MLWE)-Problem.

| Parameter | ML-KEM-512 | ML-KEM-768 | ML-KEM-1024 |
|-----------|-----------|-----------|------------|
| Oeffentlicher Schluessel (ek) | 800 bytes | **1,184 bytes** | 1,568 bytes |
| Chiffretext (ct) | 768 bytes | **1,088 bytes** | 1,568 bytes |
| Gemeinsames Geheimnis | 32 bytes | 32 bytes | 32 bytes |
| NIST-Kategorie | 1 (128-bit) | **3 (192-bit)** | 5 (256-bit) |

**ML-KEM-768** ist die empfohlene Wahl — es ist der Parametersatz, der von X-Wing,
Signals PQXDH und dem hybriden TLS-Schluesselaustausch von Chrome/Firefox verwendet
wird. Kategorie 3 bietet einen komfortablen Spielraum gegen zukuenftige Fortschritte
in der Gitter-Kryptoanalyse.

### Wie das Hybride Schema Funktioniert

**Aktueller Ablauf (verwundbar):**

```text
Sender:
  esk = PRF(rseed, rho)                    // deterministisch aus der Note
  epk = [esk] * g_d                         // Pallas-Kurvenpunkt
  shared_secret = [esk] * pk_d              // ECDH (durch Shor gebrochen)
  K_enc = BLAKE2b("Zcash_OrchardKDF", shared_secret || epk)
  enc_ciphertext = ChaCha20(K_enc, note_plaintext)
```

**Hybrider Ablauf (quantenresistent):**

```text
Sender:
  esk = PRF(rseed, rho)                    // unveraendert
  epk = [esk] * g_d                         // unveraendert
  ss_ecdh = [esk] * pk_d                    // gleiches ECDH

  (ct_pq, ss_pq) = ML-KEM-768.Encaps(ek_pq)  // NEU: gitterbasiertes KEM
                                                // ek_pq aus der Empfaengeradresse

  K_enc = BLAKE2b(                          // GEAENDERT: kombiniert beide Geheimnisse
      "DashPlatform_HybridKDF",
      ss_ecdh || ss_pq || ct_pq || epk
  )

  enc_ciphertext = ChaCha20(K_enc, note_plaintext)  // unveraendert
```

**Empfaengerentschluesselung:**

```text
Empfaenger:
  ss_ecdh = [ivk] * epk                    // gleiches ECDH (mit eingehendem Betrachtungsschluessel)
  ss_pq = ML-KEM-768.Decaps(dk_pq, ct_pq)  // NEU: KEM-Dekapselung
  K_enc = BLAKE2b("DashPlatform_HybridKDF", ss_ecdh || ss_pq || ct_pq || epk)
  note_plaintext = ChaCha20.Decrypt(K_enc, enc_ciphertext)
```

### Sicherheitsgarantie

Das kombinierte KEM ist IND-CCA2-sicher, wenn **eines der beiden** Komponenten-KEMs
sicher ist. Dies ist formal bewiesen von [Giacon, Heuer und Poettering (2018)](https://eprint.iacr.org/2018/024)
fuer KEM-Kombinierer unter Verwendung eines PRF (BLAKE2b qualifiziert sich), und
unabhaengig durch den [X-Wing-Sicherheitsbeweis](https://eprint.iacr.org/2024/039).

| Szenario | ECDH | ML-KEM | Kombinierter Schluessel | Status |
|----------|------|--------|------------------------|--------|
| Klassische Welt | Sicher | Sicher | **Sicher** | Beide intakt |
| Quanten brechen ECC | **Gebrochen** | Sicher | **Sicher** | ML-KEM schuetzt |
| Gitter-Fortschritte brechen ML-KEM | Sicher | **Gebrochen** | **Sicher** | ECDH schuetzt (wie heute) |
| Beide gebrochen | Gebrochen | Gebrochen | **Gebrochen** | Erfordert zwei gleichzeitige Durchbrueche |

Fuer den zuvor beschriebenen Angriff bedeutet dies, dass das Wiederherstellen von
`ivk` aus einer Adresse nichts mehr oeffnet: `K_enc` benoetigt auch `ss_pq`, und
dafuer braucht es den Dekapselungsschluessel. Das Herausgeben oder Veroeffentlichen
einer Adresse ist dann kein retroaktives Risiko mehr fuer die Inhalte von Notes, die
unter dem hybriden Schema erstellt wurden.

Eine Exposition bleibt, und sie betrifft, wann Notes gesendet wurden, nicht was sie
enthalten. Eine fuer eine einzelne Gegenpartei erstellte Adresse erlaubt es jedem,
der sie erlangt, zu jedem spaeteren Zeitpunkt ihre Tags zu berechnen und zu sehen,
welche gespeicherten Notes an sie gesendet wurden (siehe
[Adressen, Verknuepfbarkeit und Note-Erkennung](#addresses-linkability-and-note-detection)).
Eine veroeffentlichte Adresse hat diese Exposition nicht.

Notes, die vor dem hybriden Schema gespeichert wurden, bleiben so exponiert, wie sie
waren.

### Groessenauswirkung

Das hybride KEM fuegt den ML-KEM-768-Chiffretext (1,088 bytes) zu jeder gespeicherten
Note hinzu und erweitert den ausgehenden Chiffretext um das ML-KEM-Shared-Secret fuer
die Sender-Wiederherstellung. Ein 16-Byte-Erkennungs-Tag, erklaert unter
[Adressen, Verknuepfbarkeit und Note-Erkennung](#addresses-linkability-and-note-detection),
vervollstaendigt den Datensatz:

**Gespeicherter Datensatz pro Note:**

```text
┌──────────────────────────────────────────────────────────────────┐
│  Aktuell (312 bytes)         Hybrid (1,448 bytes)                │
│                                                                  │
│  cmx:             32         cmx:              32                │
│  rho:             32         rho:              32                │
│  cv_net:          32         cv_net:           32                │
│  epk:             32         epk:              32                │
│  enc_ciphertext: 104         ct_pq:         1,088  ← NEU         │
│  out_ciphertext:  80         tag:              16  ← NEU         │
│                              enc_ciphertext:  104                │
│                              out_ciphertext:  112  ← +32         │
│  ─────────────────           ──────────────────────              │
│  Total:          312         Total:          1,448  (4.6x)       │
└──────────────────────────────────────────────────────────────────┘
```

**Speicher im grossen Massstab:**

| Notes | Aktuell (312 B) | Hybrid (1,448 B) | Delta |
|-------|----------------|------------------|-------|
| 100,000 | 29.8 MB | 138 MB | +108 MB |
| 1,000,000 | 298 MB | 1.35 GB | +1.06 GB |
| 10,000,000 | 2.91 GB | 13.5 GB | +10.6 GB |

**Adressgroesse:**

```text
Aktuell: diversifier (11) + pk_d (32) = 43 bytes
Hybrid:  diversifier (11) + pk_d (32) + ek_pq (1,184) = 1,227 bytes
```

Der 1,184-Byte-ML-KEM-oeffentliche Schluessel muss in der Adresse enthalten sein,
damit Sender die Kapselung durchfuehren koennen. Mit etwa 1,960 Bech32m-Zeichen ist
dies gross, passt aber immer noch in einen QR-Code (maximal ~2,953 alphanumerische
Zeichen). Die Adresse gibt ausserdem an, ob sie eine veroeffentlichte oder eine
Gegenpartei-Adresse ist, was bestimmt, wie ihr Sender das Tag befuellt.

### Schluesselverwaltung

Jedes ML-KEM-Schluesselpaar wird deterministisch aus dem Ausgabenschluessel
abgeleitet, ueber eine gemeinsame Wurzel. Ein Konto hat mehr als ein Schluesselpaar;
der naechste Abschnitt erklaert, warum.

```text
SpendingKey (sk) [32 bytes]
  |
  +-> ... (gesamte bestehende Orchard-Schluesselableitung unveraendert)
  |
  +-> kem_root = PRF^expand(sk, [T_KEM])[0..32]
        |
        +-> Kontoschluessel:         d || z = PRF^expand(kem_root, [0x00])
        +-> Gegenpartei-Schluessel:  d || z = PRF^expand(kem_root, [0x01] || context)
              |
              +-> (ek_pq, dk_pq) = ML-KEM-768.KeyGen(d, z)
                    ek_pq: 1,184 bytes (oeffentlich, in der Adresse enthalten)
                    dk_pq: 2,400 bytes (privat, bei Bedarf aus d || z neu aufgebaut)
```

`PRF^expand` liefert 64 Bytes, genau den Seed `d || z`, den die Schluesselerzeugung
nach FIPS 203 erwartet. `context` sind 32 Bytes, die eine Beziehung zu einer
Gegenpartei benennen. Die Anwendung waehlt ihn, und er muss etwas sein, das eine
wiederhergestellte Wallet aus Daten, die sie noch lesen kann, erneut berechnen kann.

`T_KEM` ist ein Domain-Byte, das noch nicht vergeben ist. Es muss eines sein, das
`PRF^expand` nicht bereits verwendet. Eine fruehere Version dieses Kapitels zeigte
`0x09` und `0x0A`; `0x09` ist belegt, es leitet `psi` aus `rseed` ab.

**Keine Backup-Aenderungen erforderlich.** Die bestehende 24-Woerter-Seed-Phrase
deckt jeden ML-KEM-Schluessel ab, da sie alle deterministisch aus dem
Ausgabenschluessel abgeleitet werden. Die Wallet-Wiederherstellung funktioniert wie
zuvor, sofern jeder `context` erneut berechnet werden kann.

**Betrachtungsschluessel.** Ein Geraet, das nur auf Zahlungen achtet, braucht
`kem_root`, 32 Bytes, neben dem eingehenden Betrachtungsschluessel. Aus `kem_root`
baut das Geraet den Dekapselungsschluessel des Kontos neu auf. Fuer einen
Gegenpartei-Schluessel braucht es ausserdem den `context` dieser Gegenpartei:
Entweder kann es die Daten lesen, aus denen die Wallet `context` berechnet, oder die
Wallet uebergibt ihm die Kontexte. Ohne einen `context` kann das Geraet den Schluessel
oder die Tags dieser Gegenpartei nicht ableiten und sieht diese Zahlungen nicht.

### Adressen, Verknuepfbarkeit und Note-Erkennung {#addresses-linkability-and-note-detection}

#### Das Problem

Orchard gibt einem Konto beliebig viele Adressen, die sich nicht voneinander
unterscheiden lassen. Eine Adresse ist `(d, pk_d)` mit `pk_d = [ivk] * g_d`:
dasselbe Geheimnis, angewendet auf einen anderen Basispunkt fuer jeden diversifier
`d`. Niemand ohne `ivk` kann erkennen, dass zwei solche Adressen zusammengehoeren,
und die Wallet findet Zahlungen an alle mit einer Probeentschluesselung pro Note.

ML-KEM hat keine solche Operation. Ein Dekapselungsschluessel hat genau einen
Kapselungsschluessel. Truege jede Adresse eines Kontos denselben `ek_pq`, koennte
jeder, der zwei Adressen des Kontos besitzt, sie durch Vergleich dieser 1,184 Bytes
verknuepfen.

Das Ausmass dieses Problems:

- **Nichts erscheint auf der Blockchain.** Die Datensaetze des Pools enthalten keine
  Adressen, und von einem ML-KEM-Chiffretext wird nicht erwartet, dass er den
  Schluessel identifiziert, fuer den er erstellt wurde. Diese Eigenschaft (Anonymitaet
  oder Key Privacy) ist fuer Kyber aus Runde 3 von
  [Maram und Xagawa](https://eprint.iacr.org/2022/1696) bewiesen. Uns ist noch kein
  veroeffentlichter Beweis fuer das endgueltige FIPS-203-Schema bekannt.
- **Nur wer zwei Adressen besitzt, kann sie verknuepfen.** Ein Haendler und eine
  Boerse, die die Adressen vergleichen, die ihnen ein Kunde gegeben hat, sind der
  typische Fall.
- **Es ist ein Verlust nur gegenueber klassischen Angreifern.** Ein Quantenangreifer,
  der zwei Adressen besitzt, verknuepft sie schon heute: Er stellt `ivk` aus einer
  wieder her und prueft `pk_d' = [ivk] * g_d'` an der anderen.

#### Vorgeschlagenes Design: Ein Schluessel pro Gegenpartei, Gefunden ueber ein Tag

Eine Adresse traegt ihren eigenen ML-KEM-Schluessel, und der Schluessel haengt davon
ab, fuer wen die Adresse bestimmt ist.

| Art der Adresse | ML-KEM-Schluessel | Wer sie besitzen darf | Wie die Wallet ihre Notes findet |
|-----------------|-------------------|-----------------------|----------------------------------|
| **Veroeffentlicht** | Der Schluessel des Kontos | Jeder | Durch Probeentschluesselung |
| **Gegenpartei** | Ein frisches Schluesselpaar fuer diese Gegenpartei, aus `context` | Eine Gegenpartei | Ueber das Tag der Note |

Wechselgeld geht an eine eigene Adresse der Wallet unter dem Schluessel des Kontos
und wird durch dieselbe Probeentschluesselung gefunden.

Zwei Gegenpartei-Adressen eines Kontos, die fuer verschiedene Kontexte erstellt
wurden, teilen nichts, das sich vergleichen liesse: Ihre `pk_d` sind wie heute
unverknuepfbar, und ihre `ek_pq` sind unabhaengige Schluessel. Zwei Adressen, die
fuer denselben `context` erstellt wurden, tragen denselben `ek_pq`; deshalb benennt
ein `context` genau eine Beziehung und wird nie fuer eine andere wiederverwendet. Das
Adressformat hat fuer jede Art dieselben 1,227 Bytes. Der Adresstyp gibt an, welche
Art es ist, weil ein Sender das Tag unterschiedlich behandelt.

Unabhaengige Schluessel haben ihren Preis: Kein einzelner Dekapselungsschluessel
oeffnet jede Note, also muss die Wallet wissen, fuer welchen Schluessel eine Note
erstellt wurde, bevor sie es versucht. Dafuer ist das Tag da.

**Das Tag.** Jede gespeicherte Note traegt ein 16-Byte-Tag im Klartext.

```text
Gegenpartei-Adresse (Sender und Empfaenger besitzen beide ek_pq):
  k_tag = BLAKE2b-256("DashPlatform_TagKey", ek_pq)
  tag_n = BLAKE2b("DashPlatform_NoteTag", k_tag || n)[0..16]     n = 0, 1, 2, ...

Veroeffentlichte Adresse, Wechselgeld und Dummy-Notes:
  tag   = 16 zufaellige Bytes
```

Der Sender verwendet jedes `n` einmal und geht weiter. Beide Seiten arbeiten mit
derselben Fenstergroesse `W`, einer Konstante des Protokolls:

- Der Sender verwendet nie ein `n`, das `W` oder mehr ueber dem hoechsten `n` seiner
  eigenen gespeicherten Notes liegt. Eine gespeicherte Note ist die eigene des
  Senders, wenn sich ihr `out_ciphertext` unter dem ausgehenden
  Betrachtungsschluessel des Senders oeffnet; ein passendes Tag genuegt nicht, weil
  jeder ein Tag kopieren kann.
- Der Empfaenger haelt fuer jeden Gegenpartei-Schluessel die Tags bis `W` ueber dem
  hoechsten `n`, das entschluesselt wurde, in einer Nachschlagetabelle.

Der Empfaenger entschluesselt jede Note, die der Sender zaehlt, und moeglicherweise
mehr, denn jeder andere, der die Adresse besitzt, kann ebenfalls an sie zahlen, und
diese Notes zaehlt der Sender nicht. Das hoechste `n`, das der Empfaenger
entschluesselt hat, liegt daher nie unter dem des Senders, also steht jedes Tag, das
ein ehrlicher Sender verwenden kann, in der Tabelle des Empfaengers, sofern der
Empfaenger gespeicherte Notes in der Reihenfolge liest, in der sie gespeichert wurden
(siehe die Regeln unten).

```text
Fuer jede gespeicherte Note:
  ss_ecdh = [ivk] * epk                   // einmal; haengt nicht vom ML-KEM-Schluessel ab
  1. Das Tag nachschlagen. Bei einem Treffer nennt die Tabelle den Gegenpartei-Schluessel:
       ss_pq = ML-KEM-768.Decaps(dk_pq dieser Gegenpartei, ct_pq)
       entschluesseln; bei Erfolg das Fenster dieser Gegenpartei erweitern.
  2. Ohne Treffer, oder wenn das nicht entschluesselt hat, den Schluessel des Kontos versuchen:
       ss_pq = ML-KEM-768.Decaps(dk_pq des Kontos, ct_pq)
       entschluesseln.
```

Regeln, auf denen das Design beruht:

- **Jede Note traegt ein Tag.** Eine Note ohne Tag wuerde auffallen. Eine Zahlung an
  eine veroeffentlichte Adresse, Wechselgeld und Dummy-Notes tragen zufaellige Bytes.
- **Ein Sender verwendet ein Tag einmal.** Zwei Notes mit demselben Tag wirken
  zusammengehoerig. Dies ist eine Pflicht des Senders, die nichts erzwingt, und ein
  Zaehler kann sie nicht immer einhalten; die Faelle sind unten aufgefuehrt.
- **Ein Treffer, der nicht entschluesselt, aendert nichts.** Jeder kann ein Tag, das
  er gesehen hat, auf eine eigene Note kopieren, daher verschiebt nur eine Note, die
  entschluesselt, das Fenster. Die Tabelle behaelt die bereits verwendeten Tags,
  sodass eine Note, die eines wiederholt, trotzdem gefunden wird.
- **Eine Note jenseits des Fensters wird verpasst.** Deshalb verwenden die Grenze des
  Senders und die Tabelle des Empfaengers dasselbe `W`.
- **Der Empfaenger liest gespeicherte Notes in der Reihenfolge, in der sie
  gespeichert wurden.** Die Grenze des Senders zaehlt nur bereits gespeicherte
  Notes, daher wird die Note, die ein hoeheres `n` erlaubt, immer vor der Note
  gespeichert, die es verwendet. Eine Wallet, die in anderer Reihenfolge scannt, zum
  Beispiel die neuesten zuerst, muss die Notes, die sie nicht oeffnen konnte, jedes
  Mal erneut versuchen, wenn sich ein Fenster verschiebt.
- **Wallets gleichen Tags lokal ab.** Eine Wallet, die einen Server nach den Notes mit
  bestimmten Tags fragt, verraet diesem Server, welche Notes ihre eigenen sind.
- **Eine Gegenpartei-Adresse geht an eine einzige Gegenpartei.** Wer sie besitzt, kann
  ihre Tags berechnen und so jede an sie geleistete Zahlung erkennen.
- **Eine Gegenpartei-Adresse wird ueber einen Post-Quanten-Kanal uebertragen.** Wer
  sie bei der Uebertragung liest, erfaehrt ebenfalls ihre Tags.
- **Das Tag und `ct_pq` sind durch den Signatur-Hash des Bundles abgedeckt**, wie
  heute die Chiffretexte, sodass keines von beiden bei der Uebertragung veraendert
  werden kann.

Ein aus seinem Seed wiederhergestellter Sender hat keine Aufzeichnung der `n`, die er
verwendet hat. Er berechnet `tag_0, tag_1, ...` fuer die Adresse und sucht jedes unter
den gespeicherten Notes, wobei er eine Note nur zaehlt, wenn sie seine eigene ist. Die
Suche endet nach `W` aufeinanderfolgenden Zaehlerwerten ohne eine solche: Die Grenze
des Senders bedeutet, dass keine Luecke zwischen zwei seiner gespeicherten Notes so
lang sein kann. Der Sender setzt dann eine feste Marge hinter dem hoechsten gefundenen
`n` fort. Die Marge ist noetig, weil eine vor der Wiederherstellung gesendete
Transaktion noch ausstehen kann und ihr Tag noch nicht sichtbar ist. Die Marge
betraegt hoechstens `W - 2`, was den Sender innerhalb seiner Grenze haelt.

Ein Zaehler kann nicht jede Wiederholung ausschliessen. Dasselbe `n` wird zweimal
gewaehlt, wenn:

- zwei Geraete eines Senders dieselbe Gegenpartei bezahlen, waehrend die Zahlung des
  einen noch aussteht oder vom anderen noch nicht gesehen wurde;
- ein wiederhergestellter Sender mehr ausstehende Transaktionen hatte, als die Marge
  erlaubt;
- ein Sender ein zweites Mal oder auf einem zweiten Geraet wiederhergestellt wird,
  waehrend eine seit der ersten Wiederherstellung geleistete Zahlung noch aussteht.
  Die Suche findet dasselbe hoechste `n`, und die feste Marge fuehrt zur selben Wahl,
  sodass eine einzige ausstehende Zahlung genuegt.

Ein wiederholtes Tag fuehrt nicht zum Verlust einer Zahlung: Der Empfaenger findet
beide Notes. Einem Beobachter legt es nahe, dass die beiden Notes zusammengehoeren,
gleicher Sender und gleiche Gegenpartei, ohne zu zeigen, wer sie sind. Es ist kein
Beweis, weil jeder ein Tag, das er gesehen hat, auf eine eigene Note kopieren kann.
Ein an die Note gebundenes Tag, beschrieben unter den Alternativen, kann sich nicht
wiederholen.

Das Tag ist das 16-Byte-Feld des gespeicherten Datensatzes, der unter
Groessenauswirkung gezeigt wird.

#### Was Jede Partei Erfahren Kann

| Wer | Was er erfaehrt |
|-----|-----------------|
| Blockchain-Beobachter | Nichts aus einer einzelnen Note: Ein Tag sieht zufaellig aus, und der Chiffretext identifiziert seinen Schluessel nicht (vorbehaltlich des obigen Anonymitaetsbeweises). Zwei Notes mit demselben Tag legen nahe, dass sie zusammengehoeren |
| Eine Gegenpartei | Welche Notes an die ihr gegebene Adresse gesendet wurden: ihre eigenen Zahlungen |
| Jemand anderes, der eine Gegenpartei-Adresse erlangt | Welche Notes an diese Adresse gesendet wurden, und wann. Nicht ihren Inhalt |
| Zwei Gegenparteien, die ihre Adressen vergleichen | Klassisch nichts. Ein Quantenangreifer verknuepft sie ueber `ivk`, wie schon heute |
| Jeder, der die veroeffentlichte Adresse besitzt | Wie man an sie zahlt. Nicht, welche Notes an sie gingen |
| Ein Quantenangreifer, der eine beliebige Adresse besitzt | `ivk`. Fuer sich allein oeffnet das keine Note mehr, weil jeder Schluessel auch `ss_pq` benoetigt |

#### Scan-Kosten

Diese Zahlen wenden die Schaetzungen pro Schritt aus dem naechsten Abschnitt auf jedes
Design an. Sie sind Rechnungen mit Schaetzungen, keine Messungen.

| Design | Arbeit pro gespeicherter Note | 100,000 Notes |
|--------|-------------------------------|---------------|
| Heute | 1 ECDH | ~10 s |
| Ein Schluessel pro Konto | 1 ECDH + 1 Decaps | ~14 s |
| Schluessel pro Gegenpartei mit Tags | 1 Nachschlagen + 1 ECDH + 1 Decaps | ~14 s |
| Schluessel pro Gegenpartei ohne Tags, 50 Gegenparteien | 1 ECDH + 50 Decaps | ~3.5 min |
| Konto pro Gegenpartei ohne Tags, 50 Gegenparteien | 50 ECDH + 50 Decaps | ~12 min |

Mit Tags geht die Anzahl der Gegenparteien nicht in die Kosten ein. Die Zeile zaehlt
eine Dekapselung pro Note. Eine Note, die ein bekanntes Tag kopiert, ohne zu
entschluesseln, kostet eine weitere, etwa 40 us, weil die Wallet dann auch den
Schluessel des Kontos versucht; das ECDH wird nicht wiederholt. Wer dies tut, bezahlt
jedes Mal fuer eine Note.

#### Erwogene Alternativen

- **Ein Schluessel pro Konto.** Das einfachste Design und das, was dieses Kapitel
  zuerst vorgeschlagen hat. Wer zwei Adressen besitzt, kann sie verknuepfen. Das ist
  akzeptabel, wo von jeder Adresse eines Kontos bereits bekannt ist, dass sie einem
  einzigen Eigentuemer gehoert.
- **Ein Konto pro Gegenpartei.** Nichts wird geteilt, nicht einmal `ivk`, sodass die
  Adressen auch gegenueber einem Quantenangreifer unverknuepfbar bleiben. Es
  vervielfacht das Schluesselmaterial, benoetigt Tags oder eine Probeentschluesselung
  pro Konto, und eine Zahlung, die auf Notes von zwei Gegenparteien zurueckgreift,
  benoetigt zwei Ausgabenschluessel in einem Bundle.
- **Ein an die Note gebundenes Tag statt eines Zaehlers.**
  `tag = BLAKE2b("DashPlatform_NoteTag", k_tag || rho)[0..16]`, mit dem `rho` der
  Note selbst, das neben ihr gespeichert ist. Ein `rho` ist der Nullifier, den die
  Action der Note offenlegt, daher wiederholt es sich nicht, solange der Pool den
  Nullifier jeder Action aufzeichnet, einschliesslich der Dummy-Ausgaben von Bundles
  nur mit Outputs (Dash Platform tut dies ab Protokollversion 14). Der Sender fuehrt
  dann keinen Zaehler, ein Tag kann nicht zweimal vorkommen, und ein auf eine andere
  Note kopiertes Tag passt zu nichts. Der Preis ist, dass der Empfaenger ein Tag
  nicht mehr nachschlagen kann:
  Fuer jede gespeicherte Note berechnet er einen Hash pro Gegenpartei-Schluessel. Bei
  den ~0.5 us pro BLAKE2b, die der naechste Abschnitt annimmt, sind das ~25 us pro
  Note bei 50 Gegenparteien und ~500 us bei 1,000, gegenueber ~141 us fuer die
  Probeentschluesselung. Der Zaehler haelt das Scannen unabhaengig von der Anzahl der
  Gegenparteien; das an die Note gebundene Tag haelt den Sender zustandslos und
  schliesst Wiederholungen aus.
- **Mehrere Kapselungsschluessel fuer einen Dekapselungsschluessel.** Das waere echte
  Diversifizierung. ML-KEM bietet sie in der standardisierten Form nicht, und wir
  haben keine veroeffentlichte Konstruktion gefunden, daher stuetzt sich das Design
  auf keine.

Zcashs Tachyon-Design geht in dieselbe Richtung: Eine Adresse ist ein
Zahlungsschluessel plus ein ML-KEM-Kapselungsschluessel, frisch fuer jeden Sender
erzeugt, und Notes werden ueber Tags entdeckt (siehe die
[Tachyon-Beschreibung](https://github.com/tachyon-zcash/tachyon/pull/129)).

#### Beispiel: DashPay

Eine DashPay-Kontaktanfrage traegt bereits eine geschuetzte Adresse, die nur fuer
diesen Kontakt bestimmt ist und aus dem eindeutigen Schluessel der Anfrage abgeleitet
wird. Ein Hash desselben eindeutigen Schluessels kann als `context` dienen, und die
Anfrage traegt die Gegenpartei-Adresse mit ihrem ML-KEM-Schluessel. Die eigene
Verschluesselung der Anfrage muss dann post-quanten-sicher sein, was der
secp256k1-Schluesselaustausch von DIP-15 nicht ist. Die geschuetzte Adresse eines
oeffentlichen Profils ist eine veroeffentlichte Adresse.

#### Offene Fragen

- Die Anonymitaet von ML-KEM-Chiffretexten unter FIPS 203, wie oben erwaehnt.
- Ob das Tag einem Zaehler folgt oder an die Note gebunden ist. Mit einem Zaehler:
  wie ein Sender mit mehreren Geraeten vermeidet, ein `n` zweimal zu verwenden.
- Die Tag-Groesse, die Fenstergroesse `W` und die Marge nach einer Wiederherstellung.
- Was ein reines Beobachtungsgeraet erhaelt: `kem_root` und die Kontexte, oder nur die
  Seeds einiger Schluessel.
- Die Domain-Separatoren.

Nichts davon wurde bisher von einem Kryptographen geprueft.

### Leistung der Probeentschluesselung

| Schritt | Aktuell | Hybrid | Delta |
|---------|---------|--------|-------|
| Pallas ECDH | ~100 us | ~100 us | — |
| ML-KEM-768 Decaps | — | ~40 us | +40 us |
| BLAKE2b KDF | ~0.5 us | ~1 us | — |
| ChaCha20 (52 bytes) | ~0.1 us | ~0.1 us | — |
| **Gesamt pro Note** | **~101 us** | **~141 us** | **+40% Overhead** |

Scannen von 100,000 Notes: ~10.1 Sek. → ~14.1 Sek. Der Overhead ist bedeutsam, aber
nicht prohibitiv. Die ML-KEM-Dekapselung laeuft in konstanter Zeit ohne
Stapelverarbeitungsvorteil (im Gegensatz zu Operationen auf elliptischen Kurven) und
skaliert daher linear.

### Auswirkung auf ZK-Schaltkreise

**Keine.** Das hybride KEM befindet sich vollstaendig in der Transport-/
Verschluesselungsschicht. Der Halo 2-Schaltkreis beweist die Existenz von Notes,
die Korrektheit von Nullifiern und die Wertbalance — er beweist nichts ueber die
Verschluesselung. Keine Aenderungen an Beweisschluesseln, Verifikationsschluesseln
oder Schaltkreis-Constraints.

### Vergleich mit der Industrie

| System | Ansatz | Status |
|--------|--------|--------|
| **Signal** (PQXDH) | X25519 + ML-KEM-768, obligatorisch fuer alle Benutzer | **Bereitgestellt** (2023) |
| **Chrome/Firefox TLS** | X25519 + ML-KEM-768 hybrider Schluesselaustausch | **Bereitgestellt** (2024) |
| **X-Wing** (IETF-Entwurf) | X25519 + ML-KEM-768, zweckgebundener Kombinierer | Standardentwurf |
| **Zcash** | [ZIP 2005](https://zips.z.cash/zip-2005): Quantenwiederherstellbarkeit von Geldern in einem neuen Pool, die Note-Inhalte nicht schuetzt. Tachyon: eine Adresse pro Sender, jede mit eigenem ML-KEM-Schluessel | ZIP 2005 final; Tachyon im Design |
| **Dash Platform** | Pallas ECDH + ML-KEM-768 (vorgeschlagen) | Designphase |

## Wann Bereitstellen

### Die Zeitplanfrage

- **Aktueller Stand (2026):** Kein Quantencomputer kann 255-Bit-ECC brechen. Groesste
  demonstrierte Quantenfaktorisierung: ~50 Bits. Luecke: Groessenordnungen.
- **Kurzfristig (2030-2035):** Hardware-Roadmaps von IBM, Google, Quantinuum zielen auf
  Millionen von Qubits ab. ML-KEM-Implementierungen und Parametersaetze werden
  ausgereift sein.
- **Mittelfristig (2035-2050):** Die meisten Schaetzungen platzieren die Ankunft von
  CRQC in diesem Fenster. Heute gesammelte HNDL-Daten sind gefaehrdet.
- **Langfristig (2050+):** Konsens unter Kryptographen: Grossskalige Quantencomputer
  sind eine Frage des "wann", nicht des "ob".

### Empfohlene Strategie

**1. Jetzt fuer Aktualisierbarkeit entwerfen.** Sicherstellen, dass das Format des
gespeicherten Datensatzes, die `TransmittedNoteCiphertext`-Struktur und das
BulkAppendTree-Eingabelayout versioniert und erweiterbar sind. Dies ist kostenguenstig
und bewahrt die Option, spaeter den hybriden KEM-Chiffretext und das Erkennungs-Tag
hinzuzufuegen.

**2. Hybrides KEM bereitstellen, wenn bereit, und obligatorisch machen.** Keine zwei
Pools anbieten (klassisch und hybrid). Die Aufteilung der Anonymitaetsmenge
untergraebt den Zweck geschuetzter Transaktionen — Benutzer, die sich in einer
kleineren Gruppe verstecken, haben weniger Privatsphaere, nicht mehr. Bei der
Bereitstellung nutzt jede Note das hybride Schema und traegt ein Tag.

**3. Das Fenster 2028-2030 anpeilen.** Dies liegt weit vor jeder realistischen
Quantenbedrohung, aber nach der Stabilisierung von ML-KEM-Implementierungen und
Parametergroessen. Es ermoeglicht auch, aus den Bereitstellungserfahrungen von Zcash
und Signal zu lernen.

**4. Ausloeseereignisse ueberwachen:**
- NIST oder NSA, die Post-Quanten-Migrationsfristen vorschreiben
- Bedeutende Fortschritte in der Quantenhardware (>100,000 physische Qubits mit
  Fehlerkorrektur)
- Kryptoanalytische Fortschritte gegen Gitterprobleme (wuerden die ML-KEM-Wahl
  beeinflussen)

### Was Keine Dringende Aktion Erfordert

| Komponente | Warum es warten kann |
|------------|---------------------|
| Ausgabenautorisierungssignaturen | Faelschung ist in Echtzeit, nicht retroaktiv. Auf ML-DSA/SLH-DSA aktualisieren, bevor CRQC ankommt. |
| Halo 2-Beweissystem | Beweisfaelschung ist in Echtzeit. Bei Bedarf auf STARK-basiertes System migrieren. |
| Sinsemilla-Kollisionsresistenz | Nur fuer neue Angriffe nuetzlich, nicht retroaktiv. Durch Migration des Beweissystems subsumiert. |
| Wert-Commitments | Ihre verbergende Eigenschaft beruht auf keiner Haerteannahme, daher bleiben Betraege verborgen. Nur die Bindung bricht, und das in Echtzeit. Durch Migration des Beweissystems subsumiert. |
| GroveDB Merk/MMR/Blake3-Infrastruktur | **Unter aktuellen kryptografischen Annahmen bereits quantensicher.** Keine Aktion basierend auf bekannten Angriffen erforderlich. |

## Referenz der Post-Quanten-Alternativen

### Fuer Verschluesselung (Ersatz von ECDH)

| Schema | Typ | Oeffentlicher Schluessel | Chiffretext | NIST-Kategorie | Anmerkungen |
|--------|-----|------------------------|------------|----------------|-------------|
| ML-KEM-768 | Lattice (MLWE) | 1,184 B | 1,088 B | 3 (192-bit) | FIPS 203, Industriestandard |
| ML-KEM-512 | Lattice (MLWE) | 800 B | 768 B | 1 (128-bit) | Kleiner, geringerer Spielraum |
| ML-KEM-1024 | Lattice (MLWE) | 1,568 B | 1,568 B | 5 (256-bit) | Uebertrieben fuer hybrid |

### Fuer Signaturen (Ersatz von RedPallas/Schnorr)

| Schema | Typ | Oeffentlicher Schluessel | Signatur | NIST-Kategorie | Anmerkungen |
|--------|-----|------------------------|---------|----------------|-------------|
| ML-DSA-65 (Dilithium) | Lattice | 1,952 B | 3,293 B | 3 | FIPS 204, schnell |
| SLH-DSA (SPHINCS+) | Hash-basiert | 32-64 B | 7,856-49,856 B | 1-5 | FIPS 205, konservativ |
| XMSS/LMS | Hash-basiert (zustandsbehaftet) | 60 B | 2,500 B | variiert | Zustandsbehaftet — Wiederverwendung = Bruch |

### Fuer ZK-Beweise (Ersatz von Halo 2)

| System | Annahme | Beweisgroesse | Post-Quanten | Anmerkungen |
|--------|---------|--------------|-------------|-------------|
| STARKs | Hashfunktionen (Kollisionsresistenz) | ~100-400 KB | **Ja** | Verwendet von StarkNet |
| Plonky3 | FRI (hash-basiertes polynomiales Commitment) | ~50-200 KB | **Ja** | Aktive Entwicklung |
| Halo 2 (aktuell) | ECDLP auf Pasta-Kurven | ~5 KB | **Nein** | Aktuelles Orchard-System |
| Lattice SNARKs | MLWE | Forschung | **Ja** | Nicht produktionsreif |

### Rust-Crate-Oekosystem

| Crate | Quelle | FIPS 203 | Verifiziert | Anmerkungen |
|-------|--------|----------|-------------|-------------|
| `libcrux-ml-kem` | Cryspen | Ja | Formal verifiziert (hax/F*) | Hoechste Sicherheitsgarantie |
| `ml-kem` | RustCrypto | Ja | Konstante Zeit, nicht auditiert | Oekosystem-Kompatibilitaet |
| `fips203` | integritychain | Ja | Konstante Zeit | Reines Rust, no_std |

## Zusammenfassung

```text
┌─────────────────────────────────────────────────────────────────────┐
│  ZUSAMMENFASSUNG DER QUANTENBEDROHUNGEN FUER GROVEDB + ORCHARD      │
│                                                                     │
│  SICHER UNTER AKTUELLEN ANNAHMEN (hash-basiert):                    │
│    ✓ Blake3 Merk-Baeume, MMR, BulkAppendTree                        │
│    ✓ BLAKE2b KDF, PRF^expand                                        │
│    ✓ Symmetrische Verschluesselung ChaCha20-Poly1305                │
│    ✓ Alle GroveDB-Beweis-Authentifizierungsketten                   │
│                                                                     │
│  VOR DER DATENSPEICHERUNG BEHEBEN (retroaktives HNDL):              │
│    ✗ Note-Verschluesselung (ECDH-Schluesselvereinbarung) → Hybrid   │
│      exponiert: jedes Konto mit einer bekannten Adresse             │
│      nicht exponiert: Wert-Commitments, out_ciphertext              │
│                                                                     │
│  VOR ANKUNFT DER QUANTENCOMPUTER BEHEBEN (nur Echtzeit):            │
│    ~ Ausgabenautorisierung → ML-DSA / SLH-DSA                       │
│    ~ ZK-Beweise → STARKs / Plonky3                                  │
│    ~ Sinsemilla → hash-basierter Merkle-Baum                        │
│    ~ Bindung der Wert-Commitments → mit dem Beweissystem            │
│                                                                     │
│  EMPFOHLENER ZEITPLAN:                                              │
│    2026-2028: Fuer Aktualisierbarkeit entwerfen, Formate version.   │
│    2028-2030: Obligatorisches hybrides KEM fuer Verschluesselung    │
│               mit einem ML-KEM-Schluessel pro Gegenpartei und Tags  │
│    2035+: Signaturen und Beweissystem bei Bedarf migrieren          │
└─────────────────────────────────────────────────────────────────────┘
```

---
