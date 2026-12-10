# Criptografia Quântica — Análise de Ameaças Pós-Quânticas

Este capítulo analisa como computadores quânticos afetariam as primitivas
criptográficas usadas no GroveDB e nos protocolos de transações blindadas
construídos sobre ele (Orchard, Dash Platform). Abrange quais componentes são
vulneráveis, quais são seguros, o que significa "colher agora, decriptar depois"
para dados armazenados e quais estratégias de mitigação existem — incluindo
designs híbridos de KEM.

## Dois Algoritmos Quânticos Relevantes

Apenas dois algoritmos quânticos são relevantes para a criptografia na prática:

**O algoritmo de Shor** resolve o problema do logaritmo discreto (e a
fatoração de inteiros) em tempo polinomial. Para uma curva elíptica de 255 bits
como Pallas, isso requer aproximadamente 510 qubits lógicos — mas com a
sobrecarga de correção de erros, o requisito real é de aproximadamente 4 milhões
de qubits físicos. O algoritmo de Shor **quebra completamente** toda a
criptografia de curvas elípticas, independentemente do tamanho da chave.

**O algoritmo de Grover** fornece uma aceleração quadrática para busca por
força bruta. Uma chave simétrica de 256 bits efetivamente se torna de 128 bits.
No entanto, a profundidade do circuito para Grover num espaço de chaves de
128 bits ainda é de 2^64 operações quânticas — muitos criptógrafos acreditam que
isso nunca será prático em hardware real devido aos limites de decoerência.
Grover reduz as margens de segurança, mas não quebra criptografia simétrica
bem parametrizada.

| Algoritmo | Alvos | Aceleração | Impacto prático |
|-----------|-------|------------|-----------------|
| **Shor** | Logaritmo discreto ECC, fatoração RSA | Tempo polinomial (aceleração exponencial sobre clássico) | **Quebra total** de ECC |
| **Grover** | Busca de chave simétrica, pré-imagem de hash | Quadrática (reduz bits da chave pela metade) | 256 bits → 128 bits (ainda seguro) |

## Primitivas Criptográficas do GroveDB

O GroveDB e o protocolo blindado baseado em Orchard usam uma combinação de
primitivas de curvas elípticas e primitivas simétricas/baseadas em hash.
A tabela abaixo classifica cada primitiva pela sua vulnerabilidade quântica:

### Vulnerável ao Quântico (algoritmo de Shor — 0 bits pós-quânticos)

| Primitiva | Onde é usada | O que quebra |
|-----------|-------------|-------------|
| **Pallas ECDLP** | Compromissos de notas (cmx), chaves efémeras (epk/esk), chaves de visualização (ivk), chaves de pagamento (pk_d), derivação de anuladores | Recuperar qualquer chave privada a partir da sua contraparte pública |
| **Acordo de chaves ECDH** (Pallas) | Derivação de chaves simétricas de encriptação para textos cifrados de notas | Recuperar a chave de visualização de entrada a partir de um endereço conhecido → decriptar todas as notas enviadas a essa conta |
| **Hash Sinsemilla** | Caminhos Merkle da CommitmentTree, hashing em circuito | Resistência a colisões depende do ECDLP; degrada quando Pallas é quebrada |
| **Halo 2 IPA** | Sistema de provas ZK (compromisso polinomial sobre curvas Pasta) | Forjar provas para declarações falsas (falsificação, gastos não autorizados) |
| **Compromissos de Pedersen** | Compromissos de valor (cv_net) ocultando montantes de transações | Abrir um compromisso para um valor diferente (forjar provas de balanço). Os montantes continuam ocultos: o compromisso é perfeitamente ocultante |

### Seguro contra Quântico (algoritmo de Grover — 128+ bits pós-quânticos)

| Primitiva | Onde é usada | Segurança pós-quântica |
|-----------|-------------|----------------------|
| **Blake3** | Hashes de nós da árvore Merk, nós MMR, raízes de estado da BulkAppendTree, prefixos de caminho de subárvores | Pré-imagem de 128 bits, segunda pré-imagem de 128 bits |
| **BLAKE2b-256** | KDF para derivação de chave simétrica, chave de cifra de saída, PRF^expand | Pré-imagem de 128 bits |
| **ChaCha20-Poly1305** | Encripta enc_ciphertext e out_ciphertext (chaves de 256 bits) | Busca de chave de 128 bits (seguro, mas o caminho de derivação de chave via ECDH não é) |
| **PRF^expand** (BLAKE2b-512) | Deriva esk, rcm, psi a partir de rseed | Segurança PRF de 128 bits |

### Infraestrutura do GroveDB: Considerada Segura contra Quântico sob as Suposições Atuais

Todas as estruturas de dados próprias do GroveDB dependem exclusivamente de hashing
Blake3, que é considerado resistente ao quântico sob as suposições criptográficas atuais:

- **Árvores AVL Merk** — hashes de nós, combined_value_hash, propagação de hash filho
- **Árvores MMR** — hashes de nós internos, computação de picos, derivação de raiz
- **BulkAppendTree** — cadeias de hash de buffer, raízes Merkle densas, MMR de épocas
- **Raiz de estado da CommitmentTree** — `blake3("ct_state" || sinsemilla_root || bulk_state_root)`
- **Prefixos de caminho de subárvores** — hashing Blake3 de segmentos de caminho
- **Provas V1** — cadeias de autenticação através da hierarquia Merk

