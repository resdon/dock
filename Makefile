# Makefile for dock
BINARY_NAME ?= dock
PREFIX ?= $(HOME)/.local
BINDIR ?= $(PREFIX)/bin
DATADIR ?= $(PREFIX)/share/dock

# Support standard DESTDIR for packaging
DESTDIR ?=

FINAL_BINDIR = $(DESTDIR)$(BINDIR)
FINAL_DATADIR = $(DESTDIR)$(DATADIR)

.PHONY: all build install uninstall dist clean

all: build

# Build target: only compiles from source when Cargo.toml is present.
# Precompiled release archives contain no Cargo.toml, so this is a no-op.
build:
	@if [ -f Cargo.toml ]; then \
		echo "Compiling $(BINARY_NAME) (release)..."; \
		cargo build --release --bins; \
	fi

install: build
	@echo "Installing $(BINARY_NAME) binary to $(FINAL_BINDIR)..."
	mkdir -p $(FINAL_BINDIR)
	@if [ -f $(BINARY_NAME) ]; then \
		install -m 755 $(BINARY_NAME) $(FINAL_BINDIR)/$(BINARY_NAME); \
	elif [ -f target/release/$(BINARY_NAME) ]; then \
		install -m 755 target/release/$(BINARY_NAME) $(FINAL_BINDIR)/$(BINARY_NAME); \
	else \
		echo "Release build artifact not found for $(BINARY_NAME). Run 'make build' first." >&2; \
		exit 1; \
	fi
	@if [ -f target/release/volume-widget ]; then \
		install -m 755 target/release/volume-widget $(FINAL_BINDIR)/volume-widget; \
	elif [ -f volume-widget ]; then \
		install -m 755 volume-widget $(FINAL_BINDIR)/volume-widget; \
	fi
	@if [ -f target/release/monitor-widget ]; then \
		install -m 755 target/release/monitor-widget $(FINAL_BINDIR)/monitor-widget; \
	elif [ -f monitor-widget ]; then \
		install -m 755 monitor-widget $(FINAL_BINDIR)/monitor-widget; \
	fi
	@if [ -f target/release/network-widget ]; then \
		install -m 755 target/release/network-widget $(FINAL_BINDIR)/network-widget; \
	elif [ -f network-widget ]; then \
		install -m 755 network-widget $(FINAL_BINDIR)/network-widget; \
	fi
	@if [ -f target/release/keyboard-widget ]; then \
		install -m 755 target/release/keyboard-widget $(FINAL_BINDIR)/keyboard-widget; \
	elif [ -f keyboard-widget ]; then \
		install -m 755 keyboard-widget $(FINAL_BINDIR)/keyboard-widget; \
	fi
	@if [ -f target/release/audio-widget ]; then \
		install -m 755 target/release/audio-widget $(FINAL_BINDIR)/audio-widget; \
	elif [ -f audio-widget ]; then \
		install -m 755 audio-widget $(FINAL_BINDIR)/audio-widget; \
	fi
	@if [ -f target/release/bluetooth-widget ]; then \
		install -m 755 target/release/bluetooth-widget $(FINAL_BINDIR)/bluetooth-widget; \
	elif [ -f bluetooth-widget ]; then \
		install -m 755 bluetooth-widget $(FINAL_BINDIR)/bluetooth-widget; \
	fi
	@if [ -f target/release/settings-widget ]; then \
		install -m 755 target/release/settings-widget $(FINAL_BINDIR)/settings-widget; \
	elif [ -f settings-widget ]; then \
		install -m 755 settings-widget $(FINAL_BINDIR)/settings-widget; \
	fi
	@if [ -f target/release/dock-browser-bridge ]; then \
		install -m 755 target/release/dock-browser-bridge $(FINAL_BINDIR)/dock-browser-bridge; \
	elif [ -f dock-browser-bridge ]; then \
		install -m 755 dock-browser-bridge $(FINAL_BINDIR)/dock-browser-bridge; \
	fi
	@if [ -f volume-widget.desktop ]; then \
		mkdir -p $(DESTDIR)$(PREFIX)/share/applications; \
		install -m 644 volume-widget.desktop $(DESTDIR)$(PREFIX)/share/applications/volume-widget.desktop; \
	fi
	@if [ -f monitor-widget.desktop ]; then \
		mkdir -p $(DESTDIR)$(PREFIX)/share/applications; \
		install -m 644 monitor-widget.desktop $(DESTDIR)$(PREFIX)/share/applications/monitor-widget.desktop; \
	fi
	@if [ -f network-widget.desktop ]; then \
		mkdir -p $(DESTDIR)$(PREFIX)/share/applications; \
		install -m 644 network-widget.desktop $(DESTDIR)$(PREFIX)/share/applications/network-widget.desktop; \
	fi
	@if [ -f keyboard-widget.desktop ]; then \
		mkdir -p $(DESTDIR)$(PREFIX)/share/applications; \
		install -m 644 keyboard-widget.desktop $(DESTDIR)$(PREFIX)/share/applications/keyboard-widget.desktop; \
	fi
	@if [ -f audio-widget.desktop ]; then \
		mkdir -p $(DESTDIR)$(PREFIX)/share/applications; \
		install -m 644 audio-widget.desktop $(DESTDIR)$(PREFIX)/share/applications/audio-widget.desktop; \
	fi
	@if [ -f bluetooth-widget.desktop ]; then \
		mkdir -p $(DESTDIR)$(PREFIX)/share/applications; \
		install -m 644 bluetooth-widget.desktop $(DESTDIR)$(PREFIX)/share/applications/bluetooth-widget.desktop; \
	fi
	@if [ -f settings-widget.desktop ]; then \
		mkdir -p $(DESTDIR)$(PREFIX)/share/applications; \
		install -m 644 settings-widget.desktop $(DESTDIR)$(PREFIX)/share/applications/settings-widget.desktop; \
	fi
	
	@echo "Installing assets to $(FINAL_DATADIR)..."
	mkdir -p $(FINAL_DATADIR)/fonts $(FINAL_DATADIR)/svg $(FINAL_DATADIR)/widgets \
		$(FINAL_DATADIR)/browser-tabs $(FINAL_DATADIR)/scripts
	install -m 755 scripts/launcher.sh $(FINAL_DATADIR)/launcher.sh
	install -m 755 scripts/install-browser-tabs.sh $(FINAL_DATADIR)/scripts/install-browser-tabs.sh
	cp -r assets/fonts/. $(FINAL_DATADIR)/fonts/
	cp -r assets/svg/. $(FINAL_DATADIR)/svg/
	cp -r assets/browser-tabs/. $(FINAL_DATADIR)/browser-tabs/
	cp -r config/widgets/. $(FINAL_DATADIR)/widgets/

	@echo "Indexing icon paths..."
	bash ./scripts/list_icons.sh $(FINAL_DATADIR)/icon_list.txt

	@echo "Installation complete!"

