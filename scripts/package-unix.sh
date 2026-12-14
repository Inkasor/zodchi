#!/bin/bash
set -euo pipefail
version=$(node -p 'require("./plugins/zodchi/plugin.json").version')
[[ $version =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]
os=$(uname -s)
case "$(uname -m)" in
  x86_64) arch=x64 ;;
  arm64) arch=arm64 ;;
  *) exit 1 ;;
esac
tmp=$(mktemp -d)
root="$tmp/staging"
lib="$root/lib/zodchi"
mkdir -p "$lib/bin" "$lib/scripts" "$root/bin" dist
cp engine/target/release/zodchi gateway/target/release/zodchi-gateway "$lib/bin/"
cp -R roles plugins docs LICENSE README.md .agents .claude-plugin "$lib/"
cp scripts/{content*,marketing*,youtube-*,tools,tool-*,cycle,project-*}.mjs scripts/project-defaults.json "$lib/scripts/"
cp scripts/zodchi.sh "$root/bin/zodchi"
chmod 755 "$root/bin/zodchi"
embedded="$lib/plugins/zodchi/skills/zodchi-brief/scripts/onboard"
mkdir -p "$embedded"
cp scripts/tool-*.mjs scripts/project-profile.mjs "$embedded/"
if find "$root" -name project-preset.json | grep -q .; then
  echo 'Personal project-preset.json in package' >&2
  exit 1
fi
for f in project-work.mjs project-history.mjs project-guide.mjs project-skills.mjs project-skill-client.mjs project-defaults.json; do
  test -f "$lib/scripts/$f" || { echo "Missing scripts/$f" >&2; exit 1; }
done
case "$os" in
  Darwin)
    name="zodchi-$version-macos-$arch.pkg"
    pkgbuild --root "$root" --identifier io.github.inkasor.zodchi --version "$version" --ownership recommended --install-location /usr/local "dist/$name"
    sudo installer -pkg "dist/$name" -target /
    root=/usr/local
    ;;
  Linux)
    name="zodchi-$version-linux-$arch.tar.gz"
    tar -czf "dist/$name" -C "$root" bin lib
    root="$tmp/extracted"
    mkdir "$root"
    tar -xzf "dist/$name" -C "$root"
    ;;
  *) exit 1 ;;
esac
(cd dist && shasum -a 256 "$name" > "$name.sha256")
"$root/bin/zodchi" --version | grep -Fx "zodchi $version"
"$root/bin/zodchi" capabilities workflows
"$root/lib/zodchi/bin/zodchi-gateway" --version
"$root/bin/zodchi" demo
"$root/bin/zodchi" marketing build "$root/lib/zodchi/docs/presentation.json" "$tmp/deck"
test -s "$tmp/deck/index.html"
node scripts/verify-preset.mjs "$root/bin/zodchi" || { echo 'Extracted project preset failed' >&2; exit 1; }
"$root/bin/zodchi" project guide config/project-tools.json | node -e 'const j=JSON.parse(require("fs").readFileSync(0,"utf8"));if(j.version!==process.argv[1]||j.readOnly!==true||j.onboard?.status!=="selected"||j.onboard?.profilePath!=="config/project-tools.json")process.exit(1)' "$version" || { echo 'Project guide check failed' >&2; exit 1; }
