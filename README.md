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

## Organisation du dépôt

| Chemin | Contenu |
| --- | --- |
| `src/` | l'application (Rust, interface [egui](https://github.com/emilk/egui)) |
| `assets/` | icône, polices (Noto Sans, licence OFL) |
| `disque/` | fichiers à placer à la racine du disque externe (mode d'emploi, lanceurs) |
| `build.sh`, `build-macos.sh` | compilation des exécutables, dans `dist/` |
| `.github/workflows/build.yml` | compilation par GitHub Actions |

Les réglages (`.backup_tool/config.json`) reprennent ceux de l'ancienne
version (Python), qui a précédé celle-ci.

## Sur le disque

```
sauvegarde-linux   sauvegarde-windows.exe   sauvegarde-macos.app
LISEZMOI.txt       Lancer-Linux.sh          Lancer-Windows.bat
alice portable/            ← un dossier par compte et par ordinateur
    Documents/  Images/  Téléchargements/  …
bob PC-SALON/
.backup_tool/              ← caché : réglages, liste des dossiers, journaux/
```

Les sauvegardes faites avec l'ancienne organisation
(`Sauvegardes/<ordinateur>/<utilisateur>/`) sont déplacées automatiquement
au premier lancement, par simple renommage.

## Compiler

Depuis Linux, pour Linux et Windows (`dist/`) :

```sh
rustup target add x86_64-pc-windows-gnu
cargo install --locked cargo-zigbuild
python3 -m venv .venv && .venv/bin/pip install ziglang   # zig, sans droits root
sh build.sh
```

macOS : `sh build-macos.sh` sur un Mac (application universelle).

Sans machine sous la main : onglet **Actions** → **build** → **Run
workflow** (ou pousser un tag `v…`) ; les trois exécutables sont dans les
artifacts.

## Tests

```sh
cargo test --release
# captures d'écran de chaque état de la fenêtre :
SNAP_DIR=/tmp/captures cargo test --release render_screens -- --ignored
```