dist: build
	@echo "Creating release archive..."
	rm -rf dock-linux-amd64 dock-linux-amd64.tar.gz
	mkdir -p dock-linux-amd64/assets/fonts dock-linux-amd64/assets/svg dock-linux-amd64/assets/browser-tabs dock-linux-amd64/scripts dock-linux-amd64/config/widgets
	cp target/release/$(BINARY_NAME) dock-linux-amd64/
	cp target/release/dock-browser-bridge dock-linux-amd64/
	cp target/release/volume-widget dock-linux-amd64/
	cp volume-widget.desktop dock-linux-amd64/
	cp target/release/monitor-widget dock-linux-amd64/
	cp monitor-widget.desktop dock-linux-amd64/
	cp target/release/network-widget dock-linux-amd64/
	cp network-widget.desktop dock-linux-amd64/
	cp target/release/keyboard-widget dock-linux-amd64/
	cp keyboard-widget.desktop dock-linux-amd64/
	cp target/release/audio-widget dock-linux-amd64/
	cp audio-widget.desktop dock-linux-amd64/
	cp target/release/bluetooth-widget dock-linux-amd64/
	cp bluetooth-widget.desktop dock-linux-amd64/
	cp target/release/settings-widget dock-linux-amd64/
	cp settings-widget.desktop dock-linux-amd64/
	cp Makefile dock-linux-amd64/
	cp -r assets/fonts/. dock-linux-amd64/assets/fonts/
	cp -r assets/svg/. dock-linux-amd64/assets/svg/
	cp -r assets/browser-tabs/. dock-linux-amd64/assets/browser-tabs/
	cp -r config/widgets/. dock-linux-amd64/config/widgets/
	cp scripts/launcher.sh dock-linux-amd64/scripts/
	cp scripts/install-browser-tabs.sh dock-linux-amd64/scripts/
	cp scripts/list_icons.sh dock-linux-amd64/scripts/
	chmod +x dock-linux-amd64/scripts/*.sh
	tar -czvf dock-linux-amd64.tar.gz dock-linux-amd64
	rm -rf dock-linux-amd64
	@echo "Archive dock-linux-amd64.tar.gz successfully created!"

clean:
	cargo clean
	rm -f dock-linux-amd64.tar.gz

uninstall:
	rm -f $(FINAL_BINDIR)/$(BINARY_NAME)
	rm -f $(FINAL_BINDIR)/dock-browser-bridge
	rm -f $(FINAL_BINDIR)/volume-widget
	rm -f $(FINAL_BINDIR)/monitor-widget
	rm -f $(FINAL_BINDIR)/network-widget
	rm -f $(FINAL_BINDIR)/keyboard-widget
	rm -f $(FINAL_BINDIR)/audio-widget
	rm -f $(FINAL_BINDIR)/bluetooth-widget
	rm -f $(FINAL_BINDIR)/settings-widget
	rm -f $(DESTDIR)$(PREFIX)/share/applications/volume-widget.desktop
	rm -f $(DESTDIR)$(PREFIX)/share/applications/monitor-widget.desktop
	rm -f $(DESTDIR)$(PREFIX)/share/applications/network-widget.desktop
	rm -f $(DESTDIR)$(PREFIX)/share/applications/keyboard-widget.desktop
	rm -f $(DESTDIR)$(PREFIX)/share/applications/audio-widget.desktop
	rm -f $(DESTDIR)$(PREFIX)/share/applications/bluetooth-widget.desktop
	rm -f $(DESTDIR)$(PREFIX)/share/applications/settings-widget.desktop
	rm -rf $(FINAL_DATADIR)
	@echo "Uninstallation complete."
