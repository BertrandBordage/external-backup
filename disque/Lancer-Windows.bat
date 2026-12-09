@echo off
REM Lanceur Windows : ouvre Sauvegarde externe depuis ce disque.
cd /d "%~dp0"
if exist "%~dp0sauvegarde-windows.exe" (
    start "" "%~dp0sauvegarde-windows.exe"
) else (
    echo Le programme "sauvegarde-windows.exe" est introuvable a la racine du disque.
    echo Consultez LISEZMOI.txt.
    pause
)
