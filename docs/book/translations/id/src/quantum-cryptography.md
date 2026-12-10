# Kriptografi Kuantum — Analisis Ancaman Pasca-Kuantum

Bab ini menganalisis bagaimana komputer kuantum akan memengaruhi primitif
kriptografis yang digunakan dalam GroveDB dan protokol transaksi terlindung yang
dibangun di atasnya (Orchard, Dash Platform). Bab ini mencakup komponen mana
yang rentan, mana yang aman, apa arti "harvest now, decrypt later" bagi data
yang tersimpan, dan strategi mitigasi apa yang ada — termasuk desain KEM hibrid.

## Dua Algoritma Kuantum yang Penting

Hanya dua algoritma kuantum yang relevan dengan kriptografi dalam praktiknya:

**Algoritma Shor** memecahkan masalah logaritma diskret (dan faktorisasi bilangan
bulat) dalam waktu polinomial. Untuk kurva eliptik 255-bit seperti Pallas, ini
memerlukan sekitar 510 qubit logis — tetapi dengan overhead koreksi kesalahan,
kebutuhan sebenarnya adalah sekitar 4 juta qubit fisik. Algoritma Shor
**sepenuhnya memecahkan** semua kriptografi kurva eliptik terlepas dari ukuran
kunci.

**Algoritma Grover** memberikan percepatan kuadratik untuk pencarian brute-force.
Kunci simetris 256-bit secara efektif menjadi 128-bit. Namun, kedalaman sirkuit
untuk algoritma Grover pada ruang kunci 128-bit masih 2^64 operasi kuantum —
banyak kriptografer percaya ini tidak akan pernah praktis pada perangkat keras
nyata karena batas dekoherensi. Algoritma Grover mengurangi margin keamanan
tetapi tidak memecahkan kriptografi simetris yang terparameterisasi dengan baik.

| Algoritma | Target | Percepatan | Dampak praktis |
|-----------|--------|------------|----------------|
| **Shor** | ECC discrete log, RSA factoring | Waktu polinomial (percepatan eksponensial dibanding klasik) | **Pemecahan total** ECC |
| **Grover** | Pencarian kunci simetris, hash preimage | Kuadratik (membelah dua bit kunci) | 256-bit → 128-bit (masih aman) |

## Primitif Kriptografis GroveDB

GroveDB dan protokol terlindung berbasis Orchard menggunakan campuran primitif
kurva eliptik dan simetris/berbasis hash. Tabel di bawah ini mengklasifikasikan
setiap primitif berdasarkan kerentanan kuantumnya:

### Rentan Kuantum (Algoritma Shor — 0 bit pasca-kuantum)

| Primitif | Tempat penggunaan | Apa yang rusak |
|----------|-------------------|----------------|
| **Pallas ECDLP** | Note commitments (cmx), ephemeral keys (epk/esk), viewing keys (ivk), payment keys (pk_d), nullifier derivation | Memulihkan kunci privat apa pun dari pasangan publiknya |
| **ECDH key agreement** (Pallas) | Menurunkan kunci enkripsi simetris untuk note ciphertexts | Memulihkan incoming viewing key dari alamat yang diketahui → mendekripsi setiap note yang dikirim ke akun tersebut |
| **Sinsemilla hash** | Jalur Merkle CommitmentTree, in-circuit hashing | Ketahanan kolisi bergantung pada ECDLP; menurun ketika Pallas terpecahkan |
| **Halo 2 IPA** | Sistem bukti ZK (polynomial commitment over Pasta curves) | Memalsukan bukti untuk pernyataan palsu (pemalsuan, pengeluaran tidak sah) |
| **Pedersen commitments** | Value commitments (cv_net) menyembunyikan jumlah transaksi | Membuka commitment ke nilai lain (memalsukan bukti saldo). Jumlah tetap tersembunyi: commitment ini menyembunyikan secara sempurna (perfectly hiding) |

### Aman Kuantum (Algoritma Grover — 128+ bit pasca-kuantum)

| Primitif | Tempat penggunaan | Keamanan pasca-kuantum |
|----------|-------------------|------------------------|
| **Blake3** | Hash node Merk tree, MMR nodes, BulkAppendTree state roots, subtree path prefixes | 128-bit preimage, 128-bit second-preimage |
| **BLAKE2b-256** | KDF untuk penurunan kunci simetris, outgoing cipher key, PRF^expand | 128-bit preimage |
| **ChaCha20-Poly1305** | Mengenkripsi enc_ciphertext dan out_ciphertext (kunci 256-bit) | 128-bit key search (aman, tetapi jalur penurunan kunci melalui ECDH tidak aman) |
| **PRF^expand** (BLAKE2b-512) | Menurunkan esk, rcm, psi dari rseed | 128-bit PRF security |

### Infrastruktur GroveDB: Dianggap Aman Kuantum Berdasarkan Asumsi Saat Ini

Seluruh struktur data GroveDB bergantung secara eksklusif pada hashing Blake3,
yang dianggap tahan kuantum berdasarkan asumsi kriptografis saat ini:

- **Merk AVL trees** — hash node, combined_value_hash, propagasi child hash
- **MMR trees** — hash node internal, komputasi puncak, derivasi root
- **BulkAppendTree** — rantai hash buffer, dense Merkle roots, epoch MMR
- **CommitmentTree state root** — `blake3("ct_state" || sinsemilla_root || bulk_state_root)`
- **Subtree path prefixes** — hashing Blake3 dari segmen jalur
- **V1 proofs** — rantai autentikasi melalui hierarki Merk

**Tidak diperlukan perubahan berdasarkan serangan yang diketahui.** Bukti Merk
tree GroveDB, pemeriksaan konsistensi MMR, root epoch BulkAppendTree, dan semua
rantai autentikasi bukti V1 dianggap tetap aman terhadap komputer kuantum.
Infrastruktur berbasis hash adalah bagian terkuat dari sistem pasca-kuantum,
meskipun penilaian ini dapat berubah seiring teknik kriptoanalisis baru.

## Ancaman Retroaktif vs Real-Time

Perbedaan ini sangat penting untuk memprioritaskan apa yang harus diperbaiki
dan kapan.

