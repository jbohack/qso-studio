[Setup]
AppId=QSOStudio
AppName=QSO Studio
AppVersion={#AppVersion}
DefaultDirName={localappdata}\Programs\QSO Studio
DisableDirPage=yes
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
MinVersion=10.0
SetupIconFile=..\..\Resources\icons\icon.ico
UninstallDisplayIcon={app}\QSO Studio.exe
CloseApplications=no
OutputBaseFilename=qso-studio-{#AppVersion}-windows-x86_64-setup
Compression=lzma2
SolidCompression=yes

[Tasks]
Name: "desktopicon"; Description: "Create a desktop shortcut"; Flags: unchecked

[Files]
Source: "{#PackageDir}\QSO Studio.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#PackageDir}\README.txt"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#PackageDir}\LICENSE.txt"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#PackageDir}\LICENSE-ft8_lib.txt"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#PackageDir}\LICENSE-leaflet.txt"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#PackageDir}\LICENSE-tqsl.txt"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#PackageDir}\THIRD-PARTY-LICENSES.txt"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{userprograms}\QSO Studio"; Filename: "{app}\QSO Studio.exe"
Name: "{userdesktop}\QSO Studio"; Filename: "{app}\QSO Studio.exe"; Tasks: desktopicon
