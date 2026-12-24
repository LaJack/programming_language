#!/bin/sh
# Makes jack-lang.vsix, which VS Code installs. A .vsix is a zip with two
# descriptions, so this only needs `zip` and `node`.
set -e
cd "$(dirname "$0")"
version=$(node -p 'require("./package.json").version')
dir=$(mktemp -d)
mkdir -p "$dir/extension/syntaxes"
cp package.json extension.js language-configuration.json flags-configuration.json README.md ../../LICENSE "$dir/extension/"
cp syntaxes/jack.tmLanguage.json "$dir/extension/syntaxes/"
cat > "$dir/[Content_Types].xml" <<'XML'
<?xml version="1.0" encoding="utf-8"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension=".json" ContentType="application/json"/><Default Extension=".js" ContentType="application/javascript"/><Default Extension=".md" ContentType="text/markdown"/><Default Extension=".vsixmanifest" ContentType="text/xml"/></Types>
XML
cat > "$dir/extension.vsixmanifest" <<XML
<?xml version="1.0" encoding="utf-8"?>
<PackageManifest Version="2.0.0" xmlns="http://schemas.microsoft.com/developer/vsx-schema/2011">
  <Metadata>
    <Identity Language="en-US" Id="jack-lang" Version="$version" Publisher="jack-lang"/>
    <DisplayName>Jack Language</DisplayName>
    <Description xml:space="preserve">Jack: colours, the compiler's errors as you type, and where names are declared.</Description>
    <Categories>Programming Languages</Categories>
    <Properties>
      <Property Id="Microsoft.VisualStudio.Code.Engine" Value="$(node -p 'require("./package.json").engines.vscode')"/>
    </Properties>
  </Metadata>
  <Installation><InstallationTarget Id="Microsoft.VisualStudio.Code"/></Installation>
  <Dependencies/>
  <Assets>
    <Asset Type="Microsoft.VisualStudio.Code.Manifest" Path="extension/package.json" Addressable="true"/>
    <Asset Type="Microsoft.VisualStudio.Services.Content.Details" Path="extension/README.md" Addressable="true"/>
  </Assets>
</PackageManifest>
XML
rm -f jack-lang.vsix
out=$PWD/jack-lang.vsix
(cd "$dir" && zip -qr "$out" .)
rm -r "$dir"
echo "$out"
