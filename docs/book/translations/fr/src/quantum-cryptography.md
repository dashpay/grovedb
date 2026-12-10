# Cryptographie Quantique — Analyse des Menaces Post-Quantiques

Ce chapitre analyse comment les ordinateurs quantiques affecteraient les primitives
cryptographiques utilisées dans GroveDB et les protocoles de transactions blindées
construits par-dessus (Orchard, Dash Platform). Il couvre quels composants sont
vulnérables, lesquels sont sûrs, ce que signifie "récolter maintenant, déchiffrer
plus tard" pour les données stockées, et quelles stratégies d'atténuation existent
— y compris les conceptions de KEM hybride.

## Deux Algorithmes Quantiques Importants

Seuls deux algorithmes quantiques sont pertinents pour la cryptographie en pratique :

**L'algorithme de Shor** résout le problème du logarithme discret (et la factorisation
d'entiers) en temps polynomial. Pour une courbe elliptique de 255 bits comme Pallas,
cela nécessite environ 510 qubits logiques — mais avec la surcharge de correction
d'erreurs, l'exigence réelle est d'environ 4 millions de qubits physiques.
L'algorithme de Shor **casse complètement** toute la cryptographie sur courbes
elliptiques, quelle que soit la taille de la clé.

**L'algorithme de Grover** fournit une accélération quadratique pour la recherche
par force brute. Une clé symétrique de 256 bits devient effectivement 128 bits.
Cependant, la profondeur de circuit pour l'algorithme de Grover sur un espace de
clés de 128 bits reste de 2^64 opérations quantiques — de nombreux cryptographes
pensent que cela ne sera jamais pratique sur du matériel réel en raison des limites
de décohérence. L'algorithme de Grover réduit les marges de sécurité mais ne casse
pas la cryptographie symétrique bien paramétrée.

| Algorithme | Cibles | Accélération | Impact pratique |
|------------|--------|-------------|-----------------|
| **Shor** | Logarithme discret ECC, factorisation RSA | Temps polynomial (accélération exponentielle par rapport au classique) | **Rupture totale** de l'ECC |
| **Grover** | Recherche de clés symétriques, préimage de hash | Quadratique (divise les bits de clé par deux) | 256-bit → 128-bit (toujours sûr) |

## Primitives Cryptographiques de GroveDB

GroveDB et le protocole blindé basé sur Orchard utilisent un mélange de primitives
de courbes elliptiques et de primitives symétriques/basées sur le hachage. Le tableau
ci-dessous classe chaque primitive selon sa vulnérabilité quantique :

### Vulnérable au Quantique (algorithme de Shor — 0 bits post-quantiques)

