# Criptografía Cuántica — Análisis de Amenazas Post-Cuánticas

Este capítulo analiza cómo las computadoras cuánticas afectarían las primitivas
criptográficas utilizadas en GroveDB y los protocolos de transacciones blindadas
construidos sobre él (Orchard, Dash Platform). Cubre qué componentes son vulnerables,
cuáles son seguros, qué significa "cosechar ahora, descifrar después" para los datos
almacenados, y qué estrategias de mitigación existen, incluidos los diseños de KEM
híbrido.

## Dos Algoritmos Cuánticos Relevantes

Solo dos algoritmos cuánticos son relevantes para la criptografía en la práctica:

**El algoritmo de Shor** resuelve el problema del logaritmo discreto (y la
factorización de enteros) en tiempo polinomial. Para una curva elíptica de 255 bits
como Pallas, esto requiere aproximadamente 510 qubits lógicos, pero con la
sobrecarga de corrección de errores, el requisito real es aproximadamente 4 millones
de qubits físicos. El algoritmo de Shor **rompe completamente** toda la criptografía
de curvas elípticas independientemente del tamaño de la clave.

**El algoritmo de Grover** proporciona una aceleración cuadrática para la búsqueda
por fuerza bruta. Una clave simétrica de 256 bits efectivamente se convierte en
128 bits. Sin embargo, la profundidad del circuito para el algoritmo de Grover en
un espacio de claves de 128 bits sigue siendo 2^64 operaciones cuánticas — muchos
criptógrafos creen que esto nunca será práctico en hardware real debido a los límites
de decoherencia. El algoritmo de Grover reduce los márgenes de seguridad pero no
rompe la criptografía simétrica bien parametrizada.

| Algoritmo | Objetivos | Aceleración | Impacto práctico |
|-----------|-----------|-------------|------------------|
| **Shor** | Logaritmo discreto ECC, factorización RSA | Tiempo polinomial (aceleración exponencial sobre clásico) | **Ruptura total** de ECC |
| **Grover** | Búsqueda de claves simétricas, preimagen de hash | Cuadrática (reduce bits de clave a la mitad) | 256-bit → 128-bit (aún seguro) |

## Primitivas Criptográficas de GroveDB

GroveDB y el protocolo blindado basado en Orchard utilizan una combinación de
primitivas de curvas elípticas y primitivas simétricas/basadas en hash. La tabla
siguiente clasifica cada primitiva según su vulnerabilidad cuántica:

### Vulnerable a Computación Cuántica (algoritmo de Shor — 0 bits post-cuánticos)

| Primitiva | Dónde se usa | Qué se rompe |
|-----------|-------------|-------------|
| **Pallas ECDLP** | Compromisos de notas (cmx), claves efímeras (epk/esk), claves de visualización (ivk), claves de pago (pk_d), derivación de anuladores | Recuperar cualquier clave privada de su contraparte pública |
| **Acuerdo de claves ECDH** (Pallas) | Derivación de claves de cifrado simétricas para textos cifrados de notas | Recuperar la clave de visualización entrante a partir de una dirección conocida → descifrar cada nota enviada a esa cuenta |
| **Hash Sinsemilla** | Rutas Merkle del CommitmentTree, hashing dentro del circuito | La resistencia a colisiones depende de ECDLP; se degrada cuando Pallas se rompe |
| **Halo 2 IPA** | Sistema de pruebas ZK (compromiso polinomial sobre curvas Pasta) | Falsificar pruebas para declaraciones falsas (falsificación, gastos no autorizados) |
| **Compromisos de Pedersen** | Compromisos de valor (cv_net) que ocultan montos de transacciones | Abrir un compromiso a un valor distinto (falsificar pruebas de balance). Los montos siguen ocultos: el compromiso es perfectamente ocultante |

### Seguro ante Computación Cuántica (algoritmo de Grover — 128+ bits post-cuánticos)

| Primitiva | Dónde se usa | Seguridad post-cuántica |
|-----------|-------------|------------------------|
| **Blake3** | Hashes de nodos de árboles Merk, nodos MMR, raíces de estado de BulkAppendTree, prefijos de rutas de subárboles | 128-bit preimagen, 128-bit segunda preimagen |
| **BLAKE2b-256** | KDF para derivación de claves simétricas, clave de cifrado saliente, PRF^expand | 128-bit preimagen |
| **ChaCha20-Poly1305** | Cifra enc_ciphertext y out_ciphertext (claves de 256 bits) | 128-bit búsqueda de clave (seguro, pero la ruta de derivación de clave a través de ECDH no lo es) |
| **PRF^expand** (BLAKE2b-512) | Deriva esk, rcm, psi de rseed | 128-bit seguridad PRF |

### Infraestructura de GroveDB: Considerada Segura ante Computación Cuántica bajo las Suposiciones Actuales

Todas las estructuras de datos propias de GroveDB dependen exclusivamente de hashing
Blake3, que se considera resistente al cuántico bajo las suposiciones criptográficas
actuales:

- **Árboles AVL Merk** — hashes de nodos, combined_value_hash, propagación de hash hijo
- **Árboles MMR** — hashes de nodos internos, cálculo de picos, derivación de raíz
- **BulkAppendTree** — cadenas de hash de buffer, raíces Merkle densas, MMR de épocas
- **Raíz de estado del CommitmentTree** — `blake3("ct_state" || sinsemilla_root || bulk_state_root)`
- **Prefijos de rutas de subárboles** — hashing Blake3 de segmentos de ruta
- **Pruebas V1** — cadenas de autenticación a través de la jerarquía Merk

**No se necesitan cambios basándose en los ataques conocidos.** Las pruebas de árboles
Merk de GroveDB, las verificaciones de consistencia de MMR, las raíces de épocas de
BulkAppendTree y todas las cadenas de autenticación de pruebas V1 se consideran seguras
contra computadoras cuánticas. La infraestructura basada en hash es la parte más sólida
del sistema post-cuántico, aunque las evaluaciones podrían evolucionar con nuevas
técnicas criptoanalíticas.

## Amenazas Retroactivas vs. en Tiempo Real

