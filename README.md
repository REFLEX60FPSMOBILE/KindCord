# KindCord

**KindCord** est une version modifiée de [Vencord](https://github.com/Vendicated/Vencord),
réécrite en Rust, compatible avec **Discord Phoenix** (le nouveau client Discord
en Rust/GPUI) et **Discord Electron** (la version classique).

Dépôt : https://github.com/REFLEX60FPSMOBILE/KindCord

Vencord original est un mod TypeScript : il s'injecte dans le JavaScript de
Discord Electron et réécrit les fonctions du client. Discord Phoenix n'a ni
Electron ni JavaScript : il n'y a rien à patcher de cette façon (l'issue
[Vendicated/Vencord#4890](https://github.com/Vendicated/Vencord/issues/4890)
propose ce support et elle a été fermée « not planned »).

KindCord prend donc un autre chemin : un **proxy local** voit passer le trafic
que les deux clients échangent avec Discord (API REST et Gateway), et des
**plugins Rust** le lisent et le modifient. Une **interface web locale** permet
de consulter l'historique et de changer les plugins à chaud. Une petite
bibliothèque native optionnelle (`kindcord-inject`) transmet l'état de la touche
Maj pour `NoReplyMention`.

## Installation

### Linux (installateur)

```sh
curl -fsSL https://raw.githubusercontent.com/REFLEX60FPSMOBILE/KindCord/main/install.sh | sh
```

L'installateur KindCord :

- télécharge la dernière version publiée (`kindcord-<plateforme>.tar.gz`) et
  sa somme de contrôle `.sha256` depuis les releases GitHub, vérifie la somme
  avant d'extraire l'archive (un téléchargement altéré ou incomplet est
  refusé) ; s'il n'y a pas de version publiée pour la plateforme, il compile
  depuis les sources (Rust requis : https://rustup.rs) ;
- installe `kindcord`, `libkindcord_inject.so` et le script `install.sh` dans
  `~/.local/opt/kindcord` ;
- crée la commande `~/.local/bin/kindcord` ;
- ajoute l'icône et deux lanceurs au menu d'applications : **Discord Phoenix
  (KindCord)** et **Discord (KindCord)** ;
- ne demande pas les droits administrateur et ne modifie pas le binaire de
  Discord : les lanceurs démarrent Discord derrière le proxy KindCord.

Depuis un clone du dépôt, `sh ./install.sh` fait la même chose (sans pipe).

Options de `install.sh` :

| Commande | Effet |
|---|---|
| `sh install.sh` | installe ou met à jour (release GitHub, sinon compilation depuis les sources) |
| `sh install.sh --local` | installe la version du dossier courant (compile si besoin) |
| `sh install.sh --from-source` | force la compilation depuis le dépôt GitHub |
| `sh install.sh --status` | affiche ce qui est installé |
| `sh install.sh --uninstall` | désinstalle (garde les réglages et l'historique) |
| `sh install.sh --uninstall --purge` | désinstalle et supprime aussi les réglages et l'historique |
| `--no-desktop` | ne crée pas les lanceurs du menu d'applications |
| `--help` | aide |

Variables : `KINDCORD_INSTALL_DIR` (défaut `~/.local/opt/kindcord`),
`KINDCORD_BIN_DIR` (défaut `~/.local/bin`), `KINDCORD_VERSION` (tag de release à
télécharger, défaut : dernière release), `KINDCORD_REPO` (dépôt GitHub).

Après l'installation : lancez **Discord Phoenix (KindCord)** ou **Discord
(KindCord)** depuis le menu, ou `kindcord run` dans un terminal. Au premier
lancement, KindCord crée son autorité de certification locale dans
`~/.config/kindcord/ca` et affiche l'adresse de l'interface web.

Pour mettre à jour : `kindcord update` (ou `kindcord update --from-source`).
La commande relance le script d'installation conservé dans
`~/.local/opt/kindcord/share/install.sh` (ou le télécharge depuis la dernière
release s'il est absent), avec la même vérification SHA-256.

### Compiler soi-même

```sh
cargo build --release
# binaires : target/release/kindcord et target/release/libkindcord_inject.so

cargo test --workspace
# test réseau optionnel contre le vrai discord.com :
cargo test -p kindcord-proxy --test e2e -- --ignored
```

Prérequis : Rust stable récent (1.86 ou plus ; testé avec 1.100). La CI
compile et teste Linux x86-64 et Linux ARM64 (`aarch64`) ; le code
Windows/macOS est prévu (chemins de détection, variables d'environnement)
mais n'a pas été exécuté ici, et l'installateur Linux/macOS est fourni pour
Linux (paquets Linux x86-64 et Linux ARM64 publiés par la CI).

### Releases automatiques

Le workflow GitHub Actions `.github/workflows/release.yml` lance les tests
sur une matrice Linux x86-64 (`ubuntu-latest`) et Linux ARM64
(`ubuntu-24.04-arm`), compile, puis publie pour chaque cible
`kindcord-linux-<arch>.tar.gz` et sa somme `kindcord-linux-<arch>.tar.gz.sha256`,
plus `install.sh` :

- chaque push sur `main` (ou un lancement manuel du workflow) crée ou met à jour
  la release `devbuild` utilisée par `install.sh` ;
- pousser un tag `v*` (par exemple `git tag v0.1.0 && git push origin v0.1.0`)
  crée la release versionnée correspondante.

Pour vérifier un téléchargement à la main :
`sha256sum -c kindcord-linux-x86_64.tar.gz.sha256`.

## Fonctionnement

```
Discord Phoenix / Discord Electron
        │  --proxy-server=http://127.0.0.1:PORT   (+ SSL_CERT_FILE pour le certificat local)
        ▼
Proxy KindCord (127.0.0.1)
   ├─ discord.com, *.discord.com, *.discord.gg : TLS déchiffré avec la CA locale
   │     ├─ requêtes REST  ──► plugins ──► discord.com           (modifiées ou réponse locale)
   │     └─ frames Gateway ──► plugins ──► gateway.discord.gg    (modifiées ou supprimées)
   └─ tous les autres domaines : tunnel TCP tel quel, sans déchiffrement

Interface web locale (127.0.0.1:PORT) ── plugins à chaud + historique MessageLogger
kindcord-inject (LD_PRELOAD, Linux/X11) ── socket Unix ──► état de la touche Maj
```

- Le certificat de la CA locale contient une extension X.509 **Name Constraints**
  limitée à `discord.com` et `discord.gg` : une pile TLS qui respecte les name
  constraints refuse tout certificat qu'elle signe pour un autre site.
- La compression du Gateway est désactivée pour la connexion interceptée (le
  paramètre `compress=zstd-stream` / `zlib-stream` est retiré de l'URL) : le
  Gateway envoie alors du JSON en clair que les plugins peuvent lire et modifier.

## Ce que contient le dépôt

| Élément | Rôle |
|---|---|
| `crates/kindcord-core` | Cœur : trait `Plugin`, événements REST/Gateway, `PluginManager` (dépendances, isolation des panics, activation à chaud), réglages au format Vencord, analyseur multipart, état clavier natif |
| `crates/kindcord-plugins` | Plugins portés en Rust (mêmes noms et clés de réglages que Vencord) + `NoTrack` |
| `crates/kindcord-proxy` | Proxy HTTPS local (bibliothèque `hudsucker` + `rustls`), CA locale, réécriture REST et Gateway, interface web locale (axum), pont socket clavier |
| `crates/kindcord-inject` | Bibliothèque native optionnelle (`libkindcord_inject.so`, chargée par `LD_PRELOAD`) qui envoie l'état de Maj |
| `crates/kindcord-cli` | Binaire `kindcord` : lancement de Discord, plugins, réglages, CA, interface web, `kindcord update` |
| `install.sh` | Installateur : installation, vérification SHA-256, mise à jour, état, désinstallation, lanceurs de menu |
| `assets/kindcord.svg` | Icône KindCord |
| `.github/workflows/release.yml` | Tests, compilation et publication des releases Linux |

## Plugins

8 plugins Vencord sur 170 sont portés, plus `NoTrack` (propre à KindCord).
Tous fonctionnent par le réseau, donc sur Phoenix comme sur Electron.

| Plugin | Comportement dans KindCord | Limites |
|---|---|---|
| **ClearURLs** | Supprime les paramètres de suivi des liens dans les messages envoyés et modifiés (`POST`/`PATCH .../messages`). Règles ClearURLs officielles embarquées (`data/clearurls.json`, 206 fournisseurs). | — |
| **SilentTyping** | Répond `204` localement à `POST /channels/{id}/typing` : Discord ne reçoit jamais l'indicateur de saisie. Réglages `isEnabled`, `showTypingIn`. | Pas d'icône ni de case dans le menu contextuel (réglage dans `settings.json` ou l'interface web). |
| **NoReplyMention** | Ajoute `allowed_mentions.replied_user` aux réponses pour ne pas mentionner l'auteur par défaut. Réglages `userList`, `roleList`, `shouldPingListed`, `inverseShiftReply`. | La touche Maj n'est connue que si le pont natif `kindcord-inject` est actif (Linux/X11) ; sinon Maj compte comme relâchée. |
| **AnonymiseFileNames** | Renomme les fichiers des uploads multipart (`/attachments`, `/messages`) et les noms d'attachements du message. Méthodes `Random`, `Consistent`, `Timestamp`. | Pas de bouton par fichier : `anonymiseByDefault` décide pour tous les uploads. |
| **FakeNitro** | Réécrit les messages sortants : un emoji personnalisé `<:nom:id>` / `<a:nom:id>` qui n'appartient pas au serveur du salon devient un lien CDN (`https://cdn.discordapp.com/emojis/<id>.webp?size=48`, `.gif` si animé) ; un sticker connu comme appartenant à un autre serveur est retiré de `sticker_ids` et remplacé par un lien (`https://media.discordapp.net/stickers/<id>.<png\|gif>?size=160`). Réglages Vencord : `enableEmojiBypass`, `emojiSize`, `transformEmojis`, `enableStickerBypass`, `stickerSize`, `transformStickers`, `useHyperLinks`, `hyperLinkText`. | Pas de sélecteur d'emojis Nitro (Phoenix n'est pas patché) : le plugin réécrit ce que le client envoie déjà. Les permissions d'emoji externe ne sont pas calculées : seul un emoji du serveur du salon est considéré comme utilisable (les MP et salons inconnus réécrivent tous les emojis). Un sticker inconnu (packs gratuits) ou en MP n'est pas touché. `transformCompoundSentence`, `enableStreamQualityBypass`, `disableEmbedPermissionCheck` sont acceptés mais sans effet. |
| **ShowHiddenChannels** | Dans `GUILD_CREATE`, `CHANNEL_CREATE` et `CHANNEL_UPDATE`, retire `VIEW_CHANNEL` du champ `deny` des `permission_overwrites` qui cachaient un salon et y ajoute `SEND_MESSAGES` : le salon devient visible dans l'arbre de Phoenix en lecture seule. Le rôle `@everyone` reçoit `VIEW_CHANNEL` dans `GUILD_CREATE` si nécessaire. | Discord ne renvoie toujours pas les messages d'un salon interdit : ouvrir un salon caché montre un salon vide ou une erreur. Seuls les salons cachés par un overwrite qui refuse `VIEW_CHANNEL` sont révélés. Réglages d'interface de Vencord ignorés. |
| **MessageLogger** | Enregistre éditions et suppressions dans `<données>/plugins/MessageLogger/messages.jsonl` (avec le nom de l'auteur). Réglages Vencord : `logDeletes`, `logEdits`, `ignoreBots`, `ignoreSelf`, `ignoreUsers`, `ignoreChannels`, `ignoreGuilds`, plus `keepDeletedInClient` (voir plus bas). | Pas d'affichage dans le chat ; historique consultable dans l'interface web. Les réglages d'interface (`deleteStyle`, `collapseDeleted`, `inlineEdits`, …) sont acceptés mais sans effet. Les suppressions en masse (`MESSAGE_DELETE_BULK`) ne sont pas marquées dans le client. |
| **iLoveSpam** | Retire le drapeau « likely spammer » (`1 << 20`) des messages `MESSAGE_CREATE` / `MESSAGE_UPDATE` du Gateway. | — |
| **NoTrack** | Répond `204` localement à `/api/vN/science` et `/api/vN/metrics` (et leurs sous-chemins) sans transmettre au serveur Discord. | Ne vient pas de Vencord ; désactivé par défaut. |

Non porté : `PlatformIndicators` et les badges personnalisés. Les données de
plateforme (`client_status`) arrivent déjà telles quelles dans les événements
Gateway et Phoenix les affiche avec son propre rendu ; les enrichir côté proxy
n'aurait aucun effet visible. L'API HTTP locale (voir plus bas) est le point
d'entrée prévu pour une future extension.

Les ~160 autres plugins Vencord (interface, CSS, menus, commandes, correctifs
webpack, faux Nitro côté rendu, etc.) dépendent du rendu ou de fonctions
internes du client et demanderaient des hooks natifs dans le binaire GPUI de
Phoenix.

### Marquage des messages supprimés dans le client

Quand `MessageLogger` est actif et que `keepDeletedInClient` est vrai (par
défaut), une suppression `MESSAGE_DELETE` d'un message vu pendant la session
n'est pas transmise telle quelle : le plugin la remplace par un faux
`MESSAGE_UPDATE` (même numéro de séquence `s`) construit à partir du message
mis en cache, dont le contenu commence par `[Supprimé] ` et dont
`edited_timestamp` vaut l'heure de suppression. Le client garde le message
affiché avec ce préfixe au lieu de le retirer. Mettre `"keepDeletedInClient":
false` dans `settings.json` pour transmettre la suppression d'origine. Les
suppressions en masse et les messages inconnus (antérieurs au démarrage du
proxy) passent toujours tels quels. L'entrée est enregistrée dans
`messages.jsonl` dans tous les cas.

## Interface web locale

Le proxy embarque un petit serveur HTTP (axum) sur `127.0.0.1`, port libre par
défaut. Son adresse est affichée au lancement de `kindcord run`.

- **Plugins** : liste, description, auteurs, interrupteur activer/désactiver.
  Le changement s'applique immédiatement au proxy en cours d'exécution et il
  est enregistré dans `settings.json`. Un plugin désactivé après une erreur
  (panic) retrouve une chance quand on le réactive.
- **MessageLogger** : liste des suppressions et modifications, de la plus
  récente à la plus ancienne, avec auteur, salon, date, contenu mis en forme
  (retours à la ligne conservés), ancien/nouveau texte pour les modifications,
  historique des éditions et lien vers Discord. Recherche insensible à la casse
  sur le contenu, l'auteur, les identifiants et le salon ; filtre
  suppressions / modifications. Le contenu est inséré comme texte, jamais comme
  HTML.

```sh
# Interface seule, sans lancer Discord (utile pour consulter l'historique)
kindcord web
kindcord web --listen 127.0.0.1:8080

# Avec Discord : l'interface démarre automatiquement
kindcord run --web-listen 127.0.0.1:0     # valeur par défaut
kindcord run --no-web                     # désactiver l'interface
```

API JSON (même origine, sans authentification ; garder l'adresse sur
`127.0.0.1` ou ne l'exposer qu'à des personnes de confiance) :

| Route | Effet |
|---|---|
| `GET /api/status` | version, plugins actifs, chemins |
| `GET /api/plugins` | plugins, état, auteurs, tags |
| `POST /api/plugins/{nom}` avec `{"enabled": true\|false}` | active/désactive à chaud et enregistre `settings.json` |
| `GET /api/messages?q=&type=delete\|edit&limit=200` | entrées MessageLogger filtrées, plus récentes d'abord (limite 500) |

## Pont clavier natif (optionnel, Linux/X11)

`crates/kindcord-inject` produit `libkindcord_inject.so`. `kindcord run` la
charge dans Discord avec `LD_PRELOAD` (fichier à côté du binaire `kindcord`,
dans `<préfixe>/lib/` pour l'installation par `install.sh`, ou indiqué par
`KINDCORD_INJECT_LIB`) et transmet `KINDCORD_INJECT_SOCKET`. La bibliothèque
ouvre une connexion X11 avec `dlopen` (aucune dépendance à la compilation), lit
la touche Maj (gauche ou droite) dans la table du clavier X11 et envoie
`SHIFT 1` / `SHIFT 0` toutes les 50 ms sur un socket datagramme Unix
(`$XDG_RUNTIME_DIR/kindcord.sock`, `/tmp/kindcord-<utilisateur>.sock`, ou
`KINDCORD_INJECT_SOCKET`, permissions `0600`). Le proxy écoute ce socket et met
à jour l'état lu par `NoReplyMention` : `shouldMention` de Vencord est alors
appliqué exactement, y compris `inverseShiftReply` (Maj + réponse mentionne
l'auteur quand l'option est activée). Sans rapport frais depuis moins de 1,5 s,
Maj compte comme relâchée.

- `kindcord run --no-inject` désactive le pont.
- `KINDCORD_INJECT_DISABLE=1` neutralise la bibliothèque même préchargée.
- Les processus auxiliaires Chromium/Electron (`--type=...`) sont ignorés.
- **Limites** : X11 uniquement (sous Wayland natif, aucune API ne donne l'état
  global du clavier ; sans `DISPLAY` le thread s'arrête sans bruit et
  `NoReplyMention` reprend son comportement sans Maj). C'est une couche
  expérimentale : elle n'ajoute aucun hook dans le binaire de Phoenix.

## Utilisation

```sh
# Lister les plugins et leur état
kindcord plugins

# Activer / désactiver un plugin (ou passer par l'interface web)
kindcord enable SilentTyping
kindcord enable FakeNitro

# Importer un settings.json de Vencord (mêmes noms de plugins et de réglages)
kindcord settings import ~/.config/Vencord/settings.json

# Afficher les réglages
kindcord settings show

# Afficher la CA locale (créée au premier lancement)
kindcord ca

# Lancer Discord avec les plugins (Phoenix ou Electron détecté automatiquement)
kindcord run

# Indiquer l'exécutable explicitement
kindcord run --target ~/.local/opt/discord-phoenix/Discord

# Voir la commande et les variables d'environnement sans lancer Discord
kindcord run --target /chemin/vers/Discord --dry-run

# Interface web seule
kindcord web

# Mettre à jour KindCord (télécharge la dernière release via install.sh)
kindcord update
```

Options globales : `--settings <fichier>`, `--data-dir <dossier>`,
`--ca-dir <dossier>`. Par défaut (Linux) :

- réglages : `~/.config/kindcord/settings.json` (même format que Vencord :
  `{"plugins": {"NomDuPlugin": {"enabled": true, ...}}}`) ;
- données des plugins : `~/.local/share/kindcord/` ;
- CA locale : `~/.config/kindcord/ca/cert.pem` et `key.pem` (clé en `0600`).

### Ce que fait `kindcord run`

1. Charge `settings.json`, construit le `PluginManager` avec les plugins portés.
2. Charge ou crée la CA locale, démarre le proxy sur `127.0.0.1` (port libre par
   défaut, ou `--listen 127.0.0.1:PORT`).
3. Démarre l'interface web locale sur `127.0.0.1` (sauf `--no-web`) et, sous
   Linux, le pont clavier natif si `libkindcord_inject.so` est trouvé (sauf
   `--no-inject`).
4. Lance le client avec :
   - argument `--proxy-server=http://127.0.0.1:PORT` ;
   - variables `SSL_CERT_FILE=<ca>/cert.pem`, `HTTPS_PROXY`, `https_proxy`,
     `ALL_PROXY`, `all_proxy` vers le proxy ;
   - pour Electron en plus : `--ignore-certificate-errors-spki-list=<SPKI de la CA>`
     (l'empreinte SHA-256 de la clé publique de la CA, pas une désactivation
     générale des erreurs de certificat) ;
   - pour Phoenix : rien de plus, le client lit `--proxy-server` et
     `SSL_CERT_FILE` (ces chaînes sont présentes dans le binaire Phoenix 2.0.101321) ;
   - sous Linux avec le pont clavier : `LD_PRELOAD=<libkindcord_inject.so>` et
     `KINDCORD_INJECT_SOCKET=<socket>`.
5. Ferme proprement proxy, interface web et pont quand Discord se termine.

## Réglages et compatibilité Vencord

- Les noms et les clés de réglages des plugins Vencord portés sont ceux de
  Vencord. `settings import` copie l'état `enabled` et les réglages de chaque
  plugin porté, et ignore les autres.
- Les réglages inconnus (réglages d'interface de Vencord, autres plugins) ne sont
  pas recopiés dans le fichier KindCord ; relancer `settings import` après une
  modification dans Vencord.
- `keepDeletedInClient` est un réglage propre à KindCord (MessageLogger).
- Un plugin qui panique est désactivé pour la session (journal sur stderr), le
  reste continue de fonctionner ; le réactiver depuis l'interface web efface
  cet état.

## Limites et vérifications

- **Pas de hooks dans le binaire Phoenix.** KindCord agit sur le protocole
  (REST + Gateway), pas sur l'interface : pas de menus, pas de boutons, pas de
  CSS. C'est ce qui lui permet de marcher sur les deux clients sans dépendre des
  offsets d'une version de Phoenix.
- **Testé ici** :
  - 63 tests unitaires et d'intégration (`cargo test --workspace`) : cœur,
    plugins (ClearURLs, NoReplyMention avec et sans Maj, FakeNitro,
    ShowHiddenChannels, NoTrack, MessageLogger avec marquage `[Supprimé]`,
    activation à chaud avec dépendances et panics), proxy (e2e avec un faux
    Discord local : tunnel `CONNECT`, CA locale, frappe bloquée en `204`,
    ClearURLs, `Content-Length`, `iLoveSpam`, `MESSAGE_UPDATE` préfixé
    `[Supprimé]`), interface web (page HTML, API, activation de plugin écrite
    dans `settings.json`, recherche et filtres), pont clavier (socket `0600`,
    `SHIFT 1` / `SHIFT 0`, expiration, second pont refusé, chargement par
    `LD_PRELOAD` dans un processus témoin) ;
  - `kindcord web` lancé pour de vrai (page HTML 200, bascule d'un plugin
    écrite dans `settings.json`, API messages) ;
  - `kindcord run --dry-run` avec le vrai binaire Phoenix 2.0.101321 (arguments
    et variables d'environnement attendus) ;
  - appel réel `GET https://discord.com/api/v9/gateway` à travers le proxy avec
    la CA contrainte aux domaines Discord ;
  - `install.sh` : syntaxe POSIX, installation locale (`--local`) dans un HOME
    temporaire, installation depuis la release GitHub `devbuild` avec
    vérification de la somme SHA-256 (y compris le refus d'une archive
    altérée), `--status`, `--uninstall`, `--uninstall --purge` ;
  - `kindcord update` : relance du script installé (`share/install.sh`) et
    mise à jour depuis la release `devbuild`.
- **Non testé ici** : le lancement réel de Discord Phoenix (l'environnement de
  développement n'a ni affichage ni bibliothèques X11 ; seul `--dry-run` a été
  vérifié avec le vrai binaire Phoenix) et Discord Electron (absent de la
  machine). L'envoi réel d'une touche Maj vers le socket par
  `libkindcord_inject.so` sous X11 n'a pas pu être exécuté (pas de serveur X
  dans l'environnement). Le paquet Linux ARM64 est compilé et testé par la CI
  sur un runner ARM64, mais n'a pas été lancé ici (machine x86-64). Le
  lancement réel de Discord Phoenix et Electron, la validation des lanceurs
  `.desktop` et le pont clavier sous X11 restent à faire sur un poste Linux
  réel avec affichage. Si Phoenix ignore `--proxy-server`, les variables
  `HTTPS_PROXY` / `https_proxy` sont aussi transmises.
- Les corps de requêtes API sont mis en mémoire pour être lus par les plugins
  (limite pratique : quelques dizaines de Mo par upload).
- Le trafic des autres domaines (CDN, médias, voix) n'est pas déchiffré et
  traverse le proxy sans modification.
- L'interface web n'a pas d'authentification : ne pas l'écouter sur une adresse
  non locale sans protection.
- **Conditions d'utilisation Discord** : modifier le client est contraire aux
  conditions d'utilisation de Discord, avec un risque de sanction du compte.
  C'est vrai pour Vencord comme pour KindCord ; chacun décide.

## Licence et crédits

- Licence : **GPL-3.0-or-later** (comme Vencord), voir [LICENSE](LICENSE).
- KindCord est dérivé de Vencord et de ses plugins portés depuis
  [Vencord](https://github.com/Vendicated/Vencord) de Vendicated et ses
  contributeurs (auteurs indiqués dans chaque plugin : adryd, thororen,
  DustyAngel47, rae, pylix, outfoxxed, Ven, Rini, ImBanana, fawn, botato, Nyako,
  BigDuck, AverageReactEnjoyer, D3SOX, Nuckyz, Nickyux, Vendicated et les
  contributeurs de MessageLogger).
- `NoTrack`, `kindcord-inject`, l'interface web et l'installateur sont propres à
  KindCord.
- Règles ClearURLs : [ClearURLs/Rules](https://github.com/ClearURLs/Rules)
  (LGPL-3.0), embarquées dans `crates/kindcord-plugins/src/data/clearurls.json`.
- Proxy : [hudsucker](https://github.com/omjadas/hudsucker) (MIT/Apache-2.0),
  [rustls](https://github.com/rustls/rustls), [rcgen](https://github.com/rustls/rcgen).
- Interface web : [axum](https://github.com/tokio-rs/axum) (MIT), sans ressource
  externe (page HTML/CSS/JS embarquée).