| Primitive | Utilisation | Ce qui est cassé |
|-----------|------------|-----------------|
| **Pallas ECDLP** | Engagements de notes (cmx), clés éphémères (epk/esk), clés de visualisation (ivk), clés de paiement (pk_d), dérivation de nullifieurs | Récupérer toute clé privée à partir de sa contrepartie publique |
| **Accord de clés ECDH** (Pallas) | Dérivation de clés de chiffrement symétriques pour les textes chiffrés de notes | Récupérer la clé de visualisation entrante à partir d'une adresse connue → déchiffrer chaque note envoyée à ce compte |
| **Hachage Sinsemilla** | Chemins Merkle du CommitmentTree, hachage dans le circuit | La résistance aux collisions dépend de l'ECDLP ; se dégrade quand Pallas est cassé |
| **Halo 2 IPA** | Système de preuves ZK (engagement polynomial sur les courbes Pasta) | Forger des preuves pour des déclarations fausses (contrefaçon, dépenses non autorisées) |
| **Engagements de Pedersen** | Engagements de valeur (cv_net) cachant les montants des transactions | Ouvrir un engagement sur une valeur différente (forger des preuves d'équilibre). Les montants restent cachés : l'engagement est parfaitement masquant |

### Sûr face au Quantique (algorithme de Grover — 128+ bits post-quantiques)

| Primitive | Utilisation | Sécurité post-quantique |
|-----------|------------|------------------------|
| **Blake3** | Hachages des noeuds d'arbres Merk, noeuds MMR, racines d'état de BulkAppendTree, préfixes de chemins de sous-arbres | 128-bit préimage, 128-bit seconde préimage |
| **BLAKE2b-256** | KDF pour la dérivation de clés symétriques, clé de chiffrement sortante, PRF^expand | 128-bit préimage |
| **ChaCha20-Poly1305** | Chiffre enc_ciphertext et out_ciphertext (clés de 256 bits) | 128-bit recherche de clé (sûr, mais le chemin de dérivation de clé via ECDH ne l'est pas) |
| **PRF^expand** (BLAKE2b-512) | Dérive esk, rcm, psi à partir de rseed | 128-bit sécurité PRF |

### Infrastructure de GroveDB : Considérée Sûre face au Quantique sous les Hypothèses Actuelles

Toutes les structures de données propres à GroveDB reposent exclusivement sur le
hachage Blake3, considéré comme résistant au quantique sous les hypothèses
cryptographiques actuelles :

- **Arbres AVL Merk** — hachages de noeuds, combined_value_hash, propagation du hash enfant
- **Arbres MMR** — hachages de noeuds internes, calcul des sommets, dérivation de la racine
- **BulkAppendTree** — chaînes de hachage de tampon, racines Merkle denses, MMR d'époques
- **Racine d'état du CommitmentTree** — `blake3("ct_state" || sinsemilla_root || bulk_state_root)`
- **Préfixes de chemins de sous-arbres** — hachage Blake3 des segments de chemin
- **Preuves V1** — chaînes d'authentification à travers la hiérarchie Merk

**Aucun changement nécessaire sur la base des attaques connues.** Les preuves d'arbres
Merk de GroveDB, les vérifications de cohérence de MMR, les racines d'époques de
BulkAppendTree et toutes les chaînes d'authentification de preuves V1 sont considérées
comme sécurisées contre les ordinateurs quantiques. L'infrastructure basée sur le hachage
est la partie la plus solide du système post-quantique, bien que les évaluations puissent
évoluer avec de nouvelles techniques cryptanalytiques.

## Menaces Rétroactives vs. en Temps Réel

Cette distinction est essentielle pour prioriser ce qu'il faut corriger et quand.

**Les menaces rétroactives** compromettent des données déjà stockées. Un adversaire
enregistre des données aujourd'hui et les déchiffre lorsque les ordinateurs quantiques
deviennent disponibles. Ces menaces **ne peuvent pas être atténuées après coup** — une
fois que les données sont sur la blockchain, elles ne peuvent pas être re-chiffrées
ni retirées.

**Les menaces en temps réel** n'affectent que les transactions créées dans le futur.
Un adversaire disposant d'un ordinateur quantique pourrait forger des signatures ou des
preuves, mais uniquement pour de nouvelles transactions. Les anciennes transactions ont
déjà été validées et confirmées par le réseau.

| Menace | Type | Ce qui est exposé | Urgence |
|--------|------|------------------|---------|
| **Déchiffrement de notes** (enc_ciphertext) | **Rétroactive** | Chaque note envoyée à un compte dont l'adversaire connaît l'une des adresses : quelle adresse, montant, mémo, rseed | **Élevée** — stocké en permanence |
| Engagements de valeur (cv_net) | Non rétroactive | Rien. L'engagement est parfaitement masquant, donc les montants restent cachés ; seule sa propriété de liaison est cassée (voir falsification de signature de liaison) | Aucune |
| Données de récupération de l'expéditeur (out_ciphertext) | Non rétroactive | Rien tant que la clé de visualisation sortante reste secrète : sa clé est une PRF BLAKE2b de `ovk`, pas un accord de clés | Aucune |
| Falsification d'autorisation de dépense | Temps réel | Pourrait forger de nouvelles signatures de dépense | Faible — mettre à jour avant l'arrivée de l'OQ |
| Falsification de preuves Halo 2 | Temps réel | Pourrait forger de nouvelles preuves (contrefaçon) | Faible — mettre à jour avant l'arrivée de l'OQ |
| Collision de Sinsemilla | Temps réel | Pourrait forger de nouveaux chemins Merkle | Faible — subsumée par la falsification de preuves |
| Falsification de signature de liaison | Temps réel | Pourrait forger de nouvelles preuves d'équilibre | Faible — mettre à jour avant l'arrivée de l'OQ |

### Qu'est-ce Qui Est Exactement Révélé ?

**Si le chiffrement de notes est cassé** (la menace HNDL principale) :

L'attaque part d'une adresse de paiement, pas de la blockchain. Une adresse est
`(d, pk_d)` avec `pk_d = [ivk] * g_d` et `g_d = DiversifyHash(d)`. Un adversaire
quantique qui détient une adresse d'un compte résout cette équation pour obtenir la
clé de visualisation entrante `ivk` avec l'algorithme de Shor. Avec `ivk`, il fait ce
que fait le portefeuille du propriétaire : pour chaque note stockée, il calcule
`[ivk] * epk`, dérive la clé symétrique et tente de déchiffrer `enc_ciphertext`.
Chaque note envoyée à **n'importe quelle** adresse de ce compte s'ouvre, car toutes
les adresses diversifiées d'un compte partagent un même `ivk`. Cela révèle le texte
clair complet de la note :

| Champ | Taille | Ce que cela révèle |
|-------|--------|-------------------|
| version | 1 byte | Version du protocole (non sensible) |
| diversifier | 11 bytes | Laquelle des adresses du compte a été payée |
| value | 8 bytes | Montant exact de la transaction |
| rseed | 32 bytes | L'aléa de la note (`esk`, `rcm`, `psi`) |
| memo | 36 bytes (DashMemo) | Données applicatives, potentiellement identifiantes |

Sans une adresse du compte du destinataire, l'enregistrement stocké ne donne à
l'adversaire rien à résoudre : `epk = [esk] * g_d` a deux inconnues, car ni `g_d` ni
`pk_d` ne sont stockés, et l'engagement de note masque les deux.

L'exposition se fait donc par compte, et elle dépend de qui connaît l'une des adresses
du compte :

- **Une adresse publiée**, comme l'adresse blindée d'un profil public. N'importe qui
  peut mener l'attaque contre ce compte.
- **Une adresse donnée à une contrepartie** : une plateforme d'échange, un commerçant,
  un contact. Cette contrepartie, et quiconque à qui elle a transmis l'adresse, peut
  la mener.
- **Une adresse qui a transité sous un accord de clés classique**, comme une adresse
  contenue dans un message chiffré avec un échange de clés sur courbe elliptique. Le
  même adversaire casse d'abord cet accord de clés et lit l'adresse.

Pour un tel compte, l'adversaire apprend chaque paiement entrant : son montant, son
mémo et l'adresse à laquelle il a été envoyé. Cela seul ne lui apprend pas quand une
note est dépensée. Le nullifieur d'une note dépend aussi de la clé de dérivation de
nullifieur `nk`, qui ne peut être récupérée ni à partir d'une adresse ni à partir de
`ivk`. (La monnaie rendue qu'un portefeuille envoie à une adresse sous le même `ivk`
est exposée comme toute autre note entrante, et elle marque la transaction qui l'a
produite comme appartenant au compte.)

**Les engagements de valeur ne sont pas une menace rétroactive.**

`cv_net = [v]*V + [rcv]*R` est un engagement de Pedersen avec un `rcv` aléatoire
frais. Il est parfaitement masquant : pour chaque montant candidat, il existe un `rcv`
qui donne le même point, donc résoudre des logarithmes discrets fournit une équation
à deux inconnues et n'apprend rien à l'adversaire sur `v`. Ce que l'algorithme de Shor
casse, c'est la **liaison** de l'engagement : l'adversaire peut ouvrir un engagement
sur un autre montant, ce qui correspond à la falsification d'équilibre en temps réel
listée ci-dessus.

**Les données de récupération de l'expéditeur ne sont pas non plus une menace rétroactive.**

`out_ciphertext` est chiffré sous une clé dérivée avec BLAKE2b à partir de la clé de
visualisation sortante `ovk` de l'expéditeur, de l'engagement de valeur, de
l'engagement de note et de `epk`. Aucun accord de clés n'intervient, et `ovk` n'a pas
de contrepartie publique, donc l'algorithme de Shor n'a rien à attaquer. Il ne s'ouvre
que pour quelqu'un qui détient `ovk`.

## L'Attaque "Récolter Maintenant, Déchiffrer Plus Tard"

C'est la menace quantique la plus urgente et la plus pratique.

**Modèle d'attaque :** Un adversaire étatique (ou toute partie disposant d'un stockage
suffisant) enregistre toutes les données de transactions blindées sur la blockchain
aujourd'hui. Ces données sont publiquement disponibles sur la blockchain et sont
immuables. L'adversaire collecte aussi les adresses de paiement partout où elles
apparaissent. Il attend un ordinateur quantique cryptographiquement pertinent (CRQC),
puis, pour chaque compte dont il détient une adresse :

```text
Étape 1: Prendre une adresse de paiement du compte, (d, pk_d) : publiée, reçue en
         tant que contrepartie, ou lue dans un message chiffré de façon classique.

Étape 2: Résoudre l'ECDLP sur Pallas via l'algorithme de Shor :
         pk_d = [ivk] * g_d,  g_d = DiversifyHash(d)  →  récupérer ivk

Étape 3: Lire chaque enregistrement stocké du BulkAppendTree du CommitmentTree :
         cmx (32) || rho (32) || cv_net (32) || epk (32) || enc_ciphertext (104) || out_ciphertext (80)

Étape 4: Calculer le secret partagé comme le ferait le portefeuille du destinataire :
         shared_secret = [ivk] * epk

Étape 5: Dériver la clé symétrique (BLAKE2b est sûr quantiquement, mais l'entrée est compromise) :
         K_enc = BLAKE2b-256("Zcash_OrchardKDF", shared_secret || epk)

Étape 6: Tenter de déchiffrer enc_ciphertext avec ChaCha20-Poly1305. Il s'ouvre pour
         chaque note envoyée à n'importe quelle adresse du compte :
         → version || diversifier || value || rseed || memo
```

Une seule exécution de Shor par compte suffit. Les étapes 3 à 6 sont le déchiffrement
par essai ordinaire qu'effectue un portefeuille, et ne nécessitent aucun ordinateur
quantique.

**Constat essentiel :** Le chiffrement symétrique (ChaCha20-Poly1305) est parfaitement
sûr face au quantique. La vulnérabilité réside entièrement dans le **chemin de
dérivation de la clé** — la clé symétrique est dérivée d'un secret partagé ECDH,
et l'ECDH est cassé par l'algorithme de Shor. L'attaquant ne casse pas le chiffrement ;
il récupère la clé.

**Rétroactivité :** Cette attaque est **entièrement rétroactive**. Chaque note déjà
stockée pour un compte devient lisible dès qu'un CRQC existe et que son opérateur
connaît l'une des adresses du compte, y compris une adresse qui ne devient connue que
plus tard. Les données ne peuvent pas être re-chiffrées ni protégées après coup. C'est
pourquoi cela doit être traité avant que les données ne soient stockées, pas après.

## Atténuation : KEM Hybride (ML-KEM + ECDH)

La défense contre le HNDL consiste à dériver la clé de chiffrement symétrique à
partir de **deux mécanismes indépendants d'accord de clés**, de sorte que la rupture
d'un seul soit insuffisante. C'est ce qu'on appelle un KEM hybride.

### ML-KEM-768 (CRYSTALS-Kyber)

ML-KEM est le mécanisme d'encapsulation de clés post-quantique standardisé par le
NIST (FIPS 203, août 2024), basé sur le problème Module Learning With Errors (MLWE).

| Paramètre | ML-KEM-512 | ML-KEM-768 | ML-KEM-1024 |
|-----------|-----------|-----------|------------|
| Clé publique (ek) | 800 bytes | **1,184 bytes** | 1,568 bytes |
| Texte chiffré (ct) | 768 bytes | **1,088 bytes** | 1,568 bytes |
| Secret partagé | 32 bytes | 32 bytes | 32 bytes |
| Catégorie NIST | 1 (128-bit) | **3 (192-bit)** | 5 (256-bit) |

**ML-KEM-768** est le choix recommandé — c'est le jeu de paramètres utilisé par
X-Wing, PQXDH de Signal et l'échange de clés hybride TLS de Chrome/Firefox. La
Catégorie 3 fournit une marge confortable contre les avancées futures en cryptanalyse
des réseaux.

### Comment Fonctionne le Schéma Hybride

**Flux actuel (vulnérable) :**

```text
Expéditeur :
  esk = PRF(rseed, rho)                    // déterministe à partir de la note
  epk = [esk] * g_d                         // point de courbe Pallas
  shared_secret = [esk] * pk_d              // ECDH (cassé par Shor)
  K_enc = BLAKE2b("Zcash_OrchardKDF", shared_secret || epk)
  enc_ciphertext = ChaCha20(K_enc, note_plaintext)
```

**Flux hybride (résistant au quantique) :**

```text
Expéditeur :
  esk = PRF(rseed, rho)                    // inchangé
  epk = [esk] * g_d                         // inchangé
  ss_ecdh = [esk] * pk_d                    // même ECDH

  (ct_pq, ss_pq) = ML-KEM-768.Encaps(ek_pq)  // NOUVEAU : KEM basé sur les réseaux
                                                // ek_pq de l'adresse du destinataire

  K_enc = BLAKE2b(                          // MODIFIÉ : combine les deux secrets
      "DashPlatform_HybridKDF",
      ss_ecdh || ss_pq || ct_pq || epk
  )

  enc_ciphertext = ChaCha20(K_enc, note_plaintext)  // inchangé
```

**Déchiffrement du destinataire :**

```text
Destinataire :
  ss_ecdh = [ivk] * epk                    // même ECDH (avec la clé de visualisation entrante)
  ss_pq = ML-KEM-768.Decaps(dk_pq, ct_pq)  // NOUVEAU : désencapsulation KEM
  K_enc = BLAKE2b("DashPlatform_HybridKDF", ss_ecdh || ss_pq || ct_pq || epk)
  note_plaintext = ChaCha20.Decrypt(K_enc, enc_ciphertext)
```

### Garantie de Sécurité

Le KEM combiné est sûr IND-CCA2 si **l'un ou l'autre** des KEM composants est
sécurisé. Cela est formellement prouvé par [Giacon, Heuer et Poettering (2018)](https://eprint.iacr.org/2018/024)
pour les combineurs de KEM utilisant un PRF (BLAKE2b est éligible), et indépendamment
par la [preuve de sécurité de X-Wing](https://eprint.iacr.org/2024/039).

| Scénario | ECDH | ML-KEM | Clé combinée | Statut |
|----------|------|--------|-------------|--------|
| Monde classique | Sûr | Sûr | **Sûr** | Les deux intacts |
| Le quantique casse l'ECC | **Cassé** | Sûr | **Sûr** | ML-KEM protège |
| Des avancées sur les réseaux cassent ML-KEM | Sûr | **Cassé** | **Sûr** | ECDH protège (comme aujourd'hui) |
| Les deux cassés | Cassé | Cassé | **Cassé** | Nécessite deux percées simultanées |

Pour l'attaque décrite plus haut, cela signifie que récupérer `ivk` à partir d'une
adresse n'ouvre plus rien : `K_enc` nécessite aussi `ss_pq`, qui nécessite la clé de
désencapsulation. Distribuer ou publier une adresse cesse d'être un risque rétroactif
pour le contenu des notes créées sous le schéma hybride.

Une exposition demeure, et elle concerne le moment où les notes ont été envoyées, pas
ce qu'elles contiennent. Une adresse créée pour une seule contrepartie permet à
quiconque l'obtient, à tout moment ultérieur, de calculer ses tags et de voir quelles
notes stockées lui ont été envoyées (voir
[Adresses, Associabilité et Détection des Notes](#addresses-linkability-and-note-detection)).
Une adresse publiée n'a pas cette exposition.

Les notes stockées avant le schéma hybride restent aussi exposées qu'elles l'étaient.

### Impact sur la Taille

Le KEM hybride ajoute le texte chiffré ML-KEM-768 (1,088 bytes) à chaque note
stockée et agrandit le texte chiffré sortant pour inclure le secret partagé ML-KEM
pour la récupération de l'expéditeur. Un tag de détection de 16 bytes, expliqué dans
[Adresses, Associabilité et Détection des Notes](#addresses-linkability-and-note-detection),
complète l'enregistrement :

**Enregistrement stocké par note :**

```text
┌──────────────────────────────────────────────────────────────────┐
│  Actuel (312 bytes)          Hybride (1,448 bytes)               │
│                                                                  │
│  cmx:             32         cmx:              32                │
│  rho:             32         rho:              32                │
│  cv_net:          32         cv_net:           32                │
│  epk:             32         epk:              32                │
│  enc_ciphertext: 104         ct_pq:         1,088  ← NOUVEAU     │
│  out_ciphertext:  80         tag:              16  ← NOUVEAU     │
│                              enc_ciphertext:  104                │
│                              out_ciphertext:  112  ← +32         │
│  ─────────────────           ──────────────────────              │
│  Total:          312         Total:          1,448  (4.6x)       │
└──────────────────────────────────────────────────────────────────┘
```

**Stockage à grande échelle :**

| Notes | Actuel (312 B) | Hybride (1,448 B) | Delta |
|-------|----------------|-------------------|-------|
| 100,000 | 29.8 MB | 138 MB | +108 MB |
| 1,000,000 | 298 MB | 1.35 GB | +1.06 GB |
| 10,000,000 | 2.91 GB | 13.5 GB | +10.6 GB |

**Taille d'adresse :**

```text
Actuel :  diversifier (11) + pk_d (32) = 43 bytes
Hybride : diversifier (11) + pk_d (32) + ek_pq (1,184) = 1,227 bytes
```

La clé publique ML-KEM de 1,184 bytes doit être incluse dans l'adresse pour que les
expéditeurs puissent effectuer l'encapsulation. Avec environ 1,960 caractères Bech32m,
c'est volumineux mais cela tient encore dans un code QR (maximum ~2,953 caractères
alphanumériques). L'adresse indique aussi s'il s'agit d'une adresse publiée ou d'une
adresse de contrepartie, ce qui détermine comment son expéditeur remplit le tag.

### Gestion des Clés

Chaque paire de clés ML-KEM est dérivée de manière déterministe à partir de la clé
de dépense, via une racine unique. Un compte possède plus d'une paire de clés ; la
section suivante explique pourquoi.

```text
SpendingKey (sk) [32 bytes]
  |
  +-> ... (toute la dérivation de clés Orchard existante inchangée)
  |
  +-> kem_root = PRF^expand(sk, [T_KEM])[0..32]
        |
        +-> clé du compte :          d || z = PRF^expand(kem_root, [0x00])
        +-> clé de contrepartie :    d || z = PRF^expand(kem_root, [0x01] || context)
              |
              +-> (ek_pq, dk_pq) = ML-KEM-768.KeyGen(d, z)
                    ek_pq: 1,184 bytes (publique, incluse dans l'adresse)
                    dk_pq: 2,400 bytes (privée, reconstruite à partir de d || z au besoin)
```

`PRF^expand` renvoie 64 bytes, soit exactement la graine `d || z` que prend la
génération de clés FIPS 203. `context` est une valeur de 32 bytes qui désigne une
relation avec une contrepartie. L'application la choisit, et ce doit être une valeur
qu'un portefeuille restauré peut recalculer à partir de données qu'il peut encore lire.

`T_KEM` est un byte de domaine qui n'est pas encore attribué. Ce doit être un byte que
`PRF^expand` n'utilise pas déjà. Une version antérieure de ce chapitre montrait
`0x09` et `0x0A` ; `0x09` est déjà pris, il dérive `psi` à partir de `rseed`.

**Aucun changement de sauvegarde nécessaire.** La phrase de récupération de 24 mots
existante couvre chaque clé ML-KEM car elles sont toutes dérivées de la clé de dépense
de manière déterministe. La récupération de portefeuille fonctionne comme avant, à
condition que chaque `context` puisse être recalculé.

**Clés de visualisation.** Un appareil qui ne fait que surveiller les paiements a
besoin de `kem_root`, 32 bytes, en plus de la clé de visualisation entrante. À partir
de `kem_root`, l'appareil reconstruit la clé de désencapsulation du compte. Pour une
clé de contrepartie, il lui faut aussi le `context` de cette contrepartie : soit il
peut lire les données à partir desquelles le portefeuille calcule `context`, soit le
portefeuille lui transmet les contextes. Sans un `context`, l'appareil ne peut dériver
ni la clé ni les tags de cette contrepartie, et ne voit pas ces paiements.

### Adresses, Associabilité et Détection des Notes {#addresses-linkability-and-note-detection}

#### Le Problème

Orchard donne à un compte un nombre quelconque d'adresses impossibles à distinguer.
Une adresse est `(d, pk_d)` avec `pk_d = [ivk] * g_d` : le même secret appliqué à un
point de base différent pour chaque diversifier `d`. Personne sans `ivk` ne peut dire
que deux telles adresses vont ensemble, et le portefeuille trouve les paiements vers
toutes ces adresses avec un seul déchiffrement par essai par note.

ML-KEM n'a pas d'opération de ce type. Une clé de désencapsulation a une seule clé
d'encapsulation. Si chaque adresse d'un compte portait le même `ek_pq`, quiconque
détient deux adresses du compte pourrait les associer en comparant ces 1,184 bytes.

L'ampleur de ce problème :

- **Rien n'apparaît sur la blockchain.** Les enregistrements du pool ne contiennent
  aucune adresse, et un texte chiffré ML-KEM n'est pas censé identifier la clé pour
  laquelle il a été créé. Cette propriété (anonymat, ou confidentialité de la clé)
  est prouvée pour Kyber du 3e tour par
  [Maram et Xagawa](https://eprint.iacr.org/2022/1696). Nous ne connaissons pas
  encore de preuve publiée pour le schéma FIPS 203 final.
- **Seules les personnes qui détiennent deux adresses peuvent les associer.** Un
  commerçant et une plateforme d'échange comparant les adresses qu'un même client
  leur a données constituent le cas typique.
- **C'est une perte uniquement face aux adversaires classiques.** Un adversaire
  quantique détenant deux adresses les associe dès aujourd'hui : il récupère `ivk` à
  partir de l'une et vérifie `pk_d' = [ivk] * g_d'` sur l'autre.

#### Conception Proposée : une Clé par Contrepartie, Trouvée par un Tag

Une adresse porte sa propre clé ML-KEM, et la clé dépend de la personne à qui
l'adresse est destinée.

| Type d'adresse | Clé ML-KEM | Qui peut la détenir | Comment le portefeuille trouve ses notes |
|----------------|-----------|---------------------|------------------------------------------|
| **Publiée** | La clé du compte | N'importe qui | Par déchiffrement par essai |
| **Contrepartie** | Une nouvelle paire de clés pour cette contrepartie, issue de `context` | Une seule contrepartie | Par le tag de la note |

La monnaie rendue va à une adresse propre au portefeuille sous la clé du compte, et
elle est trouvée par le même déchiffrement par essai.

Deux adresses de contrepartie d'un même compte, créées pour des contextes
différents, ne partagent rien qui puisse être comparé : leurs `pk_d` sont non
associables comme aujourd'hui, et leurs `ek_pq` sont des clés indépendantes. Deux
adresses créées pour le même `context` portent le même `ek_pq`, c'est pourquoi un
`context` désigne une seule relation et n'est jamais réutilisé pour une autre. Le
format d'adresse fait les mêmes 1,227 bytes pour chaque type. Le type d'adresse
indique de quel type il s'agit, car un expéditeur traite le tag différemment.

Des clés indépendantes ont un coût : aucune clé de désencapsulation unique n'ouvre
toutes les notes, donc le portefeuille doit savoir pour quelle clé une note a été
créée avant d'essayer. C'est à cela que sert le tag.

**Le tag.** Chaque note stockée porte un tag de 16 bytes en clair.

```text
Adresse de contrepartie (l'expéditeur et le destinataire détiennent tous deux ek_pq) :
  k_tag = BLAKE2b-256("DashPlatform_TagKey", ek_pq)
  tag_n = BLAKE2b("DashPlatform_NoteTag", k_tag || n)[0..16]     n = 0, 1, 2, ...

Adresse publiée, monnaie rendue et notes factices :
  tag   = 16 bytes aléatoires
```

L'expéditeur utilise chaque `n` une fois puis passe au suivant. Les deux côtés
travaillent avec une même taille de fenêtre `W`, une constante du protocole :

- L'expéditeur n'utilise jamais un `n` situé à `W` ou plus au-delà du plus grand `n`
  de ses propres notes stockées. Une note stockée est celle de l'expéditeur lorsque
  son `out_ciphertext` s'ouvre sous la clé de visualisation sortante de l'expéditeur ;
  un tag correspondant ne suffit pas, car n'importe qui peut copier un tag.
- Le destinataire conserve, pour chaque clé de contrepartie, les tags jusqu'à `W`
  au-delà du plus grand `n` déchiffré, dans une table de correspondance.

Le destinataire déchiffre chaque note que l'expéditeur compte, et peut-être davantage,
puisque toute autre personne détenant l'adresse peut aussi la payer et que
l'expéditeur ne compte pas ces notes. Le plus grand `n` que le destinataire a
déchiffré n'est donc jamais inférieur à celui de l'expéditeur, si bien que chaque tag
qu'un expéditeur honnête peut utiliser se trouve dans la table du destinataire, à
condition que le destinataire lise les notes stockées dans l'ordre où elles ont été
stockées (voir les règles ci-dessous).

```text
Pour chaque note stockée :
  ss_ecdh = [ivk] * epk                   // une fois ; ne dépend pas de la clé ML-KEM
  1. Chercher le tag. En cas de correspondance, la table désigne la clé de contrepartie :
       ss_pq = ML-KEM-768.Decaps(dk_pq de cette contrepartie, ct_pq)
       déchiffrer ; en cas de succès, étendre la fenêtre de cette contrepartie.
  2. Sans correspondance, ou si cela n'a pas déchiffré, essayer la clé du compte :
       ss_pq = ML-KEM-768.Decaps(dk_pq du compte, ct_pq)
       déchiffrer.
```

Règles dont dépend la conception :

- **Chaque note porte un tag.** Une note sans tag se remarquerait. Un paiement vers
  une adresse publiée, la monnaie rendue et les notes factices portent des bytes
  aléatoires.
- **Un expéditeur utilise un tag une seule fois.** Deux notes avec le même tag
  semblent liées. C'est une obligation de l'expéditeur que rien n'impose, et un
  compteur ne peut pas toujours la respecter ; les cas sont listés ci-dessous.
- **Une correspondance qui ne déchiffre pas ne change rien.** N'importe qui peut
  copier un tag qu'il a vu sur une note à lui, donc seule une note qui déchiffre fait
  avancer la fenêtre. La table conserve les tags déjà utilisés, donc une note qui en
  répète un est quand même trouvée.
- **Une note au-delà de la fenêtre est manquée.** C'est pourquoi la borne de
  l'expéditeur et la table du destinataire utilisent le même `W`.
- **Le destinataire lit les notes stockées dans l'ordre où elles ont été
  stockées.** La borne de l'expéditeur ne compte que les notes déjà stockées, donc
  la note qui permet un `n` plus grand est toujours stockée avant la note qui
  l'utilise. Un portefeuille qui parcourt les notes dans un autre ordre, les plus
  récentes d'abord par exemple, doit réessayer les notes qu'il n'a pas pu ouvrir
  chaque fois qu'une fenêtre avance.
- **Les portefeuilles comparent les tags localement.** Un portefeuille qui demande à
  un serveur les notes portant des tags donnés indique à ce serveur quelles notes
  sont les siennes.
- **Une adresse de contrepartie est remise à une seule contrepartie.** Quiconque la
  détient peut calculer ses tags et ainsi reconnaître chaque paiement qui lui est
  fait.
- **Une adresse de contrepartie transite par un canal post-quantique.** Quelqu'un qui
  la lit en transit apprend aussi ses tags.
- **Le tag et `ct_pq` sont couverts par le hachage de signature du bundle**, comme le
  sont aujourd'hui les textes chiffrés, donc aucun des deux ne peut être modifié en
  transit.

Un expéditeur restauré à partir de sa graine n'a aucune trace des `n` qu'il a
utilisés. Il calcule `tag_0, tag_1, ...` pour l'adresse et cherche chacun parmi les
notes stockées, en ne comptant une note que lorsqu'elle est la sienne. La recherche
s'arrête après `W` compteurs consécutifs sans aucune : la borne de l'expéditeur
garantit qu'aucun écart entre deux de ses notes stockées ne peut être aussi long.
L'expéditeur continue ensuite avec une marge fixe au-delà du plus grand `n` trouvé.
La marge est nécessaire car une transaction envoyée avant la restauration peut être
encore en attente, et son tag n'est pas encore visible. La marge est d'au plus
`W - 2`, ce qui maintient l'expéditeur dans sa borne.

Un compteur ne peut pas exclure toute répétition. Le même `n` est choisi deux fois
lorsque :

- deux appareils d'un même expéditeur paient la même contrepartie alors que le
  paiement de l'un est encore en attente, ou pas encore vu par l'autre ;
- un expéditeur restauré avait plus de transactions en attente que la marge ne le
  permet ;
- un expéditeur est restauré une seconde fois, ou sur un second appareil, alors qu'un
  paiement effectué depuis la première restauration est encore en attente. La
  recherche trouve le même plus grand `n` et la marge fixe mène au même choix, donc
  un seul paiement en attente suffit.

Un tag répété ne fait pas perdre de paiement : le destinataire trouve les deux notes.
Pour un observateur, il suggère que les deux notes sont liées, même expéditeur et
même contrepartie, sans montrer qui ils sont. Ce n'est pas une preuve, car n'importe
qui peut copier un tag qu'il a vu sur une note à lui. Un tag lié à la note, décrit
dans les alternatives, ne peut pas se répéter.

Le tag est le champ de 16 bytes de l'enregistrement stocké présenté dans Impact sur
la Taille.

#### Ce que Chaque Partie Peut Apprendre

| Qui | Ce qu'il apprend |
|-----|------------------|
| Observateur de la blockchain | Rien à partir d'une seule note : un tag semble aléatoire, et le texte chiffré n'identifie pas sa clé (sous réserve de la preuve d'anonymat ci-dessus). Deux notes avec le même tag suggèrent qu'elles sont liées |
| Une contrepartie | Quelles notes ont été envoyées à l'adresse qui lui a été donnée : ses propres paiements |
| Quelqu'un d'autre qui obtient une adresse de contrepartie | Quelles notes ont été envoyées à cette adresse, et quand. Pas leur contenu |
| Deux contreparties comparant leurs adresses | Rien, classiquement. Un adversaire quantique les associe via `ivk`, comme aujourd'hui |
| Quiconque détient l'adresse publiée | Comment la payer. Pas quelles notes lui ont été envoyées |
| Un adversaire quantique détenant n'importe quelle adresse | `ivk`. À lui seul, cela n'ouvre plus aucune note, car chaque clé nécessite aussi `ss_pq` |

#### Coût d'Analyse

Ces chiffres appliquent les estimations par étape de la section suivante à chaque
conception. Il s'agit d'arithmétique sur des estimations, pas de mesures.

| Conception | Travail par note stockée | 100,000 notes |
|------------|--------------------------|---------------|
| Aujourd'hui | 1 ECDH | ~10 s |
| Une clé par compte | 1 ECDH + 1 Decaps | ~14 s |
| Clé par contrepartie avec tags | 1 recherche + 1 ECDH + 1 Decaps | ~14 s |
| Clé par contrepartie sans tags, 50 contreparties | 1 ECDH + 50 Decaps | ~3.5 min |
| Compte par contrepartie sans tags, 50 contreparties | 50 ECDH + 50 Decaps | ~12 min |

Avec les tags, le nombre de contreparties n'entre pas dans le coût. La ligne compte
une désencapsulation par note. Une note qui copie un tag connu sans déchiffrer coûte
une désencapsulation de plus, environ 40 us, car le portefeuille essaie alors aussi
la clé du compte ; l'ECDH n'est pas répété. Quiconque fait cela paie une note à
chaque fois.

#### Alternatives Envisagées

- **Une clé par compte.** La conception la plus simple, et ce que ce chapitre
  proposait d'abord. Les détenteurs de deux adresses peuvent les associer. C'est
  acceptable lorsque l'on sait déjà que chaque adresse d'un compte appartient à un
  même propriétaire.
- **Un compte par contrepartie.** Rien n'est partagé, pas même `ivk`, donc les
  adresses restent non associables même face à un adversaire quantique. Cela
  multiplie le matériel de clés, nécessite des tags ou un déchiffrement par essai par
  compte, et un paiement qui puise dans des notes reçues de deux contreparties
  nécessite deux clés de dépense dans un même bundle.
- **Un tag lié à la note, et non à un compteur.**
  `tag = BLAKE2b("DashPlatform_NoteTag", k_tag || rho)[0..16]`, avec le `rho` de la
  note elle-même, qui est stocké à côté d'elle. Un `rho` est le nullifieur révélé par
  l'action de la note, donc il ne se répète pas tant que le pool enregistre le
  nullifieur de chaque action, y compris les dépenses factices des bundles ne
  contenant que des sorties (Dash Platform le fait à partir de la version de
  protocole 14). L'expéditeur ne tient alors aucun compteur, un tag ne peut pas
  apparaître deux fois, et un tag copié sur une autre note ne correspond à rien. Le
  prix est que le destinataire ne peut plus chercher un tag dans une table :
  pour chaque note stockée, il calcule un hachage par clé de contrepartie. À
  ~0.5 us par BLAKE2b, comme le suppose la section suivante, cela fait ~25 us par
  note pour 50 contreparties et ~500 us pour 1,000, contre ~141 us pour le
  déchiffrement par essai. Le compteur rend l'analyse indépendante du nombre de
  contreparties ; le tag lié à la note rend l'expéditeur sans état et exclut les
  répétitions.
- **Plusieurs clés d'encapsulation pour une clé de désencapsulation.** Ce serait une
  vraie diversification. ML-KEM tel que standardisé ne l'offre pas, et nous n'avons
  trouvé aucune construction publiée, donc la conception ne s'appuie sur aucune.

La conception Tachyon de Zcash prend la même direction : une adresse est une clé de
paiement plus une clé d'encapsulation ML-KEM, générée à neuf pour chaque expéditeur,
et les notes sont découvertes par des tags (voir la
[description de Tachyon](https://github.com/tachyon-zcash/tachyon/pull/129)).

#### Exemple : DashPay

Une demande de contact DashPay porte déjà une adresse blindée destinée à ce seul
contact, dérivée de la clé unique de la demande. Un hachage de cette même clé unique
peut servir de `context`, et la demande porte l'adresse de contrepartie avec sa clé
ML-KEM. Le chiffrement propre à la demande doit alors être post-quantique, ce que
l'échange de clés secp256k1 de DIP-15 n'est pas. L'adresse blindée d'un profil public
est une adresse publiée.

#### Questions Ouvertes

- L'anonymat des textes chiffrés ML-KEM sous FIPS 203, comme indiqué plus haut.
- Si le tag suit un compteur ou est lié à la note. Avec un compteur : comment un
  expéditeur disposant de plusieurs appareils évite d'utiliser deux fois un même `n`.
- La taille du tag, la taille de fenêtre `W` et la marge après une restauration.
- Ce qui est remis à un appareil en lecture seule : `kem_root` et les contextes, ou
  seulement les graines de certaines clés.
- Les séparateurs de domaine.

Rien de tout cela n'a encore été examiné par un cryptographe.

### Performance de Déchiffrement par Essai

| Étape | Actuel | Hybride | Delta |
|-------|--------|---------|-------|
| Pallas ECDH | ~100 us | ~100 us | — |
| ML-KEM-768 Decaps | — | ~40 us | +40 us |
| BLAKE2b KDF | ~0.5 us | ~1 us | — |
| ChaCha20 (52 bytes) | ~0.1 us | ~0.1 us | — |
| **Total par note** | **~101 us** | **~141 us** | **+40% de surcharge** |

Analyse de 100,000 notes : ~10.1 sec → ~14.1 sec. La surcharge est significative mais
pas prohibitive. La désencapsulation ML-KEM est en temps constant sans avantage de
traitement par lots (contrairement aux opérations sur courbes elliptiques), elle évolue
donc linéairement.

### Impact sur les Circuits ZK

**Aucun.** Le KEM hybride est entièrement dans la couche de transport/chiffrement. Le
circuit Halo 2 prouve l'existence des notes, la correction des nullifieurs et l'équilibre
des valeurs — il ne prouve rien concernant le chiffrement. Aucun changement aux clés
de preuve, clés de vérification ni aux contraintes de circuit.

### Comparaison avec l'Industrie

| Système | Approche | Statut |
|---------|----------|--------|
| **Signal** (PQXDH) | X25519 + ML-KEM-768, obligatoire pour tous les utilisateurs | **Déployé** (2023) |
| **Chrome/Firefox TLS** | X25519 + ML-KEM-768 échange de clés hybride | **Déployé** (2024) |
| **X-Wing** (brouillon IETF) | X25519 + ML-KEM-768, combineur dédié | Brouillon de standard |
| **Zcash** | [ZIP 2005](https://zips.z.cash/zip-2005) : récupérabilité quantique des fonds dans un nouveau pool, qui ne protège pas le contenu des notes. Tachyon : une adresse par expéditeur, chacune avec sa propre clé ML-KEM | ZIP 2005 finalisé ; Tachyon en conception |
| **Dash Platform** | Pallas ECDH + ML-KEM-768 (proposé) | Phase de conception |

## Quand Déployer

### La Question du Calendrier

- **État actuel (2026) :** Aucun ordinateur quantique ne peut casser l'ECC à 255 bits.
  La plus grande factorisation quantique démontrée : ~50 bits. Écart : ordres de grandeur.
- **Court terme (2030-2035) :** Les feuilles de route matérielles d'IBM, Google,
  Quantinuum visent des millions de qubits. Les implémentations et jeux de paramètres
  ML-KEM auront mûri.
- **Moyen terme (2035-2050) :** La plupart des estimations situent l'arrivée de la
  CRQC dans cette fenêtre. Les données HNDL collectées aujourd'hui sont à risque.
- **Long terme (2050+) :** Consensus parmi les cryptographes : les ordinateurs
  quantiques à grande échelle sont une question de "quand", pas de "si".

### Stratégie Recommandée

**1. Concevoir pour l'évolutivité dès maintenant.** S'assurer que le format
d'enregistrement stocké, la structure `TransmittedNoteCiphertext` et la disposition
des entrées du BulkAppendTree sont versionnés et extensibles. C'est peu coûteux et
préserve l'option d'ajouter plus tard le texte chiffré du KEM hybride et le tag de
détection.

**2. Déployer le KEM hybride quand il est prêt, le rendre obligatoire.** Ne pas offrir
deux pools (classique et hybride). Diviser l'ensemble d'anonymat annule l'objectif des
transactions blindées — les utilisateurs se cachant parmi un groupe plus petit ont
moins de confidentialité, pas plus. Lors du déploiement, chaque note utilise le
schéma hybride et porte un tag.

**3. Viser la fenêtre 2028-2030.** C'est bien avant toute menace quantique réaliste
mais après que les implémentations de ML-KEM et les tailles de paramètres se soient
stabilisées. Cela permet également d'apprendre de l'expérience de déploiement de
Zcash et Signal.

**4. Surveiller les événements déclencheurs :**
- Le NIST ou la NSA imposant des délais de migration post-quantique
- Des avancées significatives dans le matériel quantique (>100,000 qubits physiques
  avec correction d'erreurs)
- Des avancées cryptanalytiques contre les problèmes de réseaux (affecteraient le
  choix de ML-KEM)

### Ce Qui Ne Nécessite Pas d'Action Urgente

| Composant | Pourquoi cela peut attendre |
|-----------|---------------------------|
| Signatures d'autorisation de dépense | La falsification est en temps réel, pas rétroactive. Passer à ML-DSA/SLH-DSA avant l'arrivée de la CRQC. |
| Système de preuves Halo 2 | La falsification de preuves est en temps réel. Migrer vers un système basé sur STARK si nécessaire. |
| Résistance aux collisions de Sinsemilla | Utile uniquement pour de nouvelles attaques, pas rétroactives. Subsumée par la migration du système de preuves. |
| Engagements de valeur | Leur propriété de masquage ne repose sur aucune hypothèse de difficulté, donc les montants restent cachés. Seule la liaison est cassée, et cela en temps réel. Subsumée par la migration du système de preuves. |
| Infrastructure GroveDB Merk/MMR/Blake3 | **Déjà sûre face au quantique sous les hypothèses cryptographiques actuelles.** Aucune action nécessaire basée sur les attaques connues. |

## Référence des Alternatives Post-Quantiques

### Pour le Chiffrement (remplacement de l'ECDH)

| Schéma | Type | Clé publique | Texte chiffré | Catégorie NIST | Notes |
|--------|------|-------------|--------------|----------------|-------|
| ML-KEM-768 | Lattice (MLWE) | 1,184 B | 1,088 B | 3 (192-bit) | FIPS 203, standard industriel |
| ML-KEM-512 | Lattice (MLWE) | 800 B | 768 B | 1 (128-bit) | Plus petit, marge inférieure |
| ML-KEM-1024 | Lattice (MLWE) | 1,568 B | 1,568 B | 5 (256-bit) | Excessif pour l'hybride |

### Pour les Signatures (remplacement de RedPallas/Schnorr)

| Schéma | Type | Clé publique | Signature | Catégorie NIST | Notes |
|--------|------|-------------|----------|----------------|-------|
| ML-DSA-65 (Dilithium) | Lattice | 1,952 B | 3,293 B | 3 | FIPS 204, rapide |
| SLH-DSA (SPHINCS+) | Basé sur le hachage | 32-64 B | 7,856-49,856 B | 1-5 | FIPS 205, conservateur |
| XMSS/LMS | Basé sur le hachage (à état) | 60 B | 2,500 B | variable | À état — réutiliser = casser |

### Pour les Preuves ZK (remplacement de Halo 2)

| Système | Hypothèse | Taille de preuve | Post-quantique | Notes |
|---------|-----------|-----------------|----------------|-------|
| STARKs | Fonctions de hachage (résistance aux collisions) | ~100-400 KB | **Oui** | Utilisé par StarkNet |
| Plonky3 | FRI (engagement polynomial basé sur le hachage) | ~50-200 KB | **Oui** | Développement actif |
| Halo 2 (actuel) | ECDLP sur les courbes Pasta | ~5 KB | **Non** | Système actuel d'Orchard |
| Lattice SNARKs | MLWE | Recherche | **Oui** | Pas prêt pour la production |

### Écosystème de Crates Rust

| Crate | Source | FIPS 203 | Vérifié | Notes |
|-------|--------|----------|---------|-------|
| `libcrux-ml-kem` | Cryspen | Oui | Formellement vérifié (hax/F*) | Plus haute assurance |
| `ml-kem` | RustCrypto | Oui | Temps constant, non audité | Compatibilité écosystème |
| `fips203` | integritychain | Oui | Temps constant | Rust pur, no_std |

## Résumé

```text
┌─────────────────────────────────────────────────────────────────────┐
│  RÉSUMÉ DES MENACES QUANTIQUES POUR GROVEDB + ORCHARD               │
│                                                                     │
│  SÛR SOUS LES HYPOTHÈSES ACTUELLES (basé sur le hachage) :          │
│    ✓ Arbres Merk Blake3, MMR, BulkAppendTree                        │
│    ✓ BLAKE2b KDF, PRF^expand                                        │
│    ✓ Chiffrement symétrique ChaCha20-Poly1305                       │
│    ✓ Toutes les chaînes d'authentification de preuves GroveDB       │
│                                                                     │
│  CORRIGER AVANT LE STOCKAGE DES DONNÉES (HNDL rétroactif) :         │
│    ✗ Chiffrement de notes (accord de clés ECDH) → KEM Hybride       │
│      exposé : chaque compte dont une adresse est connue             │
│      non exposé : engagements de valeur, out_ciphertext             │
│                                                                     │
│  CORRIGER AVANT L'ARRIVÉE DES ORDINATEURS QUANTIQUES                │
│  (temps réel uniquement) :                                          │
│    ~ Autorisation de dépense → ML-DSA / SLH-DSA                     │
│    ~ Preuves ZK → STARKs / Plonky3                                  │
│    ~ Sinsemilla → arbre Merkle basé sur le hachage                  │
│    ~ Liaison des engagements de valeur → avec le système de preuves │
│                                                                     │
│  CALENDRIER RECOMMANDÉ :                                            │
│    2026-2028 : Concevoir pour l'évolutivité, versionner les formats │
│    2028-2030 : Déployer le KEM hybride obligatoire pour le chiffr.  │
│                avec une clé ML-KEM par contrepartie et des tags     │
│    2035+ : Migrer les signatures et le système de preuves si besoin │
└─────────────────────────────────────────────────────────────────────┘
```

---
