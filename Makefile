# Makefile for dock
BINARY_NAME ?= dock
BUILD_PROFILE ?= release
INSTALL_BINARIES := dock-browser-bridge volume-widget monitor-widget network-widget \
	keyboard-widget audio-widget bluetooth-widget devices-widget notification-widget \
	settings-widget desktop-settings-widget
BUILD_BINARIES := $(sort $(BINARY_NAME) $(INSTALL_BINARIES))
BUILD_DIR := target/$(BUILD_PROFILE)
DIST_ARCH ?= $(shell uname -m)
DIST_NAME ?= dock-linux-$(DIST_ARCH)
DIST_ARCHIVE ?= $(DIST_NAME).tar.gz
# A sudo uninstall without an explicit PREFIX should find the invoking user's local install.
SUDO_HOME := $(shell if [ -n "$(SUDO_USER)" ]; then getent passwd "$(SUDO_USER)" 2>/dev/null | cut -d: -f6; fi)
DEFAULT_HOME := $(if $(and $(filter uninstall,$(MAKECMDGOALS)),$(SUDO_HOME)),$(SUDO_HOME),$(HOME))
PREFIX ?= $(DEFAULT_HOME)/.local
BINDIR ?= $(PREFIX)/bin
ifeq ($(PREFIX),$(DEFAULT_HOME)/.local)
DATADIR ?= $(if $(XDG_DATA_HOME),$(XDG_DATA_HOME)/dock,$(PREFIX)/share/dock)
else
DATADIR ?= $(PREFIX)/share/dock
endif
AUTOSTART_DIR ?= $(if $(filter $(DEFAULT_HOME)/.local,$(PREFIX)),$(if $(XDG_CONFIG_HOME),$(XDG_CONFIG_HOME),$(DEFAULT_HOME)/.config)/autostart,/etc/xdg/autostart)
INSTALL_DESKTOP_ENTRIES := volume-widget.desktop monitor-widget.desktop network-widget.desktop \
	keyboard-widget.desktop audio-widget.desktop bluetooth-widget.desktop devices-widget.desktop \
	notification-widget.desktop settings-widget.desktop desktop-settings-widget.desktop
INSTALL_AUTOSTART_ENTRIES := notification-service.desktop

# Support standard DESTDIR for packaging
DESTDIR ?=

FINAL_BINDIR = $(DESTDIR)$(BINDIR)
FINAL_DATADIR = $(DESTDIR)$(DATADIR)
APPLICATIONS_DIR = $(DESTDIR)$(PREFIX)/share/applications
FINAL_AUTOSTART_DIR = $(DESTDIR)$(AUTOSTART_DIR)

.PHONY: all build install uninstall dist clean

all: build

# Build target: only compiles from source when Cargo.toml is present.
# Binary distribution archives contain no Cargo.toml, so this is a no-op there.
build:
	@if [ -f Cargo.toml ]; then \
		echo "Compiling $(BUILD_PROFILE) binaries..."; \
		cargo build --profile $(BUILD_PROFILE) $(foreach bin,$(BUILD_BINARIES),--bin $(bin)) --locked; \
	fi