**Ancaman retroaktif** mengkompromikan data yang sudah tersimpan. Penyerang
merekam data hari ini dan mendekripsinya ketika komputer kuantum tersedia.
Ancaman ini **tidak dapat dimitigasi setelah terjadi** — begitu data ada di
on-chain, data tersebut tidak dapat dienkripsi ulang atau ditarik kembali.

**Ancaman real-time** hanya memengaruhi transaksi yang dibuat di masa depan.
Penyerang dengan komputer kuantum dapat memalsukan tanda tangan atau bukti,
tetapi hanya untuk transaksi baru. Transaksi lama sudah divalidasi dan
dikonfirmasi oleh jaringan.

| Ancaman | Tipe | Apa yang terekspos | Urgensi |
|---------|------|--------------------|---------|
| **Dekripsi note** (enc_ciphertext) | **Retroaktif** | Setiap note yang dikirim ke akun yang salah satu alamatnya diketahui penyerang: alamat mana, jumlah, memo, rseed | **Tinggi** — tersimpan selamanya |
| Value commitments (cv_net) | Tidak retroaktif | Tidak ada. Commitment ini menyembunyikan secara sempurna, sehingga jumlah tetap tersembunyi; hanya sifat binding-nya yang terpecahkan (lihat pemalsuan tanda tangan binding) | Tidak ada |
| Data pemulihan pengirim (out_ciphertext) | Tidak retroaktif | Tidak ada selama outgoing viewing key tetap rahasia: kuncinya adalah PRF BLAKE2b dari `ovk`, bukan kesepakatan kunci | Tidak ada |
| Pemalsuan otorisasi pengeluaran | Real-time | Dapat memalsukan tanda tangan pengeluaran baru | Rendah — upgrade sebelum QC tiba |
| Pemalsuan bukti Halo 2 | Real-time | Dapat memalsukan bukti baru (pemalsuan) | Rendah — upgrade sebelum QC tiba |
| Kolisi Sinsemilla | Real-time | Dapat memalsukan jalur Merkle baru | Rendah — tercakup oleh pemalsuan bukti |
| Pemalsuan tanda tangan binding | Real-time | Dapat memalsukan bukti saldo baru | Rendah — upgrade sebelum QC tiba |

### Apa Tepatnya yang Terungkap?

**Jika enkripsi note terpecahkan** (ancaman HNDL utama):

Serangan dimulai dari alamat pembayaran, bukan dari chain. Sebuah alamat adalah
`(d, pk_d)` dengan `pk_d = [ivk] * g_d` dan `g_d = DiversifyHash(d)`. Penyerang
kuantum yang memegang satu alamat sebuah akun memecahkan persamaan itu untuk
mendapatkan incoming viewing key `ivk` melalui algoritma Shor. Dengan `ivk`, ia
melakukan apa yang dilakukan dompet pemiliknya: untuk setiap note yang tersimpan
ia menghitung `[ivk] * epk`, menurunkan kunci simetris, dan mencoba mendekripsi
`enc_ciphertext`. Setiap note yang dikirim ke alamat **mana pun** dari akun itu
terbuka, karena semua alamat terdiversifikasi dari satu akun berbagi satu `ivk`.
Ini mengungkapkan plaintext note lengkap:

| Field | Ukuran | Apa yang diungkapkan |
|-------|--------|----------------------|
| version | 1 byte | Versi protokol (tidak sensitif) |
| diversifier | 11 bytes | Alamat akun mana yang dibayar |
| value | 8 bytes | Jumlah transaksi persis |
| rseed | 32 bytes | Keacakan note (`esk`, `rcm`, `psi`) |
| memo | 36 bytes (DashMemo) | Data aplikasi, berpotensi mengidentifikasi |

Tanpa alamat dari akun penerima, catatan tersimpan tidak memberi penyerang apa
pun untuk dipecahkan: `epk = [esk] * g_d` memiliki dua variabel yang tidak
diketahui, karena baik `g_d` maupun `pk_d` tidak disimpan, dan note commitment
menyembunyikan keduanya.

Karena itu, keterpaparan bersifat per akun, dan bergantung pada siapa yang
mengetahui salah satu alamat akun tersebut:

- **Alamat yang dipublikasikan**, seperti alamat terlindung dari profil publik.
  Siapa pun dapat menjalankan serangan terhadap akun tersebut.
- **Alamat yang diberikan kepada pihak lawan transaksi**: bursa, pedagang,
  kontak. Pihak tersebut, dan siapa pun yang menerima alamat itu darinya, dapat
  menjalankannya.
- **Alamat yang dikirim melalui kesepakatan kunci klasik**, seperti alamat di
  dalam pesan yang dienkripsi dengan pertukaran kunci kurva eliptik. Penyerang
  yang sama memecahkan kesepakatan kunci itu terlebih dahulu lalu membaca
  alamatnya.

Untuk akun seperti itu, penyerang mengetahui setiap pembayaran masuk: jumlahnya,
memonya, dan alamat tujuan pengirimannya. Dari ini saja ia tidak mengetahui
kapan sebuah note dibelanjakan. Nullifier sebuah note juga bergantung pada
nullifier deriving key `nk`, yang tidak dapat dipulihkan dari alamat atau dari
`ivk`. (Kembalian yang dikirim dompet ke alamat di bawah `ivk` yang sama
terekspos seperti note masuk lainnya, dan menandai transaksi yang
menghasilkannya sebagai milik akun tersebut.)

**Value commitments bukan ancaman retroaktif.**

`cv_net = [v]*V + [rcv]*R` adalah Pedersen commitment dengan `rcv` acak yang
baru. Commitment ini menyembunyikan secara sempurna: untuk setiap kandidat
jumlah ada `rcv` yang menghasilkan titik yang sama, sehingga memecahkan
logaritma diskret hanya menghasilkan satu persamaan dengan dua variabel yang
tidak diketahui dan tidak memberi tahu penyerang apa pun tentang `v`. Yang
dipecahkan algoritma Shor adalah sifat **binding** commitment tersebut:
penyerang dapat membuka commitment ke jumlah lain, yaitu pemalsuan saldo
real-time yang tercantum di atas.

