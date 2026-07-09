.PHONY: clean clean_all

PROJ_DIR := $(dir $(abspath $(lastword $(MAKEFILE_LIST))))

EXTENSION_NAME=agentmemory

# Unstable API required by duckdb-rs
USE_UNSTABLE_C_API=1

# Target DuckDB version
TARGET_DUCKDB_VERSION ?= v1.5.4

all: configure debug

# Include makefiles from DuckDB
include extension-ci-tools/makefiles/c_api_extensions/base.Makefile
include extension-ci-tools/makefiles/c_api_extensions/rust.Makefile

configure: venv platform extension_version

debug: build_extension_library_debug build_extension_with_metadata_debug

release: build_extension_library_release build_extension_with_metadata_release

test: test_debug
test_debug: test_extension_debug test_reopen_debug
test_release: test_extension_release test_reopen_release

# In-process reopen regression (see test/reopen_test.py for why this is not a
# sqllogictest)
test_reopen_debug:
	$(PYTHON_VENV_BIN) test/reopen_test.py build/debug/$(EXTENSION_NAME).duckdb_extension
test_reopen_release:
	$(PYTHON_VENV_BIN) test/reopen_test.py build/release/$(EXTENSION_NAME).duckdb_extension

clean: clean_build clean_rust
clean_all: clean_configure clean