install: build
	@echo "Installing required binaries to $(FINAL_BINDIR)..."
	@set -eu; \
		mkdir -p "$(FINAL_BINDIR)"; \
		for bin in $(BUILD_BINARIES); do \
			if [ -f "$(BUILD_DIR)/$$bin" ]; then source="$(BUILD_DIR)/$$bin"; \
			elif [ -f "$$bin" ]; then source="$$bin"; \
			else echo "Required binary $$bin is missing; build the complete install set first." >&2; exit 1; fi; \
			install -m 755 "$$source" "$(FINAL_BINDIR)/$$bin"; \
		done
	@echo "Installing required desktop entries..."
	@set -eu; \
		mkdir -p "$(APPLICATIONS_DIR)"; \
		for desktop in $(INSTALL_DESKTOP_ENTRIES); do \
			if [ ! -f "$$desktop" ]; then echo "Required desktop entry $$desktop is missing." >&2; exit 1; fi; \
			install -m 644 "$$desktop" "$(APPLICATIONS_DIR)/$$desktop"; \
		done; \
		mkdir -p "$(FINAL_AUTOSTART_DIR)"; \
		for desktop in $(INSTALL_AUTOSTART_ENTRIES); do \
			if [ ! -f "$$desktop" ]; then echo "Required autostart entry $$desktop is missing." >&2; exit 1; fi; \
			install -m 644 "$$desktop" "$(FINAL_AUTOSTART_DIR)/$$desktop"; \
		done
	
	@echo "Installing assets to $(FINAL_DATADIR)..."
	mkdir -p $(FINAL_DATADIR)/widgets $(FINAL_DATADIR)/scripts
	install -m 755 scripts/launcher.sh $(FINAL_DATADIR)/launcher.sh
	install -m 755 scripts/install-browser-tabs.sh $(FINAL_DATADIR)/scripts/install-browser-tabs.sh
	mkdir -p $(DESTDIR)$(PREFIX)/share/licenses/dock $(DESTDIR)$(PREFIX)/share/doc/dock
	install -m 644 LICENSE $(DESTDIR)$(PREFIX)/share/licenses/dock/LICENSE
	install -m 644 assets/licenses/Unifont-OFL-1.1.txt \
		$(DESTDIR)$(PREFIX)/share/licenses/dock/Unifont-OFL-1.1.txt
	install -m 644 assets/licenses/Google-Fonts-OFL-1.1-NOTICE.txt \
		$(DESTDIR)$(PREFIX)/share/licenses/dock/Google-Fonts-OFL-1.1-NOTICE.txt
	install -m 644 assets/licenses/Paper-icons-NOTICE.txt \
		$(DESTDIR)$(PREFIX)/share/licenses/dock/Paper-icons-NOTICE.txt
	install -m 644 assets/licenses/Paper-icons-CC-BY-SA-4.0.txt \
		$(DESTDIR)$(PREFIX)/share/licenses/dock/Paper-icons-CC-BY-SA-4.0.txt
	install -m 644 assets/licenses/Moka-icons-NOTICE.txt \
		$(DESTDIR)$(PREFIX)/share/licenses/dock/Moka-icons-NOTICE.txt
	install -m 644 assets/licenses/flag-icons-MIT.txt \
		$(DESTDIR)$(PREFIX)/share/licenses/dock/flag-icons-MIT.txt
	install -m 644 assets/licenses/Papirus-icons-NOTICE.txt \
		$(DESTDIR)$(PREFIX)/share/licenses/dock/Papirus-icons-NOTICE.txt
	install -m 644 assets/licenses/Papirus-GPL-3.0.txt \
		$(DESTDIR)$(PREFIX)/share/licenses/dock/Papirus-GPL-3.0.txt
	install -m 644 assets/licenses/Papirus-AUTHORS.txt \
		$(DESTDIR)$(PREFIX)/share/licenses/dock/Papirus-AUTHORS.txt
	install -m 644 assets/licenses/GNOME-Adwaita-NOTICE.txt \
		$(DESTDIR)$(PREFIX)/share/licenses/dock/GNOME-Adwaita-NOTICE.txt
	install -m 644 assets/licenses/GNOME-Adwaita-COPYING_CCBYSA3.txt \
		$(DESTDIR)$(PREFIX)/share/licenses/dock/GNOME-Adwaita-COPYING_CCBYSA3.txt
	install -m 644 docs/asset-licensing.md $(DESTDIR)$(PREFIX)/share/doc/dock/asset-licensing.md
	cp -r assets/. $(FINAL_DATADIR)/
	@set -eu; \
		for removed in \
			bluetooth/1-column.png bluetooth/2-column.png \
			bluetooth/AIR_Screenshot_2026-11-12_22-07-44.png \
			bluetooth/footer.png bluetooth/header.png bluetooth/off.png \
			bluetooth/on.png bluetooth/pair-card.png bluetooth/scan.png \
			bluetooth/scanned.png bluetooth/unpaired-card.png \
			svg/apps/headphones.svg svg/apps/phone.svg \
			svg/gui/bt-symbol.svg svg/gui/gear-btn.svg \
			svg/gui/header-icon.svg svg/gui/minimize-btn.svg \
			svg/gui/scan-icon.svg; do \
			rm -f "$(FINAL_DATADIR)/$$removed"; \
		done; \
		rmdir "$(FINAL_DATADIR)/bluetooth" 2>/dev/null || true
	cp -r config/widgets/. $(FINAL_DATADIR)/widgets/
	rm -f "$(FINAL_DATADIR)/fonts/Final Draft.otf"

	@echo "Indexing icon paths..."
	bash ./scripts/list_icons.sh $(FINAL_DATADIR)/icon_list.txt

	@echo "Installation complete!"

