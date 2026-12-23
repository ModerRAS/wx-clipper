; wx-clipper installer for Inno Setup 6.3+.
; Installs for the current user only; no administrator rights are required.

#ifndef MyAppVersion
  #define MyAppVersion "0.5.0"
#endif
#ifndef MyVersionInfoVersion
  #define MyVersionInfoVersion "0.5.0.0"
#endif
#ifndef MySourceDir
  #define MySourceDir "..\target\release"
#endif

#define MyAppName "wx-clipper"
#define MyAppPublisher "ModerRAS"
#define MyAppURL "https://github.com/ModerRAS/wx-clipper"
#define MyAppExeName "wx-clipper.exe"
#define MyListenAddr "127.0.0.1:17331"

[Setup]
AppId={{7E7402D5-DC3D-480D-AD42-64791038F674}
AppName={#MyAppName}
AppVersion={#MyAppVersion}
AppVerName={#MyAppName} {#MyAppVersion}
AppPublisher={#MyAppPublisher}
AppPublisherURL={#MyAppURL}
AppSupportURL={#MyAppURL}/issues
AppUpdatesURL={#MyAppURL}/releases
VersionInfoVersion={#MyVersionInfoVersion}
VersionInfoCompany={#MyAppPublisher}
VersionInfoDescription=wx-clipper tray application setup
VersionInfoProductName={#MyAppName}
DefaultDirName={localappdata}\Programs\{#MyAppName}
DefaultGroupName={#MyAppName}
DisableProgramGroupPage=auto
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
OutputDir=..\dist
OutputBaseFilename=wx-clipper-{#MyAppVersion}-x64-setup
SetupIconFile=..\assets\wx-clipper.ico
UninstallDisplayIcon={app}\{#MyAppExeName}
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern
CloseApplications=yes
RestartApplications=no
UsePreviousAppDir=yes
AllowNoIcons=yes

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "autostart"; Description: "Start wx-clipper in the notification area after signing in"; GroupDescription: "Startup:"; Flags: checkedonce
Name: "desktopicon"; Description: "Create a desktop shortcut"; GroupDescription: "Shortcuts:"; Flags: unchecked

[Files]
Source: "{#MySourceDir}\{#MyAppExeName}"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{group}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"; Parameters: "tray --addr {#MyListenAddr} --output ""{code:GetClipsDir}"""; WorkingDir: "{app}"; IconFilename: "{app}\{#MyAppExeName}"; Comment: "Open wx-clipper in the notification area"
Name: "{group}\Uninstall {#MyAppName}"; Filename: "{uninstallexe}"; Comment: "Uninstall wx-clipper"
Name: "{autodesktop}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"; Parameters: "tray --addr {#MyListenAddr} --output ""{code:GetClipsDir}"""; WorkingDir: "{app}"; IconFilename: "{app}\{#MyAppExeName}"; Comment: "Open wx-clipper in the notification area"; Tasks: desktopicon

[Run]
; Register through the app itself so the tray menu shows the real enabled state.
Filename: "{app}\{#MyAppExeName}"; Parameters: "install --addr {#MyListenAddr} --output ""{code:GetClipsDir}"""; StatusMsg: "Registering wx-clipper for sign-in..."; Tasks: autostart; Check: IsFreshInstall; Flags: runhidden waituntilterminated
Filename: "{app}\{#MyAppExeName}"; Parameters: "tray --addr {#MyListenAddr} --output ""{code:GetClipsDir}"""; Description: "{cm:LaunchProgram,{#MyAppName}}"; Flags: nowait postinstall skipifsilent

[UninstallRun]
; The tray menu toggles the Run value independently of Inno Setup; ask the app to remove it.
Filename: "{app}\{#MyAppExeName}"; Parameters: "uninstall"; Flags: runhidden waituntilterminated; RunOnceId: "RemoveWxClipperAutostart"

[Code]
var
  HadPreviousInstall: Boolean;

function HasPreviousInstall: Boolean;
begin
  Result := RegKeyExists(HKCU, 'Software\Microsoft\Windows\CurrentVersion\Uninstall\{7E7402D5-DC3D-480D-AD42-64791038F674}_is1')
    or RegKeyExists(HKCU32, 'Software\Microsoft\Windows\CurrentVersion\Uninstall\{7E7402D5-DC3D-480D-AD42-64791038F674}_is1')
    or RegKeyExists(HKCU64, 'Software\Microsoft\Windows\CurrentVersion\Uninstall\{7E7402D5-DC3D-480D-AD42-64791038F674}_is1');
end;

function InitializeSetup(): Boolean;
begin
  // Sample before this run creates its own uninstall registration.
  HadPreviousInstall := HasPreviousInstall;
  Result := True;
end;

function GetClipsDir(Param: String): String;
begin
  Result := ExpandConstant('{userdocs}\wx-clipper\clips');
end;

function IsFreshInstall: Boolean;
begin
  Result := not HadPreviousInstall;
end;
