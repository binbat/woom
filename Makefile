CTR=docker
NAME=woom

.PHONY: default
default: build

.PHONY: build
build: webapp
	cargo build --release --locked

.PHONY: all-in-one
all-in-one: webapp
	cargo build --release --locked --features all-in-one --bin woom

.PHONY: bins
bins: webapp
	cargo build --release --locked --features all-in-one --bins

.PHONY: webapp
webapp:
	npm run build

.PHONY: webapp-clean
webapp-clean:
	rm -rf static/dist

.PHONY: clean
clean: webapp-clean
	cargo clean