Esta distinción es crítica para priorizar qué arreglar y cuándo.

**Las amenazas retroactivas** comprometen datos que ya están almacenados. Un adversario
registra datos hoy y los descifra cuando las computadoras cuánticas estén disponibles.
Estas amenazas **no pueden mitigarse después del hecho** — una vez que los datos están
en la cadena de bloques, no pueden re-cifrarse ni retirarse.

**Las amenazas en tiempo real** solo afectan transacciones creadas en el futuro. Un
adversario con una computadora cuántica podría falsificar firmas o pruebas, pero solo
para nuevas transacciones. Las transacciones antiguas ya fueron validadas y confirmadas
por la red.

| Amenaza | Tipo | Qué se expone | Urgencia |
|---------|------|--------------|----------|
| **Descifrado de notas** (enc_ciphertext) | **Retroactiva** | Cada nota enviada a una cuenta de la que el adversario conoce alguna dirección: qué dirección, monto, memo, rseed | **Alta** — almacenado permanentemente |
| Compromisos de valor (cv_net) | No retroactiva | Nada. El compromiso es perfectamente ocultante, así que los montos siguen ocultos; solo se rompe su vinculación (ver falsificación de firma de vinculación) | Ninguna |
| Datos de recuperación del remitente (out_ciphertext) | No retroactiva | Nada mientras la clave de visualización saliente siga siendo secreta: su clave es un PRF BLAKE2b de `ovk`, no un acuerdo de claves | Ninguna |
| Falsificación de autorización de gasto | En tiempo real | Podría falsificar nuevas firmas de gasto | Baja — actualizar antes de que llegue la CC |
| Falsificación de pruebas Halo 2 | En tiempo real | Podría falsificar nuevas pruebas (falsificación) | Baja — actualizar antes de que llegue la CC |
| Colisión de Sinsemilla | En tiempo real | Podría falsificar nuevas rutas Merkle | Baja — subsumida por la falsificación de pruebas |
| Falsificación de firma de vinculación | En tiempo real | Podría falsificar nuevas pruebas de balance | Baja — actualizar antes de que llegue la CC |

### Qué se Revela Exactamente?

**Si se rompe el cifrado de notas** (la amenaza HNDL principal):

El ataque parte de una dirección de pago, no de la cadena. Una dirección es
`(d, pk_d)` con `pk_d = [ivk] * g_d` y `g_d = DiversifyHash(d)`. Un adversario
cuántico que posee una dirección de una cuenta resuelve esa ecuación para obtener
la clave de visualización entrante `ivk` con el algoritmo de Shor. Con `ivk` hace lo
mismo que la billetera del propietario: para cada nota almacenada calcula
`[ivk] * epk`, deriva la clave simétrica e intenta descifrar `enc_ciphertext`. Se
abre cada nota enviada a **cualquier** dirección de esa cuenta, porque todas las
direcciones diversificadas de una cuenta comparten un mismo `ivk`. Esto revela el
texto plano completo de la nota:

| Campo | Tamaño | Qué revela |
|-------|--------|-----------|
| version | 1 byte | Versión del protocolo (no sensible) |
| diversifier | 11 bytes | Cuál de las direcciones de la cuenta recibió el pago |
| value | 8 bytes | Monto exacto de la transacción |
| rseed | 32 bytes | La aleatoriedad de la nota (`esk`, `rcm`, `psi`) |
| memo | 36 bytes (DashMemo) | Datos de la aplicación, potencialmente identificadores |

Sin una dirección de la cuenta del destinatario, el registro almacenado no le da al
adversario nada que resolver: `epk = [esk] * g_d` tiene dos incógnitas, porque ni
`g_d` ni `pk_d` se almacenan, y el compromiso de nota oculta ambos.

Por lo tanto, la exposición es por cuenta, y depende de quién conoce una de las
direcciones de la cuenta:

- **Una dirección publicada**, como la dirección blindada de un perfil público.
  Cualquiera puede ejecutar el ataque contra esa cuenta.
- **Una dirección entregada a una contraparte**: un exchange, un comercio, un
  contacto. Esa contraparte, y cualquiera a quien le haya pasado la dirección,
  puede ejecutarlo.
- **Una dirección que viajó bajo un acuerdo de claves clásico**, como una dirección
  dentro de un mensaje cifrado con un intercambio de claves de curva elíptica. El
  mismo adversario rompe primero ese acuerdo de claves y lee la dirección.

Para una cuenta así, el adversario conoce cada pago entrante: su monto, su memo y la
dirección a la que se envió. Con esto solo no sabe cuándo se gasta una nota. El
anulador de una nota también depende de la clave de derivación de anuladores `nk`,
que no puede recuperarse a partir de una dirección ni de `ivk`. (El cambio que una
billetera se envía a una dirección bajo el mismo `ivk` queda expuesto como cualquier
otra nota entrante, y marca la transacción que lo produjo como propia de la cuenta.)

**Los compromisos de valor no son una amenaza retroactiva.**

`cv_net = [v]*V + [rcv]*R` es un compromiso de Pedersen con un `rcv` aleatorio nuevo.
Es perfectamente ocultante: para cada monto candidato existe un `rcv` que da el mismo
punto, así que resolver logaritmos discretos produce una ecuación con dos incógnitas
y no le dice al adversario nada sobre `v`. Lo que rompe el algoritmo de Shor es la
**vinculación** del compromiso: el adversario puede abrir un compromiso a otro monto,
que es la falsificación de balance en tiempo real indicada arriba.

**Los datos de recuperación del remitente tampoco son una amenaza retroactiva.**

`out_ciphertext` se cifra con una clave derivada con BLAKE2b a partir de la clave de
visualización saliente del remitente `ovk`, el compromiso de valor, el compromiso de
nota y `epk`. No interviene ningún acuerdo de claves, y `ovk` no tiene contraparte
pública, así que el algoritmo de Shor no tiene nada que atacar. Solo se abre para
quien posee `ovk`.

## El Ataque "Cosechar Ahora, Descifrar Después"

Esta es la amenaza cuántica más urgente y práctica.

