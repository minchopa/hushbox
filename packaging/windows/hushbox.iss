; Installer for the current user, without administrator rights. The folder is
; one the updater can write to, so an installed Hushbox updates itself.
; ISCC /DVersion=1.2.3 packaging\windows\hushbox.iss  ->  target\release\hushbox-setup.exe

#ifndef Version
  #error Version is missing
#endif

[Setup]
; Never change AppId: Windows would list a second Hushbox.
AppId={{6D0B1E0B-5C35-4F0B-9E0E-6B0F7C1D2A54}
AppName=Hushbox
AppVersion={#Version}
AppPublisher=Hushbox
AppPublisherURL=https://github.com/minchopa/hushbox
VersionInfoVersion={#Version}
DefaultDirName={localappdata}\Programs\Hushbox
PrivilegesRequired=lowest
DisableProgramGroupPage=yes
DisableDirPage=yes
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0
SetupIconFile=..\..\src-tauri\icons\icon.ico
UninstallDisplayIcon={app}\hushbox-viewer.exe
LicenseFile=..\..\LICENSE
OutputDir=..\..\target\release
OutputBaseFilename=hushbox-setup
SolidCompression=yes
WizardStyle=modern
; The programs are ended below. The daemon has no window to ask.
CloseApplications=no
ChangesAssociations=yes

[Languages]
Name: "en"; MessagesFile: "compiler:Default.isl"
#if FileExists(CompilerPath + "Languages\Korean.isl")
Name: "ko"; MessagesFile: "compiler:Languages\Korean.isl"
#endif

[CustomMessages]
en.DeleteData=Also delete the Google sign-in and the settings that Hushbox keeps on this computer?%n%nChoose No to keep them for a later installation.
#if FileExists(CompilerPath + "Languages\Korean.isl")
ko.DeleteData=이 컴퓨터에 저장한 Google 로그인 정보와 Hushbox 설정도 지울까요?%n%n다시 설치할 때 쓰려면 [아니요]를 누르세요.
#endif

[Files]
Source: "..\..\target\release\hushbox-daemon.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\..\target\release\hushbox-viewer.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\..\LICENSE"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\..\THIRD_PARTY_NOTICES.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\..\THIRD_PARTY_LICENSES.md"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
; The same id as the notifications (WINDOWS_APP_ID in hushbox-core).
Name: "{userprograms}\Hushbox"; Filename: "{app}\hushbox-daemon.exe"; Parameters: "--show"; AppUserModelID: "Hushbox.Daemon"

[Registry]
; Offers Hushbox in the Windows settings for mail links. It does not become
; the default by itself: that is the user's choice.
Root: HKCU; Subkey: "Software\Classes\Hushbox.Url.mailto"; ValueType: string; ValueData: "URL:MailTo Protocol"; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Classes\Hushbox.Url.mailto"; ValueType: string; ValueName: "URL Protocol"; ValueData: ""
Root: HKCU; Subkey: "Software\Classes\Hushbox.Url.mailto\DefaultIcon"; ValueType: string; ValueData: """{app}\hushbox-daemon.exe"",0"
Root: HKCU; Subkey: "Software\Classes\Hushbox.Url.mailto\shell\open\command"; ValueType: string; ValueData: """{app}\hushbox-daemon.exe"" ""%1"""
Root: HKCU; Subkey: "Software\Clients\Mail\Hushbox"; ValueType: string; ValueData: "Hushbox"; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Clients\Mail\Hushbox\Capabilities"; ValueType: string; ValueName: "ApplicationName"; ValueData: "Hushbox"
Root: HKCU; Subkey: "Software\Clients\Mail\Hushbox\Capabilities"; ValueType: string; ValueName: "ApplicationDescription"; ValueData: "Light desktop app for Gmail"
Root: HKCU; Subkey: "Software\Clients\Mail\Hushbox\Capabilities\URLAssociations"; ValueType: string; ValueName: "mailto"; ValueData: "Hushbox.Url.mailto"
Root: HKCU; Subkey: "Software\RegisteredApplications"; ValueType: string; ValueName: "Hushbox"; ValueData: "Software\Clients\Mail\Hushbox\Capabilities"; Flags: uninsdeletevalue
; The name and icon of the notifications, written by the program itself.
Root: HKCU; Subkey: "Software\Classes\AppUserModelId\Hushbox.Daemon"; ValueType: none; Flags: dontcreatekey uninsdeletekey
; "Start at login" is set by the program itself; only remove it.
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: none; ValueName: "Hushbox"; Flags: dontcreatekey uninsdeletevalue

[Run]
Filename: "{app}\hushbox-daemon.exe"; Parameters: "--show"; Description: "{cm:LaunchProgram,Hushbox}"; Flags: nowait postinstall skipifsilent

[UninstallDelete]
; Left by an update that was interrupted.
Type: filesandordirs; Name: "{app}\.hushbox-update"

[Code]
var
  DeleteData: Boolean;

procedure StopHushbox();
var
  Code: Integer;
  Daemon: String;
begin
  { Asked first, so that it closes its windows and removes its tray icon. A
    daemon before --quit refuses the option and is ended below. }
  Daemon := ExpandConstant('{app}\hushbox-daemon.exe');
  if FileExists(Daemon) then
    if Exec(Daemon, '--quit', '', SW_HIDE, ewWaitUntilTerminated, Code) then
      if Code = 0 then
        Sleep(2000);
  { The viewer ends together with the daemon. }
  Exec(ExpandConstant('{sys}\taskkill.exe'), '/F /T /IM hushbox-daemon.exe', '', SW_HIDE, ewWaitUntilTerminated, Code);
  Sleep(1000);
end;

function HasWebView2(): Boolean;
var
  Key, Found: String;
begin
  Key := 'Microsoft\EdgeUpdate\Clients\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}';
  Result :=
    (RegQueryStringValue(HKLM, 'SOFTWARE\WOW6432Node\' + Key, 'pv', Found) or
     RegQueryStringValue(HKCU, 'Software\' + Key, 'pv', Found)) and
    (Found <> '') and (Found <> '0.0.0.0');
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
begin
  StopHushbox();
  Result := '';
end;

procedure CurStepChanged(CurStep: TSetupStep);
begin
  if (CurStep = ssPostInstall) and not HasWebView2() then
    SuppressibleMsgBox('Hushbox needs the Microsoft Edge WebView2 Runtime, which this computer does not have.' + #13#10 +
      'Install it from https://go.microsoft.com/fwlink/p/?LinkId=2124703', mbInformation, MB_OK, IDOK);
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
begin
  if CurUninstallStep = usUninstall then
  begin
    { Asked before anything is removed, "Yes" first. A silent removal, as by a
      script or a package manager, has nobody to ask and keeps everything. }
    DeleteData := False;
    if not UninstallSilent() then
      DeleteData := MsgBox(CustomMessage('DeleteData'), mbConfirmation, MB_YESNO) = IDYES;
    StopHushbox();
  end;
  { Once the programs have ended and let go of their files. }
  if (CurUninstallStep = usPostUninstall) and DeleteData then
  begin
    DelTree(ExpandConstant('{userappdata}\hushbox'), True, True, True);
    DelTree(ExpandConstant('{localappdata}\dev.hushbox.viewer'), True, True, True);
  end;
end;
