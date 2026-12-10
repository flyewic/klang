PREFIX ?= $(HOME)/.local
BINDIR ?= $(PREFIX)/bin
SYSTEMD_USER_DIR ?= $(HOME)/.config/systemd/user
APPLICATIONS_DIR ?= $(HOME)/.local/share/applications

BINS := klangd klang klang-control klang-desktop klang-gui
UNITS := klangd.service klang-control.service klang-desktop.service

.PHONY: all build install uninstall check

all: build

build:
	cargo build --release -p klangd -p klang -p klang-control -p klang-desktop -p klang-gui

install: build
	install -d "$(BINDIR)" "$(SYSTEMD_USER_DIR)" "$(APPLICATIONS_DIR)"
	@for bin in $(BINS); do \
		install -m 755 "target/release/$$bin" "$(BINDIR)/$$bin"; \
	done
	@for unit in $(UNITS); do \
		sed "s|%h/.local/bin|$(BINDIR)|g" "assets/systemd/$$unit" > "$(SYSTEMD_USER_DIR)/$$unit"; \
		chmod 644 "$(SYSTEMD_USER_DIR)/$$unit"; \
	done
	sed "s|^Exec=klang-gui$$|Exec=$(BINDIR)/klang-gui|" assets/desktop/klang.desktop > "$(APPLICATIONS_DIR)/klang.desktop"
	chmod 644 "$(APPLICATIONS_DIR)/klang.desktop"
	@if command -v systemctl >/dev/null 2>&1; then \
		systemctl --user daemon-reload || true; \
	fi
	@echo "Installed Klang binaries to $(BINDIR), systemd units to $(SYSTEMD_USER_DIR), and desktop entry to $(APPLICATIONS_DIR)."

uninstall:
	@for bin in $(BINS); do \
		rm -f "$(BINDIR)/$$bin"; \
	done
	@for unit in $(UNITS); do \
		rm -f "$(SYSTEMD_USER_DIR)/$$unit"; \
	done
	rm -f "$(APPLICATIONS_DIR)/klang.desktop"
	@if command -v systemctl >/dev/null 2>&1; then \
		systemctl --user daemon-reload || true; \
	fi

check:
	cargo xtask check
