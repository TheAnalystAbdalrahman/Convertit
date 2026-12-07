; "Convert with Convertit" in File Explorer's right-click menu (#134), for the current user
; only, like the rest of the install. Each file type Convertit opens gets a verb under
; SystemFileAssociations, which adds to the menu of whatever app owns the type instead of
; taking the type over. Explorer starts one convertit.exe per selected file; the running
; Convertit gathers them into one window (src-tauri/src/launch.rs).
;
; The types listed must be CONVERT_EXTENSIONS in src-tauri/src/inputs.rs; a test checks it.

!macro CONVERTIT_ADD_VERB EXT
  WriteRegStr HKCU "Software\Classes\SystemFileAssociations\.${EXT}\shell\Convertit" "" "Convert with Convertit"
  WriteRegStr HKCU "Software\Classes\SystemFileAssociations\.${EXT}\shell\Convertit" "Icon" "$\"$INSTDIR\${MAINBINARYNAME}.exe$\",0"
  ; Shown for any number of selected files, not only up to 15.
  WriteRegStr HKCU "Software\Classes\SystemFileAssociations\.${EXT}\shell\Convertit" "MultiSelectModel" "Player"
  WriteRegStr HKCU "Software\Classes\SystemFileAssociations\.${EXT}\shell\Convertit\command" "" "$\"$INSTDIR\${MAINBINARYNAME}.exe$\" $\"%1$\""
!macroend

!macro CONVERTIT_REMOVE_VERB EXT
  DeleteRegKey HKCU "Software\Classes\SystemFileAssociations\.${EXT}\shell\Convertit"
  ; The keys above it too, unless another app keeps something there.
  DeleteRegKey /ifempty HKCU "Software\Classes\SystemFileAssociations\.${EXT}\shell"
  DeleteRegKey /ifempty HKCU "Software\Classes\SystemFileAssociations\.${EXT}"
!macroend

; Tells Explorer that file type handlers changed, so the menu updates without a restart.
!macro CONVERTIT_MENU_CHANGED
  System::Call 'shell32::SHChangeNotify(i 0x08000000, i 0, p 0, p 0)'
!macroend

!macro NSIS_HOOK_POSTINSTALL
  !insertmacro CONVERTIT_ADD_VERB mp4
  !insertmacro CONVERTIT_ADD_VERB m4a
  !insertmacro CONVERTIT_ADD_VERB wav
  !insertmacro CONVERTIT_ADD_VERB jpg
  !insertmacro CONVERTIT_ADD_VERB jpeg
  !insertmacro CONVERTIT_ADD_VERB png
  !insertmacro CONVERTIT_ADD_VERB webp
  !insertmacro CONVERTIT_ADD_VERB pdf
  !insertmacro CONVERTIT_MENU_CHANGED
!macroend

!macro NSIS_HOOK_POSTUNINSTALL
  !insertmacro CONVERTIT_REMOVE_VERB mp4
  !insertmacro CONVERTIT_REMOVE_VERB m4a
  !insertmacro CONVERTIT_REMOVE_VERB wav
  !insertmacro CONVERTIT_REMOVE_VERB jpg
  !insertmacro CONVERTIT_REMOVE_VERB jpeg
  !insertmacro CONVERTIT_REMOVE_VERB png
  !insertmacro CONVERTIT_REMOVE_VERB webp
  !insertmacro CONVERTIT_REMOVE_VERB pdf
  !insertmacro CONVERTIT_MENU_CHANGED
!macroend