**Modelo de ataque:** Un adversario a nivel estatal (o cualquier parte con
almacenamiento suficiente) registra todos los datos de transacciones blindadas
en cadena hoy. Estos datos están disponibles públicamente en la blockchain y son
inmutables. El adversario también recopila direcciones de pago dondequiera que
aparezcan. Espera una computadora cuántica criptográficamente relevante (CRQC) y
entonces, para cada cuenta de la que posee una dirección:

```text
Paso 1: Tomar una dirección de pago de la cuenta, (d, pk_d): publicada, recibida
        como contraparte, o leída de un mensaje cifrado clásicamente.

Paso 2: Resolver ECDLP en Pallas vía algoritmo de Shor:
        pk_d = [ivk] * g_d,  g_d = DiversifyHash(d)  →  recuperar ivk

Paso 3: Leer cada registro almacenado del BulkAppendTree del CommitmentTree:
        cmx (32) || rho (32) || cv_net (32) || epk (32) || enc_ciphertext (104) || out_ciphertext (80)

Paso 4: Calcular el secreto compartido como lo haría la billetera del destinatario:
        shared_secret = [ivk] * epk

Paso 5: Derivar clave simétrica (BLAKE2b es seguro cuánticamente, pero la entrada está comprometida):
        K_enc = BLAKE2b-256("Zcash_OrchardKDF", shared_secret || epk)

Paso 6: Intentar descifrar enc_ciphertext usando ChaCha20-Poly1305. Se abre para
        cada nota enviada a cualquier dirección de la cuenta:
        → version || diversifier || value || rseed || memo
```

Basta una ejecución de Shor por cuenta. Los pasos 3 a 6 son el descifrado por prueba
ordinario que realiza una billetera, y no necesitan una computadora cuántica.

**Hallazgo clave:** El cifrado simétrico (ChaCha20-Poly1305) es perfectamente
seguro ante computación cuántica. La vulnerabilidad está enteramente en la **ruta
de derivación de la clave** — la clave simétrica se deriva de un secreto compartido
ECDH, y ECDH es roto por el algoritmo de Shor. El atacante no rompe el cifrado;
recupera la clave.

**Retroactividad:** Este ataque es **completamente retroactivo**. Cada nota ya
almacenada para una cuenta se vuelve legible una vez que existe una CRQC y su
operador conoce una de las direcciones de la cuenta, incluida una dirección que solo
llegue a conocerse más tarde. Los datos no pueden re-cifrarse ni protegerse después
del hecho. Por eso debe abordarse antes de que los datos sean almacenados, no
después.

## Mitigación: KEM Híbrido (ML-KEM + ECDH)

La defensa contra HNDL es derivar la clave de cifrado simétrica de
**dos mecanismos independientes de acuerdo de claves**, de manera que romper solo
uno sea insuficiente. Esto se llama KEM híbrido.

### ML-KEM-768 (CRYSTALS-Kyber)

ML-KEM es el mecanismo de encapsulación de claves post-cuántico estandarizado por
NIST (FIPS 203, agosto 2024) basado en el problema Module Learning With Errors (MLWE).

| Parámetro | ML-KEM-512 | ML-KEM-768 | ML-KEM-1024 |
|-----------|-----------|-----------|------------|
| Clave pública (ek) | 800 bytes | **1,184 bytes** | 1,568 bytes |
| Texto cifrado (ct) | 768 bytes | **1,088 bytes** | 1,568 bytes |
| Secreto compartido | 32 bytes | 32 bytes | 32 bytes |
| Categoría NIST | 1 (128-bit) | **3 (192-bit)** | 5 (256-bit) |

**ML-KEM-768** es la opción recomendada — es el conjunto de parámetros utilizado por
X-Wing, PQXDH de Signal y el intercambio de claves híbrido TLS de Chrome/Firefox.
La Categoría 3 proporciona un margen cómodo contra futuros avances en criptoanálisis
de redes.

### Cómo Funciona el Esquema Híbrido

**Flujo actual (vulnerable):**

```text
Remitente:
  esk = PRF(rseed, rho)                    // determinístico desde la nota
  epk = [esk] * g_d                         // punto de curva Pallas
  shared_secret = [esk] * pk_d              // ECDH (roto por Shor)
  K_enc = BLAKE2b("Zcash_OrchardKDF", shared_secret || epk)
  enc_ciphertext = ChaCha20(K_enc, note_plaintext)
```

**Flujo híbrido (resistente a computación cuántica):**

```text
Remitente:
  esk = PRF(rseed, rho)                    // sin cambios
  epk = [esk] * g_d                         // sin cambios
  ss_ecdh = [esk] * pk_d                    // mismo ECDH

  (ct_pq, ss_pq) = ML-KEM-768.Encaps(ek_pq)  // NUEVO: KEM basado en redes
                                                // ek_pq de la dirección del destinatario

  K_enc = BLAKE2b(                          // MODIFICADO: combina ambos secretos
      "DashPlatform_HybridKDF",
      ss_ecdh || ss_pq || ct_pq || epk
  )

  enc_ciphertext = ChaCha20(K_enc, note_plaintext)  // sin cambios
```

**Descifrado del destinatario:**

```text
Destinatario:
  ss_ecdh = [ivk] * epk                    // mismo ECDH (usando clave de visualización entrante)
  ss_pq = ML-KEM-768.Decaps(dk_pq, ct_pq)  // NUEVO: desencapsulación KEM
  K_enc = BLAKE2b("DashPlatform_HybridKDF", ss_ecdh || ss_pq || ct_pq || epk)
  note_plaintext = ChaCha20.Decrypt(K_enc, enc_ciphertext)
```

### Garantía de Seguridad

