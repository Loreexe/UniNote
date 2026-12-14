; UniNote — Installer Windows x64 (NSIS, per-utente, nessuna elevazione)
; Generato in CI dal runtime gvsbuild + uninote.exe + pdfium.dll.
; Non è una release: l'artefatto viene caricato come artifact della pipeline.

Unicode true
!include "MUI2.nsh"

!ifndef APP_VERSION
  !define APP_VERSION "0.7.0"
!endif

!define APP_NAME "UniNote"
!define APP_EXE "uninote.exe"
!define REG_UNINSTALL "Software\Microsoft\Windows\CurrentVersion\Uninstall\UniNote"

Name "${APP_NAME}"
OutFile "..\..\dist\windows\UniNote-Setup-${APP_VERSION}-x64.exe"
InstallDir "$LOCALAPPDATA\UniNote"
InstallDirRegKey HKCU "Software\UniNote" "InstallDir"
RequestExecutionLevel user
SetCompressor /SOLID lzma
BrandingText "UniNote ${APP_VERSION} — Windows x64"

!define MUI_ABORTWARNING
!define MUI_ICON "..\..\data\icons\windows\uninote.ico"
!define MUI_UNICON "..\..\data\icons\windows\uninote.ico"

!insertmacro MUI_PAGE_WELCOME
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH

!insertmacro MUI_LANGUAGE "Italian"
!insertmacro MUI_LANGUAGE "English"

Section "UniNote" SecUniNote
  SetOutPath "$INSTDIR"
  ; Eseguibile, DLL del runtime GTK, carichi gdk-pixbuf e dati condivisi.
  File /r "..\..\package\UniNote\*.*"

  ; Rigenera loaders.cache con i percorsi assoluti dell'installazione,
  ; così PNG/SVG (formule LaTeX) funzionano anche dopo la copia.
  SetOutPath "$INSTDIR"
  nsExec::ExecToStack 'cmd /c "set $\"GDK_PIXBUF_MODULEDIR=$INSTDIR\lib\gdk-pixbuf-2.0\2.10.0\loaders$\" && $\"$INSTDIR\gdk-pixbuf-query-loaders.exe$\""'
  Pop $0
  Pop $1
  ${If} $0 != "0"
    MessageBox MB_ICONSTOP|MB_OK "Generazione di loaders.cache fallita (codice $0).$\r$\nVerificare l'installazione di UniNote in $INSTDIR."
    Abort
  ${EndIf}
  ${If} $1 == ""
    MessageBox MB_ICONSTOP|MB_OK "gdk-pixbuf-query-loaders non ha restituito alcun contenuto."
    Abort
  ${EndIf}
  FileOpen $2 "$INSTDIR\lib\gdk-pixbuf-2.0\2.10.0\loaders.cache" w
  ${If} $2 == ""
    MessageBox MB_ICONSTOP|MB_OK "Impossibile scrivere loaders.cache in $INSTDIR."
    Abort
  ${EndIf}
  FileWrite $2 "$1"
  FileClose $2

  ; Collegamenti
  CreateShortcut "$DESKTOP\UniNote.lnk" "$INSTDIR\${APP_EXE}"
  CreateDirectory "$SMPROGRAMS\UniNote"
  CreateShortcut "$SMPROGRAMS\UniNote\UniNote.lnk" "$INSTDIR\${APP_EXE}"
  CreateShortcut "$SMPROGRAMS\UniNote\Nuovo quaderno.lnk" "$INSTDIR\${APP_EXE}" "--new-notebook"
  CreateShortcut "$SMPROGRAMS\UniNote\Nuova lavagna.lnk" "$INSTDIR\${APP_EXE}" "--new-whiteboard"

  ; Associazioni file e registrazione applicazione
  WriteRegStr HKCU "Software\UniNote" "InstallDir" "$INSTDIR"
  WriteRegStr HKCU "Software\Classes\.uninote" "" "UniNote.Document"
  WriteRegStr HKCU "Software\Classes\UniNote.Document" "" "Documento UniNote"
  WriteRegStr HKCU "Software\Classes\UniNote.Document\DefaultIcon" "" "$INSTDIR\${APP_EXE},0"
  WriteRegStr HKCU "Software\Classes\UniNote.Document\shell\open\command" "" '"$INSTDIR\${APP_EXE}" "%1"'

  ; Voce Installazione applicazioni
  WriteRegStr HKCU "${REG_UNINSTALL}" "DisplayName" "${APP_NAME}"
  WriteRegStr HKCU "${REG_UNINSTALL}" "DisplayVersion" "${APP_VERSION}"
  WriteRegStr HKCU "${REG_UNINSTALL}" "Publisher" "UniNote"
  WriteRegStr HKCU "${REG_UNINSTALL}" "InstallLocation" "$INSTDIR"
  WriteRegStr HKCU "${REG_UNINSTALL}" "DisplayIcon" "$INSTDIR\${APP_EXE},0"
  WriteRegStr HKCU "${REG_UNINSTALL}" "UninstallString" '"$INSTDIR\uninstall.exe"'
  WriteRegDWORD HKCU "${REG_UNINSTALL}" "NoModify" 1
  WriteRegDWORD HKCU "${REG_UNINSTALL}" "NoRepair" 1
  WriteUninstaller "$INSTDIR\uninstall.exe"
SectionEnd

Section "Uninstall"
  Delete "$DESKTOP\UniNote.lnk"
  RMDir /r "$SMPROGRAMS\UniNote"
  DeleteRegKey HKCU "Software\Classes\UniNote.Document"
  DeleteRegKey HKCU "Software\Classes\.uninote"
  DeleteRegKey HKCU "${REG_UNINSTALL}"
  DeleteRegKey HKCU "Software\UniNote"
  RMDir /r "$INSTDIR"
SectionEnd
