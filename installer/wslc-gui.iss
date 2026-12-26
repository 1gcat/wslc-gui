; wslc-gui Inno Setup 6 installer script.
; Parameterize via:
;   iscc /DAppVersion=0.1.0 /DAppArch=x64 [/DTargetTriple=x86_64-pc-windows-msvc] [/DOutputDir=...] installer\wslc-gui.iss

#ifndef AppVersion
  #define AppVersion "0.1.0"
#endif
#ifndef AppArch
  #define AppArch "x64"
#endif
#ifndef RepoRoot
  #define RepoRoot ".."
#endif
#ifndef OutputDir
  #define OutputDir RepoRoot + "\dist"
#endif
#ifdef TargetTriple
  #define ReleaseExe RepoRoot + "\target\" + TargetTriple + "\release\wslc-gui.exe"
#else
  #define ReleaseExe RepoRoot + "\target\release\wslc-gui.exe"
#endif

[Setup]
AppId={{D33F1058-4591-4430-A04F-3D606EC4C3FA}
AppName=wslc-gui
AppVersion={#AppVersion}
AppPublisher=1gcat
AppPublisherURL=https://github.com/1gcat/wslc-gui
AppSupportURL=https://github.com/1gcat/wslc-gui/issues
AppUpdatesURL=https://github.com/1gcat/wslc-gui/releases
DefaultDirName={autopf}\wslc-gui
DefaultGroupName=wslc-gui
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=dialog
LicenseFile={#RepoRoot}\LICENSE
SetupIconFile={#RepoRoot}\assets\generated\app.ico
UninstallDisplayIcon={app}\wslc-gui.exe
OutputDir={#OutputDir}
OutputBaseFilename=wslc-gui-{#AppVersion}-windows-{#AppArch}-setup
Compression=lzma2
SolidCompression=yes
WizardStyle=modern
CloseApplications=yes
RestartApplications=no
#if AppArch == "arm64"
ArchitecturesAllowed=arm64
ArchitecturesInstallIn64BitMode=arm64
#else
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
#endif

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[Files]
Source: "{#ReleaseExe}"; DestDir: "{app}"; DestName: "wslc-gui.exe"; Flags: ignoreversion
Source: "{#RepoRoot}\LICENSE"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#RepoRoot}\THIRD_PARTY_NOTICES.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#RepoRoot}\README.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#RepoRoot}\README.zh-CN.md"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{group}\wslc-gui"; Filename: "{app}\wslc-gui.exe"
Name: "{autodesktop}\wslc-gui"; Filename: "{app}\wslc-gui.exe"; Tasks: desktopicon

[Run]
Filename: "{app}\wslc-gui.exe"; Description: "{cm:LaunchProgram,wslc-gui}"; Flags: nowait postinstall skipifsilent
Filename: "{app}\wslc-gui.exe"; Flags: nowait runasoriginaluser; Check: ShouldRelaunchAfterSilentUpdate

[Code]
function HasSwitch(SwitchName: String): Boolean;
var
  I: Integer;
begin
  Result := False;
  for I := 1 to ParamCount do
  begin
    if CompareText(ParamStr(I), SwitchName) = 0 then
    begin
      Result := True;
      exit;
    end;
  end;
end;

function ShouldRelaunchAfterSilentUpdate: Boolean;
begin
  Result := HasSwitch('/RELAUNCH');
end;
