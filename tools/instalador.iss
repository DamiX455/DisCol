; Instalador de DisCol (Inno Setup 6). Lo compila tools\crear-instalador.ps1.
#define App "DisCol"
#define Origen "..\target\release"

[Setup]
AppId=DisCol
AppName={#App}
AppVersion={#Version}
AppVerName={#App} {#Version}
VersionInfoVersion={#Version}
AppPublisher=Drakco_L
AppComments=Cliente de Discord ligero, no oficial
DefaultDirName={autopf}\{#App}
DisableDirPage=no
; Actualizar encima de lo instalado es lo normal.
DirExistsWarning=no
DisableWelcomePage=no
DisableProgramGroupPage=yes
AlwaysShowDirOnReadyPage=yes
; Para un solo usuario no pide administrador; «todos los usuarios» sí.
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=dialog
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
; Media Foundation y el montón de segmentos piden Windows 10 2004.
MinVersion=10.0.19041
; Cierra DisCol si está abierto, avisando antes en el asistente.
CloseApplications=force
RestartApplications=no
SetupIconFile=discol.ico
UninstallDisplayIcon={app}\DisCol.exe
UninstallDisplayName={#App}
WizardStyle=modern
Compression=lzma2/ultra64
SolidCompression=yes
OutputDir=..\dist
OutputBaseFilename=DisCol-Instalador

[Languages]
Name: "es"; MessagesFile: "compiler:Languages\Spanish.isl"

[Tasks]
Name: "escritorio"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"

[Files]
Source: "{#Origen}\app.exe"; DestDir: "{app}"; DestName: "DisCol.exe"; Flags: ignoreversion
Source: "{#Origen}\dl-video-helper.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#Origen}\lily-engine.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "discol.ico"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\LICENSE"; DestDir: "{app}"; DestName: "LICENCIA.txt"; Flags: ignoreversion
Source: "..\LICENCIAS-TERCEROS.txt"; DestDir: "{app}"; Flags: ignoreversion
; Los fondos de la galería no están en el repositorio: se dejan en dist\fondos.
Source: "..\dist\fondos\*"; DestDir: "{app}\fondos"; Flags: ignoreversion nocompression skipifsourcedoesntexist

[Icons]
Name: "{autoprograms}\{#App}"; Filename: "{app}\DisCol.exe"; WorkingDir: "{app}"; IconFilename: "{app}\discol.ico"
Name: "{autodesktop}\{#App}"; Filename: "{app}\DisCol.exe"; WorkingDir: "{app}"; IconFilename: "{app}\discol.ico"; Tasks: escritorio

[Registry]
; «Iniciar con Windows» lo escribe la propia app: se quita al desinstalar.
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: none; ValueName: "DisCol"; Flags: dontcreatekey uninsdeletevalue

[Run]
Filename: "{app}\DisCol.exe"; Description: "{cm:LaunchProgram,{#App}}"; Flags: nowait postinstall skipifsilent
; El actualizador de la app pide reabrirla (silencioso, sin administrador).
Filename: "{app}\DisCol.exe"; Flags: nowait runasoriginaluser; Check: Reabrir
Filename: "{win}\explorer.exe"; Parameters: """{app}"""; Description: "Ver la carpeta con los archivos"; Flags: nowait postinstall skipifsilent unchecked

[UninstallRun]
Filename: "{sys}\taskkill.exe"; Parameters: "/F /IM DisCol.exe"; Flags: runhidden; RunOnceId: "CerrarDisCol"
Filename: "{sys}\taskkill.exe"; Parameters: "/F /IM lily-engine.exe"; Flags: runhidden; RunOnceId: "CerrarLily"

[Code]
function Reabrir: Boolean;
var
  I: Integer;
begin
  Result := False;
  for I := 1 to ParamCount do
    if CompareText(ParamStr(I), '/REABRIR') = 0 then
      Result := True;
end;

procedure CurUninstallStepChanged(Paso: TUninstallStep);
var
  Codigo: Integer;
begin
  if (Paso = usPostUninstall) and not UninstallSilent then
    if MsgBox('¿Borrar también tus ajustes y la sesión guardada en este PC?' + #13#10 +
      'Si piensas reinstalar DisCol, elige No.', mbConfirmation, MB_YESNO or MB_DEFBUTTON2) = IDYES then
    begin
      Exec(ExpandConstant('{sys}\cmdkey.exe'), '/delete:token.discord-ligero', '', SW_HIDE, ewWaitUntilTerminated, Codigo);
      DelTree(ExpandConstant('{localappdata}\DiscordLigero'), True, True, True);
    end;
end;
