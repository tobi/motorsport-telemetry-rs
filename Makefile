# Compatibility wrapper: the recipes live in the justfile (needs `just`, which
# `nix develop` provides).
.PHONY: build install uninstall clean

export PREFIX
export DESTDIR
export CARGO

CARGO ?= cargo

build:
	$(CARGO) build --release --bin motorsport-telemetry

install:
	just install

uninstall:
	just uninstall

clean:
	$(CARGO) clean
