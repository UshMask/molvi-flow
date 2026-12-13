; Compiled by build-installer.ps1 from a verified Windows ZIP.
Unicode true
RequestExecutionLevel user
ManifestDPIAware true
SetCompressor zlib
Name "Molvi Flow"
OutFile "${OUTPUT}"
VIProductVersion "${VERSION}.0"
VIAddVersionKey "ProductName" "Molvi Flow"
VIAddVersionKey "CompanyName" "UshMask"
VIAddVersionKey "FileDescription" "Установка Molvi Flow для Windows x64"
VIAddVersionKey "FileVersion" "${VERSION}"
VIAddVersionKey "LegalCopyright" "Molvi Flow contributors"

!include MUI2.nsh
!include x64.nsh
!include "${MANIFEST}"
!define REGKEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\Molviflow"
!define APP "molvi-desktop.exe"
!define REMOVER "Uninstall.exe"
!ifdef QA_ROOT
  !define DEST "${QA_ROOT}\installed"
!else
  !define DEST "$LOCALAPPDATA\Programs\Molviflow"
!endif

!define MUI_ICON "${APP_ICON}"
!define MUI_UNICON "${APP_ICON}"
!define MUI_WELCOMEPAGE_TITLE "Установка Molvi Flow ${VERSION}"
!define MUI_WELCOMEPAGE_TEXT "Голосовой ввод для Windows x64.$\r$\n$\r$\nПрограмма будет доступна в меню «Пуск» для текущего пользователя.$\r$\n$\r$\nЕсли Molvi Flow уже работает, завершите программу через значок в трее. Настройки, история и модели сохранятся.$\r$\n$\r$\nМодель распознавания можно скачать при первом запуске или установить с диска."
!insertmacro MUI_PAGE_WELCOME
!insertmacro MUI_PAGE_INSTFILES
!define MUI_FINISHPAGE_TITLE "Molvi Flow установлен"
!define MUI_FINISHPAGE_TEXT "Мастер поможет проверить микрофон, выбрать клавишу и распознать первую фразу. Для примеров микрофон не нужен."
!ifndef QA_ROOT
  !define MUI_FINISHPAGE_RUN "$INSTDIR\${APP}"
  !define MUI_FINISHPAGE_RUN_TEXT "Запустить Molvi Flow"
!endif
!insertmacro MUI_PAGE_FINISH
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!define MUI_FINISHPAGE_TEXT "Программа удалена. Настройки, история и модели сохранены в $APPDATA\Molviflow. Ключи в диспетчере учётных данных Windows не удалены."
!insertmacro MUI_UNPAGE_FINISH
!insertmacro MUI_LANGUAGE "Russian"

Var stage

; Reject reparse points and files in use before touching existing files.
!macro CheckPath path
  StrCpy $0 "${path}"
  System::Call 'kernel32::GetFileAttributesW(w r0) i.r1'
  ${If} $1 != -1
    IntOp $1 $1 & 0x400
    ${If} $1 != 0
      Goto locked
    ${EndIf}
  ${EndIf}
!macroend
!macro CheckDirectory name
  !insertmacro CheckPath "$INSTDIR\${name}"
!macroend
!macro CheckFile name
  !insertmacro CheckPath "$INSTDIR\${name}"
  ${If} $1 != -1
    ; Request write and delete access without sharing.
    System::Call 'kernel32::CreateFileW(w r0, i 0x40010000, i 0, p 0, i 3, i 0, p 0) p.r2'
    ${If} $2 == -1
      Goto locked
    ${EndIf}
    System::Call 'kernel32::CloseHandle(p r2)'
  ${EndIf}
!macroend
!macro Prepare
  SetShellVarContext current
  SetRegView 64
  ${IfNot} ${RunningX64}
    MessageBox MB_ICONSTOP "Нужна 64-разрядная версия Windows." /SD IDOK
    SetErrorLevel 3
    Abort
  ${EndIf}
  !ifndef QA_ROOT
    !insertmacro CheckPath "$LOCALAPPDATA\Programs"
  !endif
  !insertmacro CheckPath "$INSTDIR"
  !insertmacro EachDirectory CheckDirectory
  !insertmacro EachFile CheckFile
  Goto ready
locked:
  MessageBox MB_ICONSTOP "Не удалось получить доступ к файлу.$\r$\n$0$\r$\n$\r$\nЗавершите Molvi Flow через трей и повторите попытку. Проверьте права на папку." /SD IDOK
  SetErrorLevel 32
  Abort
ready:
!macroend
!macro MakeDirectory name
  CreateDirectory "$INSTDIR\${name}"
  CreateDirectory "$stage\old\${name}"
!macroend
!macro BackupFile name
  IfFileExists "$INSTDIR\${name}" 0 +3
  Rename "$INSTDIR\${name}" "$stage\old\${name}"
  IfErrors restore
!macroend
!macro PublishFile name
  Rename "$stage\new\${name}" "$INSTDIR\${name}"
  IfErrors revert
!macroend
!macro RevertFile name
  IfFileExists "$stage\new\${name}" +2 0
  Delete "$INSTDIR\${name}"
