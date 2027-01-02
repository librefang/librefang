#!/usr/bin/env bash
# Exercise the real cloud-init download selection without installing anything.
set -euo pipefail

root=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.." && pwd)
template="$root/deploy/gcp/cloud-init.yml.tpl"
unit="$root/deploy/librefang.service"

# A Type=simple service must keep its main process in the foreground.
grep -Fxq '      Type=simple' "$template"
grep -Fxq "      $(grep '^ExecStart=' "$unit")" "$template"
grep -Eq '^      ExecStart=.+ start --foreground$' "$template"

# Stop before the download, extraction and service start. Bash runs the
# template's shell expressions, including the version placeholder.
selection=$(awk '
  /^    VERSION=/ { emit = 1 }
  /^    curl .*"\$DOWNLOAD_URL"/ { exit }
  emit { print }
' "$template")
[[ "$selection" == *DOWNLOAD_URL* && "$selection" != *"tar xzf"* ]]

select_url() {
  ARCH_FIXTURE="$1" librefang_version="$2" ASSETS="$3" bash -eu -c '
    uname() { echo "$ARCH_FIXTURE"; }
    curl() {
      [[ "$*" == "-fsSL https://api.github.com/repos/librefang/librefang/releases/latest" ]] || exit 2
      echo "$ASSETS"
    }
  '"$selection"'
    echo "$DOWNLOAD_URL"
  '
}

for arch in x86_64 aarch64; do
  stem="librefang-$arch-unknown-linux-gnu"
  variants=$(cat <<EOF
{"assets":[
  {"name":"$stem-debug-symbols.tar.gz","browser_download_url":"debug"},
  {"name":"$stem-mini.tar.gz","browser_download_url":"mini"},
  {"name":"$stem.tar.gz","browser_download_url":"standard"}
]}
EOF
)
  [[ "$(select_url "$arch" latest "$variants")" == standard ]]
  [[ "$(select_url "$arch" v1.2.3 '{}')" == "https://github.com/librefang/librefang/releases/download/v1.2.3/$stem.tar.gz" ]]
  if select_url "$arch" latest '{"assets":[]}' >/dev/null 2>&1; then
    echo "Missing release asset accepted for $arch" >&2
    exit 1
  fi
done
echo 'GCP cloud-init tests passed.'
