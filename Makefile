# rustup installs into ~/.cargo/bin; find it even if it is not in PATH.
export PATH := $(HOME)/.cargo/bin:$(PATH)

# Installs for the current user by default. For everyone:
#   make build && sudo make install PREFIX=/usr/local
CARGO  ?= cargo
PREFIX ?= $(HOME)/.local
BIN    := target/release/imge
FILE   ?=
ARGS   ?=
# Cargo features for `make build` and `make install`, such as bundled-libjpeg.
FEATURES ?=
BINDIR  := $(DESTDIR)$(PREFIX)/bin
APPDIR  := $(DESTDIR)$(PREFIX)/share/applications
HICOLOR := $(DESTDIR)$(PREFIX)/share/icons/hicolor
ICON_SIZES := 16 24 32 48 64 128 256 512
MIME_TYPES := image/png image/jpeg image/webp image/bmp image/x-bmp image/gif image/tiff image/x-icon image/vnd.microsoft.icon image/heic image/heif
# Keep local paths (home directory, username) out of release binaries.
# Note: Cargo ignores build.rustflags when the RUSTFLAGS environment variable is set.
CARGO_HOME_DIR := $(or $(CARGO_HOME),$(HOME)/.cargo)
REMAP_PATHS = --config 'build.rustflags=["--remap-path-prefix=$(CARGO_HOME_DIR)=/cargo","--remap-path-prefix=$(CURDIR)=/imge"]'

# Under sudo, HOME is root's: the default PREFIX would install into /root/.local.
define not_root_home
	@if [ "$$(id -u)" = 0 ] && [ "$(origin PREFIX)" = file ]; then \
		echo "as root, give PREFIX: sudo make $@ PREFIX=/usr/local (or run make $@ without sudo)"; exit 1; fi
endef

# Builds first, but never as root: that would leave root-owned files in target/.
define build_unless_root
	@if [ "$$(id -u)" != 0 ]; then $(MAKE) --no-print-directory build; \
	elif [ ! -x $(BIN) ]; then echo "$(BIN) not found: run 'make build' first, without sudo"; exit 1; fi
endef

# Tells the desktop about the change. Skipped for staged installs. An icon cache
# is only updated if there is one: a new one would hide icons added later.
define refresh
	@if [ -z "$(DESTDIR)" ]; then \
		update-desktop-database -q "$(APPDIR)" 2>/dev/null; \
		if [ -f "$(HICOLOR)/icon-theme.cache" ]; then gtk-update-icon-cache -qtf "$(HICOLOR)"; fi; \
		touch "$(HICOLOR)" 2>/dev/null; \
	fi; true
endef

.DEFAULT_GOAL := help
.PHONY: help build release run dev test lint fmt check install associate-mime uninstall clean distclean bench

help: ## Show this list
	@awk -F ':.*## ' '/^[a-z-]+:.*## / {printf "  make %-15s %s\n", $$1, $$2}' $(MAKEFILE_LIST)

build: ## Build the optimised app (target/release/imge)
	$(CARGO) build --release --locked $(if $(FEATURES),--features "$(FEATURES)") $(REMAP_PATHS)

release: build

# Starts the binary directly: "cargo run" would build it again without REMAP_PATHS.
run: build ## Build and start (make run FILE=photo.png)
	./$(BIN) $(if $(FILE),"$(FILE)") $(ARGS)

dev: ## Build and start a debug version
	$(CARGO) run -- $(if $(FILE),"$(FILE)") $(ARGS)

test: ## Run all tests
	$(CARGO) test --locked

lint: ## Check formatting and common mistakes
	$(CARGO) fmt --all --check
	$(CARGO) clippy --all-targets --locked -- -D warnings

fmt: ## Format the code
	$(CARGO) fmt --all

check: lint test ## What CI runs: do this before a push

bench: build ## Measure startup, memory and image operations
	python3 bench/run_benchmarks.py

install: ## Build and install the app, menu entry and icons
	$(not_root_home)
	$(build_unless_root)
	install -Dm755 $(BIN) "$(BINDIR)/imge"
	install -Dm644 assets/imge.desktop "$(APPDIR)/imge.desktop"
	sed -i 's|@BIN@|$(PREFIX)/bin/imge|' "$(APPDIR)/imge.desktop"
	for s in $(ICON_SIZES); do \
		install -Dm644 "assets/icons/$${s}x$${s}.png" "$(HICOLOR)/$${s}x$${s}/apps/imge.png" || exit 1; \
	done
	install -Dm644 assets/icons/imge.svg "$(HICOLOR)/scalable/apps/imge.svg"
	$(refresh)
	@echo "To open images with imge by default: make associate-mime"

associate-mime: ## Make imge the default viewer for all its image types
	@for mime in $(MIME_TYPES); do \
		xdg-mime default imge.desktop $$mime 2>/dev/null || true; \
		gio mime $$mime imge.desktop >/dev/null 2>&1 || true; \
	done

uninstall: ## Remove what install added
	$(not_root_home)
	rm -f "$(BINDIR)/imge" "$(APPDIR)/imge.desktop" \
		"$(HICOLOR)"/*/apps/imge.png "$(HICOLOR)/scalable/apps/imge.svg"
	$(refresh)

clean: ## Delete build files (target/)
	$(CARGO) clean

distclean: clean ## Also delete backup files and .cache
	rm -f *.rs.bk *~
	rm -rf .cache
