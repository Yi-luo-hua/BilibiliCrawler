; Remove the legacy Python sidecar payload ($INSTDIR\resources\backend) before
; extracting the pure-Rust build.
;
; Why this is needed: Tauri's uninstall section is expanded at build time into
; one Delete per shipped file and contains no RMDir /r, so an uninstaller only
; removes what its own build shipped. The pure-Rust desktop build no longer
; bundles resources\backend, so an in-place upgrade from Python v3.x builds
; would otherwise strand the entire legacy sidecar (sidecar.exe and _internal)
; on disk through both the upgrade and every later uninstall.
;
; Three properties this hook preserves:
;
; 1. User data is never moved, never deleted, never at risk. Builds up to
;    v3.2.0 wrote runs into resources\backend\sidecar\_internal\analysis-runs
;    and analysis-assets, and the Rust app still migrates them on first launch
;    - the installer runs before that. If either legacy data directory is
;    present, this hook does nothing at all: resources\backend is left intact
;    so startup migration runs safely first, and cleanup waits for a later
;    upgrade.
;
; 2. Nothing is deleted while the legacy payload is in use. Closing the main
;    binary is not enough: a legacy Python sidecar is a separate process
;    (sidecar.exe) spawned DETACHED_PROCESS, and a forced kill can orphan it
;    with _internal DLLs mapped until stdin reaches EOF. Rather than killing
;    "sidecar.exe" by name (which is generic enough to hit unrelated software),
;    this tests the condition directly by atomically renaming
;    $INSTDIR\resources\backend to a sibling temporary name. A mapped DLL or
;    running sidecar.exe makes Rename fail; once Rename succeeds, the payload
;    is deleted under the temporary name with no rename-back window.
;
; 3. No half-deleted install and no collateral deletion. The template inserts
;    this hook before its own CheckIfAppIsRunning, so we invoke it first here;
;    cancelling at that prompt aborts before touching any directory. After
;    removing resources\backend, $INSTDIR\resources is removed only with a
;    non-recursive RMDir (only when empty), preserving any unrelated files.

!macro NSIS_HOOK_PREINSTALL
  ; One id for every label below. ${__LINE__} is evaluated per line, so
  ; using it directly would give the definition and its Goto different names.
  !define BCC_PREINSTALL_ID ${__LINE__}
  ; Ask about (and close) a running app before deleting anything.
  !insertmacro CheckIfAppIsRunning "${MAINBINARYNAME}.exe" "${PRODUCTNAME}"

  ; The template owns the register file across this section, so borrow and
  ; restore rather than assuming these are free.
  Push $R4
  Push $R5
  Push $R6

  StrCpy $R4 "$INSTDIR\resources\backend"
  StrCpy $R5 "$INSTDIR\resources\backend.old-payload"
  IfFileExists "$R4\*.*" 0 preinstall_leftover_${BCC_PREINSTALL_ID}

  ; Unmigrated user data from v3.2.0 and earlier. Leave everything alone so
  ; the Rust app's startup migration runs safely first.
  IfFileExists "$INSTDIR\resources\backend\sidecar\_internal\analysis-runs\*.*" preinstall_done_${BCC_PREINSTALL_ID}
  IfFileExists "$INSTDIR\resources\backend\sidecar\_internal\analysis-assets\*.*" preinstall_done_${BCC_PREINSTALL_ID}

  ; Past this point resources\backend holds only legacy Python sidecar payload
  ; (sidecar.exe, _internal, and any interrupted _internal.old-payload), so a
  ; leftover backend.old-payload from an interrupted run carries no user data
  ; and is safe to remove.
  IfFileExists "$R5\*.*" 0 preinstall_probe_start_${BCC_PREINSTALL_ID}
  RMDir /r "$R5"

  ; Probe for open handles by atomically renaming resources\backend, then
  ; delete under the temporary name. A running sidecar.exe or mapped _internal
  ; DLL makes Rename fail; give an orphaned sidecar time to reach EOF and exit.
  preinstall_probe_start_${BCC_PREINSTALL_ID}:
  StrCpy $R6 0
  preinstall_probe_${BCC_PREINSTALL_ID}:
    ClearErrors
    Rename "$R4" "$R5"
    IfErrors 0 preinstall_delete_${BCC_PREINSTALL_ID}
    IntOp $R6 $R6 + 1
    IntCmp $R6 20 preinstall_done_${BCC_PREINSTALL_ID} 0 preinstall_done_${BCC_PREINSTALL_ID}
    Sleep 500
    Goto preinstall_probe_${BCC_PREINSTALL_ID}

  preinstall_leftover_${BCC_PREINSTALL_ID}:
  ; Clean up a leftover backend.old-payload if a previous pure-Rust upgrade was
  ; interrupted after renaming (only ever created after the user-data guard).
  IfFileExists "$R5\*.*" 0 preinstall_rmdir_resources_${BCC_PREINSTALL_ID}

  preinstall_delete_${BCC_PREINSTALL_ID}:
  RMDir /r "$R5"

  preinstall_rmdir_resources_${BCC_PREINSTALL_ID}:
  ; Remove $INSTDIR\resources only if empty (never /r, so unrelated files in
  ; $INSTDIR\resources are never touched).
  IfFileExists "$INSTDIR\resources\*.*" 0 preinstall_done_${BCC_PREINSTALL_ID}
  RMDir "$INSTDIR\resources"

  preinstall_done_${BCC_PREINSTALL_ID}:
  ClearErrors
  Pop $R6
  Pop $R5
  Pop $R4

  !undef BCC_PREINSTALL_ID
!macroend
