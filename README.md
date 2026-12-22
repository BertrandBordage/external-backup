# Sauvegarde externe (external-backup)

Outil de sauvegarde personnel pour Windows, Linux et macOS, qui se range et se
lance **depuis le disque externe** lui-même. Une fenêtre liste les dossiers de
l'ordinateur (Documents, Images, Téléchargements…) ; un clic les copie sur le
disque. Rien n'est copié sans ce clic.

- **Copie incrémentale** : seuls les fichiers nouveaux ou modifiés (taille ou
  date) sont recopiés.
- **Copies vérifiées** : chaque copie est relue sur le disque, hors cache, et
  comparée à l'original par empreinte (XXH3). Une copie n'en remplace une
  ancienne qu'une fois vérifiée.
- **Téléphones Android** branchés en USB : photos, vidéos et fichiers, avec un
  dossier de sauvegarde par téléphone. Le téléphone est seulement lu.
- **Contrôle à la demande** (« Vérifier les copies ») : relit toutes les
  copies, montre les fichiers différents (original et copie à ouvrir côte à
  côte) et les recopie sur demande.
- **Santé des disques** (SMART, sans droits d'administrateur) : disque de
  sauvegarde et disques de l'ordinateur.
- **Place disque** : espace libre, estimation avant la copie, arrêt propre si
  le disque est plein.
- **Ouverture au branchement** (option) : la fenêtre s'ouvre et prépare la
  sauvegarde quand le disque est branché ; la copie attend toujours un clic.
- Noms de dossiers localisés conservés, sauvegardes récursives évitées,
  simulation, miroir strict (désactivé par défaut).

## Installation

1. Téléchargez, dans [Releases](https://github.com/BertrandBordage/external-backup/releases/latest),
   le fichier de chaque système à prendre en charge : `sauvegarde-windows.exe`,
   `sauvegarde-linux`, `sauvegarde-macos.zip` (à décompresser).
2. Copiez-les à la racine du disque externe, formaté de préférence en
   **exFAT** (lisible par les trois systèmes ; FAT32 refuse les fichiers de
   plus de 4 Go).
3. Ouvrez celui de l'ordinateur depuis le disque. Le premier lancement peut
   demander une confirmation, les fichiers n'étant pas signés par Microsoft
   ni par Apple :
   - **Windows** : « Windows a protégé votre ordinateur » → « Informations
     complémentaires » → « Exécuter quand même » ;
   - **macOS** : si l'ouverture est refusée, Réglages Système →
     Confidentialité et sécurité → « Ouvrir quand même » (jusqu'à macOS 14,
     clic droit → Ouvrir suffit) ;
   - **Linux** : si le fichier ne s'ouvre pas (disque formaté en ext4, par
     exemple), clic droit → Propriétés → autoriser l'exécution.

## Sauvegarder un téléphone Android

1. Branchez le téléphone à l'ordinateur (câble qui transmet les données) et
   déverrouillez-le.
2. Choisissez « Transfert de fichiers » dans sa notification USB.
3. Dans la fenêtre : « Ajouter un téléphone… », cochez les dossiers, puis
   « Démarrer la sauvegarde ».

À savoir :

- Ni le mode développeur ni le débogage USB ne sont nécessaires.
- Rien n'est jamais écrit ni effacé sur le téléphone. Une photo effacée du
  téléphone reste sur le disque, même avec le miroir strict.
- Les messages, les applications et leurs données ne sont pas accessibles par
  USB : seuls les fichiers le sont.
- Ne sont pas copiés : vignettes (`.thumbnails`), corbeille et photos en cours
  d'enregistrement.
- Sous Linux, le téléphone disparaît du gestionnaire de fichiers le temps du
  travail (un seul programme peut le lire à la fois), puis y revient.
- Essayé sous Linux (GNOME) avec un Samsung. Windows et macOS : le code compile,
  mais n'a pas encore été essayé avec un vrai téléphone ; macOS peut garder le téléphone
  pour lui.
- Les iPhone ne sont pas pris en charge.

## Organisation du dépôt

| Chemin | Contenu |
| --- | --- |
| `src/` | l'application (Rust, interface [egui](https://github.com/emilk/egui)) |
| `assets/` | icône, polices (Noto Sans, licence OFL) |
| `build.sh`, `build-macos.sh` | compilation des exécutables, dans `dist/` |
| `.github/workflows/build.yml` | compilation par GitHub Actions |

## Sur le disque

```
sauvegarde-linux   sauvegarde-windows.exe   sauvegarde-macos.app
alice portable/            ← un dossier par compte et par ordinateur
    Documents/  Images/  Téléchargements/  …
bob PC-SALON/
Samsung SM-S908B/           ← et un par téléphone
    DCIM/  Pictures/  Download/  …
.backup_tool/              ← caché : réglages, liste des dossiers, journaux/
```

## Compiler

Depuis Linux, pour Linux et Windows (`dist/`) :

```sh
rustup target add x86_64-pc-windows-gnu
cargo install --locked cargo-zigbuild
python3 -m venv .venv && .venv/bin/pip install ziglang   # zig, sans droits root
sh build.sh
```

macOS : `sh build-macos.sh` sur un Mac (application universelle).

Sans Mac sous la main : onglet **Actions** → **build** → **Run workflow** ;
les trois exécutables sont dans les artifacts.

Publier une version : `git tag -a v1.2.3 -m "description"` puis
`git push origin v1.2.3`. Le message de l'étiquette devient la description
de la version dans Releases, avec les trois fichiers à télécharger.

## Tests

```sh
cargo test --release
# captures d'écran de chaque état de la fenêtre :
SNAP_DIR=/tmp/captures cargo test --release render_screens -- --ignored
# sur un vrai téléphone branché (copie puis efface un petit dossier d'essai) :
PHONE_SERIAL=… cargo test --release real_phone -- --ignored --nocapture
```
