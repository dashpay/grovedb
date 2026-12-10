# Kuantum Kriptografi -- Kuantum Sonrası Tehdit Analizi

Bu bölüm, kuantum bilgisayarların GroveDB'de kullanılan kriptografik temel bileşenleri ve bunun üzerine inşa edilen korumalı işlem protokollerini (Orchard, Dash Platform) nasıl etkileyeceğini analiz eder. Hangi bileşenlerin savunmasız, hangilerinin güvenli olduğunu, "şimdi topla, sonra çöz" kavramının depolanan veriler için ne anlama geldiğini ve hibrit KEM tasarımları dahil hangi azaltma stratejilerinin mevcut olduğunu kapsar.

## Önemli İki Kuantum Algoritması

Pratikte kriptografi ile ilgili yalnızca iki kuantum algoritması vardır:

**Shor algoritması** ayrık logaritma problemini (ve tamsayı çarpanlarını ayırmayı) polinom zamanda çözer. Pallas gibi 255 bitlik bir eliptik eğri için yaklaşık 510 mantıksal kübit gerektirir -- ancak hata düzeltme yükü ile gerçek gereksinim yaklaşık 4 milyon fiziksel kübittir. Shor algoritması, anahtar boyutundan bağımsız olarak tüm eliptik eğri kriptografisini **tamamen kırar**.

**Grover algoritması** kaba kuvvet araması için ikinci dereceden hızlanma sağlar. 256 bitlik bir simetrik anahtar etkin olarak 128 bit olur. Ancak, 128 bitlik bir anahtar uzayı için Grover'ın devre derinliği hâlâ 2^64 kuantum işlemidir -- birçok kriptograf, dekoherans sınırları nedeniyle bunun gerçek donanım üzerinde asla pratik olmayacağına inanmaktadır. Grover güvenlik marjlarını azaltır ancak iyi parametrelenmiş simetrik kriptografiyi kırmaz.

| Algoritma | Hedefler | Hızlanma | Pratik etki |
|-----------|---------|---------|------------------|
| **Shor** | ECC ayrık logaritma, RSA çarpanlarına ayırma | Üstel (polinom zaman) | ECC'nin **tamamen kırılması** |
| **Grover** | Simetrik anahtar arama, hash ön-görüntü | İkinci dereceden (anahtar bitlerini yarıya indirir) | 256 bit -> 128 bit (hâlâ güvenli) |

## GroveDB'nin Kriptografik Temel Bileşenleri

GroveDB ve Orchard tabanlı korumalı protokol, eliptik eğri ile simetrik/hash tabanlı temel bileşenlerin bir karışımını kullanır. Aşağıdaki tablo, her bir temel bileşeni kuantum savunmasızlığına göre sınıflandırır:

### Kuantuma Karşı Savunmasız (Shor algoritması -- kuantum sonrası 0 bit)

| Temel bileşen | Kullanım yeri | Ne kırılır |
|-----------|-----------|-------------|
| **Pallas ECDLP** | Not taahhütleri (cmx), geçici anahtarlar (epk/esk), görüntüleme anahtarları (ivk), ödeme anahtarları (pk_d), nullifier türetimi | Herhangi bir özel anahtarı kamusal karşılığından kurtar |
| **ECDH anahtar anlaşma** (Pallas) | Not şifreli metinleri için simetrik şifreleme anahtarı türetimi | Bilinen bir adresten gelen görüntüleme anahtarını kurtar -> o hesaba gönderilen her notu çöz |
| **Sinsemilla hash** | CommitmentTree Merkle yolları, devre içi hashleme | Çarpışma direnci ECDLP'ye bağlıdır; Pallas kırıldığında zayıflar |
| **Halo 2 IPA** | ZK ispat sistemi (Pasta eğrileri üzerinde polinom taahhüt) | Yanlış ifadeler için ispat sahteciliği (sahtecilik, yetkisiz harcama) |
| **Pedersen taahhütleri** | İşlem tutarlarını gizleyen değer taahhütleri (cv_net) | Bir taahhüdü farklı bir değere aç (bakiye ispatlarını sahtecilikle oluştur). Tutarlar gizli kalır: taahhüt mükemmel şekilde gizleyicidir |

### Kuantuma Karşı Güvenli (Grover algoritması -- kuantum sonrası 128+ bit)

| Temel bileşen | Kullanım yeri | Kuantum sonrası güvenlik |
|-----------|-----------|----------------------|
| **Blake3** | Merk ağacı düğüm hashleri, MMR düğümleri, BulkAppendTree durum kökleri, alt ağaç yol önekleri | 128 bit ön-görüntü, 128 bit ikinci ön-görüntü |
| **BLAKE2b-256** | Simetrik anahtar türetimi için KDF, giden şifre anahtarı, PRF^expand | 128 bit ön-görüntü |
| **ChaCha20-Poly1305** | enc_ciphertext ve out_ciphertext şifreleme (256 bit anahtarlar) | 128 bit anahtar arama (güvenli, ancak ECDH üzerinden anahtar türetim yolu güvenli değil) |
| **PRF^expand** (BLAKE2b-512) | rseed'den esk, rcm, psi türetimi | 128 bit PRF güvenliği |

### GroveDB Altyapısı: Mevcut Kriptografik Varsayımlar Altında Kuantuma Karşı Güvenli

GroveDB'nin kendi veri yapıları yalnızca Blake3 hashlemesine dayanır ve mevcut
kriptografik varsayımlar altında kuantuma karşı dayanıklı olarak kabul edilir:

- **Merk AVL ağaçları** -- düğüm hashleri, combined_value_hash, çocuk hash yayılımı
- **MMR ağaçları** -- iç düğüm hashleri, tepe hesabı, kök türetimi
- **BulkAppendTree** -- tampon hash zincirleri, yoğun Merkle kökleri, dönem MMR
- **CommitmentTree durum kökü** -- `blake3("ct_state" || sinsemilla_root || bulk_state_root)`
- **Alt ağaç yol önekleri** -- yol segmentlerinin Blake3 hashlemesi
- **V1 ispatlar** -- Merk hiyerarşisi üzerinden doğrulama zincirleri