**Nenhuma alteração necessária com base nos ataques conhecidos.** As provas de árvore
Merk do GroveDB, verificações de consistência MMR, raízes de época da BulkAppendTree
e todas as cadeias de autenticação de provas V1 são consideradas seguras contra
computadores quânticos. A infraestrutura baseada em hash é a parte mais forte do
sistema pós-quântico, embora as avaliações possam evoluir com novas técnicas
criptoanalíticas.

## Ameaças Retroativas vs em Tempo Real

Esta distinção é crítica para priorizar o que corrigir e quando.

**Ameaças retroativas** comprometem dados que já estão armazenados. Um
adversário grava dados hoje e os decripta quando computadores quânticos
estiverem disponíveis. Essas ameaças **não podem ser mitigadas após o facto** —
uma vez que os dados estão na blockchain, não podem ser re-encriptados ou
recuperados.

**Ameaças em tempo real** afetam apenas transações criadas no futuro. Um
adversário com um computador quântico poderia forjar assinaturas ou provas,
mas apenas para novas transações. Transações antigas já foram validadas e
confirmadas pela rede.

| Ameaça | Tipo | O que é exposto | Urgência |
|--------|------|----------------|----------|
| **Decriptação de notas** (enc_ciphertext) | **Retroativa** | Todas as notas enviadas a uma conta da qual o adversário conhece um dos endereços: qual endereço, montante, memo, rseed | **Alta** — armazenado para sempre |
| Compromissos de valor (cv_net) | Não retroativa | Nada. O compromisso é perfeitamente ocultante, portanto os montantes continuam ocultos; apenas a sua vinculação quebra (ver falsificação de assinatura de vinculação) | Nenhuma |
| Dados de recuperação do remetente (out_ciphertext) | Não retroativa | Nada enquanto a chave de visualização de saída permanecer secreta: a sua chave é um PRF BLAKE2b de `ovk`, não um acordo de chaves | Nenhuma |
| Falsificação de autorização de gasto | Tempo real | Poderia forjar novas assinaturas de gasto | Baixa — atualizar antes do QC chegar |
| Falsificação de prova Halo 2 | Tempo real | Poderia forjar novas provas (falsificação) | Baixa — atualizar antes do QC chegar |
| Colisão Sinsemilla | Tempo real | Poderia forjar novos caminhos Merkle | Baixa — subsumida pela falsificação de provas |
| Falsificação de assinatura de vinculação | Tempo real | Poderia forjar novas provas de balanço | Baixa — atualizar antes do QC chegar |

### O Que Exatamente é Revelado?

**Se a encriptação de notas for quebrada** (a principal ameaça HNDL):

O ataque começa a partir de um endereço de pagamento, não a partir da
blockchain. Um endereço é `(d, pk_d)` com `pk_d = [ivk] * g_d` e
`g_d = DiversifyHash(d)`. Um adversário quântico que detenha um endereço de uma
conta resolve essa equação para a chave de visualização de entrada `ivk` com o
algoritmo de Shor. Com `ivk`, faz o que a carteira do proprietário faz: para
cada nota armazenada calcula `[ivk] * epk`, deriva a chave simétrica e tenta
decriptar `enc_ciphertext`. Todas as notas enviadas a **qualquer** endereço
dessa conta se abrem, porque todos os endereços diversificados de uma conta
compartilham um único `ivk`. Isso revela o texto plano completo da nota:

| Campo | Tamanho | O que revela |
|-------|---------|-------------|
| version | 1 byte | Versão do protocolo (não sensível) |
| diversifier | 11 bytes | Qual dos endereços da conta foi pago |
| value | 8 bytes | Montante exato da transação |
| rseed | 32 bytes | A aleatoriedade da nota (`esk`, `rcm`, `psi`) |
| memo | 36 bytes (DashMemo) | Dados da aplicação, potencialmente identificadores |

Sem um endereço da conta do destinatário, o registro armazenado não dá ao
adversário nada para resolver: `epk = [esk] * g_d` tem duas incógnitas, porque
nem `g_d` nem `pk_d` são armazenados, e o compromisso da nota oculta ambos.

A exposição é, portanto, por conta, e depende de quem conhece um dos endereços
da conta:

- **Um endereço publicado**, como o endereço blindado de um perfil público.
  Qualquer pessoa pode executar o ataque contra essa conta.
- **Um endereço entregue a uma contraparte**: uma exchange, um comerciante, um
  contacto. Essa contraparte, e qualquer pessoa a quem ela tenha passado o
  endereço, pode executá-lo.
- **Um endereço que viajou sob um acordo de chaves clássico**, como um endereço
  dentro de uma mensagem encriptada com uma troca de chaves de curva elíptica.
  O mesmo adversário quebra primeiro esse acordo de chaves e lê o endereço.

Para uma conta assim, o adversário fica a conhecer todos os pagamentos
recebidos: o seu montante, o seu memo e o endereço para o qual foram enviados.
Só com isto não fica a saber quando uma nota é gasta. O anulador de uma nota
depende também da chave de derivação de anuladores `nk`, que não pode ser
recuperada a partir de um endereço nem a partir de `ivk`. (O troco que uma
carteira envia para um endereço sob o mesmo `ivk` fica exposto como qualquer
outra nota recebida, e marca a transação que o produziu como sendo da própria
conta.)

**Os compromissos de valor não são uma ameaça retroativa.**

