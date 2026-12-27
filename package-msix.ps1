param(
    [string]$BuildDirectory = (Join-Path $PSScriptRoot 'target\release'),
    [string]$MakeAppx,
    [string]$MakePri,
    [string]$IdentityName = 'ScoreDraw.Development',
    [string]$Publisher = 'CN=ScoreDraw Development',
    [string]$PublisherDisplayName = 'ScoreDraw',
    [version]$Version = '0.4.47.0',
    [string]$OutputDirectory = (Join-Path $PSScriptRoot 'target\msix')
)

$ErrorActionPreference = 'Stop'
if ($Version.Revision -ne 0) { throw 'For Microsoft Store submissions, use a version ending in .0.' }
if (-not $MakeAppx) {
    $command = Get-Command makeappx.exe -ErrorAction SilentlyContinue
    if ($command) { $MakeAppx = $command.Source }
    else {
        $bin = Join-Path ${env:ProgramFiles(x86)} 'Windows Kits\10\bin'
        if (Test-Path -LiteralPath $bin) {
            $MakeAppx = Get-ChildItem -LiteralPath $bin -Filter makeappx.exe -Recurse |
                Where-Object { $_.Directory.Name -eq 'x64' } |
                Sort-Object FullName -Descending | Select-Object -First 1 -ExpandProperty FullName
        }
    }
}
if (-not $MakeAppx) { throw 'MakeAppx not found. Specify its path with -MakeAppx.' }
if (-not $MakePri) {
    $sibling = Join-Path (Split-Path -Parent $MakeAppx) 'makepri.exe'
    if (Test-Path -LiteralPath $sibling -PathType Leaf) { $MakePri = $sibling }
    else {
        $command = Get-Command makepri.exe -ErrorAction SilentlyContinue
        if ($command) { $MakePri = $command.Source }
        else {
            $bin = Join-Path ([Environment]::GetFolderPath('ProgramFilesX86')) 'Windows Kits\10\bin'
            if (Test-Path -LiteralPath $bin) {
                $MakePri = Get-ChildItem -LiteralPath $bin -Filter makepri.exe -Recurse |
                    Where-Object { $_.Directory.Name -eq 'x64' } |
                    Sort-Object FullName -Descending | Select-Object -First 1 -ExpandProperty FullName
            }
        }
    }
}
if (-not $MakePri) { throw 'MakePri not found. Specify its path with -MakePri.' }

$build = (Resolve-Path -LiteralPath $BuildDirectory).ProviderPath
$files = @('scoredraw.exe', 'pdfium.dll', 'PDFium-LICENSE')
foreach ($file in $files) {
    if (-not (Test-Path -LiteralPath (Join-Path $build $file) -PathType Leaf)) {
        throw "$file is missing from the build directory. Build ScoreDraw and run setup-pdfium.ps1."
    }
}
$pdfiumLicenses = Join-Path $build 'PDFium-licenses'
if (-not (Test-Path -LiteralPath $pdfiumLicenses -PathType Container) -or
    -not (Get-ChildItem -LiteralPath $pdfiumLicenses -File)) {
    throw 'PDFium dependency licenses are missing. Run setup-pdfium.ps1 for this build directory.'
}
$exe = [IO.File]::ReadAllBytes((Join-Path $build 'scoredraw.exe'))
$peHeader = [BitConverter]::ToInt32($exe, 60)
$architecture = switch ([BitConverter]::ToUInt16($exe, $peHeader + 4)) {
    34404 { 'x64' }
    43620 { 'arm64' }
    332 { 'x86' }
    default { throw 'Unrecognized executable architecture.' }
}

$output = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($OutputDirectory)
$stage = Join-Path $output ([Guid]::NewGuid().ToString('N'))
$assets = Join-Path $stage 'Assets'
New-Item -ItemType Directory -Path $assets -Force | Out-Null
foreach ($file in $files) { Copy-Item -LiteralPath (Join-Path $build $file) -Destination $stage }
Copy-Item -LiteralPath (Join-Path $PSScriptRoot 'LICENSE') -Destination $stage
Copy-Item -LiteralPath (Join-Path $PSScriptRoot 'THIRD_PARTY_NOTICES.md') -Destination $stage
Copy-Item -LiteralPath $pdfiumLicenses -Destination $stage -Recurse
Copy-Item -LiteralPath (Join-Path $PSScriptRoot 'assets\scoredraw.ico') -Destination $assets

