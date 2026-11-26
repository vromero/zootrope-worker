param([Parameter(Mandatory)][string]$OutputPath)
$ErrorActionPreference = 'Stop'

$noticeToolVersion = '0.9.3'
$archiveName = "cargo-about-$noticeToolVersion-x86_64-pc-windows-msvc.tar.gz"
$download = "https://github.com/EmbarkStudios/cargo-about/releases/download/$noticeToolVersion/$archiveName"
$temp = New-Item -ItemType Directory (Join-Path ([System.IO.Path]::GetTempPath()) ("zootrope-notices-" + [guid]::NewGuid()))
$archive = Join-Path $temp.FullName $archiveName
Invoke-WebRequest -Uri $download -OutFile $archive
Invoke-WebRequest -Uri "$download.sha256" -OutFile "$archive.sha256"
$expected = (Get-Content -Raw "$archive.sha256").Trim() -split '\s+'
if ((Get-FileHash -Algorithm SHA256 $archive).Hash -ne $expected[0]) {
    throw 'Dependency notice tool checksum mismatch.'
}
tar -xzf $archive -C $temp.FullName
if ($LASTEXITCODE -ne 0) { throw 'Could not extract the dependency notice tool.' }
$tool = Get-ChildItem $temp.FullName -Filter cargo-about.exe -Recurse | Select-Object -First 1
$env:CARGO = (Get-Command cargo).Source
$env:RUSTC = (Get-Command rustc).Source
& $tool.FullName about generate --locked -o $OutputPath about.hbs
if ($LASTEXITCODE -ne 0) { throw 'Could not generate dependency notices.' }

# The icon set is bundled by a dependency and has its own notice.
$metadataJson = cargo metadata --locked --format-version 1 --filter-platform x86_64-pc-windows-msvc
if ($LASTEXITCODE -ne 0) { throw 'Could not locate the bundled icon notice.' }
$metadata = $metadataJson | ConvertFrom-Json
$assets = $metadata.packages | Where-Object name -eq 'gpui-kit-assets'
$lucide = Get-Content -Raw (Join-Path (Split-Path $assets.manifest_path) 'LICENSE-LUCIDE')
Add-Content -LiteralPath $OutputPath -Encoding utf8 -Value "`n## Lucide icons`n`n$lucide"
foreach ($package in $metadata.packages | Where-Object source) {
    $packagePath = Split-Path $package.manifest_path
    foreach ($notice in Get-ChildItem -LiteralPath $packagePath -Filter 'NOTICE*' -File) {
        $content = Get-Content -Raw -LiteralPath $notice.FullName
        Add-Content -LiteralPath $OutputPath -Encoding utf8 -Value "`n## $($package.name) $($package.version) — $($notice.Name)`n`n$content"
    }
}
