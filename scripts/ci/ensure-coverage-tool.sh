#!/usr/bin/env bash
# Run the workflow's locked installation only when its actual executable needs repair.
set -euo pipefail

if [[ $# -lt 6 || $1 != cargo || $2 != install || $4 != --version || $6 != --locked ]]; then
    echo 'Expected cargo install TOOL --version VERSION --locked [installation options]' >&2
    exit 2
fi
tool=$3
expected=$5
case "$tool" in
    cargo-nextest|cargo-llvm-cov) ;;
    *) echo "Unsupported coverage tool: $tool" >&2; exit 2 ;;
esac
install_root=${CARGO_INSTALL_ROOT:-${CARGO_HOME:-$HOME/.cargo}}
binary="$install_root/bin/$tool"
matches_pin() {
    local output name version rest
    [[ -x "$binary" ]] || return 1
    output=$("$binary" "${tool#cargo-}" --version 2>/dev/null) || return 1
    read -r name version rest <<<"$output"
    [[ $name == "$tool" && $version == "$expected" ]]
}
if matches_pin; then
    echo "Verified $tool $expected in $install_root/bin"
    exit 0
fi
script_dir=$(cd -- "$(dirname -- "$0")" && pwd)
"$script_dir/install-native-cargo-tool.sh" "${@:3}" --root "$install_root" --force
if ! matches_pin; then
    echo "Installation did not produce $tool $expected in $install_root/bin" >&2
    exit 1
fi
