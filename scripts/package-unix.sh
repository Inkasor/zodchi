#!/bin/bash
set -euo pipefail
cd "$(dirname "$0")/.."
mode=release
if [[ $# -eq 1 && "$1" == --local ]]; then
  mode=local
elif [[ $# -ne 0 ]]; then
  echo 'Usage: bash scripts/package-unix.sh [--local]' >&2
  exit 2
fi
version=$(node -p 'require("./plugins/zodchi/plugin.json").version')
[[ $version =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]
os=$(uname -s)
case "$(uname -m)" in
  x86_64) arch=x64 ;;
  arm64) arch=arm64 ;;
  *) exit 1 ;;
esac
if [[ $mode == local ]]; then
  mkdir -p .agent-tmp
  root=$(mktemp -d "$PWD/.agent-tmp/zodchi-$version-$arch.XXXXXXXX")
else
  tmp=$(mktemp -d)
  root="$tmp/staging"
  mkdir -p dist
fi
lib="$root/lib/zodchi"
mkdir -p "$lib/bin" "$lib/scripts" "$root/bin"
cp engine/target/release/zodchi gateway/target/release/zodchi-gateway "$lib/bin/"
cp -R roles plugins docs LICENSE README.md CONTRIBUTING.md .agents .claude-plugin "$lib/"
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
for f in project-work.mjs project-history.mjs project-report.mjs project-guide.mjs project-skills.mjs project-skill-client.mjs project-defaults.json; do
  test -f "$lib/scripts/$f" || { echo "Missing scripts/$f" >&2; exit 1; }
done
if [[ $mode == local ]]; then
  "$root/bin/zodchi" --version >&2
  "$lib/bin/zodchi-gateway" --version >&2
  "$root/bin/zodchi" --help >/dev/null
  printf '%s\n' "$root/bin/zodchi"
  exit 0
fi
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
ZODCHI_E2E_PACKAGE="$root/lib/zodchi" ZODCHI_E2E_PREFIX="$root" \
  cargo run --manifest-path cases/acceptance/Cargo.toml --locked --offline --quiet -- --extracted