!macroend
!macro RestoreFile name
  IfFileExists "$stage\old\${name}" 0 +2
  Rename "$stage\old\${name}" "$INSTDIR\${name}"
!macroend
!macro DeleteFile name
  IfFileExists "$INSTDIR\${name}" 0 +2
  Delete "$INSTDIR\${name}"
!macroend
!macro DeleteDirectory name
  RMDir "$INSTDIR\${name}"
!macroend

Function .onInit
  ; Use a fixed per-user path even when /D was supplied.
  StrCpy $INSTDIR "${DEST}"
FunctionEnd

; Check dependencies of the x64 application, not the x86 NSIS stub.
; Do not require the runtime to remove Molvi Flow.
Function CheckRuntime
  ${DisableX64FSRedirection}
  IfFileExists "$WINDIR\System32\MSVCP140.dll" 0 missing
  IfFileExists "$WINDIR\System32\MSVCP140_1.dll" 0 missing
  IfFileExists "$WINDIR\System32\VCRUNTIME140.dll" 0 missing
  IfFileExists "$WINDIR\System32\VCRUNTIME140_1.dll" 0 missing
  ${EnableX64FSRedirection}
  Return
missing:
  ${EnableX64FSRedirection}
  MessageBox MB_YESNO|MB_ICONEXCLAMATION|MB_DEFBUTTON2 "Для запуска Molvi Flow нужен Microsoft Visual C++ Redistributable (x64). Установите его, затем снова запустите установку Molvi Flow.$\r$\n$\r$\nОткрыть официальную ссылку Microsoft для скачивания в браузере?$\r$\nhttps://aka.ms/vc14/vc_redist.x64.exe" /SD IDNO IDNO stop
  ExecShell "open" "https://aka.ms/vc14/vc_redist.x64.exe"
stop:
  SetErrorLevel 6
  Abort
FunctionEnd

Section "Molvi Flow"
  !insertmacro Prepare
  Call CheckRuntime
  ClearErrors
  CreateDirectory "$INSTDIR"
  IfErrors failed
  ; Stage on the destination volume for atomic file moves.
  GetTempFileName $stage "$INSTDIR"
  IfErrors failed
  Delete "$stage"
  CreateDirectory "$stage\new"
  IfErrors failed
  SetOutPath "$stage\new"
  File /r "${SOURCE}\*"
  WriteUninstaller "$stage\new\${REMOVER}"
  SetOutPath "$INSTDIR"
  !insertmacro EachDirectory MakeDirectory
  IfErrors failed
  !insertmacro EachFile BackupFile
  !insertmacro EachFile PublishFile

  !ifndef QA_ROOT
    CreateShortcut "$SMPROGRAMS\Molvi Flow.lnk" "$INSTDIR\${APP}"
    WriteRegStr HKCU "${REGKEY}" "DisplayName" "Molvi Flow"
    WriteRegStr HKCU "${REGKEY}" "DisplayVersion" "${VERSION}"
    WriteRegStr HKCU "${REGKEY}" "Publisher" "UshMask"
    WriteRegStr HKCU "${REGKEY}" "InstallLocation" "$INSTDIR"
    WriteRegStr HKCU "${REGKEY}" "DisplayIcon" "$INSTDIR\${APP}"
    WriteRegStr HKCU "${REGKEY}" "UninstallString" '"$INSTDIR\${REMOVER}"'
    WriteRegStr HKCU "${REGKEY}" "QuietUninstallString" '"$INSTDIR\${REMOVER}" /S'
    WriteRegDWORD HKCU "${REGKEY}" "EstimatedSize" ${SIZE_KB}
    WriteRegDWORD HKCU "${REGKEY}" "NoModify" 1
    WriteRegDWORD HKCU "${REGKEY}" "NoRepair" 1
  !endif
  ; Only our fresh staging directory, never the installation root.
  RMDir /r "$stage"
  Goto done
revert:
  !insertmacro EachFile RevertFile
restore:
  !insertmacro EachFile RestoreFile
failed:
  MessageBox MB_ICONSTOP "Установка не завершена. Проверьте доступ к папке и свободное место.$\r$\n$INSTDIR" /SD IDOK
  SetErrorLevel 4
  Abort
done:
SectionEnd

Section "Uninstall"
  ${If} $INSTDIR != "${DEST}"
    SetErrorLevel 5
    Abort
  ${EndIf}
  !insertmacro Prepare
  ClearErrors
  !insertmacro EachFile DeleteFile
  IfErrors 0 +4
  MessageBox MB_ICONSTOP "Не все файлы удалось удалить. Завершите Molvi Flow и повторите попытку." /SD IDOK
  SetErrorLevel 4
  Abort
  !insertmacro EachDirectory DeleteDirectory
  RMDir "$INSTDIR"
  !ifndef QA_ROOT
    Delete "$SMPROGRAMS\Molvi Flow.lnk"
    DeleteRegKey HKCU "${REGKEY}"
    ReadRegStr $0 HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "Molviflow"
    ${If} $0 == '"$INSTDIR\${APP}"'
      DeleteRegValue HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "Molviflow"
    ${EndIf}
  !endif
SectionEnd