**Bilinen saldırılara dayalı olarak değişiklik gerekmez.** GroveDB'nin Merk ağacı
ispatları, MMR tutarlılık kontrolleri, BulkAppendTree dönem kökleri ve tüm V1 ispat
doğrulama zincirleri kuantum bilgisayarlara karşı güvenli kabul edilir. Hash tabanlı
altyapı, sistemin kuantum sonrası en güçlü parçasıdır; ancak değerlendirmeler yeni
kriptoanalitik tekniklerle değişebilir.

## Geriye Dönük ve Gerçek Zamanlı Tehditler

Bu ayrım, neyin ne zaman düzeltilmesi gerektiğini önceliklendirmek için kritiktir.

**Geriye dönük tehditler** halihazırda depolanan verileri tehlikeye atar. Bir saldırgan bugün verileri kaydeder ve kuantum bilgisayarlar kullanılabilir hale geldiğinde çözer. Bu tehditler **sonradan azaltılamaz** -- veri zincir üzerinde olduğunda yeniden şifrelenemez veya geri alınamaz.

**Gerçek zamanlı tehditler** yalnızca gelecekte oluşturulan işlemleri etkiler. Kuantum bilgisayara sahip bir saldırgan imza veya ispat sahteciliği yapabilir, ancak yalnızca yeni işlemler için. Eski işlemler ağ tarafından zaten doğrulanmış ve onaylanmıştır.

| Tehdit | Tür | Açığa çıkan | Aciliyet |
|--------|------|---------------|---------|
| **Not çözme** (enc_ciphertext) | **Geriye dönük** | Saldırganın adreslerinden birini bildiği bir hesaba gönderilen her not: hangi adres, tutar, memo, rseed | **Yüksek** -- kalıcı depolama |
| Değer taahhütleri (cv_net) | Geriye dönük değil | Hiçbir şey. Taahhüt mükemmel şekilde gizleyicidir, bu yüzden tutarlar gizli kalır; yalnızca bağlayıcılığı kırılır (bkz. bağlama imza sahteciliği) | Yok |
| Gönderen kurtarma verileri (out_ciphertext) | Geriye dönük değil | Giden görüntüleme anahtarı gizli kaldığı sürece hiçbir şey: anahtarı bir anahtar anlaşması değil, `ovk`'nin bir BLAKE2b PRF'sidir | Yok |
| Harcama yetkilendirme sahteciliği | Gerçek zamanlı | Yeni harcama imzaları sahteleyebilir | Düşük -- QC gelmeden önce yükselt |
| Halo 2 ispat sahteciliği | Gerçek zamanlı | Yeni ispatlar sahteleyebilir (sahtecilik) | Düşük -- QC gelmeden önce yükselt |
| Sinsemilla çarpışması | Gerçek zamanlı | Yeni Merkle yolları sahteleyebilir | Düşük -- ispat sahteciliği kapsamında |
| Bağlama imza sahteciliği | Gerçek zamanlı | Yeni bakiye ispatları sahteleyebilir | Düşük -- QC gelmeden önce yükselt |

### Tam Olarak Ne Açığa Çıkar?

**Not şifreleme kırılırsa** (birincil HNDL tehdidi):

Saldırı zincirden değil, bir ödeme adresinden başlar. Bir adres `(d, pk_d)` biçimindedir; burada `pk_d = [ivk] * g_d` ve `g_d = DiversifyHash(d)`. Bir hesabın tek bir adresine sahip kuantum saldırgan, bu denklemi Shor algoritmasıyla gelen görüntüleme anahtarı `ivk` için çözer. `ivk` ile sahibin cüzdanının yaptığını yapar: depolanan her not için `[ivk] * epk` değerini hesaplar, simetrik anahtarı türetir ve `enc_ciphertext`'i çözmeyi dener. O hesabın **herhangi bir** adresine gönderilen her not açılır, çünkü bir hesabın tüm çeşitlendirilmiş adresleri tek bir `ivk`'yi paylaşır. Bu, tam not düz metnini ortaya çıkarır:

| Alan | Boyut | Ne ortaya çıkarır |
|-------|------|----------------|
| version | 1 byte | Protokol sürümü (hassas değil) |
| diversifier | 11 bytes | Hesabın adreslerinden hangisine ödeme yapıldığı |
| value | 8 bytes | Kesin işlem tutarı |
| rseed | 32 bytes | Notun rastgeleliği (`esk`, `rcm`, `psi`) |
| memo | 36 bytes (DashMemo) | Uygulama verileri, potansiyel olarak tanımlayıcı |

Alıcının hesabına ait bir adres olmadan depolanan kayıt saldırgana çözülecek hiçbir şey vermez: `epk = [esk] * g_d` iki bilinmeyenlidir, çünkü ne `g_d` ne de `pk_d` depolanır ve not taahhüdü ikisini de gizler.

Bu nedenle açığa çıkma hesap başınadır ve hesabın adreslerinden birini kimin bildiğine bağlıdır:

- **Yayımlanmış bir adres**, örneğin herkese açık bir profilin korumalı adresi. Bu hesaba karşı saldırıyı herkes yürütebilir.
- **Bir karşı tarafa verilmiş bir adres**: bir borsa, bir satıcı, bir kişi. O karşı taraf ve adresi ilettiği herkes saldırıyı yürütebilir.
- **Klasik bir anahtar anlaşması altında iletilmiş bir adres**, örneğin eliptik eğri anahtar değişimiyle şifrelenmiş bir mesajın içindeki adres. Aynı saldırgan önce o anahtar anlaşmasını kırar ve adresi okur.

Böyle bir hesap için saldırgan gelen her ödemeyi öğrenir: tutarını, memosunu ve gönderildiği adresi. Yalnızca bundan bir notun ne zaman harcandığını öğrenemez. Bir notun nullifier'ı ayrıca nullifier türetme anahtarı `nk`'ye de bağlıdır ve bu anahtar bir adresten ya da `ivk`'den kurtarılamaz. (Bir cüzdanın aynı `ivk` altındaki bir adrese gönderdiği para üstü, diğer gelen notlar gibi açığa çıkar ve onu üreten işlemi hesabın kendi işlemi olarak işaretler.)

**Değer taahhütleri geriye dönük bir tehdit değildir.**

