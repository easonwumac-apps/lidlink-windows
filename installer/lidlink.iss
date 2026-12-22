; Inno Setup 6 script. Build: iscc /DAppVersion=0.1.0 installer\lidlink.iss
; (run from the repository root, after `cargo build --release`).

#ifndef AppVersion
  #define AppVersion "0.1.4"
#endif

#define AppName "Lidlink"
#define AppExe "lidlink.exe"
#define AppURL "https://github.com/easonwumac-apps/lidlink-windows"
#define RunKey "Software\Microsoft\Windows\CurrentVersion\Run"

[Setup]
AppId={{FEA6AAA9-8490-47BC-8DA1-1C0418CAC477}
AppName={#AppName}
AppVersion={#AppVersion}
AppVerName={#AppName} {#AppVersion}
AppPublisher=easonwumac
AppPublisherURL={#AppURL}
AppSupportURL={#AppURL}
AppUpdatesURL={#AppURL}/releases
VersionInfoVersion={#AppVersion}
DefaultDirName={autopf}\{#AppName}
DefaultGroupName={#AppName}
DisableProgramGroupPage=yes
PrivilegesRequired=admin
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
; Version 2004: the first that keeps the darkening windows out of what the phone sees.
MinVersion=10.0.19041
; The autostart value is per user (HKCU, as the app's tray menu uses it). It lands in the account that
; approves the UAC prompt, which is the signed-in user unless an administrator password is typed for another account.
UsedUserAreasWarning=no
SetupIconFile=..\assets\lidlink.ico
UninstallDisplayIcon={app}\{#AppExe}
UninstallDisplayName={#AppName}
OutputDir=..\target\installer
OutputBaseFilename=Lidlink-Setup-{#AppVersion}
Compression=lzma2
SolidCompression=yes
WizardStyle=modern
ShowLanguageDialog=auto
CloseApplications=yes
RestartApplications=no

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"; InfoBeforeFile: "privacy-en.txt"
Name: "chinesetraditional"; MessagesFile: "ChineseTraditional.isl"; InfoBeforeFile: "privacy-zh.txt"

[CustomMessages]
english.StartAtSignIn=Start Lidlink when I sign in
chinesetraditional.StartAtSignIn=登入時自動啟動 Lidlink

[Tasks]
Name: "autostart"; Description: "{cm:StartAtSignIn}"
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; Flags: unchecked

[Files]
Source: "..\target\release\{#AppExe}"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\target\release\THIRD-PARTY-NOTICES.txt"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\LICENSE-MIT"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\LICENSE-APACHE"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\{#AppName}"; Filename: "{app}\{#AppExe}"
Name: "{autodesktop}\{#AppName}"; Filename: "{app}\{#AppExe}"; Tasks: desktopicon

[Registry]
Root: HKCU; Subkey: "{#RunKey}"; ValueType: string; ValueName: "{#AppName}"; \
  ValueData: """{app}\{#AppExe}"" --background"; Flags: uninsdeletevalue; Tasks: autostart

[Run]
Filename: "{sys}\netsh.exe"; Parameters: "advfirewall firewall delete rule name=""{#AppName}"""; \
  Flags: runhidden waituntilterminated; StatusMsg: "Configuring the firewall..."
Filename: "{sys}\netsh.exe"; \
  Parameters: "advfirewall firewall add rule name=""{#AppName}"" dir=in action=allow program=""{app}\{#AppExe}"" enable=yes profile=any"; \
  Flags: runhidden waituntilterminated; StatusMsg: "Configuring the firewall..."
Filename: "{app}\{#AppExe}"; Parameters: "--install-service"; \
  Flags: runhidden waituntilterminated; StatusMsg: "Starting the Lidlink Desktop service..."
Filename: "{app}\{#AppExe}"; Description: "{cm:LaunchProgram,{#AppName}}"; \
  Flags: nowait postinstall skipifsilent runasoriginaluser

[UninstallRun]
; First, or the service manager starts it again after taskkill ends it.
Filename: "{app}\{#AppExe}"; Parameters: "--remove-service"; \
  Flags: runhidden waituntilterminated; RunOnceId: "RemoveService"
Filename: "{sys}\taskkill.exe"; Parameters: "/im {#AppExe} /f"; \
  Flags: runhidden waituntilterminated; RunOnceId: "StopLidlink"
Filename: "{sys}\netsh.exe"; Parameters: "advfirewall firewall delete rule name=""{#AppName}"""; \
  Flags: runhidden waituntilterminated; RunOnceId: "RemoveFirewallRule"

[Code]
var
  ServiceRemoved, Installed: Boolean;

// The service and its helper run the installed program: stop them before files are replaced. A version from
// before the service does not know the switch and exits at once.
function PrepareToInstall(var NeedsRestart: Boolean): String;
var
  Code: Integer;
begin
  Result := '';
  if FileExists(ExpandConstant('{app}\{#AppExe}')) then
    ServiceRemoved := Exec(ExpandConstant('{app}\{#AppExe}'), '--remove-service', '', SW_HIDE, ewWaitUntilTerminated, Code);
end;

procedure CurStepChanged(CurStep: TSetupStep);
begin
  if CurStep = ssPostInstall then
    Installed := True;
end;

// An update that stopped partway (Lidlink could not be closed, or it was cancelled) puts the service back.
procedure DeinitializeSetup();
var
  Code: Integer;
begin
  if ServiceRemoved and not Installed and FileExists(ExpandConstant('{app}\{#AppExe}')) then
    Exec(ExpandConstant('{app}\{#AppExe}'), '--install-service', '', SW_HIDE, ewWaitUntilTerminated, Code);
end;

// The tray menu can turn autostart on without the installer's task, so remove the value unconditionally.
procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
begin
  if CurUninstallStep = usPostUninstall then
    RegDeleteValue(HKEY_CURRENT_USER, '{#RunKey}', '{#AppName}');
end;