`cv_net = [v]*V + [rcv]*R` é um compromisso de Pedersen com um `rcv` aleatório
novo. É perfeitamente ocultante: para cada montante candidato existe um `rcv`
que dá o mesmo ponto, portanto resolver logaritmos discretos produz uma equação
com duas incógnitas e não diz ao adversário nada sobre `v`. O que o algoritmo de
Shor quebra é a **vinculação** do compromisso: o adversário pode abrir um
compromisso para outro montante, que é a falsificação de balanço em tempo real
listada acima.

**Os dados de recuperação do remetente também não são uma ameaça retroativa.**

`out_ciphertext` é encriptado sob uma chave derivada com BLAKE2b a partir da
chave de visualização de saída `ovk` do remetente, do compromisso de valor, do
compromisso da nota e de `epk`. Não há nenhum acordo de chaves envolvido, e
`ovk` não tem equivalente público, portanto o algoritmo de Shor não tem nada
para atacar. Só se abre para quem detém `ovk`.

## O Ataque "Colher Agora, Decriptar Depois"

Esta é a ameaça quântica mais urgente e prática.

**Modelo de ataque:** Um adversário a nível estatal (ou qualquer parte com
armazenamento suficiente) grava todos os dados de transações blindadas na
blockchain hoje. Estes dados são publicamente disponíveis na blockchain e
imutáveis. O adversário também recolhe endereços de pagamento onde quer que
apareçam. Espera por um computador quântico criptograficamente relevante
(CRQC) e então, para cada conta de que detém um endereço:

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

Uma execução de Shor por conta é suficiente. Os passos 3 a 6 são a decriptação
por tentativa comum que uma carteira realiza, e não precisam de nenhum
computador quântico.

**Ponto chave:** A encriptação simétrica (ChaCha20-Poly1305) é perfeitamente
segura contra quântico. A vulnerabilidade está inteiramente no **caminho de
derivação de chave** — a chave simétrica é derivada de um segredo compartilhado
ECDH, e o ECDH é quebrado pelo algoritmo de Shor. O atacante não quebra a
encriptação; ele recupera a chave.

**Retroatividade:** Este ataque é **totalmente retroativo**. Todas as notas já
armazenadas para uma conta tornam-se legíveis assim que um CRQC existir e um dos
endereços da conta for conhecido pelo seu operador, incluindo um endereço que só
venha a ser conhecido mais tarde. Os dados não podem ser re-encriptados ou
protegidos após o facto. É por isso que deve ser abordado antes de os dados
serem armazenados, não depois.

## Mitigação: KEM Híbrido (ML-KEM + ECDH)

A defesa contra HNDL é derivar a chave de encriptação simétrica a partir de
**dois mecanismos de acordo de chaves independentes**, de modo que quebrar
apenas um seja insuficiente. Isto chama-se KEM híbrido.

### ML-KEM-768 (CRYSTALS-Kyber)

ML-KEM é o mecanismo de encapsulamento de chaves pós-quântico padronizado pelo
NIST (FIPS 203, agosto de 2024), baseado no problema Module Learning With
Errors (MLWE).

| Parâmetro | ML-KEM-512 | ML-KEM-768 | ML-KEM-1024 |
|-----------|-----------|-----------|------------|
| Chave pública (ek) | 800 bytes | **1.184 bytes** | 1.568 bytes |
| Texto cifrado (ct) | 768 bytes | **1.088 bytes** | 1.568 bytes |
| Segredo compartilhado | 32 bytes | 32 bytes | 32 bytes |
| Categoria NIST | 1 (128-bit) | **3 (192-bit)** | 5 (256-bit) |

**ML-KEM-768** é a escolha recomendada — é o conjunto de parâmetros usado pelo
X-Wing, PQXDH do Signal e troca híbrida de chaves TLS do Chrome/Firefox.
A Categoria 3 fornece uma margem confortável contra avanços futuros na
criptoanálise de reticulados.

### Como o Esquema Híbrido Funciona

**Fluxo atual (vulnerável):**

```text
Sender:
  esk = PRF(rseed, rho)                    // deterministic from note
  epk = [esk] * g_d                         // Pallas curve point
  shared_secret = [esk] * pk_d              // ECDH (broken by Shor's)
  K_enc = BLAKE2b("Zcash_OrchardKDF", shared_secret || epk)
  enc_ciphertext = ChaCha20(K_enc, note_plaintext)
```

**Fluxo híbrido (resistente a quântico):**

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

**Decriptação pelo destinatário:**

```text
Recipient:
  ss_ecdh = [ivk] * epk                    // same ECDH (using incoming viewing key)
  ss_pq = ML-KEM-768.Decaps(dk_pq, ct_pq)  // NEW: KEM decapsulation
  K_enc = BLAKE2b("DashPlatform_HybridKDF", ss_ecdh || ss_pq || ct_pq || epk)
  note_plaintext = ChaCha20.Decrypt(K_enc, enc_ciphertext)
```

### Garantia de Segurança

