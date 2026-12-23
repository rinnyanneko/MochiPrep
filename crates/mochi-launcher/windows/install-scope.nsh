; Who MochiPrep is installed for: only the current user, or everyone on the computer.
;
; Tauri's installer template asks this through NSIS's MultiUser.nsh, which does not fit here:
; - It starts elevated for every administrator, so a per-user install and each of its updates would
;   ask for administrator rights.
; - It finds an earlier install only by a value that MochiPrep up to 0.3.0 never wrote. An update of
;   such a copy would go to Program Files and leave the old one behind.
; - It cannot elevate for a standard user, whose update of a copy for everyone would add a second one.
;
; This file stands in for it. It takes MultiUser.nsh's include guard and provides what the template
; uses: $MultiUser.InstallMode and the macros MULTIUSER_PAGE_INSTALLMODE, MULTIUSER_INIT and
; MULTIUSER_UNINIT. The rules:
; - A new install is only for the current user, unless they choose otherwise.
; - An existing install keeps its scope, so there is never a second copy.
; - Only an install for everyone asks for administrator rights, and only once it is chosen.
; - The .msi that releases up to 0.3.0 also had was for everyone. It is removed first.
;
; Command line, next to NSIS's /S and /D= and the template's /P, /UPDATE, /R and /NS:
;   /CurrentUser, /AllUsers   the scope of a new install
; Exit code 740 means that the installer needs to be started as administrator, 2 that MochiPrep is
; already installed for the other scope, and 3 that the .msi could not be removed. Nothing is changed.

!define MULTIUSER_INCLUDED
RequestExecutionLevel user
!define MUI_CUSTOMFUNCTION_GUIINIT ScopeGuiInit

!define SCOPE_NEEDS_ADMIN 740 ; ERROR_ELEVATION_REQUIRED
!define SCOPE_CONFLICT 2
!define SCOPE_MSI_LEFT 3

Var MultiUser.InstallMode ; CurrentUser or AllUsers
Var ScopeAdmin            ; 1 when running with administrator rights
Var ScopeElevated         ; 1 in the copy that ScopeElevate started
Var ScopeInstalled        ; CurrentUser or AllUsers when an .exe install exists, else ""
Var ScopeMsi              ; the .msi install's product code, else ""
Var ScopeKeepDir          ; 1 when /D= gave the folder
Var ScopeOnlyMe
Var ScopeEveryone
Var un.ScopeOtherAccount ; 1 when the uninstaller got another account's administrator rights

; Moves a program file that is not running out of the way, before the template's check whether
; MochiPrep still runs. That check asks Windows to close every program that has mochi-launcher.exe
; open, and stops with "Failed to kill MochiPrep" if one stays. Antivirus software can have the file
; open for a long time and refuses to be closed (seen with McAfee), but lets it be moved and deleted.
; A running program cannot be opened for writing, so MochiPrep itself is still left to that check.
!macro ScopeFreeFile file
  ${If} ${FileExists} "${file}" ; opening it would create it
    ClearErrors
    FileOpen $0 "${file}" a
    ${IfNot} ${Errors}
      FileClose $0
      ; Moved first: a deleted file can keep its name until the last program closes it.
      Delete "${file}.old"
      Rename "${file}" "${file}.old"
      Delete "${file}.old"
    ${EndIf}
    ClearErrors
  ${EndIf}
!macroend

!macro ScopeFreeFiles
  !insertmacro ScopeFreeFile "$INSTDIR\${MAINBINARYNAME}.exe"
  ; With the launcher still there, the check can end the installer: the user may choose Cancel.
  ; Nothing may be missing then.
  ${IfNot} ${FileExists} "$INSTDIR\${MAINBINARYNAME}.exe"
    !insertmacro ScopeFreeFile "$INSTDIR\mochi-server.exe"
  ${EndIf}
!macroend

!macro NSIS_HOOK_PREINSTALL
  !insertmacro ScopeFreeFiles
!macroend

