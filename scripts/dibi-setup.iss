; Windows installer for DiBi (Inno Setup 6, free). Built by .github/workflows/release.yml:
;   iscc /DAppVersion=0.1.0 scripts\dibi-setup.iss    -> dist\DiBi-0.1.0-windows-x86_64-setup.exe
; Installs per user by default (no administrator prompt), into %LOCALAPPDATA%\Programs\DiBi; the user may choose
; "for all users" instead. Start menu entry, optional desktop icon, uninstaller in Settings > Apps.
; The configuration (connections, vault) lives in %APPDATA%\dibi and is left alone on uninstall.

#ifndef AppVersion
  #define AppVersion "0.0.0"
#endif

[Setup]
; Never change AppId: Windows recognises a newer DiBi as an upgrade of this one by it.
AppId={{A7DF92AB-1EE7-47CE-BC03-AA589D593651}
AppName=DiBi
AppVersion={#AppVersion}
AppVerName=DiBi {#AppVersion}
AppPublisher=DiBi
AppPublisherURL=https://github.com/diantowa/dibi
AppSupportURL=https://github.com/diantowa/dibi/issues
DefaultDirName={autopf}\DiBi
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=dialog
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
LicenseFile=..\LICENSE
OutputDir=..\dist
OutputBaseFilename=DiBi-{#AppVersion}-windows-x86_64-setup
UninstallDisplayIcon={app}\dibi-app.exe
UninstallDisplayName=DiBi
Compression=lzma2
SolidCompression=yes
WizardStyle=modern

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[Files]
Source: "..\target\release\dibi-app.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\LICENSE"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\DiBi"; Filename: "{app}\dibi-app.exe"
Name: "{autodesktop}\DiBi"; Filename: "{app}\dibi-app.exe"; Tasks: desktopicon

[Run]
Filename: "{app}\dibi-app.exe"; Description: "{cm:LaunchProgram,DiBi}"; Flags: nowait postinstall skipifsilent
