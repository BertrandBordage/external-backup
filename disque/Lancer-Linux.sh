#!/bin/sh
# Lanceur Linux : ouvre Sauvegarde externe depuis ce disque.
DIR="$(cd "$(dirname "$0")" && pwd)"
BIN="$DIR/sauvegarde-linux"

if [ ! -f "$BIN" ]; then
    echo "Le programme 'sauvegarde-linux' est introuvable a la racine du disque."
    echo "Consultez LISEZMOI.txt."
    exit 1
fi

# exFAT ne conserve pas toujours le droit d'execution : on l'ajoute si possible.
chmod +x "$BIN" 2>/dev/null

if "$BIN" "$@"; then
    exit 0
else
    echo
    echo "Le lancement direct a echoue."
    echo "Si le disque est monte en 'noexec', copiez 'sauvegarde-linux' dans votre"
    echo "dossier personnel et lancez-le de la. Voir LISEZMOI.txt."
    exit 1
fi
