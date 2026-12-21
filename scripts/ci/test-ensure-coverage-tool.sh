#!/usr/bin/env bash
# Integration replay using genuine Cargo-installed tools in disposable roots.
set -euo pipefail
script_dir=$(cd -- "$(dirname -- "$0")" && pwd)
fixture=$(mktemp -d "${TMPDIR:-/tmp}/coverage-tool-test.XXXXXXXX")
trap 'rm -rf -- "$fixture"' EXIT
build_dir=${COVERAGE_TOOL_TEST_TARGET:-"$fixture/target"}
# These are real releases with different version output. A caller can supply its
# existing wrong-version executable to avoid compiling the second release.
wrong_cov=${COVERAGE_TOOL_TEST_OTHER_COV:-}
if [[ -z "$wrong_cov" ]]; then
    cargo install cargo-llvm-cov --version 0.9.1 --locked --root "$fixture/other" --target-dir "$build_dir"
    wrong_cov="$fixture/other/bin/cargo-llvm-cov"
fi
[[ $("$wrong_cov" llvm-cov --version) == 'cargo-llvm-cov 0.9.1' ]]
export CARGO_INSTALL_ROOT="$fixture/initially-absent"
install_cov() {
    bash "$script_dir/ensure-coverage-tool.sh" cargo install cargo-llvm-cov --version 0.8.5 --locked --target-dir "$build_dir"
}
install_cov
[[ $("$CARGO_INSTALL_ROOT/bin/cargo-llvm-cov" llvm-cov --version) == 'cargo-llvm-cov 0.8.5' ]]
for scenario in metadata-free wrong-version; do
    export CARGO_INSTALL_ROOT="$fixture/$scenario"
    mkdir -p "$CARGO_INSTALL_ROOT/bin"
    if [[ $scenario == metadata-free ]]; then
        cp "$fixture/initially-absent/bin/cargo-llvm-cov" "$CARGO_INSTALL_ROOT/bin/"
        CARGO_NET_OFFLINE=true install_cov
        test ! -e "$CARGO_INSTALL_ROOT/.crates.toml"
    else
        cp "$wrong_cov" "$CARGO_INSTALL_ROOT/bin/cargo-llvm-cov"
        install_cov
    fi
    [[ $("$CARGO_INSTALL_ROOT/bin/cargo-llvm-cov" llvm-cov --version) == 'cargo-llvm-cov 0.8.5' ]]
done
echo 'Verified absent, pinned without Cargo metadata, and wrong-version executables.'
