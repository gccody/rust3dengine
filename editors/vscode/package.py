#!/usr/bin/env python3
"""Builds the Ember Spark VS Code extension into a .vsix, without a network.

A .vsix is a zip file: the extension's files under `extension/`, an
`extension.vsixmanifest` describing it and a `[Content_Types].xml`. The
extension has no npm dependencies, so packaging is just writing that zip;
`vsce` is not needed.

    python3 editors/vscode/package.py [--out DIR]

writes `ember-spark-<version>.vsix` into DIR (default `target/vscode`) and
prints its path. Install it with `code --install-extension <file>` or, in
VS Code, Extensions > ... > Install from VSIX.
"""

import argparse
import json
import os
import shutil
import subprocess
import sys
import zipfile
from xml.sax.saxutils import escape

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(os.path.dirname(HERE))

# Files shipped in the extension (relative to this folder).
FILES = [
    "package.json",
    "README.md",
    "language-configuration.json",
    "syntaxes/spark.tmLanguage.json",
    "src/extension.js",
]

CONTENT_TYPES = """<?xml version="1.0" encoding="utf-8"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
  <Default Extension=".json" ContentType="application/json"/>
  <Default Extension=".js" ContentType="application/javascript"/>
  <Default Extension=".md" ContentType="text/markdown"/>
  <Default Extension=".vsixmanifest" ContentType="text/xml"/>
</Types>
"""


def manifest(pkg):
    """The extension.vsixmanifest of a package.json."""
    tags = ",".join(pkg.get("keywords", []) + ["spark"])
    return f"""<?xml version="1.0" encoding="utf-8"?>
<PackageManifest Version="2.0.0" xmlns="http://schemas.microsoft.com/developer/vsx-schema/2011" xmlns:d="http://schemas.microsoft.com/developer/vsx-schema-design/2011">
  <Metadata>
    <Identity Language="en-US" Id="{escape(pkg['name'])}" Version="{escape(pkg['version'])}" Publisher="{escape(pkg['publisher'])}" />
    <DisplayName>{escape(pkg['displayName'])}</DisplayName>
    <Description xml:space="preserve">{escape(pkg['description'])}</Description>
    <Tags>{escape(tags)}</Tags>
    <Categories>{escape(",".join(pkg.get('categories', [])))}</Categories>
    <GalleryFlags>Public</GalleryFlags>
    <Properties>
      <Property Id="Microsoft.VisualStudio.Code.Engine" Value="{escape(pkg['engines']['vscode'])}" />
      <Property Id="Microsoft.VisualStudio.Code.ExtensionDependencies" Value="" />
      <Property Id="Microsoft.VisualStudio.Code.ExtensionPack" Value="" />
      <Property Id="Microsoft.VisualStudio.Code.ExtensionKind" Value="workspace" />
      <Property Id="Microsoft.VisualStudio.Code.LocalizedLanguages" Value="" />
      <Property Id="Microsoft.VisualStudio.Services.GitHubFlavoredMarkdown" Value="true" />
    </Properties>
  </Metadata>
  <Installation>
    <InstallationTarget Id="Microsoft.VisualStudio.Code" />
  </Installation>
  <Dependencies />
  <Assets>
    <Asset Type="Microsoft.VisualStudio.Code.Manifest" Path="extension/package.json" Addressable="true" />
    <Asset Type="Microsoft.VisualStudio.Services.Content.Details" Path="extension/README.md" Addressable="true" />
  </Assets>
</PackageManifest>
"""


def check():
    """Validates the JSON files and, when Node.js is installed, the script."""
    for f in FILES:
        if f.endswith(".json"):
            with open(os.path.join(HERE, f), encoding="utf-8") as fh:
                json.load(fh)
    node = shutil.which("node")
    if node:
        subprocess.run([node, "--check", os.path.join(HERE, "src", "extension.js")], check=True)


def build(out_dir):
    """Writes the .vsix into `out_dir` and returns its path."""
    check()
    with open(os.path.join(HERE, "package.json"), encoding="utf-8") as fh:
        pkg = json.load(fh)
    os.makedirs(out_dir, exist_ok=True)
    name = f"{pkg['name']}-{pkg['version']}.vsix"
    final = os.path.join(out_dir, name)
    tmp = final + ".tmp"
    with zipfile.ZipFile(tmp, "w", zipfile.ZIP_DEFLATED) as z:
        z.writestr("[Content_Types].xml", CONTENT_TYPES)
        z.writestr("extension.vsixmanifest", manifest(pkg))
        for f in FILES:
            z.write(os.path.join(HERE, f), "extension/" + f)
    os.replace(tmp, final)
    return final


def main():
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--out", default=os.path.join(ROOT, "target", "vscode"), help="output folder")
    args = ap.parse_args()
    print(build(os.path.abspath(args.out)))
    return 0


if __name__ == "__main__":
    sys.exit(main())
