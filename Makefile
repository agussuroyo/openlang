# Short commands for daily work on macOS, Windows and Linux. Run `make` to see them.
# Windows: run make from Git Bash. CI uses these same targets.

# What differs per system. Every target below is written once.
ifeq ($(OS),Windows_NT)
  # whisper.cpp's Vulkan shader build passes MSBuild's 260 character path limit under a deep
  # target directory.
  export CARGO_TARGET_DIR ?= C:/t
  SYSTEM := windows
else
  SYSTEM := $(shell uname -s)
endif

TARGET := $(or $(CARGO_TARGET_DIR),target)
# Set TRIPLE to build for another processor, e.g. TRIPLE=x86_64-apple-darwin.
RELEASE := $(TARGET)/$(if $(TRIPLE),$(TRIPLE)/)release
BUNDLE := $(RELEASE)/bundle
newest = $$(ls -t $(BUNDLE)/$(1) | head -1)

ifeq ($(SYSTEM),Darwin)
  # rustup and cmake from Homebrew are not on PATH by default.
  TOOLS := PATH="/opt/homebrew/opt/rustup/bin:/opt/homebrew/bin:$$PATH"
  BUNDLES := macos/OpenLang.app dmg/*.dmg
  OPEN := open $(BUNDLE)/macos/OpenLang.app
  INSTALL := mount=$$(mktemp -d) && hdiutil attach -nobrowse -readonly -quiet -mountpoint $$mount "$(call newest,dmg/*.dmg)" \
    && rm -rf /Applications/OpenLang.app && cp -R $$mount/OpenLang.app /Applications/; \
    status=$$?; hdiutil detach -quiet $$mount; [ $$status = 0 ] && open /Applications/OpenLang.app
else ifeq ($(SYSTEM),windows)
  BUNDLES := nsis/*.exe
  # onnxruntime's DirectML.dll goes beside the app; tauri-build wants it there before it compiles.
  DLLS := app/DirectML.dll
  # The app needs app/vulkan-1.dll and app/DirectML.dll beside it or on PATH.
  OPEN := PATH="$(CURDIR)/app:$$PATH" "$(RELEASE)/openlang.exe" &
  # The installer offers to open OpenLang when it is done.
  INSTALL := "$(call newest,nsis/*.exe)"
else
  BUNDLES := deb/*.deb appimage/*.AppImage
  OPEN := "$(call newest,appimage/*.AppImage)" &
  INSTALL := sudo apt install -y "$$(realpath $(call newest,deb/*.deb))" && (openlang &)
endif

.PHONY: help build dev open run install check test test-models test-realtime conventions ui

# Building the speakers crate makes ort download onnxruntime once into the user's cache (ORT_CACHE_DIR
# when set), DirectML.dll beside it.
# Again after Cargo.lock changes, so a new ort brings its own DirectML.dll. The cache folder is named by
# the sha256 that ort-sys picks: the first row for the target in its dist.tsv, as no provider feature is on.
app/DirectML.dll: Cargo.lock
	$(TOOLS) cargo build -q -p openlang-audio-speakers $(if $(TRIPLE),--target $(TRIPLE))
	triple=$${TRIPLE:-$$(rustc -vV | sed -n 's/^host: //p')}; \
	version=$$(sed -n '/^name = "ort-sys"/{n;s/^version = "\([^"]*\)".*/\1/p;}' Cargo.lock); \
	hash=$$(awk -v target=$$triple '$$1 == target { print $$4; exit }' \
		"$${CARGO_HOME:-$$HOME/.cargo}"/registry/src/*/ort-sys-$$version/build/download/dist.tsv); \
	cp "$${ORT_CACHE_DIR:-$$LOCALAPPDATA/ort.pyke.io}/dfbin/$$triple/$$hash/DirectML.dll" $@

# The UI's packages, installed again only when the lockfile changes.
UI_DEPS := ui/node_modules/.package-lock.json

help:
	@echo "make build          build OpenLang ($(BUNDLES) in $(BUNDLE))"
	@echo "make dev            run OpenLang with the UI reloading on every save"
	@echo "make open           open the last build"
	@echo "make run            build, then open"
	@echo "make install        build, then install it on this computer and open it"
	@echo "make check          format check, lint, UI types and lint"
	@echo "make test           fast tests: no models, no network, no real-time audio"
	@echo "make test-models    tests on real models (speaks real audio on macOS, needs network once)"
	@echo "make test-realtime  captions keep up with speech played in real time (minutes, a real machine)"
	@echo "                    ARGS=... passes more arguments to cargo test"
	@echo "make conventions    branch name and commit subjects since BASE (CONTRIBUTING.md)"
	@echo "                    TITLE=... also checks a pull request title"

$(UI_DEPS): ui/package-lock.json
	cd ui && npm ci

# The app crate embeds ui/dist when it compiles, so cargo needs it built first. Built again only when
# a UI source changed.
UI_BUILT := ui/dist/.built
ui: $(UI_BUILT)
$(UI_BUILT): $(UI_DEPS) $(shell find ui/src ui/*/index.html ui/vite.config.ts ui/tsconfig*.json -type f 2>/dev/null)
	cd ui && npm run build
	touch $@

dev: $(UI_DEPS) $(DLLS)
	cd app && $(TOOLS) npx --yes @tauri-apps/cli@2 dev

build: $(UI_DEPS) $(DLLS)
	cd app && $(TOOLS) npx --yes @tauri-apps/cli@2 build $(if $(TRIPLE),--target $(TRIPLE))
	@for b in $(BUNDLES); do ls -d $(BUNDLE)/$$b; done

open:
	$(OPEN)

run: build open

install: build
	$(INSTALL)

check: ui $(DLLS)
	$(TOOLS) cargo fmt --all --check
	$(TOOLS) cargo clippy -q --workspace --all-targets -- -D warnings
	cd ui && npm run typecheck && npm run lint

# Tests that need real models or real time are `#[ignore]`d with the target that runs them.
test: ui $(DLLS)
	$(TOOLS) cargo test --workspace $(ARGS)

test-models: ui $(DLLS)
	$(TOOLS) cargo test --workspace $(ARGS) -- --ignored --skip realtime_

test-realtime: ui $(DLLS)
	$(TOOLS) cargo test -p openlang-provider-whisper --test realtime $(ARGS) -- --ignored

# CONTRIBUTING.md describes these rules. TITLE and BRANCH reach the shell through the
# environment, so quotes in a pull request title cannot break the command.
TYPES := feat|fix|perf|refactor|docs|test|build|ci|chore|revert
BASE ?= origin/main
export TITLE BRANCH

conventions:
	@branch="$${BRANCH:-$$(git rev-parse --abbrev-ref HEAD)}"; bad=0; \
	if [ "$$branch" != main ] && ! printf '%s\n' "$$branch" | grep -Eq '^($(TYPES))/[a-z0-9]+(-[a-z0-9]+)*$$'; then \
	  echo "branch, want type/kebab-name: $$branch"; bad=1; fi; \
	subjects=$$(git log --no-merges --format=%s $(BASE)..HEAD) || exit 1; \
	wrong=$$(printf '%s\n%s\n' "$$subjects" "$$TITLE" \
	  | awk -v re='^($(TYPES))([(][a-z0-9-]+[)])?!?: [a-z0-9](.*[^.])?$$' 'NF && (!($$0 ~ re) || length > 72)'); \
	if [ -n "$$wrong" ]; then echo "subject, want type(scope): summary, 72 characters at most:"; \
	  printf '%s\n' "$$wrong" | sed 's/^/  /'; bad=1; fi; \
	exit $$bad