O KEM combinado é IND-CCA2 seguro se **qualquer um** dos KEMs componentes for
seguro. Isto é formalmente provado por [Giacon, Heuer e Poettering (2018)](https://eprint.iacr.org/2018/024)
para combinadores de KEM usando um PRF (BLAKE2b qualifica-se), e independentemente
pela [prova de segurança do X-Wing](https://eprint.iacr.org/2024/039).

| Cenário | ECDH | ML-KEM | Chave combinada | Estado |
|---------|------|--------|----------------|--------|
| Mundo clássico | Seguro | Seguro | **Seguro** | Ambos intactos |
| Quântico quebra ECC | **Quebrado** | Seguro | **Seguro** | ML-KEM protege |
| Avanços em reticulados quebram ML-KEM | Seguro | **Quebrado** | **Seguro** | ECDH protege (igual a hoje) |
| Ambos quebrados | Quebrado | Quebrado | **Quebrado** | Requer dois avanços simultâneos |

Para o ataque descrito anteriormente, isto significa que recuperar `ivk` a
partir de um endereço já não abre nada: `K_enc` também precisa de `ss_pq`, e
isso precisa da chave de desencapsulação. Entregar ou publicar um endereço deixa
de ser um risco retroativo para o conteúdo das notas criadas sob o esquema
híbrido.

Resta uma exposição, e diz respeito a quando as notas foram enviadas, não ao que
contêm. Um endereço feito para uma única contraparte permite a quem o obtiver,
em qualquer momento posterior, calcular as suas tags e ver quais notas
armazenadas lhe foram enviadas (ver
[Endereços, Vinculabilidade e Deteção de Notas](#addresses-linkability-and-note-detection)).
Um endereço publicado não tem esta exposição.

As notas armazenadas antes do esquema híbrido continuam tão expostas como
estavam.

### Impacto no Tamanho

O KEM híbrido adiciona o texto cifrado ML-KEM-768 (1.088 bytes) a cada nota
armazenada e expande o texto cifrado de saída para incluir o segredo
compartilhado ML-KEM para recuperação do remetente. Uma tag de deteção de
16 bytes, explicada em
[Endereços, Vinculabilidade e Deteção de Notas](#addresses-linkability-and-note-detection),
completa o registro:

**Registro armazenado por nota:**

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

**Armazenamento em escala:**

| Notas | Atual (312 B) | Híbrido (1.448 B) | Delta |
|-------|--------------|-------------------|-------|
| 100.000 | 29,8 MB | 138 MB | +108 MB |
| 1.000.000 | 298 MB | 1,35 GB | +1,06 GB |
| 10.000.000 | 2,91 GB | 13,5 GB | +10,6 GB |

**Tamanho do endereço:**

```text
Current:  diversifier (11) + pk_d (32) = 43 bytes
Hybrid:   diversifier (11) + pk_d (32) + ek_pq (1,184) = 1,227 bytes
```

A chave pública ML-KEM de 1.184 bytes deve ser incluída no endereço para que
remetentes possam realizar o encapsulamento. Com ~1.960 caracteres Bech32m,
é grande mas ainda cabe num código QR (máximo ~2.953 caracteres alfanuméricos).
O endereço também indica se é um endereço publicado ou de contraparte, o que
decide como o seu remetente preenche a tag.

### Gestão de Chaves

Cada par de chaves ML-KEM é derivado deterministicamente a partir da chave de
gasto, através de uma única raiz. Uma conta tem mais de um par de chaves; a
secção seguinte explica porquê.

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

`PRF^expand` devolve 64 bytes, que é exatamente a semente `d || z` que a
geração de chaves do FIPS 203 recebe. `context` são 32 bytes que identificam uma
relação com uma contraparte. A aplicação escolhe-o, e tem de ser algo que uma
carteira restaurada consiga calcular de novo a partir de dados que ainda
consegue ler.

`T_KEM` é um byte de domínio que ainda não está atribuído. Tem de ser um que
`PRF^expand` ainda não use. Uma versão anterior deste capítulo mostrava
`0x09` e `0x0A`; `0x09` está ocupado, deriva `psi` a partir de `rseed`.

**Nenhuma alteração de backup necessária.** A frase semente existente de 24
palavras cobre todas as chaves ML-KEM porque todas são derivadas
deterministicamente da chave de gasto. A recuperação de carteira funciona como
antes, desde que cada `context` possa ser recalculado.

**Chaves de visualização.** Um dispositivo que apenas observa pagamentos precisa
de `kem_root`, 32 bytes, além da chave de visualização de entrada. A partir de
`kem_root`, o dispositivo reconstrói a chave de desencapsulação da conta. Para
uma chave de contraparte precisa também do `context` dessa contraparte: ou
consegue ler os dados a partir dos quais a carteira calcula `context`, ou a
carteira entrega-lhe os contextos. Sem um `context`, o dispositivo não consegue
derivar a chave nem as tags dessa contraparte, e não vê esses pagamentos.

### Endereços, Vinculabilidade e Deteção de Notas {#addresses-linkability-and-note-detection}

#### O problema

O Orchard dá a uma conta qualquer número de endereços que não se conseguem
distinguir entre si. Um endereço é `(d, pk_d)` com `pk_d = [ivk] * g_d`: o mesmo
segredo aplicado a um ponto base diferente para cada diversificador `d`.
Ninguém sem `ivk` consegue dizer que dois desses endereços estão relacionados, e
a carteira encontra os pagamentos para todos eles com uma decriptação por
tentativa por nota.

O ML-KEM não tem tal operação. Uma chave de desencapsulação tem uma única chave
de encapsulamento. Se todos os endereços de uma conta transportassem o mesmo
`ek_pq`, qualquer pessoa que detivesse dois dos endereços da conta poderia
ligá-los comparando esses 1.184 bytes.

A dimensão desse problema:

- **Nada aparece na blockchain.** Os registros do pool não contêm endereços, e
  não se espera que um texto cifrado ML-KEM identifique a chave para a qual foi
  feito. Essa propriedade (anonimato, ou privacidade de chave) está provada para
  o Kyber da ronda 3 por
  [Maram e Xagawa](https://eprint.iacr.org/2022/1696). Ainda não conhecemos
  nenhuma prova publicada para o esquema final FIPS 203.
- **Só quem detém dois endereços os pode ligar.** Um comerciante e uma exchange
  que comparam os endereços que um mesmo cliente lhes deu é o caso típico.
- **É uma perda apenas contra adversários clássicos.** Um adversário quântico
  que detenha dois endereços liga-os já hoje: recupera `ivk` de um e verifica
  `pk_d' = [ivk] * g_d'` no outro.

#### Design proposto: uma chave por contraparte, encontrada por uma tag

Um endereço transporta a sua própria chave ML-KEM, e a chave depende de para
quem é o endereço.

| Tipo de endereço | Chave ML-KEM | Quem pode detê-lo | Como a carteira encontra as suas notas |
|------------------|-------------|-------------------|----------------------------------------|
| **Publicado** | A chave da conta | Qualquer pessoa | Por decriptação por tentativa |
| **De contraparte** | Um par de chaves novo para esta contraparte, a partir de `context` | Uma contraparte | Pela tag da nota |

O troco vai para um endereço da própria carteira sob a chave da conta, e é
encontrado pela mesma decriptação por tentativa.

Dois endereços de contraparte de uma conta, feitos para contextos diferentes,
não compartilham nada que possa ser comparado: os seus `pk_d` são não
vinculáveis tal como hoje, e os seus `ek_pq` são chaves independentes. Dois
endereços feitos para o mesmo `context` transportam o mesmo `ek_pq`, e é por
isso que um `context` designa uma única relação e nunca é reutilizado para
outra. O formato de endereço tem os mesmos 1.227 bytes para todos os tipos. O
tipo de endereço indica de que tipo se trata, porque um remetente trata a tag
de forma diferente.

Chaves independentes têm um custo: nenhuma chave de desencapsulação única abre
todas as notas, por isso a carteira tem de saber para que chave uma nota foi
feita antes de tentar. É para isso que serve a tag.

**A tag.** Cada nota armazenada transporta uma tag de 16 bytes em claro.

```text
Counterparty address (sender and recipient both hold ek_pq):
  k_tag = BLAKE2b-256("DashPlatform_TagKey", ek_pq)
  tag_n = BLAKE2b("DashPlatform_NoteTag", k_tag || n)[0..16]     n = 0, 1, 2, ...

Published address, change, and dummy notes:
  tag   = 16 random bytes
```

O remetente usa cada `n` uma vez e avança. Ambos os lados trabalham com um
mesmo tamanho de janela `W`, uma constante do protocolo:

- O remetente nunca usa um `n` que esteja `W` ou mais acima do `n` mais alto das
  suas próprias notas armazenadas. Uma nota armazenada é do próprio remetente
  quando o seu `out_ciphertext` se abre sob a chave de visualização de saída do
  remetente; uma tag correspondente não basta, porque qualquer pessoa pode
  copiar uma tag.
- O destinatário mantém, para cada chave de contraparte, as tags até `W` acima
  do `n` mais alto que foi decriptado, numa tabela de pesquisa.

O destinatário decripta todas as notas que o remetente conta, e possivelmente
mais, já que qualquer outra pessoa que detenha o endereço também lhe pode pagar
e o remetente não conta essas. O `n` mais alto que o destinatário decriptou
nunca está, portanto, abaixo do do remetente, por isso cada tag que um
remetente honesto pode usar está na tabela do destinatário, desde que o
destinatário leia as notas armazenadas por ordem (ver as regras abaixo).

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

Regras de que o design depende:

- **Cada nota transporta uma tag.** Uma nota sem tag destacar-se-ia. Um
  pagamento a um endereço publicado, o troco e as notas fictícias transportam
  bytes aleatórios.
- **Um remetente usa uma tag uma vez.** Duas notas com a mesma tag parecem
  relacionadas. Esta é uma obrigação do remetente que nada impõe, e um contador
  nem sempre a consegue cumprir; os casos estão listados abaixo.
- **Uma correspondência que não decripta não muda nada.** Qualquer pessoa pode
  copiar uma tag que tenha visto para uma nota sua, por isso só uma nota que
  decripta move a janela. A tabela mantém as tags já usadas, portanto uma nota
  que repita uma delas continua a ser encontrada.
- **Uma nota para lá da janela é perdida.** É por isso que o limite do
  remetente e a tabela do destinatário usam o mesmo `W`.
- **O destinatário lê as notas armazenadas pela ordem em que foram
  armazenadas.** O limite do remetente conta apenas notas já armazenadas, por
  isso a nota que permite um `n` mais alto é sempre armazenada antes da nota
  que o usa. Uma carteira que percorra as notas noutra ordem, por exemplo das
  mais recentes para as mais antigas, tem de voltar a tentar as notas que não
  conseguiu abrir sempre que uma janela se move.
- **As carteiras comparam as tags localmente.** Uma carteira que pede a um
  servidor as notas com determinadas tags diz a esse servidor quais notas são
  suas.
- **Um endereço de contraparte vai para uma única contraparte.** Quem o detém
  pode calcular as suas tags e assim reconhecer todos os pagamentos feitos para
  ele.
- **Um endereço de contraparte viaja por um canal pós-quântico.** Quem o ler em
  trânsito também fica a conhecer as suas tags.
- **A tag e `ct_pq` são cobertos pelo hash de assinatura do bundle**, tal como
  os textos cifrados hoje, portanto nenhum deles pode ser alterado em trânsito.

Um remetente restaurado a partir da sua semente não tem registro dos `n` que
usou. Calcula `tag_0, tag_1, ...` para o endereço e procura cada uma entre as
notas armazenadas, contando uma nota apenas quando é sua. A pesquisa termina
após `W` contadores seguidos sem nenhuma: o limite do remetente significa que
nenhuma lacuna entre duas das suas notas armazenadas pode ser tão longa. O
remetente continua então com uma margem fixa acima do `n` mais alto que
encontrou. A margem é necessária porque uma transação enviada antes do restauro
pode ainda estar pendente, e a sua tag ainda não é visível. A margem é no máximo
`W - 2`, o que mantém o remetente dentro do seu limite.

Um contador não consegue excluir todas as repetições. O mesmo `n` é escolhido
duas vezes quando:

- dois dispositivos de um mesmo remetente pagam à mesma contraparte enquanto o
  pagamento de um ainda está pendente, ou ainda não foi visto pelo outro;
- um remetente restaurado tinha mais transações pendentes do que a margem
  permite;
- um remetente é restaurado uma segunda vez, ou num segundo dispositivo,
  enquanto um pagamento feito desde o primeiro restauro ainda está pendente. A
  pesquisa encontra o mesmo `n` mais alto e a margem fixa leva à mesma escolha,
  portanto basta um pagamento pendente.

Uma tag repetida não faz perder um pagamento: o destinatário encontra ambas as
notas. Para um observador, sugere que as duas notas estão relacionadas, mesmo
remetente e mesma contraparte, sem mostrar quem são. Não é prova, porque
qualquer pessoa pode copiar uma tag que tenha visto para uma nota sua. Uma tag
vinculada à nota, descrita nas alternativas, não se pode repetir.

A tag é o campo de 16 bytes do registro armazenado mostrado em Impacto no
Tamanho.

#### O que cada parte pode saber

| Quem | O que fica a saber |
|------|--------------------|
| Observador da blockchain | Nada a partir de uma única nota: uma tag parece aleatória, e o texto cifrado não identifica a sua chave (sujeito à prova de anonimato acima). Duas notas com a mesma tag sugerem que estão relacionadas |
| Uma contraparte | Quais notas foram enviadas para o endereço que lhe foi dado: os seus próprios pagamentos |
| Outra pessoa que obtenha um endereço de contraparte | Quais notas foram enviadas para esse endereço, e quando. Não o seu conteúdo |
| Duas contrapartes que comparam os seus endereços | Nada, classicamente. Um adversário quântico liga-os através de `ivk`, como faz hoje |
| Qualquer pessoa que detenha o endereço publicado | Como pagar-lhe. Não quais notas foram para ele |
| Um adversário quântico que detenha qualquer endereço | `ivk`. Por si só isso já não abre nenhuma nota, porque cada chave também precisa de `ss_pq` |

#### Custo de varredura

Estes valores aplicam as estimativas por etapa da secção seguinte a cada design.
São aritmética sobre estimativas, não medições.

| Design | Trabalho por nota armazenada | 100.000 notas |
|--------|------------------------------|---------------|
| Hoje | 1 ECDH | ~10 s |
| Uma chave por conta | 1 ECDH + 1 Decaps | ~14 s |
| Chave por contraparte com tags | 1 pesquisa + 1 ECDH + 1 Decaps | ~14 s |
| Chave por contraparte sem tags, 50 contrapartes | 1 ECDH + 50 Decaps | ~3,5 min |
| Conta por contraparte sem tags, 50 contrapartes | 50 ECDH + 50 Decaps | ~12 min |

Com tags, o número de contrapartes não entra no custo. A linha conta uma
desencapsulação por nota. Uma nota que copia uma tag conhecida sem decriptar
custa mais uma, cerca de 40 us, porque a carteira tenta então também a chave da
conta; o ECDH não é repetido. Quem faz isto paga por uma nota de cada vez.

#### Alternativas consideradas

- **Uma chave por conta.** O design mais simples, e o que este capítulo propôs
  primeiro. Quem detém dois endereços pode ligá-los. Isso é aceitável quando já
  se sabe que todos os endereços de uma conta pertencem a um único dono.
- **Uma conta por contraparte.** Nada é compartilhado, nem sequer `ivk`, por
  isso os endereços continuam não vinculáveis também contra um adversário
  quântico. Multiplica o material de chaves, precisa de tags ou de uma
  decriptação por tentativa por conta, e um pagamento que use notas recebidas de
  duas contrapartes precisa de duas chaves de gasto num só bundle.
- **Uma tag vinculada à nota, não a um contador.**
  `tag = BLAKE2b("DashPlatform_NoteTag", k_tag || rho)[0..16]`, com o `rho`
  da própria nota, que é armazenado ao lado dela. Um `rho` é o anulador revelado
  pela ação da nota, portanto não se repete desde que o pool registe o anulador
  de cada ação, incluindo os gastos fictícios de bundles só com saídas (a Dash
  Platform fá-lo a partir da versão de protocolo 14). O remetente deixa então de
  manter um contador, uma tag não pode ocorrer duas vezes, e uma tag copiada
  para outra nota não corresponde a nada. O preço é que o destinatário já não
  pode procurar uma tag numa tabela:
  para cada nota armazenada calcula um hash por chave de contraparte. Aos
  ~0,5 us por BLAKE2b que a secção seguinte assume, isso dá ~25 us por nota
  para 50 contrapartes e ~500 us para 1.000, contra ~141 us da decriptação por
  tentativa. O contador mantém a varredura independente do número de
  contrapartes; a tag vinculada à nota mantém o remetente sem estado e exclui
  repetições.
- **Várias chaves de encapsulamento para uma chave de desencapsulação.** Isto
  seria uma verdadeira diversificação. O ML-KEM, tal como padronizado, não o
  oferece, e não encontrámos nenhuma construção publicada, por isso o design não
  depende de uma.

O design Tachyon do Zcash segue a mesma direção: um endereço é uma chave de
pagamento mais uma chave de encapsulamento ML-KEM, gerada de novo para cada
remetente, e as notas são descobertas por tags (ver o
[texto sobre o Tachyon](https://github.com/tachyon-zcash/tachyon/pull/129)).

#### Exemplo: DashPay

Um pedido de contacto DashPay já transporta um endereço blindado destinado
apenas a esse contacto, derivado da chave única do pedido. Um hash da mesma
chave única pode servir de `context`, e o pedido transporta o endereço de
contraparte com a sua chave ML-KEM. A encriptação do próprio pedido tem então de
ser pós-quântica, o que a troca de chaves secp256k1 do DIP-15 não é. O endereço
blindado de um perfil público é um endereço publicado.

#### Questões em aberto

- O anonimato dos textos cifrados ML-KEM sob o FIPS 203, como referido acima.
- Se a tag segue um contador ou é vinculada à nota. Com um contador: como um
  remetente com vários dispositivos evita usar o mesmo `n` duas vezes.
- O tamanho da tag, o tamanho da janela `W` e a margem após um restauro.
- O que é dado a um dispositivo apenas de observação: `kem_root` e os contextos,
  ou apenas as sementes de algumas chaves.
- Os separadores de domínio.

Nada disto foi ainda revisto por um criptógrafo.

### Desempenho de Decriptação por Tentativa

| Etapa | Atual | Híbrido | Delta |
|-------|-------|---------|-------|
| Pallas ECDH | ~100 us | ~100 us | — |
| ML-KEM-768 Decaps | — | ~40 us | +40 us |
| BLAKE2b KDF | ~0,5 us | ~1 us | — |
| ChaCha20 (52 bytes) | ~0,1 us | ~0,1 us | — |
| **Total por nota** | **~101 us** | **~141 us** | **+40% sobrecarga** |

Varredura de 100.000 notas: ~10,1 seg → ~14,1 seg. A sobrecarga é significativa
mas não proibitiva. A desencapsulação ML-KEM é de tempo constante sem vantagem
de agrupamento (ao contrário de operações de curvas elípticas), portanto escala
linearmente.

### Impacto nos Circuitos ZK

**Nenhum.** O KEM híbrido está inteiramente na camada de transporte/encriptação.
O circuito Halo 2 prova existência de notas, correção de anuladores e balanço
de valores — não prova nada sobre encriptação. Nenhuma alteração em chaves de
prova, chaves de verificação ou restrições de circuito.

### Comparação com a Indústria

| Sistema | Abordagem | Estado |
|---------|-----------|--------|
| **Signal** (PQXDH) | X25519 + ML-KEM-768, obrigatório para todos os utilizadores | **Implantado** (2023) |
| **Chrome/Firefox TLS** | X25519 + ML-KEM-768 troca híbrida de chaves | **Implantado** (2024) |
| **X-Wing** (rascunho IETF) | X25519 + ML-KEM-768, combinador dedicado | Rascunho de padrão |
| **Zcash** | [ZIP 2005](https://zips.z.cash/zip-2005): recuperabilidade quântica de fundos num novo pool, que não protege o conteúdo das notas. Tachyon: um endereço por remetente, cada um com a sua própria chave ML-KEM | ZIP 2005 final; Tachyon em design |
| **Dash Platform** | Pallas ECDH + ML-KEM-768 (proposto) | Fase de design |

## Quando Implantar

### A Questão da Linha Temporal

- **Estado atual (2026):** Nenhum computador quântico consegue quebrar ECC de
  255 bits. Maior fatoração quântica demonstrada: ~50 bits. Diferença: ordens
  de grandeza.
- **Curto prazo (2030-2035):** Roteiros de hardware da IBM, Google, Quantinuum
  visam milhões de qubits. Implementações e conjuntos de parâmetros ML-KEM terão
  amadurecido.
- **Médio prazo (2035-2050):** A maioria das estimativas coloca a chegada do
  CRQC nesta janela. Dados HNDL recolhidos hoje estão em risco.
- **Longo prazo (2050+):** Consenso entre criptógrafos: computadores quânticos
  de grande escala são uma questão de "quando," não "se."

### Estratégia Recomendada

**1. Projetar para atualizabilidade agora.** Garantir que o formato de registro
armazenado, a struct `TransmittedNoteCiphertext` e o layout de entradas da
BulkAppendTree sejam versionados e extensíveis. Isto tem baixo custo e preserva
a opção de adicionar posteriormente o texto cifrado do KEM híbrido e a tag de
deteção.

**2. Implantar KEM híbrido quando pronto, torná-lo obrigatório.** Não oferecer
dois pools (clássico e híbrido). Dividir o conjunto de anonimato anula o
propósito das transações blindadas — utilizadores escondendo-se num grupo menor
são menos privados, não mais. Quando implantado, cada nota usa o esquema
híbrido e transporta uma tag.

**3. Visar a janela 2028-2030.** Isto é bem antes de qualquer ameaça quântica
realista, mas após implementações ML-KEM e tamanhos de parâmetros terem
estabilizado. Também permite aprender com a experiência de implantação do Zcash
e do Signal.

**4. Monitorar eventos gatilho:**
- NIST ou NSA mandatando prazos de migração pós-quântica
- Avanços significativos em hardware quântico (>100.000 qubits físicos com
  correção de erros)
- Avanços criptoanalíticos contra problemas de reticulados (afetaria a escolha
  de ML-KEM)

### O Que Não Necessita de Ação Urgente

| Componente | Porque pode esperar |
|------------|-------------------|
| Assinaturas de autorização de gasto | Falsificação é em tempo real, não retroativa. Atualizar para ML-DSA/SLH-DSA antes do CRQC chegar. |
| Sistema de provas Halo 2 | Falsificação de provas é em tempo real. Migrar para sistema baseado em STARK quando necessário. |
| Resistência a colisões Sinsemilla | Útil apenas para novos ataques, não retroativos. Subsumida pela migração do sistema de provas. |
| Compromissos de valor | A sua ocultação não assenta em nenhuma suposição de dificuldade, por isso os montantes continuam ocultos. Só a vinculação quebra, e isso é em tempo real. Subsumidos pela migração do sistema de provas. |
| Infraestrutura GroveDB Merk/MMR/Blake3 | **Já é segura quanticamente** sob as suposições criptográficas atuais. Nenhuma ação necessária com base nos ataques conhecidos. |

## Referência de Alternativas Pós-Quânticas

### Para Encriptação (substituindo ECDH)

| Esquema | Tipo | Chave pública | Texto cifrado | Categoria NIST | Notas |
|---------|------|--------------|--------------|----------------|-------|
| ML-KEM-768 | Reticulado (MLWE) | 1.184 B | 1.088 B | 3 (192-bit) | FIPS 203, padrão da indústria |
| ML-KEM-512 | Reticulado (MLWE) | 800 B | 768 B | 1 (128-bit) | Menor, margem inferior |
| ML-KEM-1024 | Reticulado (MLWE) | 1.568 B | 1.568 B | 5 (256-bit) | Excessivo para híbrido |

### Para Assinaturas (substituindo RedPallas/Schnorr)

| Esquema | Tipo | Chave pública | Assinatura | Categoria NIST | Notas |
|---------|------|--------------|-----------|----------------|-------|
| ML-DSA-65 (Dilithium) | Reticulado | 1.952 B | 3.293 B | 3 | FIPS 204, rápido |
| SLH-DSA (SPHINCS+) | Baseado em hash | 32-64 B | 7.856-49.856 B | 1-5 | FIPS 205, conservador |
| XMSS/LMS | Baseado em hash (com estado) | 60 B | 2.500 B | varia | Com estado — reutilização = quebra |

### Para Provas ZK (substituindo Halo 2)

| Sistema | Suposição | Tamanho da prova | Pós-quântico | Notas |
|---------|-----------|-----------------|-------------|-------|
| STARKs | Funções hash (resistência a colisões) | ~100-400 KB | **Sim** | Usado pelo StarkNet |
| Plonky3 | FRI (compromisso polinomial baseado em hash) | ~50-200 KB | **Sim** | Desenvolvimento ativo |
| Halo 2 (atual) | ECDLP sobre curvas Pasta | ~5 KB | **Não** | Sistema Orchard atual |
| Lattice SNARKs | MLWE | Pesquisa | **Sim** | Não pronto para produção |

### Ecossistema de Crates Rust

| Crate | Fonte | FIPS 203 | Verificada | Notas |
|-------|-------|----------|-----------|-------|
| `libcrux-ml-kem` | Cryspen | Sim | Formalmente verificada (hax/F*) | Maior garantia |
| `ml-kem` | RustCrypto | Sim | Tempo constante, não auditada | Compatibilidade com ecossistema |
| `fips203` | integritychain | Sim | Tempo constante | Rust puro, no_std |

## Resumo

```text
┌─────────────────────────────────────────────────────────────────────┐
│  RESUMO DE AMEAÇAS QUÂNTICAS PARA GROVEDB + ORCHARD                 │
│                                                                     │
│  SEGURO SOB SUPOSIÇÕES ATUAIS (baseado em hash):                    │
│    ✓ Blake3 árvores Merk, MMR, BulkAppendTree                       │
│    ✓ BLAKE2b KDF, PRF^expand                                        │
│    ✓ ChaCha20-Poly1305 encriptação simétrica                        │
│    ✓ Todas as cadeias de autenticação de provas GroveDB             │
│                                                                     │
│  CORRIGIR ANTES DE ARMAZENAR DADOS (HNDL retroativo):               │
│    ✗ Encriptação de notas (acordo de chaves ECDH) → KEM híbrido     │
│      exposto: cada conta com um endereço conhecido                  │
│      não exposto: compromissos de valor, out_ciphertext             │
│                                                                     │
│  CORRIGIR ANTES DOS COMPUTADORES QUÂNTICOS CHEGAREM (tempo real):   │
│    ~ Autorização de gasto → ML-DSA / SLH-DSA                        │
│    ~ Provas ZK → STARKs / Plonky3                                   │
│    ~ Sinsemilla → árvore Merkle baseada em hash                     │
│    ~ Vinculação dos compromissos de valor → com o sistema de provas │
│                                                                     │
│  LINHA TEMPORAL RECOMENDADA:                                        │
│    2026-2028: Projetar para atualizabilidade, versionar formatos    │
│               armazenados                                           │
│    2028-2030: Implantar KEM híbrido obrigatório para encriptação    │
│               de notas, com uma chave ML-KEM por contraparte e tags │
│    2035+: Migrar assinaturas e sistema de provas se necessário      │
└─────────────────────────────────────────────────────────────────────┘
```

---
