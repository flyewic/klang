PREFIX ?= $(HOME)/.local
BINDIR ?= $(PREFIX)/bin
SYSTEMD_USER_DIR ?= $(HOME)/.config/systemd/user
APPLICATIONS_DIR ?= $(PREFIX)/share/applications
ICONS_DIR ?= $(PREFIX)/share/icons/hicolor

BINS := klangd klang klang-control klang-desktop klang-gui
UNITS := klangd.service klang-control.service klang-desktop.service
DESKTOP_ID := dev.klang.Klang

.PHONY: all build install uninstall check

all: build

build:
	cargo build --release -p klangd -p klang -p klang-control -p klang-desktop -p klang-gui

install: build
	install -d "$(BINDIR)" "$(SYSTEMD_USER_DIR)" "$(APPLICATIONS_DIR)" "$(ICONS_DIR)"
	@for bin in $(BINS); do \
		install -m 755 "target/release/$$bin" "$(BINDIR)/$$bin"; \
	done
	@for unit in $(UNITS); do \
		sed "s|%h/.local/bin|$(BINDIR)|g" "assets/systemd/$$unit" > "$(SYSTEMD_USER_DIR)/$$unit"; \
		chmod 644 "$(SYSTEMD_USER_DIR)/$$unit"; \
	done
	rm -f "$(APPLICATIONS_DIR)/klang.desktop"
	sed "s|^Exec=klang-gui$$|Exec=$(BINDIR)/klang-gui|" assets/desktop/klang.desktop > "$(APPLICATIONS_DIR)/$(DESKTOP_ID).desktop"
	chmod 644 "$(APPLICATIONS_DIR)/$(DESKTOP_ID).desktop"
	cp -r assets/icons/hicolor/. "$(ICONS_DIR)/"
	@if command -v gtk-update-icon-cache >/dev/null 2>&1; then \
		gtk-update-icon-cache -f -t "$(ICONS_DIR)" 2>/dev/null || true; \
	fi
	@if command -v update-desktop-database >/dev/null 2>&1; then \
		update-desktop-database "$(APPLICATIONS_DIR)" 2>/dev/null || true; \
	fi
	@if command -v kbuildsycoca6 >/dev/null 2>&1; then \
		kbuildsycoca6 --noincremental 2>/dev/null || true; \
	fi
	@if command -v systemctl >/dev/null 2>&1; then \
		systemctl --user daemon-reload || true; \
	fi
	@echo "Installed Klang binaries to $(BINDIR), systemd units to $(SYSTEMD_USER_DIR), desktop entry to $(APPLICATIONS_DIR)/$(DESKTOP_ID).desktop, and icons to $(ICONS_DIR)."

uninstall:
	@for bin in $(BINS); do \
		rm -f "$(BINDIR)/$$bin"; \
	done
	@for unit in $(UNITS); do \
		rm -f "$(SYSTEMD_USER_DIR)/$$unit"; \
	done
	rm -f "$(APPLICATIONS_DIR)/$(DESKTOP_ID).desktop" "$(APPLICATIONS_DIR)/klang.desktop"
	rm -f "$(ICONS_DIR)/scalable/apps/$(DESKTOP_ID).svg" \
		"$(ICONS_DIR)/symbolic/apps/$(DESKTOP_ID)-symbolic.svg" \
		"$(ICONS_DIR)"/*/apps/$(DESKTOP_ID).png
	@if command -v systemctl >/dev/null 2>&1; then \
		systemctl --user daemon-reload || true; \
	fi

check:
	cargo xtask check
