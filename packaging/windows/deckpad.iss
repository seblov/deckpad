; Inno Setup script for DeckPad Windows x64 installer.
; Build with: iscc /DAppVersion=0.1.0 packaging\windows\deckpad.iss

#ifndef AppVersion
  #define AppVersion "0.1.0"
#endif

#ifndef BinDir
  #define BinDir "..\..\target\release"
#endif

#ifndef OutDir
  #define OutDir "..\..\dist"
#endif

[Setup]
AppId={{8D7B2B5C-2C1B-4C7A-9F53-0D69A940E210}
AppName=DeckPad
AppVersion={#AppVersion}
AppPublisher=DeckPad Developers
AppPublisherURL=https://github.com/seblov/deckpad
AppSupportURL=https://github.com/seblov/deckpad/issues
AppUpdatesURL=https://github.com/seblov/deckpad/releases
DefaultDirName={autopf}\DeckPad
DefaultGroupName=DeckPad
DisableProgramGroupPage=yes
LicenseFile=..\..\LICENSE-MIT
OutputDir={#OutDir}
OutputBaseFilename=deckpad-{#AppVersion}-windows-x64-setup
Compression=lzma2/ultra64
SolidCompression=yes
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=dialog
WizardStyle=modern
CloseApplications=force
RestartApplications=no
UsePreviousAppDir=yes
UsePreviousGroup=yes
UsePreviousTasks=yes
SetupIconFile=..\assets\deckpad.ico
UninstallDisplayIcon={app}\deckpad-gui.exe

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked
Name: "autostartdaemon"; Description: "Start DeckPad background daemon when signing in to Windows"; GroupDescription: "Background service:"; Flags: checkedonce

[Files]
Source: "{#BinDir}\deckpad-gui.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#BinDir}\deckpad-daemon.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#BinDir}\deckpad-cli.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#BinDir}\deckpad_win_apo.dll"; DestDir: "{app}"; Flags: ignoreversion skipifsourcedoesntexist
Source: "..\assets\deckpad.ico"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\..\LICENSE-MIT"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\..\LICENSE-APACHE"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\DeckPad"; Filename: "{app}\deckpad-gui.exe"; IconFilename: "{app}\deckpad.ico"
Name: "{autodesktop}\DeckPad"; Filename: "{app}\deckpad-gui.exe"; IconFilename: "{app}\deckpad.ico"; Tasks: desktopicon

[Registry]
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: string; ValueName: "DeckPadDaemon"; ValueData: """{app}\deckpad-daemon.exe"""; Flags: uninsdeletevalue; Tasks: autostartdaemon

[Code]
procedure StopDeckPadProcesses();
var
  ResultCode: Integer;
begin
  Exec('taskkill.exe', '/F /IM deckpad-daemon.exe', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
  Exec('taskkill.exe', '/F /IM deckpad-gui.exe', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
begin
  StopDeckPadProcesses();
  Result := '';
end;

[Run]
Filename: "{app}\deckpad-daemon.exe"; Description: "Start DeckPad daemon"; Flags: nowait runhidden skipifsilent runasoriginaluser
Filename: "{app}\deckpad-gui.exe"; Description: "{cm:LaunchProgram,DeckPad}"; Flags: nowait postinstall skipifsilent runasoriginaluser
Filename: "{app}\deckpad-daemon.exe"; Flags: nowait skipifnotsilent runhidden runasoriginaluser
Filename: "{app}\deckpad-gui.exe"; Flags: nowait skipifnotsilent runasoriginaluser