**Data pemulihan pengirim juga bukan ancaman retroaktif.**

`out_ciphertext` dienkripsi dengan kunci yang diturunkan dengan BLAKE2b dari
outgoing viewing key `ovk` milik pengirim, value commitment, note commitment,
dan `epk`. Tidak ada kesepakatan kunci yang terlibat, dan `ovk` tidak memiliki
pasangan publik, sehingga algoritma Shor tidak memiliki apa pun untuk diserang.
Ciphertext ini hanya terbuka bagi siapa pun yang memegang `ovk`.

## Serangan "Harvest Now, Decrypt Later"

Ini adalah ancaman kuantum yang paling mendesak dan praktis.

**Model serangan:** Penyerang tingkat negara (atau pihak mana pun dengan
penyimpanan yang memadai) merekam semua data transaksi terlindung on-chain hari
ini. Data ini tersedia secara publik di blockchain dan tidak dapat diubah.
Penyerang juga mengumpulkan alamat pembayaran di mana pun alamat itu muncul. Ia
menunggu komputer kuantum yang relevan secara kriptografis (CRQC), kemudian,
untuk setiap akun yang alamatnya ia pegang:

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

Satu kali menjalankan Shor per akun sudah cukup. Langkah 3 sampai 6 adalah
trial decryption biasa yang dilakukan dompet, dan tidak memerlukan komputer
kuantum.

**Wawasan kunci:** Enkripsi simetris (ChaCha20-Poly1305) sangat aman terhadap
kuantum. Kerentanannya sepenuhnya ada pada **jalur penurunan kunci** — kunci
simetris diturunkan dari shared secret ECDH, dan ECDH dipecahkan oleh algoritma
Shor. Penyerang tidak memecahkan enkripsinya; mereka memulihkan kuncinya.

**Retroaktivitas:** Serangan ini **sepenuhnya retroaktif**. Setiap note yang
sudah tersimpan untuk sebuah akun menjadi dapat dibaca begitu CRQC ada dan
salah satu alamat akun tersebut diketahui oleh operatornya, termasuk alamat
yang baru diketahui kemudian. Data tersebut tidak dapat dienkripsi ulang atau
dilindungi setelah terjadi. Inilah mengapa harus ditangani sebelum data
disimpan, bukan sesudahnya.

## Mitigasi: KEM Hibrid (ML-KEM + ECDH)

Pertahanan terhadap HNDL adalah menurunkan kunci enkripsi simetris dari
**dua mekanisme kesepakatan kunci independen**, sehingga memecahkan hanya satu
saja tidak cukup. Ini disebut KEM hibrid.

### ML-KEM-768 (CRYSTALS-Kyber)

ML-KEM adalah mekanisme enkapsulasi kunci pasca-kuantum yang distandarisasi
NIST (FIPS 203, Agustus 2024) berdasarkan masalah Module Learning With Errors
(MLWE).

| Parameter | ML-KEM-512 | ML-KEM-768 | ML-KEM-1024 |
|-----------|-----------|-----------|------------|
| Public key (ek) | 800 bytes | **1.184 bytes** | 1.568 bytes |
| Ciphertext (ct) | 768 bytes | **1.088 bytes** | 1.568 bytes |
| Shared secret | 32 bytes | 32 bytes | 32 bytes |
| Kategori NIST | 1 (128-bit) | **3 (192-bit)** | 5 (256-bit) |

**ML-KEM-768** adalah pilihan yang direkomendasikan — ini adalah set parameter
yang digunakan oleh X-Wing, PQXDH Signal, dan pertukaran kunci hibrid TLS
Chrome/Firefox. Kategori 3 memberikan margin yang nyaman terhadap kemajuan
kriptoanalisis lattice di masa depan.

### Cara Kerja Skema Hibrid

**Alur saat ini (rentan):**

```text
Sender:
  esk = PRF(rseed, rho)                    // deterministic from note
  epk = [esk] * g_d                         // Pallas curve point
  shared_secret = [esk] * pk_d              // ECDH (broken by Shor's)
  K_enc = BLAKE2b("Zcash_OrchardKDF", shared_secret || epk)
  enc_ciphertext = ChaCha20(K_enc, note_plaintext)
```

**Alur hibrid (tahan kuantum):**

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

**Dekripsi penerima:**

```text
Recipient:
  ss_ecdh = [ivk] * epk                    // same ECDH (using incoming viewing key)
  ss_pq = ML-KEM-768.Decaps(dk_pq, ct_pq)  // NEW: KEM decapsulation
  K_enc = BLAKE2b("DashPlatform_HybridKDF", ss_ecdh || ss_pq || ct_pq || epk)
  note_plaintext = ChaCha20.Decrypt(K_enc, enc_ciphertext)
```

### Jaminan Keamanan