; The template deletes the app data of the account it runs as, if the user ticked that. With another
; account's administrator rights that is not the user's data, so it must stay.
!macro NSIS_HOOK_PREUNINSTALL
  !insertmacro ScopeFreeFiles
  ${If} $un.ScopeOtherAccount = 1
  ${AndIf} $DeleteAppDataCheckboxState = 1
    StrCpy $DeleteAppDataCheckboxState 0
    MessageBox MB_ICONINFORMATION "This removes ${PRODUCTNAME}, but your data stays, because another account gave the permission. To delete your data too, delete the folder ${BUNDLEID} in %APPDATA% and in %LOCALAPPDATA% yourself." /SD IDOK
  ${EndIf}
!macroend

!macro MULTIUSER_INIT
  Call ScopeInit
!macroend

!macro MULTIUSER_UNINIT
  Call un.ScopeInit
!macroend

; The functions are in this macro because they use names the template defines after including this file.
!macro MULTIUSER_PAGE_INSTALLMODE
  Page custom ScopePage ScopePageLeave

  Function ScopeSetCurrentUser
    SetShellVarContext current
    ${If} $MultiUser.InstallMode != "CurrentUser"
      StrCpy $MultiUser.InstallMode "CurrentUser"
      ${If} $ScopeKeepDir <> 1
        StrCpy $INSTDIR "$LOCALAPPDATA\${PRODUCTNAME}"
        Call RestorePreviousInstallLocation
      ${EndIf}
    ${EndIf}
  FunctionEnd

  Function ScopeSetAllUsers
    SetShellVarContext all
    ${If} $MultiUser.InstallMode != "AllUsers"
      StrCpy $MultiUser.InstallMode "AllUsers"
      ${If} $ScopeKeepDir <> 1
        StrCpy $INSTDIR "$PROGRAMFILES64\${PRODUCTNAME}"
        Call RestorePreviousInstallLocation
      ${EndIf}
    ${EndIf}
  FunctionEnd

  ; Starts this installer again as administrator, for everyone, and ends this one. Returns only if
  ; that failed, for example because the user said no.
  Function ScopeElevate
    ${GetParameters} $0
    StrCpy $1 ""
    ${If} $ScopeKeepDir = 1
      StrCpy $1 " /D=$INSTDIR" ; NSIS cuts it from the parameters, and wants it last
    ${EndIf}
    ClearErrors
    ExecShell "runas" "$EXEPATH" "/AllUsers /ELEVATED $0$1"
    ${IfNot} ${Errors}
      Quit
    ${EndIf}
  FunctionEnd

  Function ScopeInit
    StrCpy $ScopeAdmin 0
    UserInfo::GetAccountType
    Pop $0
    ${If} $0 == "Admin"
      StrCpy $ScopeAdmin 1
    ${EndIf}

    StrCpy $ScopeElevated 0
    ClearErrors
    ${GetOptions} $CMDLINE "/ELEVATED" $0
    ${IfNot} ${Errors}
      StrCpy $ScopeElevated 1
    ${EndIf}

    ; The template has put the last per-user folder in $INSTDIR by now. Any other one is from /D=.
    StrCpy $ScopeKeepDir 0
    ReadRegStr $0 HKCU "${MANUPRODUCTKEY}" ""
    ${If} $INSTDIR != "${PLACEHOLDER_INSTALL_DIR}"
    ${AndIf} $INSTDIR != $0
      StrCpy $ScopeKeepDir 1
    ${EndIf}

    StrCpy $ScopeInstalled ""
    ReadRegStr $0 HKLM "${UNINSTKEY}" "UninstallString"
    ${If} $0 != ""
      StrCpy $ScopeInstalled "AllUsers"
    ${EndIf}
    ReadRegStr $0 HKCU "${UNINSTKEY}" "UninstallString"
    ${If} $0 != ""
      StrCpy $ScopeInstalled "CurrentUser"
    ${EndIf}
    ; The elevated copy may run as another account, whose own install says nothing about this one.
    ${If} $ScopeElevated = 1
      StrCpy $ScopeInstalled "AllUsers"
    ${EndIf}

    StrCpy $ScopeMsi ""
    Call FindWixInstall
    ${If} $R6 != ""
      StrCpy $ScopeMsi $R6 "" -38 ; the key's name is the product code, {8-4-4-4-12}
    ${EndIf}

    ; What the command line asks for, then what is there, then only the current user.
    StrCpy $R7 $ScopeInstalled
    ${If} $R7 == ""
    ${AndIf} $ScopeMsi != ""
      StrCpy $R7 "AllUsers"
    ${EndIf}
    StrCpy $R8 ""
    ClearErrors
    ${GetOptions} $CMDLINE "/CurrentUser" $0
    ${IfNot} ${Errors}
      StrCpy $R8 "CurrentUser"
    ${EndIf}
    ClearErrors
    ${GetOptions} $CMDLINE "/AllUsers" $0
    ${IfNot} ${Errors}
      StrCpy $R8 "AllUsers"
    ${EndIf}
    ${If} $R8 != ""
      ${If} $ScopeInstalled == ""
        StrCpy $R7 $R8
      ${ElseIf} $ScopeInstalled != $R8
        ; The pages explain this. Without them, say no instead of doing something else.
        ${If} ${Silent}
        ${OrIf} $PassiveMode = 1
          SetErrorLevel ${SCOPE_CONFLICT}
          Quit
        ${EndIf}
      ${EndIf}
    ${EndIf}

    ${If} $R7 == "AllUsers"
      Call ScopeSetAllUsers
    ${Else}
      Call ScopeSetCurrentUser
    ${EndIf}

    ; With pages, ScopePageLeave and the template's reinstall page do the rest.
    ${If} ${Silent}
    ${OrIf} $PassiveMode = 1
      Call ScopeWithoutPages
    ${EndIf}
  FunctionEnd

  ; An update or an unattended install: no page asks for administrator rights or removes the .msi.
  Function ScopeWithoutPages
    ; Next to a per-user .exe install the .msi is already a second copy. The update leaves it to the
    ; template's reinstall page, which asks.
    ${If} $ScopeInstalled == "CurrentUser"
      Return
    ${EndIf}

    ${If} $ScopeAdmin <> 1
      ${If} $MultiUser.InstallMode == "AllUsers"
      ${OrIf} $ScopeMsi != ""
        ${IfNot} ${Silent}
        ${AndIf} $MultiUser.InstallMode == "AllUsers"
        ${AndIf} $ScopeElevated <> 1
          Call ScopeElevate
        ${EndIf}
        SetErrorLevel ${SCOPE_NEEDS_ADMIN}
        Quit
      ${EndIf}
    ${EndIf}

    ${If} $ScopeMsi != ""
      StrCpy $0 ""
      ClearErrors
      ${If} ${Silent}
        ExecWait '"$SYSDIR\msiexec.exe" /x $ScopeMsi /qn /norestart' $0
      ${Else}
        ExecWait '"$SYSDIR\msiexec.exe" /x $ScopeMsi /passive /norestart' $0
      ${EndIf}
      ${If} ${Errors} ; msiexec did not start, and $0 says nothing
        StrCpy $0 1
      ${EndIf}
      ${If} $0 <> 0
      ${AndIf} $0 <> 3010 ; removed, and Windows wants a restart to finish
        ${IfNot} ${Silent}
          MessageBox MB_ICONSTOP "The earlier ${PRODUCTNAME} install could not be removed, so nothing was changed. Uninstall it in Windows Settings, then run this installer again."
        ${EndIf}
        SetErrorLevel ${SCOPE_MSI_LEFT}
        Quit
      ${EndIf}
      ; The .msi took its shortcuts along, and an update makes new ones only when this is set. With
      ; an .exe install there too, its shortcuts stay, and the reinstall page would misread this.
      ReadRegStr $0 HKLM "${UNINSTKEY}" "UninstallString"
      ${If} $0 == ""
        StrCpy $WixMode 1
      ${EndIf}
    ${EndIf}
  FunctionEnd

  ; The elevated copy continues where the first one stopped: past the welcome and license pages.
  Function ScopeGuiInit
    ${If} $ScopeElevated = 1
    ${AndIf} $PassiveMode <> 1
      ; 0x408 is what the Next button sends (WM_NOTIFY_OUTER_NEXT). ScopePage skips itself.
      System::Call 'user32::PostMessage(p $HWNDPARENT, i 0x408, p 1, p 0)'
      !if "${LICENSE}" != ""
        System::Call 'user32::PostMessage(p $HWNDPARENT, i 0x408, p 1, p 0)'
      !endif
    ${EndIf}
  FunctionEnd

  Function ScopePage
    !insertmacro MUI_PAGE_FUNCTION_CUSTOM PRE
    ${If} $ScopeElevated = 1
      Abort
    ${EndIf}

    !insertmacro MUI_HEADER_TEXT "Choose Who to Install For" "Only you, or everyone who uses this computer."
    nsDialogs::Create 1018
    Pop $0
    ${NSD_CreateRadioButton} 10u 6u -10u 10u "&Only for me"
    Pop $ScopeOnlyMe
    ${NSD_AddStyle} $ScopeOnlyMe ${WS_GROUP}
    ${NSD_CreateRadioButton} 10u 38u -10u 10u "&Everyone on this computer"
    Pop $ScopeEveryone
    ${NSD_CreateLabel} 22u 18u -22u 10u "Needs no administrator rights."
    Pop $0
    ${NSD_CreateLabel} 22u 50u -22u 10u "Windows asks for an administrator's permission next."
    Pop $0

    ${If} $ScopeInstalled == "CurrentUser"
      EnableWindow $ScopeEveryone 0
      ${NSD_CreateLabel} 10u 76u -10u 30u "${PRODUCTNAME} is already installed only for you, and this updates it. To install it for everyone, uninstall it first. Uninstalling keeps your data unless you choose to delete it."
      Pop $0
    ${ElseIf} $ScopeInstalled == "AllUsers"
      EnableWindow $ScopeOnlyMe 0
      ${NSD_CreateLabel} 10u 76u -10u 30u "${PRODUCTNAME} is already installed for everyone, and this updates it. To install it only for you, uninstall it first. Uninstalling keeps your data unless you choose to delete it."
      Pop $0
    ${ElseIf} $ScopeMsi != ""
      ${NSD_CreateLabel} 10u 76u -10u 30u "${PRODUCTNAME} is already installed for everyone with the .msi installer. The next page removes that install first. Your data is kept."
      Pop $0
    ${EndIf}

    ${If} $MultiUser.InstallMode == "AllUsers"
      ${NSD_Check} $ScopeEveryone
      ${NSD_SetFocus} $ScopeEveryone
    ${Else}
      ${NSD_Check} $ScopeOnlyMe
      ${NSD_SetFocus} $ScopeOnlyMe
    ${EndIf}
    nsDialogs::Show
  FunctionEnd

  Function ScopePageLeave
    ${NSD_GetState} $ScopeEveryone $0
    ${If} $0 = ${BST_CHECKED}
      ${If} $ScopeAdmin <> 1
        Call ScopeElevate
        Abort ; still here: stay on the page, so the user can choose again
      ${EndIf}
      Call ScopeSetAllUsers
    ${Else}
      Call ScopeSetCurrentUser
    ${EndIf}
  FunctionEnd

  Function un.ScopeInit
    ; The copy that has administrator rights is told whose uninstall it is, by their profile folder.
    ${GetParameters} $1
    ClearErrors
    ${GetOptions} $1 "/ELEVATED=" $2
    ${If} ${Errors}
      StrCpy $2 ""
    ${EndIf}
    StrCpy $un.ScopeOtherAccount 0
    ${If} $2 != ""
    ${AndIf} $2 != $PROFILE
      StrCpy $un.ScopeOtherAccount 1
    ${EndIf}

    StrCpy $MultiUser.InstallMode "CurrentUser"
    SetShellVarContext current
    ReadRegStr $0 HKLM "${MANUPRODUCTKEY}" ""
    ${If} $0 == ""
    ${OrIf} $0 != $INSTDIR
      Return
    ${EndIf}

    StrCpy $MultiUser.InstallMode "AllUsers"
    SetShellVarContext all
    UserInfo::GetAccountType
    Pop $0
    ${If} $0 == "Admin"
      Return
    ${EndIf}
    ${If} $2 == ""
    ${AndIfNot} ${Silent}
      ExecShell "runas" "$INSTDIR\uninstall.exe" '/ELEVATED="$PROFILE" $1'
      Quit
    ${EndIf}
    SetErrorLevel ${SCOPE_NEEDS_ADMIN}
    Quit
  FunctionEnd
!macroend
