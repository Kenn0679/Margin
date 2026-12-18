; Built by scripts/package.ps1, which passes AppVersion, Stage, OutDir and OutName.
; Per-user install: no admin prompt. Config and notes are never touched on uninstall.

[Setup]
AppId={{6F3B1C52-9A0E-4D7A-B8C4-2E5D71A9F043}
AppName=Margin
AppVersion={#AppVersion}
AppPublisher=Kenn0679
AppPublisherURL=https://github.com/Kenn0679/Margin
DefaultDirName={localappdata}\Programs\Margin
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
OutputDir={#OutDir}
OutputBaseFilename={#OutName}
SetupIconFile=src-tauri\icons\icon.ico
UninstallDisplayIcon={app}\margin-core.exe
Compression=lzma2
SolidCompression=yes
WizardStyle=modern
; Margin is closed by the code below, so it can restore the taskbar and work area.
CloseApplications=no
#ifdef UseAuthenticode
SignTool=MarginAuthenticode
SignedUninstaller=yes
#endif

[Files]
Source: "{#Stage}\*"; DestDir: "{app}"; Flags: ignoreversion recursesubdirs

[Icons]
Name: "{userprograms}\Margin"; Filename: "{app}\margin-core.exe"; WorkingDir: "{app}"

[Run]
Filename: "{app}\margin-core.exe"; Description: "Start Margin"; Flags: nowait postinstall skipifsilent

[UninstallRun]
; The sign-in task Margin registers for itself (src-tauri/src/autostart.rs).
Filename: "powershell.exe"; Parameters: "-NoProfile -Command ""Unregister-ScheduledTask -TaskName ('Margin Logon ' + [Security.Principal.WindowsIdentity]::GetCurrent().User.Value) -Confirm:$false"""; Flags: runhidden; RunOnceId: "MarginLogonTask"

[Registry]
; Fallback autostart entry: only removed on uninstall, never created here.
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: none; ValueName: "Margin"; Flags: uninsdeletevalue dontcreatekey

[Code]
// Same normal quit as scripts\restart.ps1: WM_CLOSE to the hidden dispatcher window.
function CloseMargin: Boolean;
var
  Window: HWND;
  Tries: Integer;
begin
  Window := FindWindowByClassName('MarginMainDispatcher');
  if Window <> 0 then
  begin
    PostMessage(Window, 16, 0, 0);
    for Tries := 1 to 60 do
    begin
      if FindWindowByClassName('MarginMainDispatcher') = 0 then Break;
      Sleep(250);
    end;
    // The process and margin-guard exit shortly after the window.
    Sleep(2000);
  end;
  Result := FindWindowByClassName('MarginMainDispatcher') = 0;
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
begin
  if not CloseMargin then
    Result := 'Margin is still running. Quit it from the tray icon, then try again.';
end;

function InitializeUninstall: Boolean;
begin
  Result := CloseMargin;
  if not Result then
    MsgBox('Margin is still running. Quit it from the tray icon, then uninstall again.', mbError, MB_OK);
end;
