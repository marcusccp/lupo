; iscc /DArch=x64|arm64 /DScope=system|user /DVersion=x /DSource=lupo.exe windows.iss
; "system" installs for everyone (asks for admin), "user" only for the current account.
[Setup]
AppId={{6F0C2B7A-4E1D-4B8E-9C53-2A7F1D9E4C10}
AppName=Lupo
AppVersion={#Version}
AppPublisher=marcusccp
AppPublisherURL=https://github.com/marcusccp/lupo
DefaultDirName={autopf}\Lupo
DisableProgramGroupPage=yes
DisableDirPage=auto
SetupIconFile=icon.ico
UninstallDisplayIcon={app}\lupo.ico
CloseApplications=yes
Compression=lzma2/ultra64
SolidCompression=yes
WizardStyle=modern
#if Scope == "system"
PrivilegesRequired=admin
OutputBaseFilename=lupo-windows-{#Arch}-setup
#else
PrivilegesRequired=lowest
OutputBaseFilename=lupo-windows-{#Arch}-user-setup
#endif
#if Arch == "arm64"
ArchitecturesAllowed=arm64
ArchitecturesInstallIn64BitMode=arm64
#else
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
#endif

[Files]
Source: "{#Source}"; DestDir: "{app}"; DestName: "lupo.exe"; Flags: ignoreversion
Source: "icon.ico"; DestDir: "{app}"; DestName: "lupo.ico"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\Lupo"; Filename: "{app}\lupo.exe"; IconFilename: "{app}\lupo.ico"

[Run]
Filename: "{app}\lupo.exe"; Description: "Open Lupo"; Flags: nowait postinstall skipifsilent
