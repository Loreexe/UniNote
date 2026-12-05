# Installer Windows — prova su PC

L'installer è prodotto dal job CI `windows-app` come **artifact**, non come release. Non esiste alcun tag.

## Ottenere il file

1. Apri l'ultima esecuzione di CI verde su GitHub Actions.
2. Scarica l'artifact `uninote-windows-x64-installer`.
3. Dentro trovi `UniNote-Setup-0.7.0-x64.exe` (~35 MB).

In alternativa, dal workspace di sviluppo:

```bash
gh run list --workflow=ci.yml --limit 1
gh run download <RUN_ID> -n uninote-windows-x64-installer -D dist/windows
```

## Cosa fa l'installer

- Installazione **per-utente** in `%LOCALAPPDATA%\UniNote` (nessun admin).
- Copia `uninote.exe`, tutte le DLL del runtime GTK4/Libadwaita, i dati condivisi (`share`, `etc/fonts`, loaders gdk-pixbuf) e `pdfium.dll`.
- Rigenera `loaders.cache` con i percorsi reali dell'installazione (serve a PNG/SVG, quindi anche alle formule LaTeX).
- Crea i collegamenti: Desktop, Start Menu, "Nuovo quaderno" (`--new-notebook`) e "Nuova lavagna" (`--new-whiteboard`).
- Associa l'estensione `.uninote` all'app.
- Registra la voce di disinstallazione in Impostazioni → App.

## Requisiti

- Windows 10/11 **x64**. ARM64 non è ancora supportato (gvsbuild non fornisce ARM64).
- Nessun runtime da installare a mano: GTK e Pdfium sono inclusi.
- Firma del codice assente: SmartScreen mostrerà un avviso. Usa **Ulteriori informazioni → Esegui comunque**.

## Primo avvio

1. Esegui l'installer e avvia UniNote dal collegamento.
2. La Dashboard usa `%USERPROFILE%\Documents\UniNote` (o la cartella Documenti localizzata).
3. Preferenze e recenti in `%APPDATA%\uninote`; cache miniature in `%LOCALAPPDATA%\uninote` (via glib).
4. Il PDF usa Pdfium: import/export funzionano, ma gli sfondi PDF esportati su Windows sono rasterizzati (su Linux restano vettoriali).

## Se non parte

Apri PowerShell e lancia l'exe per vedere l'errore:

```powershell
& "$env:LOCALAPPDATA\UniNote\uninote.exe"
```

Cause tipiche:
- SmartScreen ha bloccato l'eseguibile → sblocca dalle proprietà del file o "Esegui comunque".
- Installazione interrotta → reinstalla; il runtime è ~200 MB scompattato.
- `pdfium.dll` mancante → reinstalla (l'installer la copia).

## Verifica integrità

```powershell
Get-FileHash .\UniNote-Setup-0.7.0-x64.exe -Algorithm SHA256
```

Il valore cambia a ogni build: confrontalo con quello riportato nella conversazione o ricalcolalo localmente prima di copiare il file.
