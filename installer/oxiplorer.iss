; OxiPlorer Windows Installer Script for Inno Setup 6 / 7
; Build locally:
;   cargo build --release
;   "C:\Program Files\Inno Setup 7\ISCC.exe" installer\oxiplorer.iss
; Override version from CI:
;   ISCC.exe /DAppVersion=0.2.0 installer\oxiplorer.iss

#ifndef AppVersion
  #define AppVersion "0.2.0"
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
UninstallDisplayIcon={app}\{#AppExeName}

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked
Name: "defaultexplorer"; Description: "Register OxiPlorer as per-user default folder handler (HKCU, reversible)"; GroupDescription: "Windows Integration:"; Flags: unchecked
Name: "shellreplace"; Description: "Replace Windows Taskbar && Classic Start Menu with OxiPlorer (HKCU, reversible; sign out/in to activate)"; GroupDescription: "Windows Integration:"; Flags: unchecked
Name: "addtopath"; Description: "Add OxiPlorer to current user PATH"; GroupDescription: "Windows Integration:"; Flags: unchecked

[Files]
Source: "..\target\release\{#AppExeName}"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\README.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\LICENSE"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\{#AppName}"; Filename: "{app}\{#AppExeName}"
Name: "{autoprograms}\{#AppName} (Shell Preview)"; Filename: "{app}\{#AppExeName}"; Parameters: "--shell --preview"
Name: "{autoprograms}\{#AppName} (Restore Windows Shell)"; Filename: "{app}\{#AppExeName}"; Parameters: "--restore-windows-shell"
Name: "{autodesktop}\{#AppName}"; Filename: "{app}\{#AppExeName}"; Tasks: desktopicon

[Registry]
; Optional per-user PATH entry
Root: HKCU; Subkey: "Environment"; ValueType: expandsz; ValueName: "Path"; ValueData: "{olddata};{app}"; Tasks: addtopath; Check: NeedsAddPath(ExpandConstant('{app}'))

[Run]
Filename: "{app}\{#AppExeName}"; Parameters: "--set-default-explorer"; Flags: runhidden nowait; Tasks: defaultexplorer
Filename: "{app}\{#AppExeName}"; Parameters: "--shell-install"; Flags: runhidden waituntilterminated; Tasks: shellreplace
Filename: "{app}\{#AppExeName}"; Description: "{cm:LaunchProgram,{#StringChange(AppName, '&', '&&')}}"; Flags: nowait postinstall skipifsilent

[UninstallRun]
; Always safely roll back any per-user HKCU shell / default-explorer hooks on uninstall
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
