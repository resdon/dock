# Maintainer: resdon
pkgname=dock
pkgver=1.5.9
pkgrel=1
pkgdesc="A hardware-accelerated Wayland dock application"
arch=('x86_64')
license=('custom')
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
)
# Source tarball contains the full project tree: wgpu-api/, build.rs, ui.slint,
# bluetooth-widget.slint, Cargo.lock, scripts/, assets/, src/, and Cargo.toml.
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
  cargo build --frozen --release --all-features --bins
}

check() {
  cd "$pkgname-$pkgver"
  cargo test --frozen --all-features
}

package() {
  cd "$pkgname-$pkgver"
  # Binary
  install -Dm755 "target/release/dock" "$pkgdir/usr/bin/dock"
  install -Dm755 "target/release/volume-widget" "$pkgdir/usr/bin/volume-widget"
  install -Dm755 "target/release/monitor-widget" "$pkgdir/usr/bin/monitor-widget"
  install -Dm755 "target/release/network-widget" "$pkgdir/usr/bin/network-widget"
  install -Dm755 "target/release/keyboard-widget" "$pkgdir/usr/bin/keyboard-widget"
  install -Dm755 "target/release/audio-widget" "$pkgdir/usr/bin/audio-widget"
  install -Dm755 "target/release/bluetooth-widget" "$pkgdir/usr/bin/bluetooth-widget"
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

  # Shared Assets
  install -Dm755 "scripts/launcher.sh" "$pkgdir/usr/share/dock/launcher.sh"
  install -Dm644 "assets/font.ttf" "$pkgdir/usr/share/dock/font.ttf"
  install -Dm644 "assets/fonts/Final Draft.otf" \
    "$pkgdir/usr/share/dock/fonts/Final Draft.otf"

  # Keyboard layout flag SVGs
  install -d "$pkgdir/usr/share/dock/flags"
  install -Dm644 assets/flags/*.svg -t "$pkgdir/usr/share/dock/flags/"

  # Animation Frame SVGs
  install -d "$pkgdir/usr/share/dock/24"
  install -Dm644 assets/24/*.svg -t "$pkgdir/usr/share/dock/24/"

  # Generate System Icon Cache Index
  chmod +x scripts/list_icons.sh
  ./scripts/list_icons.sh "$pkgdir/usr/share/dock/icon_list.txt"
}
