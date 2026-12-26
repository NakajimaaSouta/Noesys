; Inno Setup script for the Lumen desktop app.
; Build with: powershell -ExecutionPolicy Bypass -File .\installer.ps1
; Produces dist\Lumen-<version>-Setup.exe (per-user install, no admin needed).

#define AppName "Lumen"
#define AppVersion "0.1.8"
#define AppVerName "Lumen 0.1.8"
#define AppPublisher "Lumen"
#define AppExe "lumen-desktop.exe"
#define AppId "{{8F2C1B64-5D3A-4E77-9A1B-6C0E4D2F7A93}"

[Setup]
AppId={#AppId}
AppName={#AppName}
AppVersion={#AppVersion}
AppVerName={#AppVerName}
AppPublisher={#AppPublisher}
VersionInfoVersion={#AppVersion}
VersionInfoProductName={#AppName}
VersionInfoProductVersion={#AppVersion}
VersionInfoDescription={#AppVerName} Setup
DefaultDirName={autopf}\{#AppName}
DefaultGroupName={#AppName}
DisableProgramGroupPage=yes
; Per-user by default (no UAC); the user can switch to an all-users install.
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=dialog
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0
OutputDir=..\dist
OutputBaseFilename=Lumen-{#AppVersion}-Setup
SetupIconFile=..\assets\lumen.ico
UninstallDisplayIcon={app}\{#AppExe}
UninstallDisplayName={#AppVerName}
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern
LicenseFile=..\README.md
AllowNoIcons=yes
CloseApplications=yes
RestartApplications=no

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[Files]
Source: "..\bin\lumen.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\bin\lumen-desktop.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\bin\WebView2Loader.dll"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\README.md"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{group}\{#AppName}"; Filename: "{app}\{#AppExe}"; WorkingDir: "{%USERPROFILE}"; IconFilename: "{app}\{#AppExe}"
Name: "{group}\{cm:UninstallProgram,{#AppName}}"; Filename: "{uninstallexe}"
Name: "{autodesktop}\{#AppName}"; Filename: "{app}\{#AppExe}"; WorkingDir: "{%USERPROFILE}"; IconFilename: "{app}\{#AppExe}"; Tasks: desktopicon

[Registry]
; Lumen writes this for its reminders; the uninstaller removes it.
Root: HKCU; Subkey: "Software\Classes\AppUserModelId\Lumen.Planner"; Flags: dontcreatekey uninsdeletekey

[Run]
Filename: "{app}\{#AppExe}"; Description: "{cm:LaunchProgram,{#StringChange(AppVerName, '&', '&&')}}"; Flags: nowait postinstall skipifsilent

[Code]
const
  WebView2Key = 'SOFTWARE\WOW6432Node\Microsoft\EdgeUpdate\Clients\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}';
  WebView2KeyUser = 'Software\Microsoft\EdgeUpdate\Clients\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}';

function WebView2Installed: Boolean;
var
  Version: String;
begin
  Result :=
    RegQueryStringValue(HKLM, WebView2Key, 'pv', Version) or
    RegQueryStringValue(HKCU, WebView2KeyUser, 'pv', Version);
end;

function InitializeSetup: Boolean;
begin
  Result := True;
  if not WebView2Installed and not WizardSilent then
    MsgBox('Lumen needs the Microsoft Edge WebView2 Runtime, which is not installed.' + #13#10 +
      'Windows 11 normally has it. Otherwise get it from:' + #13#10 +
      'https://go.microsoft.com/fwlink/p/?LinkId=2124703', mbInformation, MB_OK);
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
  DataDir: String;
begin
  if CurUninstallStep = usPostUninstall then
  begin
    DataDir := ExpandConstant('{%USERPROFILE}\.lumen');
    { A silent uninstall has nobody to ask: the data stays. }
    if DirExists(DataDir) and not UninstallSilent then
      if MsgBox('Also delete your Lumen data (chats, settings, API keys) in' + #13#10 + DataDir + '?',
        mbConfirmation, MB_YESNO or MB_DEFBUTTON2) = IDYES then
        DelTree(DataDir, True, True, True);
  end;
end;