`cv_net = [v]*V + [rcv]*R`, taze rastgele bir `rcv` ile oluşturulmuş bir Pedersen taahhüdüdür. Mükemmel şekilde gizleyicidir: her aday tutar için aynı noktayı veren bir `rcv` vardır, bu yüzden ayrık logaritmaları çözmek iki bilinmeyenli tek bir denklem verir ve saldırgana `v` hakkında hiçbir şey söylemez. Shor algoritmasının kırdığı şey taahhüdün **bağlayıcılığıdır**: saldırgan bir taahhüdü başka bir tutara açabilir; bu da yukarıda listelenen gerçek zamanlı bakiye sahteciliğidir.

**Gönderen kurtarma verileri de geriye dönük bir tehdit değildir.**

`out_ciphertext`, BLAKE2b ile gönderenin giden görüntüleme anahtarı `ovk`, değer taahhüdü, not taahhüdü ve `epk`'den türetilen bir anahtar altında şifrelenir. Hiçbir anahtar anlaşması söz konusu değildir ve `ovk`'nin kamusal bir karşılığı yoktur, bu yüzden Shor algoritmasının saldıracağı bir şey yoktur. Yalnızca `ovk`'ye sahip olan biri için açılır.

## "Şimdi Topla, Sonra Çöz" Saldırısı

Bu, en acil ve pratik kuantum tehdididir.

**Saldırı modeli:** Devlet düzeyinde bir saldırgan (veya yeterli depolama alanı olan herhangi bir taraf) bugün zincir üzerindeki tüm korumalı işlem verilerini kaydeder. Bu veriler blokzincirde herkese açık ve değiştirilemezdir. Saldırgan ayrıca ödeme adreslerini nerede görünürlerse toplar. Kriptografik olarak ilgili bir kuantum bilgisayar (CRQC) bekler, ardından adresine sahip olduğu her hesap için:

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

Hesap başına tek bir Shor çalıştırması yeterlidir. 3 ile 6 arasındaki adımlar bir cüzdanın yaptığı olağan deneme şifre çözmedir ve kuantum bilgisayar gerektirmez.

**Temel içerik:** Simetrik şifreleme (ChaCha20-Poly1305) tamamen kuantuma karşı güvenlidir. Savunmasızlık tamamen **anahtar türetim yolunda** -- simetrik anahtar ECDH paylaşılan sırrından türetilir ve ECDH Shor algoritması tarafından kırılır. Saldırgan şifrelemeyi kırmaz; anahtarı kurtarır.

**Geriye dönüklük:** Bu saldırı **tamamen geriye dönüktür**. Bir hesap için halihazırda depolanmış her not, bir CRQC mevcut olduğunda ve hesabın adreslerinden biri onu işletene bilindiğinde, yalnızca sonradan bilinir hale gelen bir adres de dahil, okunabilir hale gelir. Veriler sonradan yeniden şifrelenemez veya korunamaz. Bu nedenle veriler depolanmadan önce, sonra değil, ele alınmalıdır.

## Azaltma: Hibrit KEM (ML-KEM + ECDH)

HNDL'ye karşı savunma, simetrik şifreleme anahtarını **iki bağımsız anahtar anlaşma mekanizmasından** türetmektir, böylece yalnızca birini kırmak yetersiz kalır. Buna hibrit KEM denir.

### ML-KEM-768 (CRYSTALS-Kyber)

ML-KEM, Modül Hatalı Öğrenme (MLWE) problemine dayanan NIST standartlaştırılmış (FIPS 203, Ağustos 2024) kuantum sonrası anahtar kapsülleme mekanizmasıdır.

| Parametre | ML-KEM-512 | ML-KEM-768 | ML-KEM-1024 |
|-----------|-----------|-----------|------------|
| Açık anahtar (ek) | 800 bytes | **1,184 bytes** | 1,568 bytes |
| Şifre metni (ct) | 768 bytes | **1,088 bytes** | 1,568 bytes |
| Paylaşılan sır | 32 bytes | 32 bytes | 32 bytes |
| NIST Kategorisi | 1 (128 bit) | **3 (192 bit)** | 5 (256 bit) |

**ML-KEM-768** önerilen seçimdir -- X-Wing, Signal'in PQXDH'si ve Chrome/Firefox TLS hibrit anahtar değişiminde kullanılan parametre setidir. Kategori 3, gelecekteki kafes kriptanaliz gelişmelerine karşı rahat bir marj sağlar.

### Hibrit Şemanın Çalışması

**Mevcut akış (savunmasız):**

```text
Sender:
  esk = PRF(rseed, rho)                    // deterministic from note
  epk = [esk] * g_d                         // Pallas curve point
  shared_secret = [esk] * pk_d              // ECDH (broken by Shor's)
  K_enc = BLAKE2b("Zcash_OrchardKDF", shared_secret || epk)
  enc_ciphertext = ChaCha20(K_enc, note_plaintext)
```

**Hibrit akış (kuantuma dirençli):**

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

**Alıcı şifre çözme:**

```text
Recipient:
  ss_ecdh = [ivk] * epk                    // same ECDH (using incoming viewing key)
  ss_pq = ML-KEM-768.Decaps(dk_pq, ct_pq)  // NEW: KEM decapsulation
  K_enc = BLAKE2b("DashPlatform_HybridKDF", ss_ecdh || ss_pq || ct_pq || epk)
  note_plaintext = ChaCha20.Decrypt(K_enc, enc_ciphertext)
```

### Güvenlik Garantisi

