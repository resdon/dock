# Maintainer: resdon
pkgname=dock
pkgver=1.6.2
pkgrel=1
pkgdesc="A hardware-accelerated Wayland dock application"
arch=('x86_64')
# The bundled asset set contains separate and not-yet-fully-verified terms; see
# docs/asset-licensing.md in the source tree and the installed documentation.
license=('MIT' 'OFL-1.1' 'CC-BY-SA-4.0' 'custom')
depends=(
  'wayland'
  'wayland-protocols'
  'libxkbcommon'
  'fontconfig'
  'dbus'
  'cairo'
  'glib2'
  'mesa'
  'gcc-libs'
  'pipewire'
)
optdepends=(
  'nethogs: per-application network rates in monitor-widget'
  'wireplumber: wpctl audio controls for audio-widget'
  'pavucontrol: full mixer launched by audio-widget'
  'bluez: Bluetooth service for bluetooth-widget'
)
makedepends=(
  'rust'
  'cargo'
  'pkgconf'
  'clang'
)
# Source tarball contains the full project tree: wgpu-api/, Cargo.lock, scripts/,
# assets/, src/, and Cargo.toml.
source=("$pkgname-$pkgver.tar.gz::https://github.com/resdon/dock/archive/refs/heads/$pkgver.tar.gz")
sha256sums=('SKIP')

prepare() {
  cd "$pkgname-$pkgver"
  cargo fetch --locked --target "$(rustc -vV | sed -n 's/host: //p')"
}

build() {
  cd "$pkgname-$pkgver"
  export RUSTUP_TOOLCHAIN=stable
  export CARGO_TARGET_DIR=target
  cargo build --frozen --release --all-features \
    --bin dock \
    --bin dock-browser-bridge \
    --bin volume-widget \
    --bin monitor-widget \
    --bin network-widget \
    --bin keyboard-widget \
    --bin audio-widget \
    --bin bluetooth-widget \
    --bin settings-widget
}

check() {
  cd "$pkgname-$pkgver"
  cargo test --frozen --all-features
}

package() {
  cd "$pkgname-$pkgver"
  install -Dm644 LICENSE "$pkgdir/usr/share/licenses/$pkgname/LICENSE"
  install -Dm644 assets/licenses/Unifont-OFL-1.1.txt \
    "$pkgdir/usr/share/licenses/$pkgname/Unifont-OFL-1.1.txt"
  install -Dm644 assets/licenses/Google-Fonts-OFL-1.1-NOTICE.txt \
    "$pkgdir/usr/share/licenses/$pkgname/Google-Fonts-OFL-1.1-NOTICE.txt"
  install -Dm644 assets/licenses/Paper-icons-NOTICE.txt \
    "$pkgdir/usr/share/licenses/$pkgname/Paper-icons-NOTICE.txt"
  install -Dm644 assets/licenses/flag-icons-MIT.txt \
    "$pkgdir/usr/share/licenses/$pkgname/flag-icons-MIT.txt"
  install -Dm644 docs/asset-licensing.md \
    "$pkgdir/usr/share/doc/$pkgname/asset-licensing.md"

  # Binary
  install -Dm755 "target/release/dock" "$pkgdir/usr/bin/dock"
  install -Dm755 "target/release/volume-widget" "$pkgdir/usr/bin/volume-widget"
  install -Dm755 "target/release/monitor-widget" "$pkgdir/usr/bin/monitor-widget"
  install -Dm755 "target/release/network-widget" "$pkgdir/usr/bin/network-widget"
  install -Dm755 "target/release/keyboard-widget" "$pkgdir/usr/bin/keyboard-widget"
  install -Dm755 "target/release/audio-widget" "$pkgdir/usr/bin/audio-widget"
  install -Dm755 "target/release/bluetooth-widget" "$pkgdir/usr/bin/bluetooth-widget"
  install -Dm755 "target/release/settings-widget" "$pkgdir/usr/bin/settings-widget"
  install -Dm755 "target/release/dock-browser-bridge" "$pkgdir/usr/bin/dock-browser-bridge"
  install -Dm644 "volume-widget.desktop" \
    "$pkgdir/usr/share/applications/volume-widget.desktop"
  install -Dm644 "monitor-widget.desktop" \
    "$pkgdir/usr/share/applications/monitor-widget.desktop"
  install -Dm644 "network-widget.desktop" \
    "$pkgdir/usr/share/applications/network-widget.desktop"
  install -Dm644 "keyboard-widget.desktop" \
    "$pkgdir/usr/share/applications/keyboard-widget.desktop"
  install -Dm644 "audio-widget.desktop" \
    "$pkgdir/usr/share/applications/audio-widget.desktop"
  install -Dm644 "bluetooth-widget.desktop" \
    "$pkgdir/usr/share/applications/bluetooth-widget.desktop"
  install -Dm644 "settings-widget.desktop" \
    "$pkgdir/usr/share/applications/settings-widget.desktop"

  # Shared assets
  install -Dm755 "scripts/launcher.sh" "$pkgdir/usr/share/dock/launcher.sh"
  install -Dm755 "scripts/install-browser-tabs.sh" \
    "$pkgdir/usr/share/dock/scripts/install-browser-tabs.sh"
  install -d "$pkgdir/usr/share/dock/widgets"
  cp -r assets/. "$pkgdir/usr/share/dock/"
  cp -r config/widgets/. "$pkgdir/usr/share/dock/widgets/"

  # Generate System Icon Cache Index
  chmod +x scripts/list_icons.sh
  ./scripts/list_icons.sh "$pkgdir/usr/share/dock/icon_list.txt"
}