KEM gabungan bersifat IND-CCA2 secure jika **salah satu** komponen KEM aman.
Ini dibuktikan secara formal oleh [Giacon, Heuer, dan Poettering (2018)](https://eprint.iacr.org/2018/024)
untuk kombinator KEM menggunakan PRF (BLAKE2b memenuhi syarat), dan secara
independen oleh [bukti keamanan X-Wing](https://eprint.iacr.org/2024/039).

| Skenario | ECDH | ML-KEM | Kunci gabungan | Status |
|----------|------|--------|----------------|--------|
| Dunia klasik | Aman | Aman | **Aman** | Keduanya utuh |
| Kuantum memecahkan ECC | **Terpecahkan** | Aman | **Aman** | ML-KEM melindungi |
| Kemajuan lattice memecahkan ML-KEM | Aman | **Terpecahkan** | **Aman** | ECDH melindungi (sama seperti sekarang) |
| Keduanya terpecahkan | Terpecahkan | Terpecahkan | **Terpecahkan** | Memerlukan dua terobosan simultan |

Untuk serangan yang dijelaskan sebelumnya, ini berarti memulihkan `ivk` dari
sebuah alamat tidak lagi membuka apa pun: `K_enc` juga memerlukan `ss_pq`, dan
itu memerlukan kunci dekapsulasi. Membagikan atau mempublikasikan alamat tidak
lagi menjadi risiko retroaktif bagi isi note yang dibuat dengan skema hibrid.

Satu keterpaparan tetap ada, dan itu menyangkut kapan note dikirim, bukan apa
isinya. Alamat yang dibuat untuk satu pihak lawan transaksi memungkinkan siapa
pun yang memperolehnya, kapan pun kemudian, menghitung tag-nya dan melihat note
tersimpan mana yang dikirim ke alamat itu (lihat
[Alamat, Keterkaitan, dan Deteksi Note](#addresses-linkability-and-note-detection)).
Alamat yang dipublikasikan tidak memiliki keterpaparan ini.

Note yang disimpan sebelum skema hibrid tetap terekspos seperti sebelumnya.

### Dampak Ukuran

KEM hibrid menambahkan ciphertext ML-KEM-768 (1.088 bytes) ke setiap note yang
disimpan dan memperluas outgoing ciphertext untuk menyertakan shared secret
ML-KEM untuk pemulihan pengirim. Tag deteksi 16 byte, yang dijelaskan di
[Alamat, Keterkaitan, dan Deteksi Note](#addresses-linkability-and-note-detection),
melengkapi catatan tersebut:

**Catatan tersimpan per note:**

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

**Penyimpanan dalam skala besar:**

| Notes | Saat ini (312 B) | Hibrid (1.448 B) | Delta |
|-------|------------------|-------------------|-------|
| 100.000 | 29,8 MB | 138 MB | +108 MB |
| 1.000.000 | 298 MB | 1,35 GB | +1,06 GB |
| 10.000.000 | 2,91 GB | 13,5 GB | +10,6 GB |

**Ukuran alamat:**

```text
Current:  diversifier (11) + pk_d (32) = 43 bytes
Hybrid:   diversifier (11) + pk_d (32) + ek_pq (1,184) = 1,227 bytes
```

Public key ML-KEM 1.184 bytes harus disertakan dalam alamat agar pengirim dapat
melakukan enkapsulasi. Dengan ~1.960 karakter Bech32m, ini besar tetapi masih
muat dalam kode QR (maks ~2.953 karakter alfanumerik). Alamat juga menyatakan
apakah ia alamat yang dipublikasikan atau alamat pihak lawan transaksi, yang
menentukan bagaimana pengirimnya mengisi tag.

### Manajemen Kunci

Setiap pasangan kunci ML-KEM diturunkan secara deterministik dari spending key,
melalui satu root. Sebuah akun memiliki lebih dari satu pasangan kunci; bagian
berikutnya menjelaskan alasannya.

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

`PRF^expand` mengembalikan 64 byte, tepat seed `d || z` yang diterima oleh
pembangkitan kunci FIPS 203. `context` adalah 32 byte yang menamai satu
hubungan dengan pihak lawan transaksi. Aplikasi memilihnya, dan nilainya harus
sesuatu yang dapat dihitung ulang oleh dompet yang dipulihkan dari data yang
masih dapat dibacanya.

`T_KEM` adalah byte domain yang belum ditetapkan. Byte ini harus yang belum
digunakan oleh `PRF^expand`. Versi sebelumnya dari bab ini menunjukkan `0x09`
dan `0x0A`; `0x09` sudah terpakai, byte itu menurunkan `psi` dari `rseed`.

**Tidak diperlukan perubahan cadangan.** Frasa seed 24 kata yang ada mencakup
setiap kunci ML-KEM karena semuanya diturunkan dari spending key secara
deterministik. Pemulihan dompet bekerja seperti sebelumnya, asalkan setiap
`context` dapat dihitung ulang.

**Viewing keys.** Perangkat yang hanya memantau pembayaran memerlukan
`kem_root`, 32 byte, di samping incoming viewing key. Dari `kem_root`
perangkat membangun ulang kunci dekapsulasi akun. Untuk kunci pihak lawan
transaksi, ia juga memerlukan `context` pihak tersebut: entah ia dapat membaca
data yang digunakan dompet untuk menghitung `context`, atau dompet memberikan
context tersebut kepadanya. Tanpa `context`, perangkat tidak dapat menurunkan
kunci atau tag pihak tersebut, dan tidak melihat pembayaran tersebut.

### Alamat, Keterkaitan, dan Deteksi Note {#addresses-linkability-and-note-detection}

#### Masalahnya

Orchard memberi satu akun sejumlah alamat berapa pun yang tidak dapat
dibedakan satu sama lain. Sebuah alamat adalah `(d, pk_d)` dengan
`pk_d = [ivk] * g_d`: rahasia yang sama diterapkan pada titik basis yang
berbeda untuk setiap diversifier `d`. Tidak ada yang tanpa `ivk` dapat
mengetahui bahwa dua alamat seperti itu milik bersama, dan dompet menemukan
pembayaran ke semuanya dengan satu trial decryption per note.

ML-KEM tidak memiliki operasi seperti itu. Satu kunci dekapsulasi memiliki satu
kunci enkapsulasi. Jika setiap alamat sebuah akun membawa `ek_pq` yang sama,
siapa pun yang memegang dua alamat akun tersebut dapat menghubungkannya dengan
membandingkan 1.184 byte tersebut.

Besarnya masalah itu:

- **Tidak ada yang muncul di on-chain.** Catatan pool tidak berisi alamat, dan
  ciphertext ML-KEM diharapkan tidak mengidentifikasi kunci tujuannya. Sifat
  itu (anonimitas, atau privasi kunci) telah dibuktikan untuk Kyber ronde 3
  oleh [Maram dan Xagawa](https://eprint.iacr.org/2022/1696). Kami belum
  mengetahui bukti yang dipublikasikan untuk skema FIPS 203 final.
- **Hanya orang yang memegang dua alamat yang dapat menghubungkannya.** Pedagang
  dan bursa yang membandingkan alamat yang diberikan satu pelanggan kepada
  mereka adalah kasus yang umum.
- **Ini hanya kerugian terhadap penyerang klasik.** Penyerang kuantum yang
  memegang dua alamat sudah dapat menghubungkannya hari ini: ia memulihkan
  `ivk` dari satu alamat dan memeriksa `pk_d' = [ivk] * g_d'` pada alamat
  lainnya.

#### Desain yang diusulkan: satu kunci per pihak lawan transaksi, ditemukan lewat tag

Sebuah alamat membawa kunci ML-KEM-nya sendiri, dan kunci itu bergantung pada
untuk siapa alamat tersebut.

| Jenis alamat | Kunci ML-KEM | Siapa yang boleh memegangnya | Cara dompet menemukan note-nya |
|-----------------|-----------|-----------------|--------------------------------|
| **Dipublikasikan** | Kunci akun | Siapa pun | Dengan trial decryption |
| **Pihak lawan transaksi** | Pasangan kunci baru untuk pihak ini, dari `context` | Satu pihak lawan transaksi | Dengan tag note |

Kembalian dikirim ke alamat milik dompet sendiri di bawah kunci akun, dan
ditemukan dengan trial decryption yang sama.

Dua alamat pihak lawan transaksi dari satu akun, yang dibuat untuk context
yang berbeda, tidak berbagi apa pun yang dapat dibandingkan: `pk_d` mereka
tidak dapat dihubungkan seperti sekarang, dan `ek_pq` mereka adalah kunci yang
independen. Dua alamat yang dibuat untuk `context` yang sama membawa `ek_pq`
yang sama, itulah sebabnya sebuah `context` menamai satu hubungan dan tidak
pernah digunakan ulang untuk hubungan lain. Format alamat sama, 1.227 byte,
untuk setiap jenis. Tipe alamat menyatakan jenisnya, karena pengirim
memperlakukan tag secara berbeda.

Kunci independen memiliki biaya: tidak ada satu kunci dekapsulasi yang membuka
setiap note, sehingga dompet harus tahu untuk kunci mana sebuah note dibuat
sebelum mencobanya. Itulah gunanya tag.

**Tag.** Setiap note yang tersimpan membawa tag 16 byte dalam bentuk terbuka.

```text
Counterparty address (sender and recipient both hold ek_pq):
  k_tag = BLAKE2b-256("DashPlatform_TagKey", ek_pq)
  tag_n = BLAKE2b("DashPlatform_NoteTag", k_tag || n)[0..16]     n = 0, 1, 2, ...

Published address, change, and dummy notes:
  tag   = 16 random bytes
```

Pengirim menggunakan setiap `n` sekali lalu beralih ke berikutnya. Kedua pihak
bekerja dengan satu ukuran jendela `W`, sebuah konstanta protokol:

- Pengirim tidak pernah menggunakan `n` yang berjarak `W` atau lebih melewati
  `n` tertinggi dari note tersimpan miliknya sendiri. Sebuah note tersimpan
  adalah milik pengirim ketika `out_ciphertext`-nya terbuka dengan outgoing
  viewing key pengirim; tag yang cocok tidak cukup, karena siapa pun dapat
  menyalin tag.
- Penerima menyimpan, untuk setiap kunci pihak lawan transaksi, tag hingga `W`
  melewati `n` tertinggi yang berhasil didekripsi, dalam sebuah tabel lookup.

Penerima mendekripsi setiap note yang dihitung pengirim, dan mungkin lebih,
karena orang lain yang memegang alamat tersebut juga dapat membayar ke alamat
itu dan pengirim tidak menghitung note tersebut. Karena itu `n` tertinggi yang
telah didekripsi penerima tidak pernah di bawah milik pengirim, sehingga setiap
tag yang dapat digunakan pengirim yang jujur ada di tabel penerima, asalkan
penerima membaca note tersimpan secara berurutan (lihat aturan di bawah).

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

Aturan yang menjadi sandaran desain ini:

- **Setiap note membawa tag.** Note tanpa tag akan menonjol. Pembayaran ke
  alamat yang dipublikasikan, kembalian, dan note dummy membawa byte acak.
- **Pengirim menggunakan sebuah tag sekali.** Dua note dengan tag yang sama
  tampak berhubungan. Ini adalah kewajiban pengirim yang tidak ditegakkan oleh
  apa pun, dan penghitung tidak selalu dapat memenuhinya; kasusnya tercantum di
  bawah.
- **Kecocokan yang tidak berhasil didekripsi tidak mengubah apa pun.** Siapa
  pun dapat menyalin tag yang pernah dilihatnya ke note miliknya sendiri,
  sehingga hanya note yang berhasil didekripsi yang menggeser jendela. Tabel
  menyimpan tag yang sudah digunakan, sehingga note yang mengulang salah satunya
  tetap ditemukan.
- **Note di luar jendela terlewat.** Itulah mengapa batas pengirim dan tabel
  penerima menggunakan `W` yang sama.
- **Penerima membaca note tersimpan sesuai urutan penyimpanannya.** Batas
  pengirim hanya menghitung note yang sudah tersimpan, sehingga note yang
  memungkinkan `n` yang lebih tinggi selalu tersimpan sebelum note yang
  menggunakannya. Dompet yang memindai dengan urutan lain, misalnya yang
  terbaru lebih dulu, harus mencoba lagi note yang belum dapat dibukanya setiap
  kali sebuah jendela bergeser.
- **Dompet mencocokkan tag secara lokal.** Dompet yang meminta server untuk
  note dengan tag tertentu memberi tahu server itu note mana yang miliknya.
- **Alamat pihak lawan transaksi diberikan ke satu pihak.** Siapa pun yang
  memegangnya dapat menghitung tag-nya dan dengan demikian mengenali setiap
  pembayaran yang dilakukan ke alamat itu.
- **Alamat pihak lawan transaksi dikirim melalui saluran pasca-kuantum.** Siapa
  pun yang membacanya dalam perjalanan juga mengetahui tag-nya.
- **Tag dan `ct_pq` dicakup oleh signature hash bundle**, seperti ciphertext
  saat ini, sehingga keduanya tidak dapat diubah dalam perjalanan.

Pengirim yang dipulihkan dari seed-nya tidak memiliki catatan `n` yang telah
digunakannya. Ia menghitung `tag_0, tag_1, ...` untuk alamat tersebut dan
mencari masing-masing di antara note tersimpan, hanya menghitung note yang
merupakan miliknya sendiri. Pencarian berakhir setelah `W` penghitung
berturut-turut tanpa note seperti itu: batas pengirim berarti tidak ada celah antara dua
note tersimpannya yang bisa sepanjang itu. Pengirim lalu melanjutkan dengan
margin tetap melewati `n` tertinggi yang ditemukannya. Margin ini diperlukan
karena transaksi yang dikirim sebelum pemulihan mungkin masih tertunda, dan
tag-nya belum terlihat. Margin paling besar `W - 2`, yang menjaga pengirim tetap
di dalam batasnya.

Penghitung tidak dapat mencegah setiap pengulangan. `n` yang sama dipilih dua
kali ketika:

- dua perangkat milik satu pengirim membayar pihak lawan transaksi yang sama
  saat pembayaran dari salah satunya masih tertunda, atau belum terlihat oleh
  yang lain;
- pengirim yang dipulihkan memiliki lebih banyak transaksi tertunda daripada
  yang diizinkan margin;
- pengirim dipulihkan untuk kedua kalinya, atau di perangkat kedua, saat
  pembayaran yang dilakukan sejak pemulihan pertama masih tertunda. Pencarian
  menemukan `n` tertinggi yang sama dan margin tetap menghasilkan pilihan yang
  sama, sehingga satu pembayaran tertunda sudah cukup.

Tag yang berulang tidak menghilangkan pembayaran: penerima menemukan kedua note.
Bagi pengamat, hal itu mengisyaratkan bahwa kedua note berhubungan, pengirim
yang sama dan pihak lawan transaksi yang sama, tanpa menunjukkan siapa mereka.
Itu bukan bukti, karena siapa pun dapat menyalin tag yang pernah dilihatnya ke
note miliknya sendiri. Tag yang terikat pada note, yang dijelaskan di bagian
alternatif, tidak dapat berulang.

Tag adalah field 16 byte dari catatan tersimpan yang ditunjukkan di Dampak
Ukuran.

#### Apa yang dapat diketahui setiap pihak

| Siapa | Apa yang diketahuinya |
|-----|----------------|
| Pengamat chain | Tidak ada dari satu note: tag tampak acak, dan ciphertext tidak mengidentifikasi kuncinya (bergantung pada bukti anonimitas di atas). Dua note dengan tag yang sama mengisyaratkan bahwa keduanya berhubungan |
| Pihak lawan transaksi | Note mana yang dikirim ke alamat yang diberikan kepadanya: pembayarannya sendiri |
| Orang lain yang memperoleh alamat pihak lawan transaksi | Note mana yang dikirim ke alamat itu, dan kapan. Bukan isinya |
| Dua pihak lawan transaksi yang membandingkan alamat mereka | Tidak ada, secara klasik. Penyerang kuantum menghubungkannya melalui `ivk`, seperti saat ini |
| Siapa pun yang memegang alamat yang dipublikasikan | Cara membayarnya. Bukan note mana yang dikirim ke sana |
| Penyerang kuantum yang memegang alamat apa pun | `ivk`. Itu saja tidak lagi membuka note mana pun, karena setiap kunci juga memerlukan `ss_pq` |

#### Biaya pemindaian

Angka-angka ini menerapkan perkiraan per langkah dari bagian berikutnya pada
setiap desain. Angka ini adalah aritmetika atas perkiraan, bukan pengukuran.

| Desain | Pekerjaan per note tersimpan | 100.000 notes |
|--------|---------------------|---------------|
| Saat ini | 1 ECDH | ~10 dtk |
| Satu kunci per akun | 1 ECDH + 1 Decaps | ~14 dtk |
| Kunci per pihak lawan transaksi dengan tag | 1 lookup + 1 ECDH + 1 Decaps | ~14 dtk |
| Kunci per pihak lawan transaksi tanpa tag, 50 pihak | 1 ECDH + 50 Decaps | ~3,5 mnt |
| Akun per pihak lawan transaksi tanpa tag, 50 pihak | 50 ECDH + 50 Decaps | ~12 mnt |

Dengan tag, jumlah pihak lawan transaksi tidak memengaruhi biaya. Baris itu
menghitung satu dekapsulasi per note. Note yang menyalin tag yang diketahui
tanpa berhasil didekripsi menambah satu lagi, sekitar 40 us, karena dompet
kemudian juga mencoba kunci akun; ECDH tidak diulang. Siapa pun yang melakukan
ini membayar untuk sebuah note setiap kali.

#### Alternatif yang dipertimbangkan

- **Satu kunci per akun.** Desain paling sederhana, dan yang pertama kali
  diusulkan bab ini. Pemegang dua alamat dapat menghubungkannya. Hal itu dapat
  diterima ketika setiap alamat sebuah akun memang sudah diketahui milik satu
  pemilik.
- **Satu akun per pihak lawan transaksi.** Tidak ada yang dibagi, bahkan `ivk`,
  sehingga alamat tetap tidak dapat dihubungkan juga terhadap penyerang
  kuantum. Ini melipatgandakan materi kunci, memerlukan tag atau satu trial
  decryption per akun, dan pembayaran yang memakai note yang diterima dari dua
  pihak lawan transaksi memerlukan dua spending key dalam satu bundle.
- **Tag yang terikat pada note, bukan pada penghitung.**
  `tag = BLAKE2b("DashPlatform_NoteTag", k_tag || rho)[0..16]`, dengan `rho`
  milik note itu sendiri, yang disimpan di sebelahnya. Sebuah `rho` adalah
  nullifier yang diungkapkan oleh action note tersebut, sehingga tidak berulang
  selama pool mencatat nullifier setiap action, termasuk dummy spend dari
  bundle yang hanya berisi output (Dash Platform melakukannya sejak versi
  protokol 14). Pengirim kemudian tidak menyimpan penghitung, sebuah tag tidak
  dapat muncul dua kali, dan tag yang disalin ke note lain tidak cocok dengan
  apa pun. Harganya adalah penerima tidak lagi dapat mencari tag di tabel:
  untuk setiap note tersimpan ia menghitung satu hash per kunci pihak lawan
  transaksi. Dengan ~0,5 us per BLAKE2b yang diasumsikan bagian berikutnya, itu
  ~25 us per note untuk 50 pihak lawan transaksi dan ~500 us untuk 1.000,
  dibandingkan ~141 us untuk trial decryption. Penghitung membuat pemindaian
  tidak bergantung pada jumlah pihak lawan transaksi; tag yang terikat pada
  note membuat pengirim tanpa state dan mencegah pengulangan.
- **Beberapa kunci enkapsulasi untuk satu kunci dekapsulasi.** Ini akan menjadi
  diversifikasi yang sebenarnya. ML-KEM sebagaimana distandarisasi tidak
  menawarkannya, dan kami tidak menemukan konstruksi yang dipublikasikan,
  sehingga desain ini tidak bergantung padanya.

Desain Tachyon dari Zcash mengambil arah yang sama: sebuah alamat adalah
payment key ditambah kunci enkapsulasi ML-KEM, dibuat baru untuk setiap
pengirim, dan note ditemukan melalui tag (lihat
[tulisan Tachyon](https://github.com/tachyon-zcash/tachyon/pull/129)).

#### Contoh: DashPay

Permintaan kontak DashPay sudah membawa alamat terlindung yang hanya ditujukan
untuk kontak tersebut, diturunkan dari kunci unik permintaan itu. Hash dari
kunci unik yang sama dapat berfungsi sebagai `context`, dan permintaan membawa
alamat pihak lawan transaksi beserta kunci ML-KEM-nya. Enkripsi permintaan itu
sendiri kemudian harus pasca-kuantum, yang tidak dipenuhi oleh pertukaran kunci
secp256k1 dari DIP-15. Alamat terlindung dari profil publik adalah alamat yang
dipublikasikan.

#### Pertanyaan terbuka

- Anonimitas ciphertext ML-KEM di bawah FIPS 203, seperti disebutkan di atas.
- Apakah tag mengikuti penghitung atau terikat pada note. Dengan penghitung:
  bagaimana pengirim dengan beberapa perangkat menghindari menggunakan satu `n`
  dua kali.
- Ukuran tag, ukuran jendela `W`, dan margin setelah pemulihan.
- Apa yang diberikan kepada perangkat watch-only: `kem_root` dan context-nya,
  atau hanya seed dari beberapa kunci.
- Domain separator.

Belum ada dari semua ini yang ditinjau oleh seorang kriptografer.

### Performa Trial Decryption

| Langkah | Saat ini | Hibrid | Delta |
|---------|----------|--------|-------|
| Pallas ECDH | ~100 us | ~100 us | — |
| ML-KEM-768 Decaps | — | ~40 us | +40 us |
| BLAKE2b KDF | ~0,5 us | ~1 us | — |
| ChaCha20 (52 bytes) | ~0,1 us | ~0,1 us | — |
| **Total per note** | **~101 us** | **~141 us** | **+40% overhead** |

Pemindaian 100.000 notes: ~10,1 detik → ~14,1 detik. Overhead-nya signifikan
tetapi tidak berlebihan. Dekapsulasi ML-KEM berjalan dalam waktu konstan tanpa
keuntungan batching (tidak seperti operasi kurva eliptik), sehingga skalanya
linear.

### Dampak pada Sirkuit ZK

**Tidak ada.** KEM hibrid sepenuhnya berada di lapisan transport/enkripsi.
Sirkuit Halo 2 membuktikan keberadaan note, kebenaran nullifier, dan
keseimbangan nilai — sirkuit ini tidak membuktikan apa pun tentang enkripsi.
Tidak ada perubahan pada proving keys, verifying keys, atau batasan sirkuit.

### Perbandingan dengan Industri

| Sistem | Pendekatan | Status |
|--------|------------|--------|
| **Signal** (PQXDH) | X25519 + ML-KEM-768, wajib untuk semua pengguna | **Diterapkan** (2023) |
| **Chrome/Firefox TLS** | X25519 + ML-KEM-768 pertukaran kunci hibrid | **Diterapkan** (2024) |
| **X-Wing** (draf IETF) | X25519 + ML-KEM-768, kombinator yang dibuat khusus | Draf standar |
| **Zcash** | [ZIP 2005](https://zips.z.cash/zip-2005): pemulihan dana secara kuantum di pool baru, yang tidak melindungi isi note. Tachyon: satu alamat per pengirim, masing-masing dengan kunci ML-KEM sendiri | ZIP 2005 final; Tachyon dalam tahap desain |
| **Dash Platform** | Pallas ECDH + ML-KEM-768 (diusulkan) | Fase desain |

## Kapan Harus Diterapkan

### Pertanyaan Garis Waktu

- **Kondisi saat ini (2026):** Tidak ada komputer kuantum yang dapat memecahkan
  ECC 255-bit. Faktorisasi kuantum terbesar yang didemonstrasikan: ~50 bit.
  Kesenjangan: beberapa orde besaran.
- **Jangka pendek (2030-2035):** Peta jalan perangkat keras dari IBM, Google,
  Quantinuum menargetkan jutaan qubit. Implementasi dan set parameter ML-KEM
  akan matang.
- **Jangka menengah (2035-2050):** Sebagian besar perkiraan menempatkan
  kedatangan CRQC di jendela ini. Data HNDL yang dikumpulkan hari ini berisiko.
- **Jangka panjang (2050+):** Konsensus di antara kriptografer: komputer
  kuantum skala besar adalah masalah "kapan," bukan "apakah."

### Strategi yang Direkomendasikan

**1. Desain untuk kemampuan upgrade sekarang.** Pastikan format catatan
tersimpan, struct `TransmittedNoteCiphertext`, dan tata letak entri
BulkAppendTree memiliki versi dan dapat diperluas. Ini berbiaya rendah dan
mempertahankan opsi untuk menambahkan ciphertext KEM hibrid dan tag deteksi
nanti.

**2. Terapkan KEM hibrid ketika siap, buat wajib.** Jangan tawarkan dua pool
(klasik dan hibrid). Memisahkan set anonimitas mengalahkan tujuan transaksi
terlindung — pengguna yang bersembunyi di antara kelompok yang lebih kecil
kurang privat, bukan lebih. Ketika diterapkan, setiap note menggunakan skema
hibrid dan membawa tag.

**3. Targetkan jendela 2028-2030.** Ini jauh sebelum ancaman kuantum realistis
mana pun tetapi setelah implementasi dan ukuran parameter ML-KEM telah stabil.
Ini juga memungkinkan pembelajaran dari pengalaman penerapan Zcash dan Signal.

**4. Pantau peristiwa pemicu:**
- NIST atau NSA mewajibkan tenggat migrasi pasca-kuantum
- Kemajuan signifikan dalam perangkat keras kuantum (>100.000 qubit fisik
  dengan koreksi kesalahan)
- Kemajuan kriptoanalitik terhadap masalah lattice (akan memengaruhi pilihan
  ML-KEM)

### Yang Tidak Memerlukan Tindakan Mendesak

| Komponen | Mengapa bisa ditunda |
|----------|----------------------|
| Tanda tangan otorisasi pengeluaran | Pemalsuan bersifat real-time, bukan retroaktif. Upgrade ke ML-DSA/SLH-DSA sebelum CRQC tiba. |
| Sistem bukti Halo 2 | Pemalsuan bukti bersifat real-time. Migrasi ke sistem berbasis STARK saat diperlukan. |
| Ketahanan kolisi Sinsemilla | Hanya berguna untuk serangan baru, bukan retroaktif. Tercakup oleh migrasi sistem bukti. |
| Value commitments | Sifat menyembunyikannya tidak bergantung pada asumsi kesulitan apa pun, sehingga jumlah tetap tersembunyi. Hanya binding yang terpecahkan, dan itu real-time. Tercakup oleh migrasi sistem bukti. |
| Infrastruktur GroveDB Merk/MMR/Blake3 | **Sudah aman kuantum** berdasarkan asumsi kriptografis saat ini. Tidak diperlukan tindakan berdasarkan serangan yang diketahui. |

## Referensi Alternatif Pasca-Kuantum

### Untuk Enkripsi (menggantikan ECDH)

| Skema | Tipe | Public key | Ciphertext | Kategori NIST | Catatan |
|-------|------|-----------|-----------|---------------|---------|
| ML-KEM-768 | Lattice (MLWE) | 1.184 B | 1.088 B | 3 (192-bit) | FIPS 203, standar industri |
| ML-KEM-512 | Lattice (MLWE) | 800 B | 768 B | 1 (128-bit) | Lebih kecil, margin lebih rendah |
| ML-KEM-1024 | Lattice (MLWE) | 1.568 B | 1.568 B | 5 (256-bit) | Berlebihan untuk hibrid |

### Untuk Tanda Tangan (menggantikan RedPallas/Schnorr)

| Skema | Tipe | Public key | Signature | Kategori NIST | Catatan |
|-------|------|-----------|----------|---------------|---------|
| ML-DSA-65 (Dilithium) | Lattice | 1.952 B | 3.293 B | 3 | FIPS 204, cepat |
| SLH-DSA (SPHINCS+) | Berbasis hash | 32-64 B | 7.856-49.856 B | 1-5 | FIPS 205, konservatif |
| XMSS/LMS | Berbasis hash (stateful) | 60 B | 2.500 B | bervariasi | Stateful — penggunaan ulang = pecah |

### Untuk Bukti ZK (menggantikan Halo 2)

| Sistem | Asumsi | Ukuran bukti | Pasca-kuantum | Catatan |
|--------|--------|--------------|---------------|---------|
| STARKs | Hash functions (collision resistance) | ~100-400 KB | **Ya** | Digunakan oleh StarkNet |
| Plonky3 | FRI (hash-based polynomial commitment) | ~50-200 KB | **Ya** | Pengembangan aktif |
| Halo 2 (saat ini) | ECDLP on Pasta curves | ~5 KB | **Tidak** | Sistem Orchard saat ini |
| Lattice SNARKs | MLWE | Riset | **Ya** | Belum siap produksi |

### Ekosistem Crate Rust

| Crate | Sumber | FIPS 203 | Terverifikasi | Catatan |
|-------|--------|----------|---------------|---------|
| `libcrux-ml-kem` | Cryspen | Ya | Terverifikasi secara formal (hax/F*) | Jaminan tertinggi |
| `ml-kem` | RustCrypto | Ya | Constant-time, belum diaudit | Kompatibilitas ekosistem |
| `fips203` | integritychain | Ya | Constant-time | Pure Rust, no_std |

## Ringkasan

```text
┌─────────────────────────────────────────────────────────────────────┐
│  RINGKASAN ANCAMAN KUANTUM UNTUK GROVEDB + ORCHARD                  │
│                                                                     │
│  AMAN BERDASARKAN ASUMSI SAAT INI (berbasis hash):                  │
│    ✓ Blake3 Merk trees, MMR, BulkAppendTree                         │
│    ✓ BLAKE2b KDF, PRF^expand                                        │
│    ✓ Enkripsi simetris ChaCha20-Poly1305                            │
│    ✓ Semua rantai autentikasi bukti GroveDB                         │
│                                                                     │
│  PERBAIKI SEBELUM DATA DISIMPAN (HNDL retroaktif):                  │
│    ✗ Enkripsi catatan (kesepakatan kunci ECDH) → KEM Hibrida        │
│      terekspos: setiap akun dengan alamat yang diketahui            │
│      tidak terekspos: komitmen nilai, out_ciphertext                │
│                                                                     │
│  PERBAIKI SEBELUM KOMPUTER KUANTUM TIBA (waktu nyata saja):         │
│    ~ Otorisasi pembelanjaan → ML-DSA / SLH-DSA                      │
│    ~ Bukti ZK → STARKs / Plonky3                                    │
│    ~ Sinsemilla → pohon Merkle berbasis hash                        │
│    ~ Binding komitmen nilai → bersama sistem bukti                  │
│                                                                     │
│  JADWAL YANG DIREKOMENDASIKAN:                                      │
│    2026-2028: Desain untuk kemampuan upgrade, versi format simpan   │
│    2028-2030: Terapkan KEM hibrida wajib untuk enkripsi catatan     │
│               dengan kunci ML-KEM per pihak lawan dan tag           │
│    2035+: Migrasi tanda tangan dan sistem bukti jika diperlukan     │
└─────────────────────────────────────────────────────────────────────┘
```

---
