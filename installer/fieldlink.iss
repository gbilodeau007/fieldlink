; Inno Setup script for the FieldLink IDE (Windows x64).
; Build with installer\build-installer.ps1, which builds the release exe first and
; passes the icon file. Version and names are read from the exe's version info.

#ifndef ExeFile
  #define ExeFile SourcePath + "..\target\release\fieldlink.exe"
#endif
#if !FileExists(ExeFile)
  #error Build the release exe first: cargo build --release -p fieldlink-ide
#endif
#define AppVersion GetStringFileInfo(ExeFile, "ProductVersion")
#define AppName "FieldLink IDE"
#ifndef IconFile
  #define IconFile ""
#endif

[Setup]
; Keep this id for all versions: it is how upgrades find the installed copy.
AppId={{9D90803D-9046-4C76-B2C0-2FF9D38ABAE8}
AppName={#AppName}
AppVersion={#AppVersion}
AppVerName={#AppName} {#AppVersion}
VersionInfoVersion={#AppVersion}
VersionInfoProductName=FieldLink
VersionInfoDescription={#AppName} Setup
; Per-user install by default (no admin rights); setup offers "all users" when it can.
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=dialog commandline
DefaultDirName={autopf}\FieldLink
DefaultGroupName=FieldLink
DisableProgramGroupPage=yes
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0
OutputDir=..\dist
OutputBaseFilename=FieldLink-Setup-{#AppVersion}
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern
UninstallDisplayIcon={app}\fieldlink.exe
UninstallDisplayName={#AppName}
#if IconFile != ""
SetupIconFile={#IconFile}
#endif
; Close a running FieldLink before replacing the exe.
CloseApplications=yes
#ifdef Sign
; Sign the setup program and the uninstaller (build-installer.ps1 defines the
; "fieldlinksign" tool when a certificate is given).
SignTool=fieldlinksign
SignedUninstaller=yes
#endif
; Tell Explorer when the .flproj association is added or removed.
ChangesAssociations=yes

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked
Name: "assocflproj"; Description: "Open FieldLink project files (.flproj) with {#AppName}"; GroupDescription: "File types:"

[Files]
Source: "{#ExeFile}"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\README.md"; DestDir: "{app}"; Flags: ignoreversion

[Registry]
; .flproj -> FieldLink.Project (HKA: the current user's or the machine's classes,
; following the install mode). Removed again on uninstall.
Root: HKA; Subkey: "Software\Classes\.flproj"; ValueType: string; ValueName: ""; ValueData: "FieldLink.Project"; Flags: uninsdeletevalue uninsdeletekeyifempty; Tasks: assocflproj
Root: HKA; Subkey: "Software\Classes\.flproj\OpenWithProgids"; ValueType: string; ValueName: "FieldLink.Project"; ValueData: ""; Flags: uninsdeletevalue uninsdeletekeyifempty; Tasks: assocflproj
Root: HKA; Subkey: "Software\Classes\FieldLink.Project"; ValueType: string; ValueName: ""; ValueData: "FieldLink project"; Flags: uninsdeletekey; Tasks: assocflproj
Root: HKA; Subkey: "Software\Classes\FieldLink.Project\DefaultIcon"; ValueType: string; ValueName: ""; ValueData: "{app}\fieldlink.exe,0"; Tasks: assocflproj
Root: HKA; Subkey: "Software\Classes\FieldLink.Project\shell\open\command"; ValueType: string; ValueName: ""; ValueData: """{app}\fieldlink.exe"" ""%1"""; Tasks: assocflproj
; Listed under "Open with" even when another app is the default.
Root: HKA; Subkey: "Software\Classes\Applications\fieldlink.exe"; Flags: uninsdeletekeyifempty
Root: HKA; Subkey: "Software\Classes\Applications\fieldlink.exe\SupportedTypes"; ValueType: string; ValueName: ".flproj"; ValueData: ""; Flags: uninsdeletekey

[Icons]
Name: "{autoprograms}\{#AppName}"; Filename: "{app}\fieldlink.exe"
Name: "{autodesktop}\{#AppName}"; Filename: "{app}\fieldlink.exe"; Tasks: desktopicon

[Run]
Filename: "{app}\fieldlink.exe"; Description: "{cm:LaunchProgram,{#AppName}}"; Flags: nowait postinstall skipifsilent

; Projects and %APPDATA%\FieldLink (GSDML library, recent projects) are the
; user's data and are kept on uninstall.

[Code]
function NpcapInstalled: Boolean;
begin
  Result := FileExists(ExpandConstant('{sys}\Npcap\wpcap.dll'));
end;

procedure CurPageChanged(CurPageID: Integer);
begin
  if (CurPageID = wpFinished) and not NpcapInstalled then
    WizardForm.FinishedLabel.Caption := WizardForm.FinishedLabel.Caption + #13#10#13#10 +
      'Note: to talk to real devices FieldLink needs Npcap (free, from npcap.com). ' +
      'The built-in Simulation network works without it.';
end;