El KEM combinado es seguro IND-CCA2 si **cualquiera** de los KEM componentes es
seguro. Esto está formalmente demostrado por [Giacon, Heuer y Poettering (2018)](https://eprint.iacr.org/2018/024)
para combinadores de KEM que usan un PRF (BLAKE2b califica), e independientemente por
la [prueba de seguridad de X-Wing](https://eprint.iacr.org/2024/039).

| Escenario | ECDH | ML-KEM | Clave combinada | Estado |
|-----------|------|--------|----------------|--------|
| Mundo clásico | Seguro | Seguro | **Seguro** | Ambos intactos |
| Cuántica rompe ECC | **Roto** | Seguro | **Seguro** | ML-KEM protege |
| Avances en redes rompen ML-KEM | Seguro | **Roto** | **Seguro** | ECDH protege (igual que hoy) |
| Ambos rotos | Roto | Roto | **Roto** | Requiere dos avances simultáneos |

Para el ataque descrito antes, esto significa que recuperar `ivk` a partir de una
dirección ya no abre nada: `K_enc` también necesita `ss_pq`, y eso requiere la clave
de desencapsulación. Entregar o publicar una dirección deja de ser un riesgo
retroactivo para el contenido de las notas creadas bajo el esquema híbrido.

Queda una exposición, y se refiere a cuándo se enviaron las notas, no a lo que
contienen. Una dirección creada para una sola contraparte permite a quien la obtenga,
en cualquier momento posterior, calcular sus etiquetas y ver qué notas almacenadas se
enviaron a ella (ver
[Direcciones, Vinculabilidad y Detección de Notas](#addresses-linkability-and-note-detection)).
Una dirección publicada no tiene esta exposición.

Las notas almacenadas antes del esquema híbrido siguen tan expuestas como estaban.

### Impacto en Tamaño

El KEM híbrido agrega el texto cifrado de ML-KEM-768 (1,088 bytes) a cada nota
almacenada y expande el texto cifrado saliente para incluir el secreto compartido
de ML-KEM para la recuperación del remitente. Una etiqueta de detección de 16 bytes,
explicada en
[Direcciones, Vinculabilidad y Detección de Notas](#addresses-linkability-and-note-detection),
completa el registro:

**Registro almacenado por nota:**

```text
┌──────────────────────────────────────────────────────────────────┐
│  Actual (312 bytes)          Híbrido (1,448 bytes)               │
│                                                                  │
│  cmx:             32         cmx:              32                │
│  rho:             32         rho:              32                │
│  cv_net:          32         cv_net:           32                │
│  epk:             32         epk:              32                │
│  enc_ciphertext: 104         ct_pq:         1,088  ← NUEVO       │
│  out_ciphertext:  80         tag:              16  ← NUEVO       │
│                              enc_ciphertext:  104                │
│                              out_ciphertext:  112  ← +32         │
│  ─────────────────           ──────────────────────              │
│  Total:          312         Total:          1,448  (4.6x)       │
└──────────────────────────────────────────────────────────────────┘
```

**Almacenamiento a escala:**

| Notas | Actual (312 B) | Híbrido (1,448 B) | Delta |
|-------|----------------|-------------------|-------|
| 100,000 | 29.8 MB | 138 MB | +108 MB |
| 1,000,000 | 298 MB | 1.35 GB | +1.06 GB |
| 10,000,000 | 2.91 GB | 13.5 GB | +10.6 GB |

**Tamaño de dirección:**

```text
Actual:   diversifier (11) + pk_d (32) = 43 bytes
Híbrido:  diversifier (11) + pk_d (32) + ek_pq (1,184) = 1,227 bytes
```

La clave pública de ML-KEM de 1,184 bytes debe incluirse en la dirección para que
los remitentes puedan realizar la encapsulación. Con aproximadamente 1,960 caracteres
Bech32m, es grande pero aún cabe en un código QR (máximo ~2,953 caracteres
alfanuméricos). La dirección también indica si es una dirección publicada o de
contraparte, lo que decide cómo su remitente rellena la etiqueta.

### Gestión de Claves

Cada par de claves ML-KEM se deriva determinísticamente de la clave de gasto, a
través de una única raíz. Una cuenta tiene más de un par de claves; la sección
siguiente explica por qué.

```text
SpendingKey (sk) [32 bytes]
  |
  +-> ... (toda la derivación de claves Orchard existente sin cambios)
  |
  +-> kem_root = PRF^expand(sk, [T_KEM])[0..32]
        |
        +-> clave de cuenta:       d || z = PRF^expand(kem_root, [0x00])
        +-> clave de contraparte:  d || z = PRF^expand(kem_root, [0x01] || context)
              |
              +-> (ek_pq, dk_pq) = ML-KEM-768.KeyGen(d, z)
                    ek_pq: 1,184 bytes (pública, incluida en la dirección)
                    dk_pq: 2,400 bytes (privada, reconstruida desde d || z cuando se necesita)
```

`PRF^expand` devuelve 64 bytes, que es exactamente la semilla `d || z` que toma la
generación de claves de FIPS 203. `context` son 32 bytes que nombran una relación
con una contraparte. La aplicación lo elige, y debe ser algo que una billetera
restaurada pueda volver a calcular a partir de datos que todavía puede leer.

`T_KEM` es un byte de dominio que aún no está asignado. Debe ser uno que
`PRF^expand` no use ya. Una versión anterior de este capítulo mostraba `0x09` y
`0x0A`; `0x09` está ocupado, deriva `psi` a partir de `rseed`.

**No se necesitan cambios en respaldos.** La frase semilla de 24 palabras existente
cubre cada clave ML-KEM porque todas se derivan de la clave de gasto
determinísticamente. La recuperación de billetera funciona como antes, siempre que
cada `context` pueda recalcularse.

**Claves de visualización.** Un dispositivo que solo vigila pagos necesita
`kem_root`, 32 bytes, junto a la clave de visualización entrante. A partir de
`kem_root` el dispositivo reconstruye la clave de desencapsulación de la cuenta. Para
una clave de contraparte también necesita el `context` de esa contraparte: o bien
puede leer los datos a partir de los cuales la billetera calcula `context`, o bien la
billetera le entrega los contextos. Sin un `context` el dispositivo no puede derivar
la clave ni las etiquetas de esa contraparte, y no ve esos pagos.

### Direcciones, Vinculabilidad y Detección de Notas {#addresses-linkability-and-note-detection}

#### El problema

Orchard da a una cuenta cualquier número de direcciones que no se pueden distinguir
entre sí. Una dirección es `(d, pk_d)` con `pk_d = [ivk] * g_d`: el mismo secreto
aplicado a un punto base distinto para cada diversifier `d`. Nadie sin `ivk` puede
saber que dos de esas direcciones van juntas, y la billetera encuentra los pagos a
todas ellas con un solo descifrado por prueba por nota.

ML-KEM no tiene una operación así. Una clave de desencapsulación tiene una sola clave
de encapsulación. Si cada dirección de una cuenta llevara el mismo `ek_pq`,
cualquiera que tuviera dos de las direcciones de la cuenta podría vincularlas
comparando esos 1,184 bytes.

La dimensión de ese problema:

- **Nada aparece en la cadena.** Los registros del pool no contienen direcciones, y
  no se espera que un texto cifrado ML-KEM identifique la clave para la que se creó.
  Esa propiedad (anonimato, o privacidad de clave) está demostrada para Kyber de la
  ronda 3 por [Maram y Xagawa](https://eprint.iacr.org/2022/1696). Aún no conocemos
  ninguna demostración publicada para el esquema final de FIPS 203.
- **Solo quienes poseen dos direcciones pueden vincularlas.** Un comercio y un
  exchange que comparan las direcciones que les dio un mismo cliente es el caso
  típico.
- **Es una pérdida solo frente a adversarios clásicos.** Un adversario cuántico que
  posee dos direcciones ya las vincula hoy: recupera `ivk` de una y comprueba
  `pk_d' = [ivk] * g_d'` en la otra.

#### Diseño propuesto: una clave por contraparte, encontrada mediante una etiqueta

Una dirección lleva su propia clave ML-KEM, y la clave depende de para quién es la
dirección.

| Tipo de dirección | Clave ML-KEM | Quién puede poseerla | Cómo encuentra la billetera sus notas |
|-------------------|--------------|----------------------|---------------------------------------|
| **Publicada** | La clave de la cuenta | Cualquiera | Por descifrado por prueba |
| **De contraparte** | Un par de claves nuevo para esta contraparte, a partir de `context` | Una contraparte | Por la etiqueta de la nota |

El cambio va a una dirección propia de la billetera bajo la clave de la cuenta, y se
encuentra con el mismo descifrado por prueba.

Dos direcciones de contraparte de una misma cuenta, creadas para contextos distintos,
no comparten nada que pueda compararse: sus `pk_d` no son vinculables, como ocurre
hoy, y sus `ek_pq` son claves independientes. Dos direcciones creadas para el mismo
`context` llevan el mismo `ek_pq`, por eso un `context` nombra una sola relación y
nunca se reutiliza para otra. El formato de dirección es el mismo de 1,227 bytes para
todos los tipos. El tipo de dirección indica de qué clase es, porque un remitente
trata la etiqueta de forma distinta.

Las claves independientes tienen un costo: ninguna clave de desencapsulación por sí
sola abre todas las notas, así que la billetera tiene que saber para qué clave se
creó una nota antes de intentarlo. Para eso sirve la etiqueta.

**La etiqueta.** Cada nota almacenada lleva una etiqueta de 16 bytes en claro.

```text
Dirección de contraparte (remitente y destinatario poseen ek_pq):
  k_tag = BLAKE2b-256("DashPlatform_TagKey", ek_pq)
  tag_n = BLAKE2b("DashPlatform_NoteTag", k_tag || n)[0..16]     n = 0, 1, 2, ...

Dirección publicada, cambio y notas ficticias:
  tag   = 16 bytes aleatorios
```

El remitente usa cada `n` una vez y avanza. Ambos lados trabajan con un mismo
tamaño de ventana `W`, una constante del protocolo:

- El remitente nunca usa un `n` que esté `W` o más por encima del `n` más alto de
  sus propias notas almacenadas. Una nota almacenada es propia del remitente cuando
  su `out_ciphertext` se abre con la clave de visualización saliente del remitente;
  una etiqueta coincidente no basta, porque cualquiera puede copiar una etiqueta.
- El destinatario guarda, para cada clave de contraparte, las etiquetas hasta `W`
  por encima del `n` más alto que se descifró, en una tabla de búsqueda.

El destinatario descifra cada nota que el remitente cuenta, y posiblemente más, ya
que cualquier otra persona que tenga la dirección también puede pagar a ella y el
remitente no cuenta esas notas. Por tanto, el `n` más alto que el destinatario ha
descifrado nunca está por debajo del del remitente, así que cada etiqueta que un
remitente honesto puede usar está en la tabla del destinatario, siempre que el
destinatario lea las notas almacenadas en el orden en que se almacenaron (véanse las
reglas más abajo).

```text
Para cada nota almacenada:
  ss_ecdh = [ivk] * epk                   // una vez; no depende de la clave ML-KEM
  1. Buscar la etiqueta. Si hay coincidencia, la tabla indica la clave de contraparte:
       ss_pq = ML-KEM-768.Decaps(dk_pq de esa contraparte, ct_pq)
       descifrar; si tiene éxito, extender la ventana de esa contraparte.
  2. Sin coincidencia, o si eso no descifró, probar la clave de la cuenta:
       ss_pq = ML-KEM-768.Decaps(dk_pq de la cuenta, ct_pq)
       descifrar.
```

Reglas de las que depende el diseño:

- **Cada nota lleva una etiqueta.** Una nota sin ella llamaría la atención. Un pago
  a una dirección publicada, el cambio y las notas ficticias llevan bytes
  aleatorios.
- **Un remitente usa una etiqueta una sola vez.** Dos notas con la misma etiqueta
  parecen relacionadas. Es una obligación del remitente que nada hace cumplir, y un
  contador no siempre puede cumplirla; los casos se enumeran más abajo.
- **Una coincidencia que no descifra no cambia nada.** Cualquiera puede copiar una
  etiqueta que haya visto en una nota propia, así que solo una nota que se descifra
  mueve la ventana. La tabla conserva las etiquetas ya usadas, de modo que una nota
  que repite una todavía se encuentra.
- **Una nota más allá de la ventana se pierde.** Por eso el límite del remitente y
  la tabla del destinatario usan el mismo `W`.
- **El destinatario lee las notas almacenadas en el orden en que se almacenaron.**
  El límite del remitente solo cuenta notas ya almacenadas, así que la nota que
  permite un `n` más alto siempre se almacena antes que la nota que lo usa. Una
  billetera que recorre las notas en otro orden, por ejemplo las más nuevas primero,
  debe volver a probar las notas que no pudo abrir cada vez que una ventana se
  mueve.
- **Las billeteras comparan etiquetas localmente.** Una billetera que pide a un
  servidor las notas con ciertas etiquetas le dice a ese servidor qué notas son
  suyas.
- **Una dirección de contraparte va a una sola contraparte.** Quien la posea puede
  calcular sus etiquetas y así reconocer cada pago hecho a ella.
- **Una dirección de contraparte viaja por un canal post-cuántico.** Quien la lea en
  tránsito también conoce sus etiquetas.
- **La etiqueta y `ct_pq` están cubiertos por el hash de firma del bundle**, como lo
  están hoy los textos cifrados, así que ninguno puede modificarse en tránsito.

Un remitente restaurado desde su semilla no tiene registro de los `n` que usó.
Calcula `tag_0, tag_1, ...` para la dirección y busca cada una entre las notas
almacenadas, contando una nota solo cuando es propia. La búsqueda termina tras `W`
contadores seguidos sin una: el límite del remitente implica que ningún hueco entre
dos de sus notas almacenadas puede ser tan largo. Después el remitente continúa con
un margen fijo por encima del `n` más alto que encontró. El margen es necesario
porque una transacción enviada antes de la restauración puede seguir pendiente, y su
etiqueta aún no es visible. El margen es como máximo `W - 2`, lo que mantiene al
remitente dentro de su límite.

Un contador no puede descartar toda repetición. Se elige el mismo `n` dos veces
cuando:

- dos dispositivos de un mismo remitente pagan a la misma contraparte mientras el
  pago de uno sigue pendiente, o el otro aún no lo ha visto;
- un remitente restaurado tenía más transacciones pendientes de las que permite el
  margen;
- un remitente se restaura por segunda vez, o en un segundo dispositivo, mientras un
  pago hecho desde la primera restauración sigue pendiente. La búsqueda encuentra el
  mismo `n` más alto y el margen fijo lleva a la misma elección, así que basta un
  pago pendiente.

Una etiqueta repetida no hace perder un pago: el destinatario encuentra ambas notas.
A un observador le sugiere que las dos notas están relacionadas, mismo remitente y
misma contraparte, sin mostrar quiénes son. No es una prueba, porque cualquiera
puede copiar una etiqueta que haya visto en una nota propia. Una etiqueta ligada a
la nota, descrita en las alternativas, no puede repetirse.

La etiqueta es el campo de 16 bytes del registro almacenado que se muestra en
Impacto en Tamaño.

#### Qué puede saber cada parte

| Quién | Qué sabe |
|-------|----------|
| Observador de la cadena | Nada a partir de una sola nota: una etiqueta parece aleatoria, y el texto cifrado no identifica su clave (sujeto a la demostración de anonimato mencionada arriba). Dos notas con la misma etiqueta sugieren que están relacionadas |
| Una contraparte | Qué notas se enviaron a la dirección que recibió: sus propios pagos |
| Otra persona que obtiene una dirección de contraparte | Qué notas se enviaron a esa dirección, y cuándo. No su contenido |
| Dos contrapartes que comparan sus direcciones | Nada, clásicamente. Un adversario cuántico las vincula mediante `ivk`, como hace hoy |
| Cualquiera que posea la dirección publicada | Cómo pagarle. No qué notas fueron a ella |
| Un adversario cuántico que posee cualquier dirección | `ivk`. Por sí solo ya no abre ninguna nota, porque cada clave también necesita `ss_pq` |

#### Costo de escaneo

Estas cifras aplican a cada diseño las estimaciones por paso de la sección
siguiente. Son aritmética sobre estimaciones, no mediciones.

| Diseño | Trabajo por nota almacenada | 100,000 notas |
|--------|-----------------------------|---------------|
| Hoy | 1 ECDH | ~10 s |
| Una clave por cuenta | 1 ECDH + 1 Decaps | ~14 s |
| Clave por contraparte con etiquetas | 1 búsqueda + 1 ECDH + 1 Decaps | ~14 s |
| Clave por contraparte sin etiquetas, 50 contrapartes | 1 ECDH + 50 Decaps | ~3.5 min |
| Cuenta por contraparte sin etiquetas, 50 contrapartes | 50 ECDH + 50 Decaps | ~12 min |

Con etiquetas, el número de contrapartes no entra en el costo. La fila cuenta una
desencapsulación por nota. Una nota que copia una etiqueta conocida sin poder
descifrarse cuesta una más, unos 40 us, porque la billetera entonces prueba también
la clave de la cuenta; el ECDH no se repite. Quien hace esto paga por una nota cada
vez.

#### Alternativas consideradas

- **Una clave por cuenta.** El diseño más simple, y lo que este capítulo propuso
  primero. Quienes poseen dos direcciones pueden vincularlas. Eso es aceptable cuando
  ya se sabe que todas las direcciones de una cuenta pertenecen a un mismo
  propietario.
- **Una cuenta por contraparte.** No se comparte nada, ni siquiera `ivk`, así que
  las direcciones siguen siendo no vinculables también frente a un adversario
  cuántico. Multiplica el material de claves, necesita etiquetas o un descifrado por
  prueba por cuenta, y un pago que use notas recibidas de dos contrapartes necesita
  dos claves de gasto en un bundle.
- **Una etiqueta ligada a la nota, no a un contador.**
  `tag = BLAKE2b("DashPlatform_NoteTag", k_tag || rho)[0..16]`, con el `rho` de la
  propia nota, que se almacena junto a ella. Un `rho` es el anulador revelado por la
  acción de la nota, así que no se repite mientras el pool registre el anulador de
  cada acción, incluidos los gastos ficticios de los bundles que solo tienen salidas
  (Dash Platform lo hace desde la versión de protocolo 14). Entonces el remitente no
  mantiene ningún contador, una etiqueta no puede aparecer dos veces, y una etiqueta
  copiada en otra nota no coincide con nada. El precio es que el destinatario ya no
  puede buscar una etiqueta en una tabla:
  para cada nota almacenada calcula un hash por cada clave de contraparte. Con los
  ~0.5 us por BLAKE2b que supone la sección siguiente, eso son ~25 us por nota para
  50 contrapartes y ~500 us para 1,000, frente a ~141 us del descifrado por prueba.
  El contador mantiene el escaneo independiente del número de contrapartes; la
  etiqueta ligada a la nota mantiene al remitente sin estado y descarta las
  repeticiones.
- **Varias claves de encapsulación para una clave de desencapsulación.** Esto sería
  una verdadera diversificación. ML-KEM tal como está estandarizado no la ofrece, y
  no encontramos ninguna construcción publicada, así que el diseño no depende de
  una.

El diseño Tachyon de Zcash va en la misma dirección: una dirección es una clave de
pago más una clave de encapsulación ML-KEM, generada de nuevo para cada remitente, y
las notas se descubren mediante etiquetas (ver el
[documento de Tachyon](https://github.com/tachyon-zcash/tachyon/pull/129)).

#### Ejemplo: DashPay

Una solicitud de contacto de DashPay ya lleva una dirección blindada destinada solo
a ese contacto, derivada de la clave única de la solicitud. Un hash de la misma clave
única puede servir como `context`, y la solicitud lleva la dirección de contraparte
con su clave ML-KEM. Entonces el cifrado propio de la solicitud tiene que ser
post-cuántico, cosa que no es el intercambio de claves secp256k1 de DIP-15. La
dirección blindada de un perfil público es una dirección publicada.

#### Preguntas abiertas

- El anonimato de los textos cifrados ML-KEM bajo FIPS 203, como se señaló arriba.
- Si la etiqueta sigue un contador o está ligada a la nota. Con un contador: cómo
  evita un remitente con varios dispositivos usar un mismo `n` dos veces.
- El tamaño de la etiqueta, el tamaño de ventana `W` y el margen tras una
  restauración.
- Qué recibe un dispositivo de solo lectura: `kem_root` y los contextos, o solo las
  semillas de algunas claves.
- Los separadores de dominio.

Nada de esto ha sido revisado todavía por un criptógrafo.

### Rendimiento de Descifrado por Prueba

| Paso | Actual | Híbrido | Delta |
|------|--------|---------|-------|
| Pallas ECDH | ~100 us | ~100 us | — |
| ML-KEM-768 Decaps | — | ~40 us | +40 us |
| BLAKE2b KDF | ~0.5 us | ~1 us | — |
| ChaCha20 (52 bytes) | ~0.1 us | ~0.1 us | — |
| **Total por nota** | **~101 us** | **~141 us** | **+40% sobrecarga** |

Escanear 100,000 notas: ~10.1 seg → ~14.1 seg. La sobrecarga es significativa pero
no prohibitiva. La desencapsulación de ML-KEM es en tiempo constante sin ventaja de
procesamiento por lotes (a diferencia de las operaciones de curvas elípticas), por lo
que escala linealmente.

### Impacto en Circuitos ZK

**Ninguno.** El KEM híbrido está enteramente en la capa de transporte/cifrado. El
circuito Halo 2 demuestra la existencia de notas, la corrección de anuladores y el
balance de valor — no demuestra nada sobre el cifrado. Sin cambios en claves de
prueba, claves de verificación ni restricciones de circuito.

### Comparación con la Industria

| Sistema | Enfoque | Estado |
|---------|---------|--------|
| **Signal** (PQXDH) | X25519 + ML-KEM-768, obligatorio para todos los usuarios | **Desplegado** (2023) |
| **Chrome/Firefox TLS** | X25519 + ML-KEM-768 intercambio de claves híbrido | **Desplegado** (2024) |
| **X-Wing** (borrador IETF) | X25519 + ML-KEM-768, combinador diseñado específicamente | Borrador de estándar |
| **Zcash** | [ZIP 2005](https://zips.z.cash/zip-2005): recuperabilidad cuántica de fondos en un nuevo pool, que no protege el contenido de las notas. Tachyon: una dirección por remitente, cada una con su propia clave ML-KEM | ZIP 2005 final; Tachyon en diseño |
| **Dash Platform** | Pallas ECDH + ML-KEM-768 (propuesto) | Fase de diseño |

## Cuándo Desplegar

### La Pregunta del Cronograma

- **Estado actual (2026):** Ninguna computadora cuántica puede romper ECC de 255 bits.
  La mayor factorización cuántica demostrada: ~50 bits. Brecha: órdenes de magnitud.
- **Corto plazo (2030-2035):** Las hojas de ruta de hardware de IBM, Google, Quantinuum
  apuntan a millones de qubits. Las implementaciones y conjuntos de parámetros de
  ML-KEM habrán madurado.
- **Mediano plazo (2035-2050):** La mayoría de las estimaciones sitúan la llegada de
  CRQC en esta ventana. Los datos HNDL recopilados hoy están en riesgo.
- **Largo plazo (2050+):** Consenso entre criptógrafos: las computadoras cuánticas a
  gran escala son cuestión de "cuándo", no de "si".

### Estrategia Recomendada

**1. Diseñar para actualizable ahora.** Asegurar que el formato del registro
almacenado, la estructura `TransmittedNoteCiphertext` y el diseño de entradas del
BulkAppendTree estén versionados y sean extensibles. Esto tiene bajo costo y preserva
la opción de agregar después el texto cifrado del KEM híbrido y la etiqueta de
detección.

**2. Desplegar KEM híbrido cuando esté listo, hacerlo obligatorio.** No ofrecer dos
pools (clásico e híbrido). Dividir el conjunto de anonimato anula el propósito de las
transacciones blindadas — los usuarios que se ocultan entre un grupo más pequeño tienen
menos privacidad, no más. Cuando se despliegue, cada nota usa el esquema híbrido y
lleva una etiqueta.

**3. Apuntar a la ventana 2028-2030.** Esto es mucho antes de cualquier amenaza
cuántica realista pero después de que las implementaciones de ML-KEM y los tamaños de
parámetros se hayan estabilizado. También permite aprender de la experiencia de
despliegue de Zcash y Signal.

**4. Monitorear eventos desencadenantes:**
- NIST o NSA imponiendo plazos de migración post-cuántica
- Avances significativos en hardware cuántico (>100,000 qubits físicos con
  corrección de errores)
- Avances criptoanalíticos contra problemas de redes (afectarían la elección de ML-KEM)

### Qué No Necesita Acción Urgente

| Componente | Por qué puede esperar |
|------------|----------------------|
| Firmas de autorización de gasto | La falsificación es en tiempo real, no retroactiva. Actualizar a ML-DSA/SLH-DSA antes de que llegue la CRQC. |
| Sistema de pruebas Halo 2 | La falsificación de pruebas es en tiempo real. Migrar a un sistema basado en STARK cuando sea necesario. |
| Resistencia a colisiones de Sinsemilla | Solo útil para nuevos ataques, no retroactivos. Subsumida por la migración del sistema de pruebas. |
| Compromisos de valor | Su ocultamiento no se basa en ninguna suposición de dificultad, así que los montos siguen ocultos. Solo se rompe la vinculación, y eso es en tiempo real. Subsumidos por la migración del sistema de pruebas. |
| Infraestructura GroveDB Merk/MMR/Blake3 | Ya es segura cuánticamente bajo las suposiciones criptográficas actuales. No se necesita acción basándose en los ataques conocidos. |

## Referencia de Alternativas Post-Cuánticas

### Para Cifrado (reemplazando ECDH)

| Esquema | Tipo | Clave pública | Texto cifrado | Categoría NIST | Notas |
|---------|------|--------------|---------------|----------------|-------|
| ML-KEM-768 | Lattice (MLWE) | 1,184 B | 1,088 B | 3 (192-bit) | FIPS 203, estándar de la industria |
| ML-KEM-512 | Lattice (MLWE) | 800 B | 768 B | 1 (128-bit) | Más pequeño, menor margen |
| ML-KEM-1024 | Lattice (MLWE) | 1,568 B | 1,568 B | 5 (256-bit) | Excesivo para híbrido |

### Para Firmas (reemplazando RedPallas/Schnorr)

| Esquema | Tipo | Clave pública | Firma | Categoría NIST | Notas |
|---------|------|--------------|-------|----------------|-------|
| ML-DSA-65 (Dilithium) | Lattice | 1,952 B | 3,293 B | 3 | FIPS 204, rápido |
| SLH-DSA (SPHINCS+) | Basado en hash | 32-64 B | 7,856-49,856 B | 1-5 | FIPS 205, conservador |
| XMSS/LMS | Basado en hash (con estado) | 60 B | 2,500 B | variable | Con estado — reutilizar = romper |

### Para Pruebas ZK (reemplazando Halo 2)

| Sistema | Supuesto | Tamaño de prueba | Post-cuántico | Notas |
|---------|----------|-----------------|---------------|-------|
| STARKs | Funciones hash (resistencia a colisiones) | ~100-400 KB | **Sí** | Usado por StarkNet |
| Plonky3 | FRI (compromiso polinomial basado en hash) | ~50-200 KB | **Sí** | Desarrollo activo |
| Halo 2 (actual) | ECDLP en curvas Pasta | ~5 KB | **No** | Sistema actual de Orchard |
| Lattice SNARKs | MLWE | Investigación | **Sí** | No listo para producción |

### Ecosistema de Crates de Rust

| Crate | Fuente | FIPS 203 | Verificado | Notas |
|-------|--------|----------|------------|-------|
| `libcrux-ml-kem` | Cryspen | Sí | Formalmente verificado (hax/F*) | Mayor garantía |
| `ml-kem` | RustCrypto | Sí | Tiempo constante, no auditado | Compatibilidad con ecosistema |
| `fips203` | integritychain | Sí | Tiempo constante | Rust puro, no_std |

## Resumen

```text
┌─────────────────────────────────────────────────────────────────────┐
│  RESUMEN DE AMENAZAS CUÁNTICAS PARA GROVEDB + ORCHARD               │
│                                                                     │
│  SEGURO BAJO SUPOSICIONES ACTUALES (basado en hash):                │
│    ✓ Árboles Merk Blake3, MMR, BulkAppendTree                       │
│    ✓ BLAKE2b KDF, PRF^expand                                        │
│    ✓ Cifrado simétrico ChaCha20-Poly1305                            │
│    ✓ Todas las cadenas de autenticación de pruebas de GroveDB       │
│                                                                     │
│  ARREGLAR ANTES DE ALMACENAR DATOS (HNDL retroactivo):              │
│    ✗ Cifrado de notas (acuerdo de claves ECDH) → KEM Híbrido        │
│      expuesto: cada cuenta con una dirección conocida               │
│      no expuesto: compromisos de valor, out_ciphertext              │
│                                                                     │
│  ARREGLAR ANTES DE QUE LLEGUEN LAS COMPUTADORAS CUÁNTICAS           │
│  (solo tiempo real):                                                │
│    ~ Autorización de gasto → ML-DSA / SLH-DSA                       │
│    ~ Pruebas ZK → STARKs / Plonky3                                  │
│    ~ Sinsemilla → árbol Merkle basado en hash                       │
│    ~ Vinculación de compromisos de valor → con el sistema de pruebas│
│                                                                     │
│  CRONOGRAMA RECOMENDADO:                                            │
│    2026-2028: Diseñar para actualizabilidad, versionar formatos     │
│    2028-2030: Desplegar KEM híbrido obligatorio para cifrado        │
│               de notas, con una clave ML-KEM por contraparte        │
│               y etiquetas                                           │
│    2035+: Migrar firmas y sistema de pruebas si es necesario        │
└─────────────────────────────────────────────────────────────────────┘
```

---
