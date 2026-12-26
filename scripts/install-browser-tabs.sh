#!/usr/bin/env bash
set -euo pipefail

host_binary="${DOCK_BROWSER_BRIDGE:-$(command -v dock-browser-bridge || true)}"
script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
if [[ -d "$script_dir/../browser-tabs" ]]; then
  extension_root="$(cd "$script_dir/../browser-tabs" && pwd)"
else
  extension_root="$(cd "$script_dir/../assets/browser-tabs" 2>/dev/null && pwd || true)"
fi
if [[ -z "$host_binary" || ! -x "$host_binary" ]]; then
  printf 'dock-browser-bridge was not found; build and install Dock first.\n' >&2
  exit 1
fi
host_binary="$(cd "$(dirname "$host_binary")" && pwd)/$(basename "$host_binary")"
if [[ "$host_binary" == *'"'* || "$host_binary" == *'\'* || "$host_binary" =~ [[:cntrl:]] ]]; then
  printf 'The native host path contains unsupported JSON characters.\n' >&2
  exit 1
fi
if [[ -z "$extension_root" || ! -d "$extension_root/firefox" || ! -d "$extension_root/chromium" ]]; then
  printf 'The installed Firefox/Chromium extensions were not found beside this script.\n' >&2
  exit 1
fi

firefox_dir="${HOME:?HOME is not set}/.mozilla/native-messaging-hosts"
chromium_dir="${HOME:?HOME is not set}/.config/chromium/NativeMessagingHosts"
chrome_dir="${HOME:?HOME is not set}/.config/google-chrome/NativeMessagingHosts"
brave_dir="${HOME:?HOME is not set}/.config/BraveSoftware/Brave-Browser/NativeMessagingHosts"
vivaldi_dir="${HOME:?HOME is not set}/.config/vivaldi/NativeMessagingHosts"
edge_dir="${HOME:?HOME is not set}/.config/microsoft-edge/NativeMessagingHosts"
mkdir -p "$firefox_dir" "$chromium_dir" "$chrome_dir" \
  "$brave_dir" "$vivaldi_dir" "$edge_dir"

write_firefox_manifest() {
  local destination="$1"
  printf '{\n  "name": "org.dock.browser_tabs",\n  "description": "Dock browser tab bridge",\n  "path": "%s",\n  "type": "stdio",\n  "allowed_extensions": ["dock-tabs@resdon"]\n}\n' \
    "$host_binary" > "$destination"
}

write_chromium_manifest() {
  local destination="$1"
  printf '{\n  "name": "org.dock.browser_tabs",\n  "description": "Dock browser tab bridge",\n  "path": "%s",\n  "type": "stdio",\n  "allowed_origins": ["chrome-extension://olljbnnifdbkiohplapbkkaaipknnijk/"]\n}\n' \
    "$host_binary" > "$destination"
}

write_firefox_manifest "$firefox_dir/org.dock.browser_tabs.json"
write_chromium_manifest "$chromium_dir/org.dock.browser_tabs.json"
write_chromium_manifest "$chrome_dir/org.dock.browser_tabs.json"
write_chromium_manifest "$brave_dir/org.dock.browser_tabs.json"
write_chromium_manifest "$vivaldi_dir/org.dock.browser_tabs.json"
write_chromium_manifest "$edge_dir/org.dock.browser_tabs.json"
printf 'Registered Dock tab bridge for Firefox and installed Chromium-family browsers.\n'
printf 'Load the unpacked Firefox extension from: %s/firefox\n' "$extension_root"
printf 'Load the unpacked Chromium extension from: %s/chromium\n' "$extension_root"