; "Convert with Convertit" in File Explorer's right-click menu (#134), for the current user
; only, like the rest of the install. Each file type Convertit opens gets a verb under
; SystemFileAssociations, which adds to the menu of whatever app owns the type instead of
; taking the type over. Explorer starts one convertit.exe per selected file; the running
; Convertit gathers them into one window (src-tauri/src/launch.rs). On Windows 11 the entry is
; under "Show more options".
;
; The types listed must be CONVERT_EXTENSIONS in src-tauri/src/inputs.rs; a test checks it.

!define CONVERTIT_MENU_KEY "Software\Classes\SystemFileAssociations"

!macro CONVERTIT_ADD_VERB EXT
  WriteRegStr HKCU "${CONVERTIT_MENU_KEY}\.${EXT}\shell\Convertit" "" "Convert with Convertit"
  WriteRegStr HKCU "${CONVERTIT_MENU_KEY}\.${EXT}\shell\Convertit" "Icon" "$\"$INSTDIR\${MAINBINARYNAME}.exe$\",0"
  ; Shown for up to 100 selected files, not only up to 15: Windows' limit for a registry verb
  ; that takes many files. Larger selections need the handler in docs/architecture/explorer-menu.md.
  WriteRegStr HKCU "${CONVERTIT_MENU_KEY}\.${EXT}\shell\Convertit" "MultiSelectModel" "Player"
  WriteRegStr HKCU "${CONVERTIT_MENU_KEY}\.${EXT}\shell\Convertit\command" "" "$\"$INSTDIR\${MAINBINARYNAME}.exe$\" $\"%1$\""
!macroend

; Removes the verb if it is this installation's, so uninstalling an old copy in another folder
; leaves the menu of the one in use.
!macro CONVERTIT_REMOVE_VERB EXT
  Push $R0
  ClearErrors
  ReadRegStr $R0 HKCU "${CONVERTIT_MENU_KEY}\.${EXT}\shell\Convertit\command" ""
  ; StrCmp, and so ==, ignores case, as Windows paths do.
  ${If} ${Errors}
  ${OrIf} $R0 == "$\"$INSTDIR\${MAINBINARYNAME}.exe$\" $\"%1$\""
    DeleteRegKey HKCU "${CONVERTIT_MENU_KEY}\.${EXT}\shell\Convertit"
  ${EndIf}
  Pop $R0
  ; Then the keys above it, each only if it holds no subkeys and no values of any type, so
  ; nothing another app or Windows keeps there is lost: /ifempty checks both, where
  ; /ifnosubkeys would check subkeys only. CI plants values that must survive this.
  DeleteRegKey /ifempty HKCU "${CONVERTIT_MENU_KEY}\.${EXT}\shell"
  DeleteRegKey /ifempty HKCU "${CONVERTIT_MENU_KEY}\.${EXT}"
!macroend

; Tells Explorer that file type handlers changed, so the menu updates without a restart.
!macro CONVERTIT_MENU_CHANGED
  System::Call 'shell32::SHChangeNotify(i 0x08000000, i 0, p 0, p 0)'
!macroend

!macro NSIS_HOOK_POSTINSTALL
  !insertmacro CONVERTIT_ADD_VERB mp4
  !insertmacro CONVERTIT_ADD_VERB mov
  !insertmacro CONVERTIT_ADD_VERB mkv
  !insertmacro CONVERTIT_ADD_VERB webm
  !insertmacro CONVERTIT_ADD_VERB m4a
  !insertmacro CONVERTIT_ADD_VERB wav
  !insertmacro CONVERTIT_ADD_VERB jpg
  !insertmacro CONVERTIT_ADD_VERB jpeg
  !insertmacro CONVERTIT_ADD_VERB png
  !insertmacro CONVERTIT_ADD_VERB webp
  !insertmacro CONVERTIT_ADD_VERB heic
  !insertmacro CONVERTIT_ADD_VERB heif
  !insertmacro CONVERTIT_ADD_VERB avif
  !insertmacro CONVERTIT_ADD_VERB pdf
  !insertmacro CONVERTIT_MENU_CHANGED
!macroend

!macro NSIS_HOOK_POSTUNINSTALL
  !insertmacro CONVERTIT_REMOVE_VERB mp4
  !insertmacro CONVERTIT_REMOVE_VERB mov
  !insertmacro CONVERTIT_REMOVE_VERB mkv
  !insertmacro CONVERTIT_REMOVE_VERB webm
  !insertmacro CONVERTIT_REMOVE_VERB m4a
  !insertmacro CONVERTIT_REMOVE_VERB wav
  !insertmacro CONVERTIT_REMOVE_VERB jpg
  !insertmacro CONVERTIT_REMOVE_VERB jpeg
  !insertmacro CONVERTIT_REMOVE_VERB png
  !insertmacro CONVERTIT_REMOVE_VERB webp
  !insertmacro CONVERTIT_REMOVE_VERB heic
  !insertmacro CONVERTIT_REMOVE_VERB heif
  !insertmacro CONVERTIT_REMOVE_VERB avif
  !insertmacro CONVERTIT_REMOVE_VERB pdf
  !insertmacro CONVERTIT_MENU_CHANGED
!macroend
