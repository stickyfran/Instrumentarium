; Instrumentarium Inno Setup Installer Script
#define MyAppName "Instrumentarium"
#ifndef MyAppVersion
#define MyAppVersion "0.9.0"
#endif
#ifndef MyAppArch
#define MyAppArch "x64"
#endif
#ifndef MyInnoArch
#define MyInnoArch "x64compatible"
#endif
#ifndef BinDir
#define BinDir "..\target\release"
#endif
#define MyAppPublisher "stickyfran"
#define MyAppURL "https://github.com/stickyfran/Instrumentarium"
#define MyAppExeName "instrumentarium-rs.exe"
#define MyMcpExeName "instrumentarium-mcp.exe"

[Setup]
AppId={{8D6B4A3E-1C92-4E7A-9B0F-7C2E5D1A4F01}
AppName={#MyAppName}
AppVersion={#MyAppVersion}
AppPublisher={#MyAppPublisher}
AppPublisherURL={#MyAppURL}
AppSupportURL={#MyAppURL}
DefaultDirName={autopf}\{#MyAppName}
DefaultGroupName={#MyAppName}
PrivilegesRequired=admin
OutputBaseFilename=Instrumentarium-{#MyAppVersion}-windows-{#MyAppArch}-Setup
SetupIconFile=instrumentarium.ico
Compression=lzma2
SolidCompression=yes
WizardStyle=modern
ArchitecturesAllowed={#MyInnoArch}
ArchitecturesInstallIn64BitMode={#MyInnoArch}
ChangesAssociations=yes

[Languages]
Name: "spanish"; MessagesFile: "compiler:Languages\Spanish.isl"
Name: "english"; MessagesFile: "compiler:Default.isl"

[Files]
Source: "{#BinDir}\{#MyAppExeName}"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#BinDir}\{#MyMcpExeName}"; DestDir: "{app}"; Flags: ignoreversion
Source: "instrumentarium.ico"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{group}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"; IconFilename: "{app}\instrumentarium.ico"
Name: "{autodesktop}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"; IconFilename: "{app}\instrumentarium.ico"; Tasks: desktopicon

[Tasks]
Name: "desktopicon"; Description: "Crear acceso directo en el escritorio"; GroupDescription: "Accesos directos:"

[Registry]
Root: HKCR; Subkey: ".vstpack"; ValueType: string; ValueName: ""; ValueData: "Instrumentarium.VSTPack"; Flags: uninsdeletevalue
Root: HKCR; Subkey: "Instrumentarium.VSTPack"; ValueType: string; ValueName: ""; ValueData: "Instrumentarium VSTPack Archive"; Flags: uninsdeletekey
Root: HKCR; Subkey: "Instrumentarium.VSTPack\DefaultIcon"; ValueType: string; ValueName: ""; ValueData: "{app}\instrumentarium.ico"
Root: HKCR; Subkey: "Instrumentarium.VSTPack\shell\open\command"; ValueType: string; ValueName: ""; ValueData: """{app}\{#MyAppExeName}"" ""%1"""

[Run]
Filename: "{app}\{#MyAppExeName}"; Description: "Ejecutar {#MyAppName}"; Flags: nowait postinstall skipifsilent
