; OxiPlorer Windows Installer Script for Inno Setup 6 / 7
; Build locally:
;   cargo build --release
;   "C:\Program Files\Inno Setup 7\ISCC.exe" installer\oxiplorer.iss
; Override version from CI:
;   ISCC.exe /DAppVersion=0.2.1 installer\oxiplorer.iss

#ifndef AppVersion
  #define AppVersion "0.2.1"
#endif

#define AppName "OxiPlorer"
#define AppPublisher "Aakash (BeyondSightTech)"
#define AppURL "https://github.com/beyondsighttech/oxiplorer"
#define AppExeName "oxiplorer.exe"

[Setup]
AppId={{8D6E4A2E-6F5B-4B9E-9A3C-7D1F5A2B8C01}
AppName={#AppName}
AppVersion={#AppVersion}
AppVerName={#AppName} {#AppVersion}
AppPublisher={#AppPublisher}
AppPublisherURL={#AppURL}
AppSupportURL={#AppURL}/issues
AppUpdatesURL={#AppURL}/releases
VersionInfoVersion={#AppVersion}.0
VersionInfoProductName={#AppName}
VersionInfoProductVersion={#AppVersion}.0
VersionInfoDescription=OxiPlorer Windows Installer
DefaultDirName={autopf}\{#AppName}
DefaultGroupName={#AppName}
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=dialog
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
DisableProgramGroupPage=yes
LicenseFile=..\LICENSE
OutputDir=..\target\installer
OutputBaseFilename=OxiPlorer-Setup-{#AppVersion}
Compression=lzma2/ultra64
SolidCompression=yes
WizardStyle=modern
CloseApplications=yes
RestartApplications=no
ChangesEnvironment=yes
UninstallDisplayIcon={app}\{#AppExeName}

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "defaultexplorer"; Description: "Open folders, drives and Win+E in OxiPlorer instead of Windows File Explorer"; GroupDescription: "Windows Integration:"; Flags: unchecked
Name: "startmenu"; Description: "Launch OxiPlorer Start Menu at sign-in (keeps Windows Taskbar, Alt+Tab && Win+B native)"; GroupDescription: "Windows Integration:"
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked
Name: "addtopath"; Description: "Add OxiPlorer to current user PATH"; GroupDescription: "Windows Integration:"; Flags: unchecked

[Files]
Source: "..\target\release\{#AppExeName}"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\README.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\LICENSE"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\{#AppName}"; Filename: "{app}\{#AppExeName}"
Name: "{autoprograms}\{#AppName} Start Menu"; Filename: "{app}\{#AppExeName}"; Parameters: "--start-menu"
Name: "{autoprograms}\{#AppName} (Restore Windows Shell)"; Filename: "{app}\{#AppExeName}"; Parameters: "--restore-windows-shell"
Name: "{autodesktop}\{#AppName}"; Filename: "{app}\{#AppExeName}"; Tasks: desktopicon

[Registry]
; Optional per-user PATH entry
Root: HKCU; Subkey: "Environment"; ValueType: expandsz; ValueName: "Path"; ValueData: "{olddata};{app}"; Tasks: addtopath; Check: NeedsAddPath(ExpandConstant('{app}'))

[Run]
; Every per-user step runs as the person who started Setup, never with administrator rights
; Optionally register OxiPlorer as per-user default File Explorer (HKCU, automatically rolled back on uninstall)
Filename: "{app}\{#AppExeName}"; Parameters: "--set-default-explorer"; Flags: runhidden waituntilterminated runasoriginaluser; Tasks: defaultexplorer
; Clean up any legacy v0.1/v0.2 login shell override so stock Windows Taskbar, Alt+Tab, and Win+B stay native
Filename: "{app}\{#AppExeName}"; Parameters: "--shell-uninstall"; Flags: runhidden waituntilterminated runasoriginaluser
; Optionally register the Start Menu companion to run at sign-in (checked by default)
Filename: "{app}\{#AppExeName}"; Parameters: "--install-start-menu"; Flags: runhidden waituntilterminated runasoriginaluser; Tasks: startmenu
Filename: "{app}\{#AppExeName}"; Parameters: "--start-menu"; Flags: runhidden nowait runasoriginaluser; Tasks: startmenu
Filename: "{app}\{#AppExeName}"; Description: "{cm:LaunchProgram,{#StringChange(AppName, '&', '&&')}}"; Flags: nowait postinstall skipifsilent

[UninstallRun]
; Always stop companion and safely roll back all per-user HKCU integrations on uninstall
Filename: "{app}\{#AppExeName}"; Parameters: "--stop-start-menu"; Flags: runhidden; RunOnceId: "OxiPlorerStopStartMenu"
Filename: "{app}\{#AppExeName}"; Parameters: "--uninstall-start-menu"; Flags: runhidden; RunOnceId: "OxiPlorerUninstallStartMenu"
Filename: "{app}\{#AppExeName}"; Parameters: "--unset-default-explorer"; Flags: runhidden; RunOnceId: "OxiPlorerUnsetDefault"
Filename: "{app}\{#AppExeName}"; Parameters: "--shell-uninstall"; Flags: runhidden; RunOnceId: "OxiPlorerShellUninstall"

[Code]
function NeedsAddPath(Param: string): boolean;
var
  OrigPath: string;
begin
  if not RegQueryStringValue(HKEY_CURRENT_USER, 'Environment', 'Path', OrigPath) then
  begin
    Result := True;
    exit;
  end;
  Result := Pos(';' + Uppercase(Param) + ';', ';' + Uppercase(OrigPath) + ';') = 0;
end;

procedure RemoveFromPath(Param: string);
var
  OrigPath: string;
  NewPath: string;
  Start: Integer;
begin
  if not RegQueryStringValue(HKEY_CURRENT_USER, 'Environment', 'Path', OrigPath) then
    exit;
  NewPath := ';' + OrigPath + ';';
  Start := Pos(';' + Uppercase(Param) + ';', Uppercase(NewPath));
  if Start = 0 then
    exit;
  Delete(NewPath, Start, Length(Param) + 1);
  NewPath := Copy(NewPath, 2, Length(NewPath) - 2);
  RegWriteExpandStringValue(HKEY_CURRENT_USER, 'Environment', 'Path', NewPath);
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
begin
  if CurUninstallStep = usPostUninstall then
    RemoveFromPath(ExpandConstant('{app}'));
end;