Birleşik KEM, **herhangi bir** bileşen KEM güvenliyse IND-CCA2 güvenlidir. Bu, PRF (BLAKE2b uygun) kullanan KEM birleştiricileri için [Giacon, Heuer ve Poettering (2018)](https://eprint.iacr.org/2018/024) tarafından resmi olarak kanıtlanmıştır ve [X-Wing güvenlik kanıtı](https://eprint.iacr.org/2024/039) tarafından bağımsız olarak kanıtlanmıştır.

| Senaryo | ECDH | ML-KEM | Birleşik anahtar | Durum |
|----------|------|--------|-------------|--------|
| Klasik dünya | Güvenli | Güvenli | **Güvenli** | İkisi de sağlam |
| Kuantum ECC'yi kırar | **Kırılmış** | Güvenli | **Güvenli** | ML-KEM korur |
| Kafes gelişmeleri ML-KEM'i kırar | Güvenli | **Kırılmış** | **Güvenli** | ECDH korur (bugünkü gibi) |
| İkisi de kırılmış | Kırılmış | Kırılmış | **Kırılmış** | İki eş zamanlı atılım gerektirir |

Daha önce anlatılan saldırı için bu şu anlama gelir: bir adresten `ivk`'yi kurtarmak artık hiçbir şeyi açmaz, çünkü `K_enc` ayrıca `ss_pq` gerektirir ve o da kapsülden çıkarma anahtarını gerektirir. Bir adresi vermek veya yayımlamak, hibrit şema altında oluşturulan notların içerikleri için geriye dönük bir risk olmaktan çıkar.

Bir açık kalır ve bu, notların ne içerdiğiyle değil, ne zaman gönderildikleriyle ilgilidir. Tek bir karşı taraf için oluşturulmuş bir adres, onu ele geçiren herkesin, daha sonraki herhangi bir zamanda, etiketlerini hesaplamasına ve depolanan notlardan hangilerinin ona gönderildiğini görmesine izin verir (bkz. [Adresler, Bağlanabilirlik ve Not Tespiti](#addresses-linkability-and-note-detection)). Yayımlanmış bir adreste bu açık yoktur.

Hibrit şemadan önce depolanan notlar eskisi kadar açıkta kalır.

### Boyut Etkisi

Hibrit KEM, depolanan her nota ML-KEM-768 şifre metnini (1,088 bytes) ekler ve gönderen kurtarma için ML-KEM paylaşılan sırrı içermesi amacıyla giden şifre metnini genişletir. [Adresler, Bağlanabilirlik ve Not Tespiti](#addresses-linkability-and-note-detection) altında açıklanan 16 baytlık bir tespit etiketi kaydı tamamlar:

**Not başına depolanan kayıt:**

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

**Ölçekte depolama:**

| Not sayısı | Mevcut (312 B) | Hibrit (1,448 B) | Fark |
|-------|----------------|------------------|-------|
| 100,000 | 29.8 MB | 138 MB | +108 MB |
| 1,000,000 | 298 MB | 1.35 GB | +1.06 GB |
| 10,000,000 | 2.91 GB | 13.5 GB | +10.6 GB |

**Adres boyutu:**

```text
Current:  diversifier (11) + pk_d (32) = 43 bytes
Hybrid:   diversifier (11) + pk_d (32) + ek_pq (1,184) = 1,227 bytes
```

1,184 byte ML-KEM açık anahtarı, gönderenlerin kapsülleme yapabilmesi için adrese dahil edilmelidir. Yaklaşık 1,960 Bech32m karakter ile büyüktür ancak bir QR koduna (maksimum ~2,953 alfanümerik karakter) hâlâ sığar. Adres ayrıca yayımlanmış bir adres mi yoksa karşı taraf adresi mi olduğunu belirtir; bu da göndereninin etiketi nasıl dolduracağını belirler.

### Anahtar Yönetimi

Her ML-KEM anahtar çifti, tek bir kök üzerinden harcama anahtarından deterministik olarak türetilir. Bir hesabın birden fazla anahtar çifti vardır; nedenini sonraki bölüm açıklar.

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

`PRF^expand` 64 bayt döndürür; bu, FIPS 203 anahtar üretiminin aldığı `d || z` tohumunun tam boyutudur. `context`, tek bir karşı taraf ilişkisini adlandıran 32 bayttır. Onu uygulama seçer ve geri yüklenmiş bir cüzdanın hâlâ okuyabildiği verilerden yeniden hesaplayabileceği bir şey olmalıdır.

`T_KEM`, henüz atanmamış bir alan baytıdır. `PRF^expand`'in zaten kullanmadığı bir bayt olmalıdır. Bu bölümün önceki bir sürümü `0x09` ve `0x0A` gösteriyordu; `0x09` doludur, `rseed`'den `psi`'yi türetir.

**Yedekleme değişikliği gerekmez.** Mevcut 24 kelimelik tohum cümlesi her ML-KEM anahtarını kapsar çünkü hepsi harcama anahtarından deterministik olarak türetilir. Her `context` yeniden hesaplanabildiği sürece cüzdan kurtarma eskisi gibi çalışır.

**Görüntüleme anahtarları.** Yalnızca ödemeleri izleyen bir cihaz, gelen görüntüleme anahtarının yanında 32 baytlık `kem_root`'a ihtiyaç duyar. Cihaz hesabın kapsülden çıkarma anahtarını `kem_root`'tan yeniden oluşturur. Bir karşı taraf anahtarı için ayrıca o karşı tarafın `context`'ine ihtiyaç duyar: ya cüzdanın `context`'i hesapladığı verileri okuyabilir ya da cüzdan ona bağlamları verir. Bir `context` olmadan cihaz o karşı tarafın anahtarını veya etiketlerini türetemez ve o ödemeleri görmez.

### Adresler, Bağlanabilirlik ve Not Tespiti {#addresses-linkability-and-note-detection}

#### Sorun

Orchard bir hesaba birbirinden ayırt edilemeyen istediği sayıda adres verir. Bir adres `(d, pk_d)` biçimindedir ve `pk_d = [ivk] * g_d`: aynı sır, her diversifier `d` için farklı bir temel noktaya uygulanır. `ivk`'ye sahip olmayan hiç kimse bu tür iki adresin birbirine ait olduğunu anlayamaz ve cüzdan hepsine yapılan ödemeleri not başına tek bir deneme şifre çözme ile bulur.

ML-KEM'de böyle bir işlem yoktur. Bir kapsülden çıkarma anahtarının tek bir kapsülleme anahtarı vardır. Bir hesabın her adresi aynı `ek_pq`'yu taşısaydı, hesabın iki adresine sahip olan herkes bu 1,184 baytı karşılaştırarak onları bağlayabilirdi.

Bu sorunun boyutu:

- **Zincirde hiçbir şey görünmez.** Havuzun kayıtları adres içermez ve bir ML-KEM şifre metninin hangi anahtar için oluşturulduğunu belli etmesi beklenmez. Bu özellik (anonimlik veya anahtar gizliliği) round 3 Kyber için [Maram ve Xagawa](https://eprint.iacr.org/2022/1696) tarafından kanıtlanmıştır. Nihai FIPS 203 şeması için henüz yayımlanmış bir kanıt bilmiyoruz.
- **Onları yalnızca iki adrese sahip olanlar bağlayabilir.** Tipik durum, bir satıcı ile bir borsanın aynı müşterinin kendilerine verdiği adresleri karşılaştırmasıdır.
- **Bu yalnızca klasik saldırganlara karşı bir kayıptır.** İki adrese sahip bir kuantum saldırgan onları bugün de bağlar: birinden `ivk`'yi kurtarır ve diğerinde `pk_d' = [ivk] * g_d'` olduğunu kontrol eder.

#### Önerilen tasarım: karşı taraf başına bir anahtar, etiketle bulunur

Bir adres kendi ML-KEM anahtarını taşır ve anahtar adresin kimin için olduğuna bağlıdır.

| Adres türü | ML-KEM anahtarı | Kim tutabilir | Cüzdan notlarını nasıl bulur |
|-----------------|-----------|-----------------|--------------------------------|
| **Yayımlanmış** | Hesabın anahtarı | Herkes | Deneme şifre çözme ile |
| **Karşı taraf** | Bu karşı taraf için `context`'ten türetilen yeni bir anahtar çifti | Tek bir karşı taraf | Notun etiketiyle |

Para üstü, cüzdanın kendisine ait, hesabın anahtarı altındaki bir adrese gider ve aynı deneme şifre çözme ile bulunur.

Bir hesabın farklı bağlamlar için oluşturulmuş iki karşı taraf adresi karşılaştırılabilecek hiçbir şey paylaşmaz: `pk_d` değerleri bugün olduğu gibi bağlanamazdır ve `ek_pq` değerleri bağımsız anahtarlardır. Aynı `context` için oluşturulmuş iki adres aynı `ek_pq`'yu taşır; bu yüzden bir `context` tek bir ilişkiyi adlandırır ve asla başka bir ilişki için yeniden kullanılmaz. Adres formatı her tür için aynı 1,227 bayttır. Adres türü hangi tür olduğunu belirtir, çünkü gönderen etiketi farklı ele alır.

Bağımsız anahtarların bir bedeli vardır: hiçbir tek kapsülden çıkarma anahtarı her notu açmaz, bu yüzden cüzdan denemeden önce bir notun hangi anahtar için oluşturulduğunu bilmek zorundadır. Etiket bunun içindir.

**Etiket.** Depolanan her not açık metin olarak 16 baytlık bir etiket taşır.

```text
Counterparty address (sender and recipient both hold ek_pq):
  k_tag = BLAKE2b-256("DashPlatform_TagKey", ek_pq)
  tag_n = BLAKE2b("DashPlatform_NoteTag", k_tag || n)[0..16]     n = 0, 1, 2, ...

Published address, change, and dummy notes:
  tag   = 16 random bytes
```

Gönderen her `n`'yi bir kez kullanır ve ilerler. Her iki taraf da protokolün bir sabiti olan tek bir pencere boyutu `W` ile çalışır:

- Gönderen, depolanmış kendi notlarının en yüksek `n`'sinin `W` veya daha fazla ilerisindeki bir `n`'yi asla kullanmaz. Depolanmış bir not, `out_ciphertext`'i göndericinin giden görüntüleme anahtarı altında açıldığında göndericinindir; eşleşen bir etiket yeterli değildir, çünkü herkes bir etiketi kopyalayabilir.
- Alıcı, her karşı taraf anahtarı için, şifresi çözülen en yüksek `n`'nin `W` ilerisine kadar olan etiketleri bir arama tablosunda tutar.

Alıcı, göndericinin saydığı her notun şifresini çözer, belki daha fazlasını da, çünkü adrese sahip başka biri de ona ödeme yapabilir ve gönderen bunları saymaz. Bu yüzden alıcının şifresini çözdüğü en yüksek `n` asla göndericininkinin altında değildir; dolayısıyla dürüst bir göndericinin kullanabileceği her etiket alıcının tablosundadır, yeter ki alıcı depolanmış notları sırayla okusun (aşağıdaki kurallara bakın).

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

Tasarımın dayandığı kurallar:

- **Her not bir etiket taşır.** Etiketsiz bir not göze çarpardı. Yayımlanmış bir adrese yapılan ödeme, para üstü ve kukla notlar rastgele baytlar taşır.
- **Gönderen bir etiketi bir kez kullanır.** Aynı etikete sahip iki not ilişkili görünür. Bu, göndericiye düşen ve hiçbir şeyin zorlamadığı bir yükümlülüktür ve bir sayaç bunu her zaman sağlayamaz; durumlar aşağıda listelenmiştir.
- **Şifresi çözülmeyen bir eşleşme hiçbir şeyi değiştirmez.** Herkes gördüğü bir etiketi kendi notuna kopyalayabilir, bu yüzden pencereyi yalnızca şifresi çözülen bir not ilerletir. Tablo kullanılmış etiketleri tutar, bu yüzden birini tekrarlayan bir not yine de bulunur.
- **Pencerenin ötesindeki bir not kaçırılır.** Göndericinin sınırı ile alıcının tablosunun aynı `W`'yi kullanmasının nedeni budur.
- **Alıcı depolanmış notları depolandıkları sırayla okur.** Göndericinin sınırı yalnızca zaten depolanmış notları sayar, bu yüzden daha yüksek bir `n`'ye izin veren not, onu kullanan nottan her zaman önce depolanır. Başka bir sırayla, örneğin en yeni nottan başlayarak tarayan bir cüzdan, açamadığı notları bir pencere her ilerlediğinde yeniden denemelidir.
- **Cüzdanlar etiketleri yerel olarak eşleştirir.** Belirli etiketlere sahip notları bir sunucudan isteyen bir cüzdan, o sunucuya hangi notların kendisine ait olduğunu söyler.
- **Bir karşı taraf adresi tek bir karşı tarafa gider.** Ona sahip olan herkes etiketlerini hesaplayabilir ve böylece ona yapılan her ödemeyi tanıyabilir.
- **Bir karşı taraf adresi kuantum sonrası bir kanal üzerinden iletilir.** Onu iletim sırasında okuyan biri etiketlerini de öğrenir.
- **Etiket ve `ct_pq`, paketin imza hash'i kapsamındadır**, bugün şifre metinlerinin olduğu gibi; bu yüzden hiçbiri iletim sırasında değiştirilemez.

Tohumundan geri yüklenen bir göndericinin kullandığı `n` değerlerine dair kaydı yoktur. Adres için `tag_0, tag_1, ...` değerlerini hesaplar ve her birini depolanan notlar arasında arar, bir notu yalnızca kendisine ait olduğunda sayar. Arama, art arda `W` sayaç boyunca hiçbiri bulunmadığında sona erer: göndericinin sınırı, depolanmış iki notu arasındaki hiçbir boşluğun bu kadar uzun olamayacağı anlamına gelir. Gönderen daha sonra bulduğu en yüksek `n`'nin sabit bir pay ötesinden devam eder. Pay gereklidir, çünkü geri yüklemeden önce gönderilen bir işlem hâlâ beklemede olabilir ve etiketi henüz görünür değildir. Pay en fazla `W - 2`'dir; bu da göndericiyi sınırı içinde tutar.

Bir sayaç her tekrarı önleyemez. Aynı `n` şu durumlarda iki kez seçilir:

- bir göndericinin iki cihazı, birinin ödemesi hâlâ beklemedeyken veya diğeri tarafından henüz görülmemişken aynı karşı tarafa ödeme yaptığında;
- geri yüklenen bir göndericinin payın izin verdiğinden daha fazla bekleyen işlemi olduğunda;
- bir gönderen ikinci kez veya ikinci bir cihazda, ilk geri yüklemeden bu yana yapılmış bir ödeme hâlâ beklemedeyken geri yüklendiğinde. Arama aynı en yüksek `n`'yi bulur ve sabit pay aynı seçime götürür, bu yüzden tek bir bekleyen ödeme yeterlidir.

Tekrarlanan bir etiket bir ödemeyi kaybettirmez: alıcı her iki notu da bulur. Bir gözlemciye, kim olduklarını göstermeden, iki notun ilişkili olduğunu, yani aynı gönderen ve aynı karşı taraf olduğunu düşündürür. Bu kanıt değildir, çünkü herkes gördüğü bir etiketi kendi notuna kopyalayabilir. Alternatifler altında anlatılan nota bağlı bir etiket tekrarlanamaz.

Etiket, Boyut Etkisi altında gösterilen depolanmış kaydın 16 baytlık alanıdır.

#### Her tarafın öğrenebilecekleri

| Kim | Ne öğrenir |
|-----|----------------|
| Zincir gözlemcisi | Tek bir nottan hiçbir şey: bir etiket rastgele görünür ve şifre metni anahtarını belli etmez (yukarıdaki anonimlik kanıtına bağlı olarak). Aynı etikete sahip iki not ilişkili olduklarını düşündürür |
| Bir karşı taraf | Kendisine verilen adrese hangi notların gönderildiği: kendi ödemeleri |
| Bir karşı taraf adresini ele geçiren başka biri | O adrese hangi notların gönderildiği ve ne zaman. İçerikleri değil |
| Adreslerini karşılaştıran iki karşı taraf | Klasik olarak hiçbir şey. Bir kuantum saldırgan onları bugün olduğu gibi `ivk` üzerinden bağlar |
| Yayımlanmış adrese sahip olan herkes | Ona nasıl ödeme yapılacağı. Hangi notların ona gittiği değil |
| Herhangi bir adrese sahip bir kuantum saldırgan | `ivk`. Bu tek başına artık hiçbir notu açmaz, çünkü her anahtar ayrıca `ss_pq` gerektirir |

#### Tarama maliyeti

Bu rakamlar, sonraki bölümün adım başına tahminlerini her tasarıma uygular. Bunlar ölçüm değil, tahminler üzerinde aritmetiktir.

| Tasarım | Depolanan not başına iş | 100,000 not |
|--------|---------------------|---------------|
| Bugün | 1 ECDH | ~10 s |
| Hesap başına tek anahtar | 1 ECDH + 1 Decaps | ~14 s |
| Etiketlerle karşı taraf başına anahtar | 1 arama + 1 ECDH + 1 Decaps | ~14 s |
| Etiketsiz karşı taraf başına anahtar, 50 karşı taraf | 1 ECDH + 50 Decaps | ~3.5 min |
| Etiketsiz karşı taraf başına hesap, 50 karşı taraf | 50 ECDH + 50 Decaps | ~12 min |

Etiketlerle karşı taraf sayısı maliyete girmez. Satır not başına bir kapsülden çıkarma sayar. Bilinen bir etiketi kopyalayan ve şifresi çözülmeyen bir not bir tane daha, yaklaşık 40 us, maliyet getirir, çünkü cüzdan bu durumda hesabın anahtarını da dener; ECDH tekrarlanmaz. Bunu yapan her seferinde bir not için ödeme yapar.

#### Değerlendirilen alternatifler

- **Hesap başına tek anahtar.** En basit tasarım ve bu bölümün ilk önerdiği. İki adrese sahip olanlar onları bağlayabilir. Bu, bir hesabın her adresinin zaten tek bir sahibe ait olduğunun bilindiği durumlarda kabul edilebilir.
- **Karşı taraf başına bir hesap.** Hiçbir şey paylaşılmaz, `ivk` bile, bu yüzden adresler bir kuantum saldırgana karşı da bağlanamaz kalır. Anahtar malzemesini katlar, etiketler veya hesap başına bir deneme şifre çözme gerektirir ve iki karşı taraftan alınan notları kullanan bir ödeme tek bir pakette iki harcama anahtarı gerektirir.
- **Sayaca değil nota bağlı bir etiket.**
  `tag = BLAKE2b("DashPlatform_NoteTag", k_tag || rho)[0..16]`; burada notun yanında depolanan, notun kendi `rho`'su kullanılır. Bir `rho`, notun eyleminin açığa çıkardığı nullifier'dır, bu yüzden havuz, yalnızca çıktı içeren paketlerin kukla harcamaları dahil her eylemin nullifier'ını kaydettiği sürece tekrarlanmaz (Dash Platform bunu protokol sürümü 14'ten itibaren yapar). Gönderen bu durumda sayaç tutmaz, bir etiket iki kez oluşamaz ve başka bir nota kopyalanan bir etiket hiçbir şeyle eşleşmez. Bedeli, alıcının artık bir etiketi tabloda arayamamasıdır:
  depolanan her not için karşı taraf anahtarı başına bir hash hesaplar. Sonraki bölümün varsaydığı BLAKE2b başına ~0.5 us ile bu, 50 karşı taraf için not başına ~25 us ve 1,000 için ~500 us eder; deneme şifre çözme için ise ~141 us. Sayaç, taramayı karşı taraf sayısından bağımsız tutar; nota bağlı etiket göndericiyi durumsuz tutar ve tekrarları önler.
- **Tek bir kapsülden çıkarma anahtarı için birden fazla kapsülleme anahtarı.** Bu gerçek çeşitlendirme olurdu. Standartlaştırıldığı haliyle ML-KEM bunu sunmaz ve yayımlanmış bir yapı bulamadık, bu yüzden tasarım böyle bir yapıya dayanmaz.

Zcash'in Tachyon tasarımı aynı yönü izler: bir adres, bir ödeme anahtarı ile her gönderen için yeni üretilen bir ML-KEM kapsülleme anahtarından oluşur ve notlar etiketlerle bulunur (bkz. [Tachyon yazısı](https://github.com/tachyon-zcash/tachyon/pull/129)).

#### Örnek: DashPay

Bir DashPay kişi isteği, isteğin benzersiz anahtarından türetilmiş ve yalnızca o kişi için tasarlanmış bir korumalı adresi zaten taşır. Aynı benzersiz anahtarın bir hash'i `context` olarak kullanılabilir ve istek, karşı taraf adresini ML-KEM anahtarıyla birlikte taşır. Bu durumda isteğin kendi şifrelemesi kuantum sonrası olmalıdır; DIP-15'in secp256k1 anahtar değişimi öyle değildir. Herkese açık bir profilin korumalı adresi yayımlanmış bir adrestir.

#### Açık sorular

- Yukarıda belirtildiği gibi, FIPS 203 altında ML-KEM şifre metinlerinin anonimliği.
- Etiketin bir sayacı mı izlediği yoksa nota mı bağlı olduğu. Sayaçla: birden fazla cihazı olan bir göndericinin aynı `n`'yi iki kez kullanmaktan nasıl kaçındığı.
- Etiket boyutu, pencere boyutu `W` ve geri yüklemeden sonraki pay.
- Yalnızca izleme yapan bir cihaza ne verildiği: `kem_root` ve bağlamlar mı, yoksa yalnızca bazı anahtarların tohumları mı.
- Alan ayırıcıları.

Bunların hiçbiri henüz bir kriptograf tarafından incelenmedi.

### Deneme Şifre Çözme Performansı

| Adım | Mevcut | Hibrit | Fark |
|------|---------|--------|-------|
| Pallas ECDH | ~100 us | ~100 us | -- |
| ML-KEM-768 Decaps | -- | ~40 us | +40 us |
| BLAKE2b KDF | ~0.5 us | ~1 us | -- |
| ChaCha20 (52 bytes) | ~0.1 us | ~0.1 us | -- |
| **Not başına toplam** | **~101 us** | **~141 us** | **+%40 ek yük** |

100,000 not tarama: ~10.1 sn -> ~14.1 sn. Ek yük anlamlıdır ancak engelleyici değildir. ML-KEM kapsülden çıkarma, (eliptik eğri işlemlerinin aksine) yığınlama avantajı olmadan sabit zamanlıdır, bu nedenle doğrusal olarak ölçeklenir.

### ZK Devreleri Üzerindeki Etkisi

**Yok.** Hibrit KEM tamamen taşıma/şifreleme katmanındadır. Halo 2 devresi not varlığını, nullifier doğruluğunu ve değer dengesini kanıtlar -- şifreleme hakkında hiçbir şey kanıtlamaz. İspat anahtarları, doğrulama anahtarları veya devre kısıtlamalarında değişiklik yoktur.

### Sektörle Karşılaştırma

| Sistem | Yaklaşım | Durum |
|--------|----------|--------|
| **Signal** (PQXDH) | X25519 + ML-KEM-768, tüm kullanıcılar için zorunlu | **Yayınlanmış** (2023) |
| **Chrome/Firefox TLS** | X25519 + ML-KEM-768 hibrit anahtar değişimi | **Yayınlanmış** (2024) |
| **X-Wing** (IETF taslağı) | X25519 + ML-KEM-768, amaca yönelik birleştirici | Taslak standart |
| **Zcash** | [ZIP 2005](https://zips.z.cash/zip-2005): yeni bir havuzda fonların kuantum kurtarılabilirliği; not içeriklerini korumaz. Tachyon: her gönderen için bir adres, her birinin kendi ML-KEM anahtarı var | ZIP 2005 nihai; Tachyon tasarım aşamasında |
| **Dash Platform** | Pallas ECDH + ML-KEM-768 (önerilmiş) | Tasarım aşaması |

## Ne Zaman Yayınlanmalı

### Zaman Çizelgesi Sorusu

- **Mevcut durum (2026):** Hiçbir kuantum bilgisayar 255 bit ECC'yi kıramaz. Gösterilmiş en büyük kuantum çarpanlarına ayırma: ~50 bit. Fark: büyüklük sıraları.
- **Yakın vadeli (2030-2035):** IBM, Google, Quantinuum'dan donanım yol haritaları milyonlarca kübiti hedefliyor. ML-KEM uygulamaları ve parametre setleri olgunlaşmış olacak.
- **Orta vadeli (2035-2050):** Çoğu tahmin CRQC varışını bu pencereye koyar. Bugün toplanan HNDL verileri risk altındadır.
- **Uzun vadeli (2050+):** Kriptograflar arasındaki uzlaşma: büyük ölçekli kuantum bilgisayarlar "eğer" değil "ne zaman" meselesidir.

### Önerilen Strateji

**1. Şimdi yükseltilebilirlik için tasarlayın.** Depolanan kayıt formatı, `TransmittedNoteCiphertext` yapısı ve BulkAppendTree giriş düzeni sürümlü ve genişletilebilir olsun. Düşük maliyetlidir ve hibrit KEM şifre metnini ve tespit etiketini daha sonra ekleme seçeneğini korur.

**2. Hazır olduğunda hibrit KEM'i yayınlayın, zorunlu kılın.** İki havuz (klasik ve hibrit) sunmayın. Anonimlik setini bölmek korumalı işlemlerin amacını bozar -- daha küçük bir grupta saklanan kullanıcılar daha az özeldir, daha fazla değil. Yayınlandığında her not hibrit şemayı kullanır ve bir etiket taşır.

**3. 2028-2030 penceresini hedefleyin.** Bu, herhangi bir gerçekçi kuantum tehditten çok önce ancak ML-KEM uygulamaları ve parametre boyutları stabilize olduktan sonradır. Ayrıca Zcash ve Signal'in yayınlama deneyiminden öğrenmeye izin verir.

**4. Tetikleyici olayları izleyin:**
- NIST veya NSA'nın kuantum sonrası göç son tarihleri dayatması
- Kuantum donanımında önemli ilerlemeler (hata düzeltme ile >100,000 fiziksel kübit)
- Kafes problemlerine karşı kriptanalitik ilerlemeler (ML-KEM seçimini etkiler)

### Acil Eylem Gerektirmeyen Şey

| Bileşen | Neden bekleyebilir |
|-----------|----------------|
| Harcama yetkilendirme imzaları | Sahtecilik gerçek zamanlıdır, geriye dönük değildir. CRQC gelmeden ML-DSA/SLH-DSA'ya yükselt. |
| Halo 2 ispat sistemi | İspat sahteciliği gerçek zamanlıdır. Gerektiğinde STARK tabanlı sisteme geç. |
| Sinsemilla çarpışma direnci | Yalnızca yeni saldırılar için yararlı, geriye dönük değil. İspat sistemi göçü kapsamında. |
| Değer taahhütleri | Gizleyicilikleri hiçbir zorluk varsayımına dayanmaz, bu yüzden tutarlar gizli kalır. Yalnızca bağlayıcılık kırılır ve bu gerçek zamanlıdır. İspat sistemi göçü kapsamında. |
| GroveDB Merk/MMR/Blake3 altyapısı | **Mevcut kriptografik varsayımlar altında zaten kuantum güvenli.** Bilinen saldırılara dayalı olarak herhangi bir eylem gerekli değildir. |

## Kuantum Sonrası Alternatifler Referansı

### Şifreleme İçin (ECDH yerine)

| Şema | Tür | Açık anahtar | Şifre metni | NIST Kategorisi | Notlar |
|--------|------|-----------|-----------|---------------|-------|
| ML-KEM-768 | Lattice (MLWE) | 1,184 B | 1,088 B | 3 (192 bit) | FIPS 203, sektör standardı |
| ML-KEM-512 | Lattice (MLWE) | 800 B | 768 B | 1 (128 bit) | Daha küçük, düşük marj |
| ML-KEM-1024 | Lattice (MLWE) | 1,568 B | 1,568 B | 5 (256 bit) | Hibrit için aşırı |

### İmzalar İçin (RedPallas/Schnorr yerine)

| Şema | Tür | Açık anahtar | İmza | NIST Kategorisi | Notlar |
|--------|------|-----------|----------|---------------|-------|
| ML-DSA-65 (Dilithium) | Lattice | 1,952 B | 3,293 B | 3 | FIPS 204, hızlı |
| SLH-DSA (SPHINCS+) | Hash tabanlı | 32-64 B | 7,856-49,856 B | 1-5 | FIPS 205, muhafazakâr |
| XMSS/LMS | Hash tabanlı (durumlu) | 60 B | 2,500 B | değişken | Durumlu -- yeniden kullanım = kırılma |

### ZK İspatlar İçin (Halo 2 yerine)

| Sistem | Varsayım | İspat boyutu | Kuantum sonrası | Notlar |
|--------|-----------|-----------|-------------|-------|
| STARKs | Hash fonksiyonları (çarpışma direnci) | ~100-400 KB | **Evet** | StarkNet tarafından kullanılır |
| Plonky3 | FRI (hash tabanlı polinom taahhüt) | ~50-200 KB | **Evet** | Aktif geliştirme |
| Halo 2 (mevcut) | Pasta eğrileri üzerinde ECDLP | ~5 KB | **Hayır** | Mevcut Orchard sistemi |
| Lattice SNARKs | MLWE | Araştırma | **Evet** | Üretime hazır değil |

### Rust Crate Ekosistemi

| Crate | Kaynak | FIPS 203 | Doğrulanmış | Notlar |
|-------|--------|----------|----------|-------|
| `libcrux-ml-kem` | Cryspen | Evet | Resmi olarak doğrulanmış (hax/F*) | En yüksek güvence |
| `ml-kem` | RustCrypto | Evet | Sabit zamanlı, denetlenmemiş | Ekosistem uyumluluğu |
| `fips203` | integritychain | Evet | Sabit zamanlı | Saf Rust, no_std |

## Özet

```text
┌─────────────────────────────────────────────────────────────────────┐
│  GROVEDB + ORCHARD İÇİN KUANTUM TEHDİT ÖZETİ                        │
│                                                                     │
│  MEVCUT VARSAYIMLAR ALTINDA GÜVENLİ (hash tabanlı):                 │
│    ✓ Blake3 Merk ağaçları, MMR, BulkAppendTree                      │
│    ✓ BLAKE2b KDF, PRF^expand                                        │
│    ✓ ChaCha20-Poly1305 simetrik şifreleme                           │
│    ✓ Tüm GroveDB kanıt doğrulama zincirleri                         │
│                                                                     │
│  VERİ DEPOLANMADAN ÖNCE DÜZELT (geriye dönük HNDL):                 │
│    ✗ Not şifreleme (ECDH anahtar anlaşması) → Hibrit KEM            │
│      açıkta: adresi bilinen her hesap                               │
│      açıkta değil: değer taahhütleri, out_ciphertext                │
│                                                                     │
│  KUANTUM BİLGİSAYARLAR GELMEDEN ÖNCE DÜZELT                         │
│  (yalnızca gerçek zamanlı):                                         │
│    ~ Harcama yetkilendirmesi → ML-DSA / SLH-DSA                     │
│    ~ ZK kanıtları → STARKs / Plonky3                                │
│    ~ Sinsemilla → hash tabanlı Merkle ağacı                         │
│    ~ Değer taahhüdü bağlayıcılığı → ispat sistemiyle birlikte       │
│                                                                     │
│  ÖNERİLEN ZAMAN ÇİZELGESİ:                                          │
│    2026-2028: Yükseltilebilirlik için tasarla, formatları versionla │
│    2028-2030: Not şifreleme için zorunlu hibrit KEM yayınla         │
│               karşı taraf başına ML-KEM anahtarı ve etiketlerle     │
│    2035+: Gerekirse imza ve ispat sistemini taşı                    │
└─────────────────────────────────────────────────────────────────────┘
```

---
