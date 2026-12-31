; The Windows setup program, for Inno Setup 6.7. package.ps1 passes these with /D:
;   Version     of Cargo.toml
;   Repository  the web address of the project
;   Folder      what to install, the same folder that becomes the zip
;   Artwork     where build.rs left marslight.ico and marslight.png
;
; Marslight updates itself by running this right before it ends:
;   setup /VERYSILENT /SUPPRESSMSGBOXES /NORESTART /SP- /DIR=FOLDER /LOG=FILE
;         /update=installed|portable [/relaunch=1]
; "portable" is a copy from the zip. It gets the new files and nothing else, so
; no shortcut, no uninstaller and no entry in Windows. /relaunch=1 starts
; Marslight afterwards, also if the update failed, but not while somebody
; uninstalls it.

#ifndef Version
  #error Run package.ps1. It passes the version and the folders.
#endif
#if Ver < EncodeVer(6, 7, 0)
  #error Marslight needs Inno Setup 6.7 or newer.
#endif

; Windows and every later setup know the installed copy by this. Never change it.
#define AppId "{3A3D3B52-BBD1-4C8F-B4C0-F568BA150052}"

[Setup]
AppId={{#AppId}
AppName=Marslight
AppVersion={#Version}
AppVerName=Marslight {#Version}
AppPublisher=Marslight
AppPublisherURL={#Repository}
AppSupportURL={#Repository}/issues
AppUpdatesURL={#Repository}/releases
VersionInfoVersion={#Version}
UninstallDisplayName=Marslight
UninstallDisplayIcon={app}\marslight.exe
SetupIconFile={#Artwork}\marslight.ico
WizardStyle=modern dynamic
WizardImageFile={#Artwork}\marslight.png
WizardImageFileDynamicDark={#Artwork}\marslight.png
WizardSmallImageFile={#Artwork}\marslight.png
WizardSmallImageFileDynamicDark={#Artwork}\marslight.png
Compression=lzma2/ultra64
SolidCompression=yes

; Per user, below %LOCALAPPDATA%\Programs.
PrivilegesRequired=lowest
DefaultDirName={autopf}\Marslight
DisableProgramGroupPage=yes
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0
; A copy from the zip can be anywhere, also in the root of a USB drive.
AllowRootDirectory=yes
; This guards setups with administrator rights. Here it would only refuse
; folders behind a junction, for Marslight too when it is started from here.
RedirectionGuard=no

; A stream must not end because of a setup. PrepareToInstall asks the user.
CloseApplications=no
RestartApplications=no
Uninstallable=not OnlyFiles

[InstallDelete]
; What a setup leaves behind if the computer loses power while it copies.
Type: files; Name: "{app}\is-*.tmp"

[Files]
; The program comes last. If a file cannot be written, the old program is still
; there and the update can be repeated.
Source: "{#Folder}\*"; Excludes: "\marslight.exe"; DestDir: "{app}"; Flags: ignoreversion overwritereadonly recursesubdirs; Check: WantsDocuments
Source: "{#Folder}\marslight.exe"; DestDir: "{app}"; Flags: ignoreversion overwritereadonly

[Tasks]
Name: desktopicon; Description: "Add an icon to the desktop"; Flags: unchecked

[Icons]
Name: "{autoprograms}\Marslight"; Filename: "{app}\marslight.exe"; Check: WantsShortcut('{autoprograms}\Marslight.lnk')
Name: "{autodesktop}\Marslight"; Filename: "{app}\marslight.exe"; Tasks: desktopicon; Check: WantsShortcut('{autodesktop}\Marslight.lnk')

[Run]
Filename: "{app}\marslight.exe"; Description: "Start Marslight"; Flags: nowait postinstall skipifsilent

[Code]
const
  GENERIC_WRITE = $40000000;
  OPEN_EXISTING = 3;
  INVALID_HANDLE_VALUE = -1;
  ERROR_SHARING_VIOLATION = 32;

function CreateFile(Name: String; Access, Share, Security, Creation, Flags: DWORD;
  Template: THandle): THandle; external 'CreateFileW@kernel32.dll stdcall';
function CloseHandle(Handle: THandle): BOOL; external 'CloseHandle@kernel32.dll stdcall';

{ The last page has room for a tall picture. The planet stays round there. }
procedure InitializeWizard;
begin
  with WizardForm.WizardBitmapImage2 do
  begin
    Left := ScaleX(24);
    Width := Width - 2 * Left;
    Top := (Height - Width) div 2;
    Height := Width;
  end;
end;

function IsUpdate: Boolean;
begin
  Result := ExpandConstant('{param:update}') <> '';
end;

{ The uninstaller comes along when somebody copies the installed folder. Such a
  copy must not take over the entry and the shortcuts of the installed one. }
function OnlyFiles: Boolean;
var
  Installed: String;
begin
  Result := IsUpdate;
  if ExpandConstant('{param:update}') = 'installed' then
    Result := not (RegQueryStringValue(HKCU,
      'Software\Microsoft\Windows\CurrentVersion\Uninstall\{#AppId}_is1',
      'Inno Setup: App Path', Installed) and PathSame(Installed, ExpandConstant('{app}')));
end;

{ Somebody can take only the program out of the zip and put it beside files of
  their own. An update must not replace a LICENSE that belongs to them. }
function WantsDocuments: Boolean;
begin
  Result := (ExpandConstant('{param:update}') <> 'portable')
    or not FileExists(ExpandConstant('{app}\marslight.exe'))
    or FileExists(ExpandConstant('{app}\THIRD_PARTY_LICENSES.html'));
end;

{ An update refreshes a shortcut, but does not bring back a deleted one. }
function WantsShortcut(Name: String): Boolean;
begin
  Result := not OnlyFiles and (not IsUpdate or FileExists(ExpandConstant(Name)));
end;

{ An update and the uninstaller of a folder know each other by this. }
function MutexOf(Folder: String): String;
begin
  Result := 'Marslight-' + GetSHA256OfUnicodeString(Lowercase(Folder));
end;

{ Whoever uninstalls Marslight has to close it first, and that can start an
  update. It must not bring Marslight back. If the uninstaller has ended already,
  the program is gone. }
function IsUninstalling: Boolean;
begin
  Result := CheckForMutexes(MutexOf(ExpandConstant('{param:dir}')) + '-uninstall')
    or ((ExpandConstant('{param:update}') = 'installed')
      and not FileExists(PathCombine(ExpandConstant('{param:dir}'), 'marslight.exe')));
end;

{ Someone can open Marslight again and update it while an earlier setup still
  waits for it to close. Two in one folder would get in each other's way. }
function InitializeSetup: Boolean;
var
  Name: String;
  Tries: Integer;
begin
  Result := True;
  if not IsUpdate then Exit;
  Name := MutexOf(ExpandConstant('{param:dir}'));
  Tries := 400;
  while CheckForMutexes(Name) and (Tries > 0) do
  begin
    Sleep(250);
    Tries := Tries - 1;
  end;
  CreateMutex(Name);
end;

{ Windows lets nobody write to a program that runs. }
function IsOpen(Name: String): Boolean;
var
  Handle: THandle;
begin
  Handle := CreateFile(Name, GENERIC_WRITE, 0, 0, OPEN_EXISTING, 0, 0);
  Result := (Handle = INVALID_HANDLE_VALUE) and (DLLGetLastError = ERROR_SHARING_VIOLATION);
  if Handle <> INVALID_HANDLE_VALUE then
    CloseHandle(Handle);
end;

{ Never ends Marslight itself. It waits a minute for a copy that is closing, or
  asks. A virus scanner can hold the file as well, so it does not ask at once. }
function IsClosed(Silent: Boolean): Boolean;
var
  Tries: Integer;
begin
  repeat
    if Silent then Tries := 240 else Tries := 8;
    repeat
      Result := not IsOpen(ExpandConstant('{app}\marslight.exe'));
      if not Result then Sleep(250);
      Tries := Tries - 1;
    until Result or (Tries = 0);
  until Result or Silent or (MsgBox('Marslight is open. Close all of its windows, then try again.',
    mbError, MB_RETRYCANCEL) = IDCANCEL);
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
begin
  if not IsClosed(WizardSilent) then
    Result := 'Marslight is still open, so nothing has changed. Close all of its windows and install it again.'
  else if IsUninstalling then
    Result := 'Marslight is being uninstalled, so nothing has changed.';
end;

procedure DeinitializeSetup;
var
  Error: Integer;
begin
  if (ExpandConstant('{param:relaunch}') <> '1') or IsUninstalling then Exit;
  if not Exec(PathCombine(ExpandConstant('{param:dir}'), 'marslight.exe'), '', '',
    SW_SHOWNORMAL, ewNoWait, Error) then
    Log('Could not start Marslight again: ' + SysErrorMessage(Error));
end;

function InitializeUninstall: Boolean;
var
  Name: String;
begin
  Name := MutexOf(ExpandConstant('{app}'));
  CreateMutex(Name + '-uninstall');
  Result := IsClosed(UninstallSilent);
  { An update that is copying its files has to finish. }
  while Result and CheckForMutexes(Name) do
  begin
    Sleep(250);
    Result := IsClosed(UninstallSilent);
  end;
end;

{ The computers and settings in %APPDATA%\marslight stay. Marslight looks for
  this folder through the same variable. }
procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
begin
  if (CurUninstallStep = usPostUninstall) and (GetEnv('LOCALAPPDATA') <> '') then
  begin
    DelTree(GetEnv('LOCALAPPDATA') + '\marslight\update', True, True, True);
    RemoveDir(GetEnv('LOCALAPPDATA') + '\marslight');
  end;
end;