dist: build
	@echo "Creating release archive..."
	@set -eu; \
		stage=$$(mktemp -d .dock-dist.XXXXXX); \
		trap 'rm -rf "$$stage"' EXIT; \
		package="$$stage/$(DIST_NAME)"; \
		mkdir -p "$$package/assets" "$$package/scripts" "$$package/config/widgets"; \
		for bin in $(BUILD_BINARIES); do cp "$(BUILD_DIR)/$$bin" "$$package/"; done; \
		cp $(INSTALL_DESKTOP_ENTRIES) $(INSTALL_AUTOSTART_ENTRIES) "$$package/"; \
		cp Makefile README.md LICENSE "$$package/"; \
		mkdir -p "$$package/docs"; \
		cp docs/asset-licensing.md "$$package/docs/"; \
		cp -r assets/. "$$package/assets/"; \
		cp -r config/widgets/. "$$package/config/widgets/"; \
		cp scripts/launcher.sh scripts/install-browser-tabs.sh scripts/list_icons.sh "$$package/scripts/"; \
		chmod +x "$$package/scripts"/*.sh; \
		tar -czvf "$(DIST_ARCHIVE)" -C "$$stage" "$(DIST_NAME)"
	@echo "Archive $(DIST_ARCHIVE) successfully created!"

clean:
	cargo clean
	rm -f $(DIST_ARCHIVE)

uninstall:
	@set -eu; \
		for bin in $(BUILD_BINARIES); do rm -f "$(FINAL_BINDIR)/$$bin"; done; \
		for desktop in $(INSTALL_DESKTOP_ENTRIES); do \
			rm -f "$(APPLICATIONS_DIR)/$$desktop"; \
		done; \
		for desktop in $(INSTALL_AUTOSTART_ENTRIES); do \
			rm -f "$(FINAL_AUTOSTART_DIR)/$$desktop"; \
		done
	rm -f $(DESTDIR)$(PREFIX)/share/licenses/dock/LICENSE
	rm -f $(DESTDIR)$(PREFIX)/share/licenses/dock/Unifont-OFL-1.1.txt
	rm -f $(DESTDIR)$(PREFIX)/share/licenses/dock/Google-Fonts-OFL-1.1-NOTICE.txt
	rm -f $(DESTDIR)$(PREFIX)/share/licenses/dock/Paper-icons-NOTICE.txt
	rm -f $(DESTDIR)$(PREFIX)/share/licenses/dock/Paper-icons-CC-BY-SA-4.0.txt
	rm -f $(DESTDIR)$(PREFIX)/share/licenses/dock/Moka-icons-NOTICE.txt
	rm -f $(DESTDIR)$(PREFIX)/share/licenses/dock/flag-icons-MIT.txt
	rm -f $(DESTDIR)$(PREFIX)/share/licenses/dock/Papirus-icons-NOTICE.txt
	rm -f $(DESTDIR)$(PREFIX)/share/licenses/dock/Papirus-GPL-3.0.txt
	rm -f $(DESTDIR)$(PREFIX)/share/licenses/dock/Papirus-AUTHORS.txt
	rm -f $(DESTDIR)$(PREFIX)/share/licenses/dock/GNOME-Adwaita-NOTICE.txt
	rm -f $(DESTDIR)$(PREFIX)/share/licenses/dock/GNOME-Adwaita-COPYING_CCBYSA3.txt
	rm -f $(DESTDIR)$(PREFIX)/share/doc/dock/asset-licensing.md
	rmdir $(DESTDIR)$(PREFIX)/share/licenses/dock 2>/dev/null || true
	rmdir $(DESTDIR)$(PREFIX)/share/doc/dock 2>/dev/null || true
	@set -eu; \
		if [ -d assets ]; then \
			find assets \( -type f -o -type l \) -print | while IFS= read -r source; do \
				rel=$${source#assets/}; \
				rm -f "$(FINAL_DATADIR)/$$rel"; \
			done; \
			find assets -mindepth 1 -depth -type d -print | while IFS= read -r source; do \
				rel=$${source#assets/}; \
				rmdir "$(FINAL_DATADIR)/$$rel" 2>/dev/null || true; \
			done; \
		fi; \
		for removed in \
			bluetooth/1-column.png bluetooth/2-column.png \
			bluetooth/AIR_Screenshot_2026-11-12_22-07-44.png \
			bluetooth/footer.png bluetooth/header.png bluetooth/off.png \
			bluetooth/on.png bluetooth/pair-card.png bluetooth/scan.png \
			bluetooth/scanned.png bluetooth/unpaired-card.png \
			svg/apps/headphones.svg svg/apps/phone.svg \
			svg/gui/bt-symbol.svg svg/gui/gear-btn.svg \
			svg/gui/header-icon.svg svg/gui/minimize-btn.svg \
			svg/gui/scan-icon.svg; do \
			rm -f "$(FINAL_DATADIR)/$$removed"; \
		done; \
		rmdir "$(FINAL_DATADIR)/bluetooth" 2>/dev/null || true; \
		if [ -d config/widgets ]; then \
			find config/widgets \( -type f -o -type l \) -print | while IFS= read -r source; do \
				rel=$${source#config/widgets/}; \
				rm -f "$(FINAL_DATADIR)/widgets/$$rel"; \
			done; \
			find config/widgets -mindepth 1 -depth -type d -print | while IFS= read -r source; do \
				rel=$${source#config/widgets/}; \
				rmdir "$(FINAL_DATADIR)/widgets/$$rel" 2>/dev/null || true; \
			done; \
		fi; \
		rm -f "$(FINAL_DATADIR)/launcher.sh" \
			"$(FINAL_DATADIR)/scripts/install-browser-tabs.sh" \
			"$(FINAL_DATADIR)/fonts/Final Draft.otf" \
			"$(FINAL_DATADIR)/icon_list.txt"; \
		rmdir "$(FINAL_DATADIR)/scripts" "$(FINAL_DATADIR)/widgets" \
			"$(FINAL_DATADIR)" 2>/dev/null || true
	@echo "Uninstallation complete."