Add-Type -AssemblyName System.Drawing
$assetDefinitions = @(
    @('Square150', 150, 'scoredraw'),
    @('Square44', 44, 'scoredraw'),
    @('StoreLogo', 50, 'scoredraw'),
    @('Pdf', 44, 'scoredraw-pdf'),
    @('Pdf.scale-200', 88, 'scoredraw-pdf'),
    @('Pdf.scale-400', 176, 'scoredraw-pdf')
)
# Use unplated app icons so the Windows shell does not add a contrasting backplate.
# The same full-color artwork has contrast on both light and dark backgrounds.
foreach ($size in @(16, 20, 24, 30, 32, 36, 40, 48, 60, 64, 72, 80, 96, 256)) {
    $assetDefinitions += ,@("Square44.targetsize-$size", $size, 'scoredraw')
    foreach ($variant in @('unplated', 'lightunplated')) {
        $assetDefinitions += ,@("Square44.targetsize-${size}_altform-$variant", $size, 'scoredraw')
    }
}
foreach ($asset in $assetDefinitions) {
    $size = [int]$asset[1]
    $source = [Drawing.Image]::FromFile((Join-Path $PSScriptRoot ('assets\' + $asset[2] + '.png')))
    $bitmap = [Drawing.Bitmap]::new($size, $size, [Drawing.Imaging.PixelFormat]::Format32bppArgb)
    $canvas = [Drawing.Graphics]::FromImage($bitmap)
    try {
        $canvas.CompositingMode = [Drawing.Drawing2D.CompositingMode]::SourceCopy
        $canvas.InterpolationMode = [Drawing.Drawing2D.InterpolationMode]::HighQualityBicubic
        $canvas.DrawImage($source, 0, 0, $size, $size)
        $bitmap.Save((Join-Path $assets ($asset[0] + '.png')), [Drawing.Imaging.ImageFormat]::Png)
    } finally {
        $canvas.Dispose()
        $bitmap.Dispose()
        $source.Dispose()
    }
}

[xml]$manifest = @'
<Package xmlns="http://schemas.microsoft.com/appx/manifest/foundation/windows10"
         xmlns:uap="http://schemas.microsoft.com/appx/manifest/uap/windows10"
         xmlns:uap3="http://schemas.microsoft.com/appx/manifest/uap/windows10/3"
         xmlns:desktop7="http://schemas.microsoft.com/appx/manifest/desktop/windows10/7"
         xmlns:rescap="http://schemas.microsoft.com/appx/manifest/foundation/windows10/restrictedcapabilities"
         IgnorableNamespaces="uap uap3 desktop7 rescap">
  <Identity Name="ScoreDraw.Development" Publisher="CN=ScoreDraw Development" Version="0.1.0.0"
            ProcessorArchitecture="x64" />
  <Properties>
    <DisplayName>ScoreDraw</DisplayName>
    <PublisherDisplayName>ScoreDraw</PublisherDisplayName>
    <Logo>Assets\StoreLogo.png</Logo>
  </Properties>
  <Resources><Resource Language="it-IT" /><Resource Language="en-US" /></Resources>
  <Dependencies>
    <TargetDeviceFamily Name="Windows.Desktop" MinVersion="10.0.19041.0" MaxVersionTested="10.0.26100.0" />
  </Dependencies>
  <Applications>
    <Application Id="ScoreDraw" Executable="scoredraw.exe" EntryPoint="Windows.FullTrustApplication">
      <uap:VisualElements DisplayName="ScoreDraw" Description="Il lettore PDF pensato per i musicisti"
                          BackgroundColor="transparent" Square150x150Logo="Assets\Square150.png"
                          Square44x44Logo="Assets\Square44.png" />
      <Extensions>
        <desktop7:Extension Category="windows.shortcut"
                            Executable="scoredraw.exe" EntryPoint="Windows.FullTrustApplication">
          <desktop7:Shortcut File="$(Desktop)\ScoreDraw.lnk" Icon="Assets\scoredraw.ico" />
        </desktop7:Extension>
        <uap:Extension Category="windows.fileTypeAssociation">
          <uap3:FileTypeAssociation Name="scoredrawpdf" Parameters="&quot;%1&quot;">
            <uap:DisplayName>Documento PDF · ScoreDraw</uap:DisplayName>
            <uap:Logo>Assets\Pdf.png</uap:Logo>
            <uap:SupportedFileTypes><uap:FileType>.pdf</uap:FileType></uap:SupportedFileTypes>
          </uap3:FileTypeAssociation>
        </uap:Extension>
      </Extensions>
    </Application>
  </Applications>
  <Capabilities>
    <rescap:Capability Name="runFullTrust" />
    <DeviceCapability Name="microphone" />
  </Capabilities>
</Package>
'@
$manifest.Package.Identity.SetAttribute('Name', $IdentityName)
$manifest.Package.Identity.SetAttribute('Publisher', $Publisher)
$manifest.Package.Identity.SetAttribute('Version', $Version.ToString())
$manifest.Package.Identity.SetAttribute('ProcessorArchitecture', $architecture)
$manifest.Package.Properties.PublisherDisplayName = $PublisherDisplayName
$manifest.Save((Join-Path $stage 'AppxManifest.xml'))

# Qualifier-named PNGs must be indexed in resources.pri; merely including them
# in the archive does not register unplated alternatives with the shell.
# Index only the manifest and visual assets, not the executable or DLL payload.
$resourceWork = "$stage-pri"
$resourceInput = Join-Path $resourceWork 'input'
New-Item -ItemType Directory -Path $resourceInput | Out-Null
Copy-Item -LiteralPath (Join-Path $stage 'AppxManifest.xml') -Destination $resourceInput
# The desktop shortcut ICO is an ordinary package file, not a PRI resource.
# Indexing it causes an indirect ms-resource shortcut icon that Windows may
# render as a blank page, even though the ICO itself is valid.
$resourceAssets = Join-Path $resourceInput 'Assets'
New-Item -ItemType Directory -Path $resourceAssets | Out-Null
Get-ChildItem -LiteralPath $assets -File -Filter '*.png' |
    ForEach-Object { Copy-Item -LiteralPath $_.FullName -Destination $resourceAssets }
$config = Join-Path $resourceWork 'priconfig.xml'
& $MakePri createconfig /cf $config /dq en-US
if ($LASTEXITCODE -ne 0) { throw "MakePri createconfig failed: $LASTEXITCODE." }
# This is a single MSIX, not a resource-pack bundle. Retain all scale
# variants in the main index rather than creating separate resource packs.
[xml]$priConfig = Get-Content -LiteralPath $config -Raw
$packaging = $priConfig.SelectSingleNode('/resources/packaging')
if ($packaging) { [void]$packaging.ParentNode.RemoveChild($packaging) }
$priConfig.Save($config)
$pri = Join-Path $stage 'resources.pri'
& $MakePri new /pr $resourceInput /cf $config /mn (Join-Path $resourceInput 'AppxManifest.xml') /of $pri
if ($LASTEXITCODE -ne 0 -or -not (Test-Path -LiteralPath $pri -PathType Leaf)) {
    throw "MakePri resource indexing failed: $LASTEXITCODE."
}

# Verify the shortcut ICO remains in the payload and absent from the resource
# index. Retain all app/taskbar and PDF type association PNG candidates.
$priDump = Join-Path $resourceWork 'pri-dump.xml'
& $MakePri dump /if $pri /of $priDump /dt detailed
if ($LASTEXITCODE -ne 0) { throw "MakePri dump failed: $LASTEXITCODE." }
[xml]$priMap = Get-Content -LiteralPath $priDump -Raw
if ($priMap.SelectSingleNode('//*[local-name()="NamedResource" and @name="scoredraw.ico"]') -or
    -not (Test-Path -LiteralPath (Join-Path $assets 'scoredraw.ico') -PathType Leaf)) {
    throw 'The desktop shortcut ICO must remain in the MSIX payload but not in resources.pri.'
}
$shellLogo = $priMap.SelectSingleNode('//*[local-name()="NamedResource" and @name="Square44.png"]')
$pdfLogo = $priMap.SelectSingleNode('//*[local-name()="NamedResource" and @name="Pdf.png"]')
if (-not $shellLogo -or @($shellLogo.SelectNodes('Candidate')).Count -ne 43 -or
    -not $pdfLogo -or @($pdfLogo.SelectNodes('Candidate')).Count -ne 3) {
    throw 'The Windows app and PDF file icon resource candidates are incomplete.'
}

$package = Join-Path $output "ScoreDraw-$Version-$architecture.msix"
& $MakeAppx pack /d $stage /p $package /o
if ($LASTEXITCODE -ne 0) { throw "MakeAppx ha restituito il codice $LASTEXITCODE." }
Get-Item -LiteralPath $package
