.PHONY: clean clean_all

PROJ_DIR := $(dir $(abspath $(lastword $(MAKEFILE_LIST))))

EXTENSION_NAME=agent_memory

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
test_debug: test_extension_debug test_python_debug
test_release: test_extension_release test_python_release

# Plain-Python scenarios sqllogictest cannot express: the in-process reopen
# regression, the v2-to-v3 schema migration, the fts/BM25 flavor switch across
# reopen, the vss HNSW recipe (those two skip gracefully when the extension
# cannot be installed, e.g. offline), and the embedding/extraction clients
# against local stub HTTP servers.
test_python_debug: test_python_debug_reopen test_python_debug_migration test_python_debug_fts test_python_debug_hnsw test_python_debug_embed test_python_debug_extract
test_python_release: test_python_release_reopen test_python_release_migration test_python_release_fts test_python_release_hnsw test_python_release_embed test_python_release_extract

test_python_debug_%:
	$(PYTHON_VENV_BIN) test/$*_test.py build/debug/$(EXTENSION_NAME).duckdb_extension
test_python_release_%:
	$(PYTHON_VENV_BIN) test/$*_test.py build/release/$(EXTENSION_NAME).duckdb_extension

clean: clean_build clean_rust
clean_all: clean_configure clean
