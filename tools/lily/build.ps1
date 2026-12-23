param([string]$Out="$PSScriptRoot/../../../t19-lily-pruebas",
      [string]$Source="$PSScriptRoot/../../../../DisCol-Material/lily")
$ErrorActionPreference='Stop'
$variants='base','rock','lofi','electronica','clasica','navidad','halloween','verano','coleta','trenzas','gafas','gorro','auriculares','lazo'
foreach($folder in $Out,$Source){
    if(!(Test-Path -LiteralPath $folder)){New-Item -ItemType Directory -Path $folder | Out-Null}
}
foreach($variant in $variants){
    & "$PSScriptRoot/render.ps1" -Mode $variant -Out $Out -Source $Source
}
python "$PSScriptRoot/bounds.py" $Out @variants
if($LASTEXITCODE){throw 'Encuadre incorrecto'}
python "$PSScriptRoot/pack.py" $Out 44 base+ rock lofi electronica clasica navidad halloween verano
if($LASTEXITCODE){throw 'Error al empaquetar'}
python "$PSScriptRoot/test_pack.py"
if($LASTEXITCODE){throw 'Atlas no valido'}
& "$PSScriptRoot/render.ps1" -Mode verify -Out $Out -Source $Source
& "$PSScriptRoot/render.ps1" -Mode views -Out $Out -Source $Source
& "$PSScriptRoot/render.ps1" -Mode portrait -Out $Out -Source $Source
if(Test-Path -LiteralPath "$Out/lamina.png"){
    python "$PSScriptRoot/compare.py" $Out
    if($LASTEXITCODE){throw 'Error de comparacion'}
}
python "$PSScriptRoot/sheet.py" $Out base 'baila*.png' 12 112
if($LASTEXITCODE){throw 'Error de hoja de bailes'}
python "$PSScriptRoot/review.py" $Out
if($LASTEXITCODE){throw 'Error de hoja de variantes'}
python "$PSScriptRoot/preview.py" $Out
if($LASTEXITCODE){throw 'Error de previsualizacion'}
